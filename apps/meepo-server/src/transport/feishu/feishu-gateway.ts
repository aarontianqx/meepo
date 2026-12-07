import type { InboundInbox } from '../../domain/im/inbound-inbox.js';
import { createHash } from 'node:crypto';

import type { Session } from '@meepo/core';
import { formatQuotedMessage, type ImageReference } from '@meepo/protocol';
import { botAuthorName } from '../../domain/im/bot-author.js';
import { SlidingWindowLimit } from '../../infra/limits/sliding-window-limit.js';
import type { DispatchOutcome, DispatchService } from '../../domain/dispatch/dispatch-service.js';
import { NoOnlineWorkerError } from '../../domain/errors.js';
import {
  decideInbound,
  GROUP_MAIN_SUB_ID,
  windowIdOf,
  type InboundDecision,
  type InboundMessage,
} from '../../domain/im/im-router.js';
import {
  MAIN_STREAM_LIMITS,
  afterLastReset,
  mainStreamContextNote,
  selectMainStreamContext,
  type MainStreamContextKind,
} from '../../domain/im/main-stream-context.js';
import type { RunRepository } from '../../domain/runs/run-repository.js';
import type { SessionService } from '../../domain/sessions/session-service.js';
import type { TranscriptService } from '../../domain/sessions/transcript-service.js';
import type { SpaceRepository } from '../../domain/spaces/space-repository.js';
import type { ImOutboundRepository } from '../../domain/outbound/im-outbound-repository.js';
import type {
  QuestionAnswerOutcome,
  QuestionRejection,
  QuestionService,
} from '../../domain/questions/question-service.js';
import { buildProcessingCard } from './card-streamer.js';
import { DedupCache } from './dedup-cache.js';
import {
  CARD_PLACEHOLDER,
  IMAGE_PLACEHOLDER,
  type CardActionResponse,
  type FeishuCardActionEvent,
  type FeishuClient,
  type FeishuMessageEvent,
} from './feishu-client.js';
import { parsePostContent } from './post-content.js';
import { ANSWER_QUESTION_ACTION, selectionOfCallback } from './question-card.js';

const MESSAGE_DEDUP_TTL_MS = 30 * 60 * 1000;
const WORKER_OFFLINE_TEXT = '当前没有在线的 worker，消息已排队，worker 恢复后会自动处理。';
const NEW_COMMAND = '/new';
const BACKFILL_WINDOW_MS = 24 * 60 * 60 * 1000;
const THREAD_SEED_LIMIT = 50;
/** Images taken from the message a turn replies to; the turn's own images are never capped. */
const MAX_QUOTED_IMAGES = 4;
/** What one session records of other bots' chatter, so a noisy bot cannot fill its context. */
const BOT_RECORD_LIMIT = 30;
const BOT_RECORD_WINDOW_MS = 60 * 60 * 1000;
const CARD_UPGRADE_NOTICE = '请升级至最新版本客户端，以查看内容';

export interface FeishuGatewayDeps {
  inbox?: InboundInbox;
  channelId?: string;
  channelSpaceId?: string;
  allowedOpenIds?: string[];
  boundChatIds?: string[];
  outboundRepo?: ImOutboundRepository;
  questions?: Pick<QuestionService, 'answer' | 'supersedeOpen'>;
  client: FeishuClient;
  sessionService: SessionService;
  dispatchService: DispatchService;
  transcriptService: TranscriptService;
  spaces: SpaceRepository;
  runs: RunRepository;
  botOpenId: string;
  defaultSpaceId?: string;
  dedup?: DedupCache;
  onError?: (err: unknown) => void;
}

/**
 * Feishu IM transport: normalizes inbound events, runs the pure decision
 * chain from `domain/im`, then executes the dispatch (prewarm / thread / p2p)
 * against the domain services. All Feishu I/O goes through the narrow
 * {@link FeishuClient} port.
 */
export class FeishuGateway {
  private readonly dedup: DedupCache;
  /** windowId -> sessionId for every window this gateway has engaged. */
  private readonly windowSessions = new Map<string, string>();
  /** Messages already told that no worker is online; their retries stay quiet. */
  private readonly offlineNoticed = new Set<string>();
  /** Display names seen in @mentions; the only place a bot's name shows up in its own events. */
  private readonly mentionNames = new Map<string, string>();
  private readonly botRecordLimit = new SlidingWindowLimit(BOT_RECORD_LIMIT, BOT_RECORD_WINDOW_MS);
  private readonly onError: (err: unknown) => void;

  constructor(private readonly deps: FeishuGatewayDeps) {
    this.dedup = deps.dedup ?? new DedupCache(MESSAGE_DEDUP_TTL_MS);
    this.onError = deps.onError ?? (() => undefined);
  }

  /** Entry point for the raw WS event. Never throws. */
  async handleEvent(event: FeishuMessageEvent): Promise<void> {
    try {
      this.rememberMentionNames(event);
      if (event.sender?.sender_type && event.sender.sender_type !== 'user') {
        await this.recordBotMessage(event);
        return;
      }
      const msg = normalizeMessage(event, this.deps.botOpenId);
      if (!msg) return;
      await this.handleInbound(msg);
    } catch (err: unknown) {
      this.report(err);
    }
  }

  private rememberMentionNames(event: FeishuMessageEvent): void {
    for (const mention of event.message.mentions ?? []) {
      if (mention.id?.open_id && mention.name)
        this.mentionNames.set(mention.id.open_id, mention.name);
    }
  }

  /**
   * A message another app's bot posted in a group: it joins the transcript of the session in its
   * window, if one exists, and never starts a turn. Without a session it is dropped; the history
   * import of a session opening later reads it from the platform.
   */
  private async recordBotMessage(event: FeishuMessageEvent): Promise<void> {
    const { message } = event;
    const senderOpenId = event.sender?.sender_id?.open_id;
    if (!senderOpenId || senderOpenId === this.deps.botOpenId || message.chat_type !== 'group')
      return;
    if (this.dedup.has(message.message_id)) return;
    const spaceId = (await this.chatSpaceMap()).get(message.chat_id);
    if (!spaceId) return;
    const session = await this.deps.sessionService.findByThread(
      spaceId,
      message.chat_id,
      message.thread_id ?? GROUP_MAIN_SUB_ID,
      this.deps.channelId
    );
    if (!session || !this.botRecordLimit.tryHit(session.id)) return;

    const { transcriptService, dispatchService } = this.deps;
    const seqBefore = await transcriptService.latestSeq(session.id);
    const recorded = await transcriptService.appendMessage(session.id, {
      externalMessageId: message.message_id,
      role: 'user',
      author: botAuthorName(this.mentionNames.get(senderOpenId) ?? senderOpenId),
      authorOpenId: senderOpenId,
      content: shortenedForContext(botMessageText(message.message_type, message.content)),
      sentAt: Number(message.create_time) || undefined,
      timestamp: Number(message.create_time) || Date.now(),
    });
    this.dedup.add(message.message_id);
    // A redelivered event returns the stored record; only a new one is news to the worker.
    if (recorded.seq > seqBefore) await dispatchService.announceContext(session.id, [recorded]);
  }

  /**
   * Re-delivers group messages from the last 24 hours that arrived while the
   * server was down. The normal pipeline filters them: already processed
   * messages are deduplicated, and only @bot or engaged-thread messages
   * dispatch. Commands and unreadable types are not replayed.
   */
  async backfill(): Promise<void> {
    const since = Date.now() - BACKFILL_WINDOW_MS;
    for (const chatId of (await this.chatSpaceMap()).keys()) {
      try {
        for (const event of (await this.deps.client.listRecentMessages?.(chatId, since)) ?? []) {
          const msg = normalizeMessage(event, this.deps.botOpenId);
          if (!msg || msg.unsupportedType || isNewCommand(msg)) continue;
          try {
            await this.handleInbound(msg);
          } catch (err: unknown) {
            this.report(err);
          }
        }
      } catch (err: unknown) {
        this.report(err);
      }
    }
  }

  async recover(): Promise<void> {
    for (const message of this.deps.inbox?.pending(this.deps.channelId ?? 'feishu') ?? []) {
      try {
        await this.handleInbound(message);
      } catch (error) {
        this.report(error);
      }
    }
  }
  private readonly inbound = new Map<string, Promise<void>>();
  handleInbound(msg: InboundMessage): Promise<void> {
    const pending = this.inbound.get(msg.messageId);
    if (pending) return pending;
    const channel = this.deps.channelId ?? 'feishu';
    this.deps.inbox?.put(channel, msg);
    const task = this.processInbound(msg)
      .then(() => this.deps.inbox?.done(channel, msg.messageId))
      .finally(() => this.inbound.delete(msg.messageId));
    this.inbound.set(msg.messageId, task);
    return task;
  }
  private async processInbound(msg: InboundMessage): Promise<void> {
    if (this.dedup.has(msg.messageId)) return;
    if (
      this.deps.channelId &&
      (await this.deps.dispatchService.hasProcessedMessage(this.deps.channelId, msg.messageId))
    )
      return;
    if (
      msg.chatType === 'p2p' &&
      this.deps.allowedOpenIds?.length &&
      !this.deps.allowedOpenIds.includes(msg.senderOpenId)
    )
      return;

    const spaceByChat = await this.chatSpaceMap();
    const spaceId = msg.chatType === 'p2p' ? this.deps.defaultSpaceId : spaceByChat.get(msg.chatId);
    if (spaceId && msg.threadId) await this.warmThreadWindow(spaceId, msg.chatId, msg.threadId);

    if (
      isNewCommand(msg) &&
      spaceId &&
      (msg.chatType === 'p2p' || msg.mentionedOpenIds.includes(this.deps.botOpenId))
    ) {
      await this.handleNewCommand(msg);
      this.dedup.add(msg.messageId);
      return;
    }

    const decision = decideInbound(msg, {
      botOpenId: this.deps.botOpenId,
      channelId: this.deps.channelId,
      defaultSpaceId: this.deps.defaultSpaceId,
      spaceIdForChat: (chatId) => spaceByChat.get(chatId),
      sessionExistsForWindow: (windowId) => this.windowSessions.has(windowId),
      seenMessage: (messageId) => this.dedup.has(messageId),
    });
    if (decision.action === 'ignore') return;
    if (msg.unsupportedType) {
      await this.deps.client.replyText(
        msg.messageId,
        `暂不支持「${msg.unsupportedType}」类型的消息，请改用文字、图片或富文本。`,
        { uuid: this.idempotencyKey(msg.messageId, 'unsupported') }
      );
      this.dedup.add(msg.messageId);
      return;
    }
    let outcome: DispatchOutcome;
    try {
      outcome = await this.executeDispatch(msg, decision);
    } catch (err: unknown) {
      // The inbox keeps the message pending and the recover loop retries it.
      if (err instanceof NoOnlineWorkerError && !this.offlineNoticed.has(msg.messageId)) {
        this.offlineNoticed.add(msg.messageId);
        await this.noticeWorkerOffline(msg, decision.sessionKind);
      }
      throw err;
    }
    this.offlineNoticed.delete(msg.messageId);
    if (outcome.queued) await this.noticeWorkerOffline(msg, decision.sessionKind);
    this.dedup.add(msg.messageId);
  }

  /** Retried "no worker" failures are an expected waiting state, not errors to log every tick. */
  private report(err: unknown): void {
    if (!(err instanceof NoOnlineWorkerError)) this.onError(err);
  }

  private async noticeWorkerOffline(
    msg: InboundMessage,
    sessionKind: 'main' | 'thread'
  ): Promise<void> {
    try {
      await this.deps.client.replyText(msg.messageId, WORKER_OFFLINE_TEXT, {
        // Thread messages already live in their thread; only a fresh main-stream mention opens one.
        replyInThread: sessionKind === 'thread' && !msg.threadId,
        uuid: this.idempotencyKey(msg.messageId, 'worker-offline'),
      });
    } catch (err: unknown) {
      this.onError(err);
    }
  }

  private idempotencyKey(messageId: string, purpose: string): string {
    return createHash('sha256')
      .update(`${this.deps.channelId}:${messageId}:${purpose}`)
      .digest('hex')
      .slice(0, 40);
  }

  /**
   * Handles `card.action.trigger`: an answer to a question card, or a run's stop button, which
   * only the run's initiating users may press. The response is the notice the clicker sees.
   */
  async handleCardAction(event: FeishuCardActionEvent): Promise<CardActionResponse | undefined> {
    try {
      const value = event.action?.value;
      if (value?.action === ANSWER_QUESTION_ACTION) return await this.answerQuestion(event);
      if (value?.action !== 'abort_run' || !value.runId) return undefined;
      const run = await this.deps.runs.getById(value.runId);
      if (!run || run.work.kind !== 'turn') return undefined;
      const session = await this.deps.sessionService.getSession(run.work.turnRef.sessionId);
      if (this.deps.channelId && session.channelId !== this.deps.channelId) return undefined;
      const operator = event.operator?.open_id;
      if (!operator || !run.initiatorIds?.includes(operator)) return undefined;
      await this.deps.dispatchService.abortRun(value.runId);
    } catch (err: unknown) {
      this.onError(err);
    }
    return undefined;
  }

  /** Anyone who can see a question card in its chat may answer it; the first submission wins. */
  private async answerQuestion(
    event: FeishuCardActionEvent
  ): Promise<CardActionResponse | undefined> {
    const questionId = event.action?.value?.questionId;
    const operator = event.operator?.open_id;
    if (!this.deps.questions || !questionId || !operator) return undefined;
    const outcome = await this.deps.questions.answer({
      questionId,
      operatorOpenId: operator,
      operatorName: (await this.deps.client.getUserName?.(operator)) ?? operator,
      selection: selectionOfCallback(event.action?.value, event.action?.form_value),
    });
    return { toast: questionToast(outcome) };
  }

  /** Sends a plain notification to a session's window (ticket results, system notices). */
  async notifySession(sessionId: string, text: string): Promise<void> {
    try {
      const session = await this.deps.sessionService.getSession(sessionId);
      if (!session.anchorMessageId) return;
      await this.deps.client.replyText(session.anchorMessageId, text, {
        replyInThread: session.kind !== 'main',
      });
    } catch (err: unknown) {
      this.onError(err);
    }
  }

  private async handleNewCommand(msg: InboundMessage): Promise<void> {
    const isMainWindow = msg.chatType === 'p2p' || !msg.threadId;
    if (!isMainWindow) {
      await this.deps.client.replyText(
        msg.messageId,
        '话题内不支持 /new（话题过长时会自动压缩）。'
      );
      return;
    }
    const windowId =
      msg.chatType === 'p2p'
        ? windowIdOf(msg.chatId, msg.senderOpenId, this.deps.channelId)
        : windowIdOf(msg.chatId, GROUP_MAIN_SUB_ID, this.deps.channelId);
    let sessionId = this.windowSessions.get(windowId);
    if (!sessionId) {
      const spaces = await this.chatSpaceMap();
      const spaceId = msg.chatType === 'p2p' ? this.deps.defaultSpaceId : spaces.get(msg.chatId);
      if (spaceId)
        sessionId = (
          await this.deps.sessionService.findByThread(
            spaceId,
            msg.chatId,
            msg.chatType === 'p2p' ? msg.senderOpenId : GROUP_MAIN_SUB_ID,
            this.deps.channelId
          )
        )?.id;
    }
    if (!sessionId) {
      await this.deps.client.replyText(msg.messageId, '当前窗口没有进行中的会话。');
      return;
    }
    const reset = await this.deps.sessionService.reset(sessionId, msg.messageId, {
      channelId: this.deps.channelId ?? 'feishu',
      messageId: msg.messageId,
    });
    if (reset) {
      this.windowSessions.set(windowId, reset.id);
      return;
    }
    const previous = await this.deps.sessionService.getSession(sessionId);
    await this.deps.sessionService.close(sessionId);
    for (const [key, value] of this.windowSessions) {
      if (value === sessionId) this.windowSessions.delete(key);
    }
    const fresh = await this.deps.sessionService.getOrCreateByThread({
      spaceId: previous.spaceId,
      channelId: previous.channelId,
      chatId: previous.chatId,
      threadId: previous.threadId,
      kind: previous.kind,
      anchorMessageId: msg.messageId,
    });
    this.windowSessions.set(windowId, fresh.id);
    await this.deps.client.replyText(msg.messageId, '已关闭当前会话并开启新会话。');
  }

  private async executeDispatch(
    msg: InboundMessage,
    decision: Extract<InboundDecision, { action: 'dispatch' }>
  ): Promise<DispatchOutcome> {
    let threadId: string;
    let anchorMessageId: string;
    let prewarmCardId: string | undefined;
    const spawned =
      decision.threadRef.kind === 'prewarm'
        ? await this.spawnedSession(decision.windowId)
        : undefined;
    if (spawned) {
      // A retry after a failed dispatch: the thread and its card already exist.
      threadId = spawned.threadId;
      anchorMessageId = spawned.anchorMessageId ?? msg.messageId;
      prewarmCardId = spawned.prewarmCardId;
    } else if (decision.threadRef.kind === 'prewarm') {
      // A thread only exists once someone replies in it, and the session needs its id before
      // the worker has produced anything. The reply is a "processing" card the first run then
      // streams into, so the thread never holds a placeholder that has to be deleted.
      const previous = await this.deps.client.findReply?.({
        chatId: msg.chatId,
        parentId: msg.messageId,
        since: Date.now() - 7 * 86400000,
        anyCard: true,
      });
      const cardId = previous?.cardId ?? (await this.deps.client.createCard(buildProcessingCard()));
      const reply =
        previous ??
        (await this.deps.client.replyCard(msg.messageId, cardId, {
          replyInThread: true,
          uuid: this.idempotencyKey(msg.messageId, 'prewarm'),
        }));
      threadId = reply.threadId ?? msg.messageId;
      anchorMessageId = msg.messageId;
      prewarmCardId = cardId;
    } else {
      threadId = decision.threadRef.threadId;
      anchorMessageId = msg.rootId ?? msg.messageId;
    }

    const sessionId = await this.resolveSession(decision.windowId, {
      spaceId: decision.spaceId,
      chatId: msg.chatId,
      threadId,
      kind: decision.sessionKind,
      anchorMessageId,
      prewarmCardId,
    });
    this.windowSessions.set(decision.windowId, sessionId);
    this.windowSessions.set(windowIdOf(msg.chatId, threadId, this.deps.channelId), sessionId);

    if (decision.seedThreadHistory) {
      await this.seedThreadHistory(sessionId, threadId, msg.messageId);
    }
    if (decision.seedMainStream) {
      await this.seedMainStreamContext(sessionId, msg);
    }
    await this.deliverOutboundBacklog(
      sessionId,
      msg.chatId,
      decision.seedMainStream ? [threadId, GROUP_MAIN_SUB_ID] : [threadId]
    );

    // A person writing in the window answers or overrides any open question, so its buttons end.
    this.deps.questions?.supersedeOpen(sessionId);
    const { prompt, images } = await this.withQuotedMessage(msg);
    return this.deps.dispatchService.dispatchSessionTurn({
      sessionId,
      ingress: { channelId: this.deps.channelId ?? 'feishu', messageId: msg.messageId },
      prompt,
      images,
      sentAt: msg.createTime,
      source: { kind: 'user_message', messageId: msg.messageId },
      delivery: 'wait',
      author: (await this.deps.client.getUserName?.(msg.senderOpenId)) ?? msg.senderName,
      authorOpenId: msg.senderOpenId,
      chatLabel: await this.chatLabelOf(msg),
    });
  }

  private async chatLabelOf(msg: InboundMessage): Promise<string> {
    if (msg.chatType === 'p2p') return '私聊';
    return this.deps.client.getChatName(msg.chatId);
  }

  /** Imports pre-existing thread messages into a new session's transcript. */
  private async seedThreadHistory(
    sessionId: string,
    threadId: string,
    excludeMessageId: string
  ): Promise<void> {
    try {
      const history = await this.deps.client.listThreadMessages(threadId, THREAD_SEED_LIMIT);
      for (const item of history) {
        if (item.messageId === excludeMessageId) continue;
        await this.deps.transcriptService.appendMessage(sessionId, {
          externalMessageId: item.messageId,
          role: item.isSelf ? 'assistant' : 'user',
          author: item.authorName,
          content: item.content,
          timestamp: item.timestamp,
        });
      }
    } catch (err: unknown) {
      this.onError(err);
    }
  }

  /**
   * Adds the bot's own `ImSend` posts that landed in these windows while no session was there, so
   * a reply to one of them reaches an agent that has seen it.
   */
  private async deliverOutboundBacklog(
    sessionId: string,
    chatId: string,
    subIds: string[]
  ): Promise<void> {
    const { outboundRepo, channelId, dispatchService } = this.deps;
    if (!outboundRepo || !channelId) return;
    try {
      const events = subIds.flatMap((subId) =>
        outboundRepo.TxDeliverBacklog({ channelId, chatId, subId }, sessionId)
      );
      await dispatchService.announceContext(sessionId, events);
    } catch (err: unknown) {
      this.onError(err);
    }
  }

  /** The turn's prompt and images, with the message it replies to (text and images) folded in. */
  private async withQuotedMessage(
    msg: InboundMessage
  ): Promise<{ prompt: string; images: ImageReference[] | undefined }> {
    const parentId = msg.parentId;
    const quoted = parentId ? await this.deps.client.getMessage?.(parentId) : undefined;
    if (!parentId || !quoted || quoted.chatId !== msg.chatId)
      return { prompt: msg.text, images: msg.images };
    const body = quoted.text || (quoted.imageKeys.length ? '[图片]' : '');
    let prompt = formatQuotedMessage(
      { sender: quoted.sender, body: body.slice(0, 12000) },
      msg.text
    );
    const omitted = quoted.imageKeys.length - MAX_QUOTED_IMAGES;
    if (omitted > 0) prompt += `\n（被引用的消息另有 ${omitted} 张图片未加载）`;
    const refs = quoted.imageKeys
      .slice(0, MAX_QUOTED_IMAGES)
      .map((fileKey): ImageReference => ({ messageId: parentId, fileKey }));
    return { prompt, images: refs.length ? [...(msg.images ?? []), ...refs] : msg.images };
  }

  /**
   * Gives the session the group's main-stream messages it has not seen, so "the discussion above"
   * has something to point at. A session that has not run a turn reads the recent window; a
   * running one continues after the message behind its last chat-triggered turn. A retried
   * dispatch repeats this; the external ids make the repeat a no-op.
   */
  private async seedMainStreamContext(sessionId: string, msg: InboundMessage): Promise<void> {
    try {
      const before = msg.createTime ?? Date.now();
      const notBefore = before - MAIN_STREAM_LIMITS.windowMs;
      const started = await this.deps.transcriptService.firstEvent(sessionId, 'user_message');
      const lastSentAt = started
        ? await this.deps.transcriptService.lastTurnSentAt(sessionId)
        : undefined;
      // A running session without a recorded send time has no cursor; guessing would repeat or skip.
      if (started && lastSentAt === undefined) return;
      const since = lastSentAt === undefined ? notBefore : lastSentAt + 1;
      if (since >= before) return;
      const recent = await this.deps.client.listMainStreamMessages?.(msg.chatId, {
        since,
        before,
        excludeMessageId: msg.messageId,
        limit: MAIN_STREAM_LIMITS.messages,
      });
      if (!recent) return;
      // `@bot /new` starts a fresh conversation: nothing before it is background.
      const sinceReset = afterLastReset(
        recent.messages,
        (item) =>
          item.mentionedOpenIds.includes(this.deps.botOpenId) && isNewCommandText(item.content)
      );
      const context = selectMainStreamContext(sinceReset.messages, {
        moreAvailable: recent.moreAvailable && !sinceReset.reset,
        notBefore,
      });
      if (context.messages.length === 0) return;
      await this.importMainStreamContext(
        sessionId,
        msg.messageId,
        started ? 'since-last-turn' : 'new-session',
        context
      );
    } catch (err: unknown) {
      this.onError(err);
    }
  }

  private async importMainStreamContext(
    sessionId: string,
    triggerMessageId: string,
    kind: MainStreamContextKind,
    context: ReturnType<typeof selectMainStreamContext>
  ): Promise<void> {
    const { transcriptService, dispatchService } = this.deps;
    const seqBefore = await transcriptService.latestSeq(sessionId);
    const added = [
      await transcriptService.appendEvent(sessionId, 'system_note', {
        externalMessageId: `main-stream-context:${triggerMessageId}`,
        content: mainStreamContextNote(kind, context.omitted),
      }),
    ];
    for (const item of context.messages) {
      added.push(
        await transcriptService.appendMessage(sessionId, {
          externalMessageId: item.messageId,
          role: 'user',
          author: item.authorName,
          authorOpenId: item.authorOpenId,
          content: item.content,
          timestamp: item.timestamp,
        })
      );
    }
    // A retry returns the records it stored the first time; only new ones are news to the worker.
    await dispatchService.announceContext(
      sessionId,
      added.filter((event) => event.seq > seqBefore)
    );
  }

  /** The open session this gateway already created for a prewarm window, if any. */
  private async spawnedSession(windowId: string): Promise<Session | undefined> {
    const id = this.windowSessions.get(windowId);
    if (!id) return undefined;
    const session = await this.deps.sessionService.getSession(id).catch(() => undefined);
    return session && session.status !== 'closed' ? session : undefined;
  }

  private async resolveSession(
    windowId: string,
    input: {
      spaceId: string;
      chatId: string;
      threadId: string;
      kind: 'main' | 'thread';
      anchorMessageId: string;
      prewarmCardId?: string;
    }
  ): Promise<string> {
    const cached = this.windowSessions.get(windowId);
    if (cached) {
      try {
        const session = await this.deps.sessionService.ensureAnchor(cached, input.anchorMessageId);
        if (session.status !== 'closed') return session.id;
      } catch {
        // session vanished; fall through and create a fresh one
      }
    }
    const session = await this.deps.sessionService.getOrCreateByThread({
      ...input,
      channelId: this.deps.channelId,
    });
    return session.id;
  }

  /** Thread windows can predate this process; re-engage them from the store. */
  private async warmThreadWindow(spaceId: string, chatId: string, threadId: string): Promise<void> {
    const windowId = windowIdOf(chatId, threadId, this.deps.channelId);
    if (this.windowSessions.has(windowId)) return;
    const session = await this.deps.sessionService.findByThread(
      spaceId,
      chatId,
      threadId,
      this.deps.channelId
    );
    if (session) this.windowSessions.set(windowId, session.id);
  }

  private async chatSpaceMap(): Promise<Map<string, string>> {
    if (this.deps.channelId && this.deps.channelSpaceId)
      return new Map((this.deps.boundChatIds ?? []).map((id) => [id, this.deps.channelSpaceId!]));
    const spaces = await this.deps.spaces.list();
    const map = new Map<string, string>();
    for (const space of spaces) {
      for (const chatId of space.boundChatIds) map.set(chatId, space.id);
    }
    return map;
  }
}

function isNewCommand(msg: InboundMessage): boolean {
  return isNewCommandText(msg.text);
}

function isNewCommandText(text: string): boolean {
  return text.replace(/@[^\s]+/g, '').trim() === NEW_COMMAND;
}

/** Normalizes a raw Feishu event into an {@link InboundMessage}; null when not actionable. */
export function normalizeMessage(
  event: FeishuMessageEvent,
  botOpenId?: string
): InboundMessage | null {
  const { message } = event;
  if (event.sender?.sender_type && event.sender.sender_type !== 'user') return null;
  const senderOpenId = event.sender?.sender_id?.open_id;
  if (!senderOpenId) return null;
  if (message.chat_type !== 'p2p' && message.chat_type !== 'group') return null;

  const body = readBody(message.message_type, message.content);
  if (!body) return null;
  let text = body.text;
  let named = body.text;

  const mentionedOpenIds: string[] = [];
  for (const mention of message.mentions ?? []) {
    if (mention.key) {
      const readable = mention.name ? `@${mention.name}` : mention.key;
      named = named.split(mention.key).join(readable);
      // The bot's own mention only addresses it; keeping the name would clutter titles and prompts.
      const isBot = botOpenId !== undefined && mention.id?.open_id === botOpenId;
      text = text.split(mention.key).join(isBot ? '' : readable);
    }
    if (mention.id?.open_id) mentionedOpenIds.push(mention.id.open_id);
  }
  // A bare "@bot" keeps its name so the turn still has a prompt.
  text = text.trim() || named.trim();

  return {
    images: body.imageKeys.length
      ? body.imageKeys.map((fileKey) => ({ messageId: message.message_id, fileKey }))
      : undefined,
    messageId: message.message_id,
    chatId: message.chat_id,
    chatType: message.chat_type,
    threadId: message.thread_id,
    rootId: message.root_id,
    // Feishu stamps every thread message with parent_id = thread root; that is not a user quote.
    parentId:
      message.thread_id && message.parent_id === message.root_id ? undefined : message.parent_id,
    createTime: Number(message.create_time) || undefined,
    senderOpenId,
    senderName: senderOpenId,
    text,
    mentionedOpenIds,
    unsupportedType: body.unsupported ? message.message_type : undefined,
  };
}

/** What a bot's message adds to the transcript: its text, or a placeholder for what has none. */
function botMessageText(type: string, rawContent: string): string {
  if (type === 'interactive') return cardText(rawContent);
  const body = readBody(type, rawContent);
  if (!body || body.unsupported) return `[${type}]`;
  if (type === 'image') return IMAGE_PLACEHOLDER;
  return [body.text, ...body.imageKeys.map(() => IMAGE_PLACEHOLDER)].filter(Boolean).join(' ');
}

/**
 * The text a card carried when it was created. A streaming card's push holds only its first
 * placeholder, and the platform serves no later version, so the result marks it as a card.
 */
function cardText(rawContent: string): string {
  let content: { title?: string; elements?: unknown; user_dsl?: string };
  try {
    content = JSON.parse(rawContent) as typeof content;
  } catch {
    return CARD_PLACEHOLDER;
  }
  const texts = [
    ...dslTexts(content.user_dsl),
    ...(content.title ? [content.title] : []),
    ...legacyTexts(content.elements),
  ].filter((text) => text && text !== CARD_UPGRADE_NOTICE);
  return texts.length ? `${CARD_PLACEHOLDER} ${texts.join('\n')}` : CARD_PLACEHOLDER;
}

/** Texts of the markdown and div elements of a card's body (wire input). */
function dslTexts(userDsl: string | undefined): string[] {
  if (!userDsl) return [];
  try {
    const dsl = JSON.parse(userDsl) as {
      body?: { elements?: { content?: string; text?: { content?: string } }[] };
    };
    return (dsl.body?.elements ?? []).map(
      (element) => element.content ?? element.text?.content ?? ''
    );
  } catch {
    return [];
  }
}

/** Texts of the flattened `elements` rows the platform derives from a card (wire input). */
function legacyTexts(elements: unknown): string[] {
  if (!Array.isArray(elements)) return [];
  return (elements as unknown[][]).flat().flatMap((node) => {
    const { tag, text } = (node ?? {}) as { tag?: string; text?: unknown };
    return tag === 'text' && typeof text === 'string' ? [text] : [];
  });
}

function shortenedForContext(text: string): string {
  return text.length > MAIN_STREAM_LIMITS.messageChars
    ? `${text.slice(0, MAIN_STREAM_LIMITS.messageChars)}…`
    : text;
}

interface MessageBody {
  text: string;
  imageKeys: string[];
  unsupported?: true;
}

/** Reads a message's content by type (wire input); null when a readable type has an invalid body. */
function readBody(type: string, rawContent: string): MessageBody | null {
  if (type !== 'text' && type !== 'image' && type !== 'post') {
    return { text: '', imageKeys: [], unsupported: true };
  }
  let content: unknown;
  try {
    content = JSON.parse(rawContent);
  } catch {
    return null;
  }
  if (!content || typeof content !== 'object') return null;
  if (type === 'post') {
    const post = parsePostContent(content);
    return post.text || post.imageKeys.length ? post : null;
  }
  if (type === 'image') {
    const imageKey = (content as { image_key?: unknown }).image_key;
    return typeof imageKey === 'string' && imageKey
      ? { text: '[Image]', imageKeys: [imageKey] }
      : null;
  }
  const text = (content as { text?: unknown }).text;
  return typeof text === 'string' ? { text, imageKeys: [] } : null;
}

const REJECTION_TOASTS: Record<QuestionRejection, string> = {
  nothing_selected: '请至少选择一项或填写内容。',
  invalid_selection: '选择无效，请重新选择。',
  text_not_allowed: '该提问不接受自由输入。',
  text_too_long: '输入内容过长。',
};

function questionToast(outcome: QuestionAnswerOutcome): CardActionResponse['toast'] {
  switch (outcome.kind) {
    case 'accepted':
      return { type: 'success', content: '已提交。' };
    case 'unknown':
      return { type: 'error', content: '该提问已不存在。' };
    case 'invalid':
      return { type: 'warning', content: REJECTION_TOASTS[outcome.reason] };
    case 'resolved':
      return {
        type: 'info',
        content:
          outcome.status === 'answered'
            ? '该提问已被回答。'
            : outcome.status === 'expired'
              ? '该提问已超时。'
              : '该提问已失效。',
      };
  }
}
