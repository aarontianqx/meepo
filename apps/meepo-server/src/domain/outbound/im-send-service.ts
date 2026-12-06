import { createHash } from 'node:crypto';
import type { CanonicalEvent, ImSendParams, ImSendResult } from '@meepo/protocol';
import type { Session } from '@meepo/core';

import type { Channel, ChannelService } from '../channels/channel-service.js';
import { validation } from '../errors.js';
import { SlidingWindowLimit } from '../../infra/limits/sliding-window-limit.js';
import { botAuthorName } from '../im/bot-author.js';
import { GROUP_MAIN_SUB_ID } from '../im/im-router.js';
import type { SessionService } from '../sessions/session-service.js';
import type { TicketService } from '../tickets/ticket-service.js';
import type { ImOutboundRepository, ImOutboundWindow } from './im-outbound-repository.js';

/** What one session or ticket may post per hour, so a looping agent cannot flood a chat. */
const POSTS_PER_HOUR = 20;

/** Where a message is posted: a chat's main stream, or a thread under `anchorMessageId`. */
export interface ImSendTarget {
  chatId: string;
  anchorMessageId?: string;
}

export interface ImGateway {
  /** Posts text; `uuid` makes the platform drop a repeated post of the same message. */
  sendText(
    channelId: string,
    target: ImSendTarget,
    text: string,
    uuid: string
  ): Promise<{ messageId: string }>;
}

/** Tells a session's worker about transcript records added without a turn. */
export interface ContextAnnouncer {
  announceContext(sessionId: string, events: CanonicalEvent[]): Promise<void>;
}

interface ResolvedTarget {
  channel: Channel;
  window: ImOutboundWindow;
  post: ImSendTarget;
  /** The session or ticket making the call; the key of its post limit. */
  caller: string;
  /** The session issuing the call; it already knows what it sent. */
  callerSessionId?: string;
}

/**
 * Posts a message the agent chose to send (`ImSend`) and keeps the transcript of the window it
 * lands in complete: people will reply to that message, and the agent answering must have seen it.
 * The caller's run lease and resource ownership are checked by the worker channel before this runs.
 */
export class ImSendService {
  private readonly postLimit = new SlidingWindowLimit(POSTS_PER_HOUR, 60 * 60 * 1000);

  constructor(
    private readonly outbound: ImOutboundRepository,
    private readonly channels: ChannelService,
    private readonly sessions: SessionService,
    private readonly tickets: TicketService,
    private readonly announcer: ContextAnnouncer,
    private readonly gateway: ImGateway
  ) {}

  async send(params: ImSendParams): Promise<ImSendResult> {
    // Wire input: the worker channel does not schema-check params.
    if (typeof params.text !== 'string' || !params.text.trim())
      throw validation('Message text cannot be empty');
    if (!params.idempotencyKey) throw validation('idempotencyKey is required');

    const prior = await this.outbound.getByIdempotencyKey(params.idempotencyKey);
    if (prior) return { messageId: prior.externalMessageId, chatId: prior.chatId };

    const target = await this.resolveTarget(params);
    if (!this.postLimit.tryHit(target.caller))
      throw validation(`ImSend limit reached: at most ${POSTS_PER_HOUR} posts per hour`);
    // Post first and record after: a refused post leaves no phantom message in any transcript.
    const { messageId } = await this.gateway.sendText(
      target.channel.id,
      target.post,
      params.text,
      createHash('sha256').update(params.idempotencyKey).digest('hex').slice(0, 36)
    );

    const targetSession = await this.sessions.findByThread(
      target.channel.spaceId,
      target.window.chatId,
      target.window.subId,
      target.channel.id
    );
    const deliverTo =
      targetSession && targetSession.id !== target.callerSessionId ? targetSession.id : undefined;
    const event = this.outbound.TxRecord(
      {
        ...target.window,
        idempotencyKey: params.idempotencyKey,
        externalMessageId: messageId,
        author: botAuthorName(target.channel.name),
        text: params.text,
        createdAt: Date.now(),
      },
      deliverTo
    );
    if (deliverTo && event) await this.announcer.announceContext(deliverTo, [event]);
    return { messageId, chatId: target.window.chatId };
  }

  private async resolveTarget(params: ImSendParams): Promise<ResolvedTarget> {
    if (params.sessionId) {
      const session = await this.sessions.getSession(params.sessionId);
      const channel = this.channelOf(session);
      if (params.targetChatId && params.targetChatId !== session.chatId) {
        if (!channel.boundChatIds.includes(params.targetChatId))
          throw validation(`Target chat is not permitted: ${params.targetChatId}`);
        return {
          channel,
          window: { channelId: channel.id, chatId: params.targetChatId, subId: GROUP_MAIN_SUB_ID },
          post: { chatId: params.targetChatId },
          caller: session.id,
          callerSessionId: session.id,
        };
      }
      return {
        ...this.ownWindow(channel, session),
        caller: session.id,
        callerSessionId: session.id,
      };
    }
    if (params.ticketId) {
      // A ticket reports back to the window it came from, nowhere else.
      const ticket = await this.tickets.getTicket(params.ticketId);
      if (!ticket.originSessionId) throw validation('Ticket has no origin window to post to');
      if (params.targetChatId) throw validation('Ticket runs can only post to their origin window');
      const origin = await this.sessions.getSession(ticket.originSessionId);
      return { ...this.ownWindow(this.channelOf(origin), origin), caller: ticket.id };
    }
    throw validation('Either sessionId or ticketId is required');
  }

  private channelOf(session: Session): Channel {
    if (!session.channelId) throw validation('Session does not belong to an IM channel');
    return this.channels.get(session.channelId);
  }

  private ownWindow(channel: Channel, session: Session): Omit<ResolvedTarget, 'caller'> {
    if (session.kind === 'thread' && !session.anchorMessageId)
      throw validation('Thread session has no message to reply under');
    return {
      channel,
      window: { channelId: channel.id, chatId: session.chatId, subId: session.threadId },
      post: {
        chatId: session.chatId,
        anchorMessageId: session.kind === 'thread' ? session.anchorMessageId : undefined,
      },
    };
  }
}
