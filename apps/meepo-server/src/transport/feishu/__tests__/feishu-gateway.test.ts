import { beforeEach, describe, expect, it, vi } from 'vitest';

import type { Space, WorkerNode } from '@meepo/core';
import type {
  CanonicalEvent,
  TranscriptMessage,
  TurnDispatchEnvelope,
  WorkerChannelDownstream,
} from '@meepo/protocol';

import { DispatchService } from '../../../domain/dispatch/dispatch-service.js';
import type { WorkerSender } from '../../../domain/dispatch/worker-sender.js';
import type { InboundMessage } from '../../../domain/im/im-router.js';
import type { MainStreamMessage } from '../../../domain/im/main-stream-context.js';
import { SessionService } from '../../../domain/sessions/session-service.js';
import { TranscriptService } from '../../../domain/sessions/transcript-service.js';
import { MemoryDispatchQueueRepository } from '../../../store/memory/dispatch-queue-memory.js';
import { MemoryRunRepository } from '../../../store/memory/run-memory.js';
import { MemorySessionEventRepository } from '../../../store/memory/session-event-memory.js';
import { MemorySessionRepository } from '../../../store/memory/session-memory.js';
import { MemorySpaceRepository } from '../../../store/memory/space-memory.js';
import { MemoryTicketRepository } from '../../../store/memory/ticket-memory.js';
import { MemoryWorkerRepository } from '../../../store/memory/worker-memory.js';
import { NoOnlineWorkerError } from '../../../domain/errors.js';
import type { FeishuClient, FeishuMessageEvent, ReplyResult } from '../feishu-client.js';
import { FeishuGateway, normalizeMessage, type FeishuGatewayDeps } from '../feishu-gateway.js';

const BOT = 'ou_bot';
const MODEL = { modelId: 'm' };

class FakeFeishuClient implements FeishuClient {
  failNextReply = false;
  readonly replies: {
    messageId: string;
    text: string;
    opts?: { replyInThread?: boolean; uuid?: string };
  }[] = [];
  readonly cardReplies: {
    messageId: string;
    cardId: string;
    opts?: { replyInThread?: boolean; uuid?: string };
  }[] = [];
  findReplyCalls = 0;
  /** thread_id handed back for reply_in_thread prewarms */
  prewarmThreadId = 'omt_prewarm';
  threadHistory: import('../feishu-client.js').ThreadHistoryMessage[] = [];
  readonly messages = new Map<
    string,
    { sender: string; text: string; chatId: string; imageKeys?: string[] }
  >();
  mainStream: { messages: MainStreamMessage[]; moreAvailable: boolean } = {
    messages: [],
    moreAvailable: false,
  };
  failMainStream = false;
  readonly mainStreamCalls: {
    chatId: string;
    range: { since: number; before: number; excludeMessageId: string; limit: number };
  }[] = [];
  readonly userNames = new Map<string, string>();
  recentMessages: FeishuMessageEvent[] = [];

  async replyText(
    messageId: string,
    text: string,
    opts?: { replyInThread?: boolean; uuid?: string }
  ): Promise<ReplyResult> {
    if (this.failNextReply) {
      this.failNextReply = false;
      throw new Error('Temporary Feishu failure');
    }
    this.replies.push({ messageId, text, opts });
    return {
      messageId: 'om_reply',
      threadId: opts?.replyInThread ? this.prewarmThreadId : undefined,
    };
  }

  async createCard(): Promise<string> {
    return 'card_1';
  }
  async replyCard(
    messageId: string,
    cardId: string,
    opts?: { replyInThread?: boolean; uuid?: string }
  ): Promise<ReplyResult> {
    if (this.failNextReply) {
      this.failNextReply = false;
      throw new Error('Temporary Feishu failure');
    }
    this.cardReplies.push({ messageId, cardId, opts });
    return {
      messageId: 'om_reply',
      threadId: opts?.replyInThread ? this.prewarmThreadId : undefined,
    };
  }
  async updateCard(): Promise<void> {}
  async updateCardSettings(): Promise<void> {}
  async listThreadMessages(): Promise<import('../feishu-client.js').ThreadHistoryMessage[]> {
    return this.threadHistory;
  }

  async getChatName(): Promise<string> {
    return 'oc_group';
  }

  async getMessage(messageId: string) {
    const message = this.messages.get(messageId);
    return message && { ...message, imageKeys: message.imageKeys ?? [] };
  }

  async listMainStreamMessages(
    chatId: string,
    range: { since: number; before: number; excludeMessageId: string; limit: number }
  ) {
    this.mainStreamCalls.push({ chatId, range });
    if (this.failMainStream) throw new Error('message.list failed');
    return this.mainStream;
  }

  async listRecentMessages(): Promise<FeishuMessageEvent[]> {
    return this.recentMessages;
  }

  async getUserName(openId: string): Promise<string> {
    return this.userNames.get(openId) ?? openId;
  }

  async findReply(): Promise<ReplyResult | undefined> {
    this.findReplyCalls++;
    return this.cardReplies.length > 0
      ? { messageId: 'om_reply', threadId: this.prewarmThreadId, cardId: 'card_1' }
      : undefined;
  }
}

class FakeSender implements WorkerSender {
  readonly connected = new Set<string>();
  readonly sent: { workerId: string; frame: WorkerChannelDownstream }[] = [];

  isConnected(workerId: string): boolean {
    return this.connected.has(workerId);
  }

  sendToWorker(workerId: string, frame: WorkerChannelDownstream): void {
    this.sent.push({ workerId, frame });
  }

  dispatches(): TurnDispatchEnvelope[] {
    return this.sent
      .filter((item) => 'event' in item.frame && item.frame.event === 'turn.dispatch')
      .map((item) => (item.frame as { payload: TurnDispatchEnvelope }).payload);
  }
}

function makeSpace(id: string, boundChatIds: string[]): Space {
  return {
    id,
    name: id,
    repoUrl: 'https://example.com/repo',
    defaultBranch: 'main',
    timezone: 'UTC',
    model: MODEL,
    boundWorkerId: 'w1',
    boundChatIds,
    requiredTags: [],
    longTermMemory: '',
    createdAt: 0,
    updatedAt: 0,
  };
}

function makeWorker(): WorkerNode {
  return {
    id: 'w1',
    spaceIds: ['sp_group', 'sp_default'],
    hostname: 'w1',
    tags: [],
    maxSlots: 4,
    activeSlots: 0,
    status: 'online',
    lastHeartbeatAt: 0,
    version: '0',
  };
}

function makeMsg(overrides?: Partial<InboundMessage>): InboundMessage {
  return {
    messageId: 'om_1',
    chatId: 'oc_group',
    chatType: 'group',
    senderOpenId: 'ou_user',
    senderName: 'ou_user',
    text: 'hello',
    mentionedOpenIds: [],
    ...overrides,
  };
}

describe('FeishuGateway', () => {
  let client: FakeFeishuClient;
  let sender: FakeSender;
  let gateway: FeishuGateway;
  let deps: FeishuGatewayDeps;
  let sessionService: SessionService;
  let transcriptService: TranscriptService;
  let runs: MemoryRunRepository;
  let errors: unknown[];
  const inbox = new Map<string, InboundMessage>();

  beforeEach(async () => {
    inbox.clear();
    errors = [];
    const spaces = new MemorySpaceRepository();
    const sessions = new MemorySessionRepository();
    const sessionEvents = new MemorySessionEventRepository();
    const workers = new MemoryWorkerRepository();
    const tickets = new MemoryTicketRepository();
    const queue = new MemoryDispatchQueueRepository();
    runs = new MemoryRunRepository();
    await spaces.save(makeSpace('sp_group', ['oc_group']));
    await spaces.save(makeSpace('sp_default', []));
    await workers.save(makeWorker());

    sender = new FakeSender();
    sender.connected.add('w1');
    sessionService = new SessionService(sessions, spaces);
    transcriptService = new TranscriptService(sessionEvents, sessions);
    const dispatchService = new DispatchService(
      sessions,
      spaces,
      workers,
      tickets,
      runs,
      queue,
      sender,
      transcriptService,
      {
        providers: [
          { id: 'p', name: 'x', kind: 'openai-completions', baseUrl: 'https://x', apiKey: 'k' },
        ],
        entries: [
          {
            id: 'm',
            providerId: 'p',
            model: 'm',
            contextWindow: 128_000,
            maxTokens: 16_384,
            reasoningEfforts: [],
            imageInput: false,
          },
        ],
        defaultModelId: 'm',
      }
    );

    client = new FakeFeishuClient();
    deps = {
      inbox: {
        put: (_channel, msg) => {
          inbox.set(msg.messageId, msg);
        },
        pending: () => [...inbox.values()],
        done: (_channel, id) => {
          inbox.delete(id);
        },
      },
      client,
      sessionService,
      dispatchService,
      transcriptService,
      spaces,
      runs,
      botOpenId: BOT,
      defaultSpaceId: 'sp_default',
      onError: (error) => errors.push(error),
    };
    gateway = new FeishuGateway(deps);
  });

  it('prewarms a thread for a main-stream mention, then dispatches a thread session', async () => {
    await gateway.handleInbound(makeMsg({ mentionedOpenIds: [BOT], text: 'help me' }));

    // The thread is spawned by a processing card, not a text placeholder.
    expect(client.replies).toHaveLength(0);
    expect(client.cardReplies).toHaveLength(1);
    expect(client.cardReplies[0].opts?.replyInThread).toBe(true);

    const session = await sessionService.findByThread('sp_group', 'oc_group', 'omt_prewarm');
    expect(session).toBeDefined();
    expect(session?.kind).toBe('thread');
    expect(session?.prewarmCardId).toBe('card_1');

    const dispatches = sender.dispatches();
    expect(dispatches).toHaveLength(1);
    expect(dispatches[0]).toMatchObject({
      sessionId: session?.id,
      sessionKind: 'thread',
      delivery: 'wait',
      source: { kind: 'user_message', messageId: 'om_1' },
    });
    expect(dispatches[0].prompt).toContain('<message sender="ou_user" open_id="ou_user"');
    expect(dispatches[0].prompt).toContain('chat="oc_group"');
    expect(dispatches[0].prompt).toContain('help me');

    const snapshot = await sessionService.getSession(session!.id);
    expect(snapshot.status).toBe('active');
  });

  it('dispatches thread follow-ups of an engaged thread into the same session', async () => {
    await gateway.handleInbound(makeMsg({ mentionedOpenIds: [BOT] }));
    const session = await sessionService.findByThread('sp_group', 'oc_group', 'omt_prewarm');

    await gateway.handleInbound(
      makeMsg({ messageId: 'om_2', threadId: 'omt_prewarm', text: 'follow up' })
    );

    const dispatches = sender.dispatches();
    expect(dispatches).toHaveLength(2);
    expect(dispatches[1]).toMatchObject({ sessionId: session?.id });
    expect(dispatches[1].prompt).toContain('follow up');
  });

  it('ignores thread messages of threads without an engaged session', async () => {
    await gateway.handleInbound(makeMsg({ threadId: 'omt_stray' }));
    expect(sender.dispatches()).toHaveLength(0);
    expect(client.replies).toHaveLength(0);
  });

  it('rejects /new inside threads but closes a group main session on /new', async () => {
    await gateway.handleInbound(
      makeMsg({ mentionedOpenIds: [BOT], rootId: 'om_root', text: 'reply with mention' })
    );
    const mainSession = (await sessionService.listBySpace('sp_group')).find(
      (s) => s.kind === 'main'
    );
    expect(mainSession).toBeDefined();

    await gateway.handleInbound(
      makeMsg({ messageId: 'om_new_t', threadId: 'omt_x', text: '/new', mentionedOpenIds: [BOT] })
    );
    expect(client.replies.at(-1)?.text).toContain('话题内不支持');
    expect((await sessionService.getSession(mainSession!.id)).status).toBe('active');

    await gateway.handleInbound(
      makeMsg({ messageId: 'om_new', text: '/new', mentionedOpenIds: [BOT] })
    );
    expect((await sessionService.getSession(mainSession!.id)).status).toBe('closed');
    expect(client.replies.at(-1)?.text).toContain('已关闭');
  });

  it('routes main-stream replies mentioning the bot to the group main session', async () => {
    await gateway.handleInbound(
      makeMsg({ mentionedOpenIds: [BOT], rootId: 'om_root', text: 'reply here' })
    );
    const dispatches = sender.dispatches();
    expect(dispatches).toHaveLength(1);
    expect(dispatches[0]).toMatchObject({ sessionKind: 'main' });
    expect(dispatches[0].prompt).toContain('reply here');
  });

  it('seeds thread history when a thread session starts from a fresh mention', async () => {
    client.threadHistory = [
      {
        messageId: 'om_h1',
        authorName: 'Aaron',
        content: 'earlier discussion',
        timestamp: 1000,
        isSelf: false,
      },
      {
        messageId: 'om_h2',
        authorName: 'TestBot',
        content: 'bot earlier reply',
        timestamp: 2000,
        isSelf: true,
      },
    ];
    await gateway.handleInbound(
      makeMsg({
        messageId: 'om_9',
        threadId: 'omt_fresh',
        mentionedOpenIds: [BOT],
        text: 'join in',
      })
    );

    const sessions = await sessionService.listBySpace('sp_group');
    const session = sessions.find((s) => s.threadId === 'omt_fresh');
    expect(session).toBeDefined();
    const snapshot = await sessionService.listBySpace('sp_group');
    expect(snapshot).toHaveLength(1);

    const dispatches = sender.dispatches();
    expect(dispatches).toHaveLength(1);
    expect(dispatches[0].prompt).toContain('join in');
  });

  describe('messages from other bots', () => {
    const OTHER_BOT = 'ou_other_bot';
    const botEvent = (overrides: Partial<FeishuMessageEvent['message']> = {}, sender = OTHER_BOT) =>
      ({
        sender: { sender_id: { open_id: sender }, sender_type: 'bot' },
        message: {
          message_id: 'om_bot_1',
          chat_id: 'oc_group',
          chat_type: 'group',
          thread_id: 'omt_prewarm',
          message_type: 'text',
          content: JSON.stringify({ text: 'build finished' }),
          create_time: '1700000000000',
          ...overrides,
        },
      }) satisfies FeishuMessageEvent;

    async function engagedThread() {
      await gateway.handleInbound(makeMsg({ mentionedOpenIds: [BOT] }));
      const session = await sessionService.findByThread('sp_group', 'oc_group', 'omt_prewarm');
      return session!.id;
    }

    const recorded = async (sessionId: string) =>
      (await transcriptService.listEvents(sessionId))
        .map((event) => event.payload as TranscriptMessage)
        .filter((message) => message.author?.endsWith('(bot)'));

    const contextFrames = () =>
      sender.sent.filter((item) => 'event' in item.frame && item.frame.event === 'context.append');

    it('records a bot message in the thread session without starting a turn', async () => {
      const sessionId = await engagedThread();
      const turnsBefore = sender.dispatches().length;

      await gateway.handleEvent(botEvent());

      expect(await recorded(sessionId)).toEqual([
        expect.objectContaining({
          role: 'user',
          author: 'ou_other_bot (bot)',
          authorOpenId: OTHER_BOT,
          content: 'build finished',
          externalMessageId: 'om_bot_1',
          timestamp: 1_700_000_000_000,
        }),
      ]);
      expect(sender.dispatches()).toHaveLength(turnsBefore);
      expect(contextFrames()).toHaveLength(1);
    });

    it('names a bot by the name it was @mentioned with', async () => {
      const sessionId = await engagedThread();
      await gateway.handleEvent({
        ...makeEvent({
          content: JSON.stringify({ text: '@_user_1 take a look' }),
          mentions: [{ key: '@_user_1', name: 'OtherBot', id: { open_id: OTHER_BOT } }],
        }),
        sender: { sender_id: { open_id: 'ou_user' }, sender_type: 'user' },
      });

      await gateway.handleEvent(botEvent());

      expect((await recorded(sessionId))[0].author).toBe('OtherBot (bot)');
    });

    it('records a main-stream bot message only when the group has a main session', async () => {
      await engagedThread();
      await gateway.handleEvent(botEvent({ thread_id: undefined }));
      expect(contextFrames()).toHaveLength(0);

      await gateway.handleInbound(
        makeMsg({ messageId: 'om_r', mentionedOpenIds: [BOT], rootId: 'om_root' })
      );
      const main = (await sessionService.listBySpace('sp_group')).find((s) => s.kind === 'main');
      await gateway.handleEvent(botEvent({ thread_id: undefined, message_id: 'om_bot_2' }));

      expect(await recorded(main!.id)).toHaveLength(1);
    });

    it('ignores its own messages, other chats and windows without a session', async () => {
      const sessionId = await engagedThread();

      await gateway.handleEvent(botEvent({}, BOT));
      await gateway.handleEvent(botEvent({ chat_id: 'oc_unbound', message_id: 'om_x' }));
      await gateway.handleEvent(botEvent({ thread_id: 'omt_unknown', message_id: 'om_y' }));

      expect(await recorded(sessionId)).toHaveLength(0);
      expect(errors).toEqual([]);
    });

    it('records a redelivered event once', async () => {
      const sessionId = await engagedThread();

      await gateway.handleEvent(botEvent());
      await gateway.handleEvent(botEvent());

      expect(await recorded(sessionId)).toHaveLength(1);
      expect(contextFrames()).toHaveLength(1);
    });

    it('records a card as such, with the text it was created with', async () => {
      const sessionId = await engagedThread();
      const card = (dsl: unknown) =>
        JSON.stringify({
          title: null,
          elements: [[{ tag: 'text', text: '请升级至最新版本客户端，以查看内容' }]],
          user_dsl: JSON.stringify(dsl),
        });

      await gateway.handleEvent(
        botEvent({
          message_type: 'interactive',
          message_id: 'om_card_1',
          content: card({ body: { elements: [{ tag: 'markdown', content: '💭 thinking' }] } }),
        })
      );
      await gateway.handleEvent(
        botEvent({
          message_type: 'interactive',
          message_id: 'om_card_2',
          content: card({ body: { elements: [] } }),
        })
      );

      expect((await recorded(sessionId)).map((m) => m.content)).toEqual([
        '[卡片消息] 💭 thinking',
        '[卡片消息]',
      ]);
    });

    it('marks files and images instead of dropping them', async () => {
      const sessionId = await engagedThread();

      await gateway.handleEvent(
        botEvent({ message_type: 'file', message_id: 'om_f', content: '{"file_key":"f"}' })
      );
      await gateway.handleEvent(
        botEvent({ message_type: 'image', message_id: 'om_i', content: '{"image_key":"k"}' })
      );

      expect((await recorded(sessionId)).map((m) => m.content)).toEqual(['[file]', '[图片]']);
    });

    it('shortens a long message and caps how many one session records per hour', async () => {
      const sessionId = await engagedThread();
      await gateway.handleEvent(
        botEvent({ content: JSON.stringify({ text: 'x'.repeat(600) }), message_id: 'om_long' })
      );
      for (let i = 0; i < 40; i++)
        await gateway.handleEvent(botEvent({ message_id: `om_flood_${i}` }));

      const messages = await recorded(sessionId);
      expect(messages[0].content).toHaveLength(501);
      expect(messages).toHaveLength(30);
    });

    it('imports other bots as speakers, not as the assistant, when a thread session starts', async () => {
      client.threadHistory = [
        {
          messageId: 'om_h1',
          authorName: 'cli_other (bot)',
          content: 'from another bot',
          timestamp: 1000,
          isSelf: false,
        },
        {
          messageId: 'om_h2',
          authorName: 'cli_self (bot)',
          content: 'my earlier reply',
          timestamp: 2000,
          isSelf: true,
        },
      ];
      await gateway.handleInbound(
        makeMsg({ messageId: 'om_9', threadId: 'omt_fresh', mentionedOpenIds: [BOT] })
      );
      const session = await sessionService.findByThread('sp_group', 'oc_group', 'omt_fresh');

      const history = (await transcriptService.listEvents(session!.id))
        .map((event) => event.payload as TranscriptMessage)
        .filter((message) => message.externalMessageId?.startsWith('om_h'));
      expect(history.map((m) => [m.role, m.author, m.content])).toEqual([
        ['user', 'cli_other (bot)', 'from another bot'],
        ['assistant', 'cli_self (bot)', 'my earlier reply'],
      ]);
    });
  });

  it('adds the bot posts staged for a window to the session that opens there', async () => {
    const staged: CanonicalEvent = {
      seq: 1,
      type: 'message',
      payload: { role: 'user', author: 'TestBot (bot)', content: 'codeword 42', timestamp: 5 },
      timestamp: 5,
    };
    const windows: string[] = [];
    const announce = vi.spyOn(deps.dispatchService, 'announceContext');
    const withBacklog = new FeishuGateway({
      ...deps,
      channelId: 'ch_t',
      outboundRepo: {
        getByIdempotencyKey: async () => undefined,
        TxRecord: () => undefined,
        TxDeliverBacklog: (window) => {
          windows.push(window.subId);
          return window.subId === '_group' ? [staged] : [];
        },
      },
    });

    await withBacklog.handleInbound(makeMsg({ mentionedOpenIds: [BOT] }));

    // A main-stream mention opens a thread session, but it reads the main stream too.
    expect(windows).toEqual(['omt_prewarm', '_group']);
    const sessionId = (await sessionService.findByThread(
      'sp_group',
      'oc_group',
      'omt_prewarm',
      'ch_t'
    ))!.id;
    expect(announce).toHaveBeenCalledWith(sessionId, [staged]);
  });

  it('lets the origin user abort a run via card action, and rejects others', async () => {
    await gateway.handleInbound(makeMsg({ mentionedOpenIds: [BOT], text: 'start' }));
    const session = (await sessionService.listBySpace('sp_group'))[0];
    await runs.save({
      id: 'run1',
      initiatorIds: ['ou_user'],
      work: { kind: 'turn', turnRef: { sessionId: session.id, sourceId: 'legacy' } },
      attempt: 1,
      workerId: 'w1',
      status: 'running',
      createdAt: 0,
    });

    await gateway.handleCardAction({
      operator: { open_id: 'ou_other' },
      action: { value: { action: 'abort_run', runId: 'run1' } },
    });
    expect(
      sender.sent.filter((s) => s.frame.kind === 'notification' && s.frame.event === 'run.abort')
    ).toHaveLength(0);

    await gateway.handleCardAction({
      operator: { open_id: 'ou_user' },
      action: { value: { action: 'abort_run', runId: 'run1' } },
    });
    const aborts = sender.sent.filter(
      (s) => s.frame.kind === 'notification' && s.frame.event === 'run.abort'
    );
    expect(aborts).toHaveLength(1);
    expect(aborts[0].workerId).toBe('w1');
  });

  describe('structured questions', () => {
    const answer = vi.fn();
    const supersedeOpen = vi.fn();
    let withQuestions: FeishuGateway;

    beforeEach(() => {
      answer.mockReset();
      supersedeOpen.mockReset();
      client.userNames.set('ou_user', 'Alice');
      withQuestions = new FeishuGateway({ ...deps, questions: { answer, supersedeOpen } });
    });

    const click = (value: Record<string, string>, formValue?: Record<string, string | string[]>) =>
      withQuestions.handleCardAction({
        operator: { open_id: 'ou_user' },
        action: {
          value: { action: 'answer_question', questionId: 'q_1', ...value },
          form_value: formValue,
        },
      });

    it('passes a button click to the question service as the clicking user', async () => {
      answer.mockResolvedValue({ kind: 'accepted' });

      const response = await click({ options: '1' });

      expect(answer).toHaveBeenCalledWith({
        questionId: 'q_1',
        operatorOpenId: 'ou_user',
        operatorName: 'Alice',
        selection: { optionIndexes: [1], other: undefined },
      });
      expect(response).toEqual({ toast: { type: 'success', content: '已提交。' } });
    });

    it('passes a form submission with its fields', async () => {
      answer.mockResolvedValue({ kind: 'accepted' });

      await click({}, { options: ['0', '2'], other: 'x' });

      expect(answer.mock.calls[0][0].selection).toEqual({ optionIndexes: [0, 2], other: 'x' });
    });

    it('tells the user why an answer was not taken', async () => {
      answer.mockResolvedValueOnce({ kind: 'resolved', status: 'expired' });
      answer.mockResolvedValueOnce({ kind: 'invalid', reason: 'nothing_selected' });
      answer.mockResolvedValueOnce({ kind: 'unknown' });

      expect((await click({ options: '0' }))?.toast).toMatchObject({ type: 'info' });
      expect((await click({}))?.toast).toMatchObject({ type: 'warning' });
      expect((await click({ options: '0' }))?.toast).toMatchObject({ type: 'error' });
    });

    it('ignores question clicks when questions are not enabled', async () => {
      expect(
        await gateway.handleCardAction({
          operator: { open_id: 'ou_user' },
          action: { value: { action: 'answer_question', questionId: 'q_1', options: '0' } },
        })
      ).toBeUndefined();
    });

    it('ends the open question when a person writes in the window', async () => {
      await withQuestions.handleInbound(makeMsg({ mentionedOpenIds: [BOT], text: 'never mind' }));

      const sessionId = sender.dispatches()[0].sessionId;
      expect(supersedeOpen).toHaveBeenCalledWith(sessionId);
    });
  });

  it('replies when /new has no active session in the window', async () => {
    await gateway.handleInbound(makeMsg({ text: '/new', mentionedOpenIds: [BOT] }));
    expect(client.replies.at(-1)?.text).toContain('没有进行中的会话');
    expect(sender.dispatches()).toHaveLength(0);
  });

  it('routes private chats to a main session in the default space and keeps it stable', async () => {
    await gateway.handleInbound(makeMsg({ chatType: 'p2p', chatId: 'oc_p2p', text: 'hi' }));
    await gateway.handleInbound(
      makeMsg({ messageId: 'om_2', chatType: 'p2p', chatId: 'oc_p2p', text: 'more' })
    );

    const dispatches = sender.dispatches();
    expect(dispatches).toHaveLength(2);
    expect(dispatches[0]).toMatchObject({ sessionKind: 'main', spaceId: 'sp_default' });
    expect(dispatches[1].sessionId).toBe(dispatches[0].sessionId);
  });

  it('drops duplicate deliveries of the same message_id', async () => {
    const msg = makeMsg({ mentionedOpenIds: [BOT] });
    await gateway.handleInbound(msg);
    await gateway.handleInbound(msg);
    expect(sender.dispatches()).toHaveLength(1);
    expect(client.cardReplies).toHaveLength(1);
  });

  it('ignores group main-stream messages that do not mention the bot', async () => {
    await gateway.handleInbound(makeMsg());
    expect(sender.dispatches()).toHaveLength(0);
  });
  it('retries a persisted inbound after a transient prewarm failure', async () => {
    client.failNextReply = true;
    const message = makeMsg({ mentionedOpenIds: [BOT] });
    await expect(gateway.handleInbound(message)).rejects.toThrow('Temporary Feishu failure');
    expect(inbox.size).toBe(1);
    await gateway.recover();
    expect(inbox.size).toBe(0);
    expect(sender.dispatches()).toHaveLength(1);
    await gateway.handleInbound(message);
    expect(sender.dispatches()).toHaveLength(1);
    expect(client.cardReplies).toHaveLength(1);
  });

  it('attributes turns to the resolved display name and keeps the open_id', async () => {
    client.userNames.set('ou_user', 'Alice');
    await gateway.handleInbound(makeMsg({ mentionedOpenIds: [BOT], text: 'hi' }));
    expect(sender.dispatches()[0].prompt).toContain('sender="Alice" open_id="ou_user"');
  });

  it('quotes an explicit reply target', async () => {
    client.messages.set('om_target', { sender: 'Bob', text: 'original words', chatId: 'oc_group' });
    await gateway.handleInbound(
      makeMsg({ mentionedOpenIds: [BOT], rootId: 'om_target', parentId: 'om_target', text: 'ok' })
    );
    expect(sender.dispatches()[0].prompt).toContain('original words');
  });

  it("loads the images of the message a turn replies to, after the turn's own", async () => {
    client.messages.set('om_target', {
      sender: 'Bob',
      text: '',
      chatId: 'oc_group',
      imageKeys: ['img_q1', 'img_q2'],
    });
    await gateway.handleInbound(
      makeMsg({
        mentionedOpenIds: [BOT],
        rootId: 'om_target',
        parentId: 'om_target',
        text: 'what is this',
        images: [{ messageId: 'om_1', fileKey: 'img_own' }],
      })
    );
    const [dispatch] = sender.dispatches();
    expect(dispatch.images).toEqual([
      { messageId: 'om_1', fileKey: 'img_own' },
      { messageId: 'om_target', fileKey: 'img_q1' },
      { messageId: 'om_target', fileKey: 'img_q2' },
    ]);
    expect(dispatch.prompt).toContain('[图片]');
  });

  it('caps the images taken from the quoted message and tells the model', async () => {
    client.messages.set('om_target', {
      sender: 'Bob',
      text: 'album',
      chatId: 'oc_group',
      imageKeys: ['a', 'b', 'c', 'd', 'e', 'f'],
    });
    await gateway.handleInbound(
      makeMsg({ mentionedOpenIds: [BOT], rootId: 'om_target', parentId: 'om_target', text: 'ok' })
    );
    const [dispatch] = sender.dispatches();
    expect(dispatch.images).toHaveLength(4);
    expect(dispatch.prompt).toContain('另有 2 张图片未加载');
  });

  it('does not touch images when the reply target is in another chat', async () => {
    client.messages.set('om_target', {
      sender: 'Bob',
      text: 'elsewhere',
      chatId: 'oc_other',
      imageKeys: ['img_x'],
    });
    await gateway.handleInbound(
      makeMsg({ mentionedOpenIds: [BOT], rootId: 'om_target', parentId: 'om_target' })
    );
    expect(sender.dispatches()[0].images).toBeUndefined();
  });

  describe('main-stream context for a new session', () => {
    const recent = (index: number): MainStreamMessage => ({
      messageId: `om_ctx${index}`,
      authorName: `User${index}`,
      authorOpenId: `ou_${index}`,
      content: `chatter ${index}`,
      timestamp: 4_000_000 + index,
      hasThread: false,
      mentionedOpenIds: [],
    });

    type Payload = { externalMessageId?: string; content?: string };

    async function events(sessionId: string) {
      return (await transcriptService.listEvents(sessionId)).map((event) => ({
        type: event.type,
        payload: event.payload as Payload,
      }));
    }

    async function importedMessages(sessionId: string) {
      return (await events(sessionId)).filter((event) =>
        /^(main-stream-context:|om_ctx)/.test(event.payload.externalMessageId ?? '')
      );
    }

    it('imports the recent main stream before the first turn of a fresh @ session', async () => {
      client.mainStream = { messages: [recent(1), recent(2)], moreAvailable: true };
      await gateway.handleInbound(
        makeMsg({ mentionedOpenIds: [BOT], text: 'summarize', createTime: 10_000_000 })
      );

      const [call] = client.mainStreamCalls;
      expect(call).toMatchObject({
        chatId: 'oc_group',
        range: { before: 10_000_000, excludeMessageId: 'om_1', limit: 30 },
      });
      expect(call.range.since).toBe(10_000_000 - 2 * 60 * 60 * 1000);

      const session = (await sessionService.listBySpace('sp_group'))[0];
      const imported = await importedMessages(session.id);
      expect(imported.map((event) => event.type)).toEqual(['system_note', 'message', 'message']);
      expect(imported[0].payload).toMatchObject({
        externalMessageId: 'main-stream-context:om_1',
        content: expect.stringContaining('更早还有消息未列出'),
      });
      expect(imported[1].payload).toMatchObject({
        externalMessageId: 'om_ctx1',
        author: 'User1',
        authorOpenId: 'ou_1',
        content: 'chatter 1',
      });
      // The context is imported before the turn that triggers it.
      const all = await events(session.id);
      expect(
        all.findIndex((event) => event.payload.content?.includes('summarize'))
      ).toBeGreaterThan(all.findIndex((event) => event.payload.externalMessageId === 'om_ctx2'));
    });

    it('starts the background after the latest @bot /new, with no note about earlier messages', async () => {
      const reset = { ...recent(3), content: '@TestBot /new', mentionedOpenIds: [BOT] };
      client.mainStream = {
        messages: [recent(1), recent(2), reset, recent(4), recent(5)],
        moreAvailable: true,
      };
      await gateway.handleInbound(
        makeMsg({ mentionedOpenIds: [BOT], text: 'summarize', createTime: 10_000_000 })
      );

      const session = (await sessionService.listBySpace('sp_group'))[0];
      const imported = await importedMessages(session.id);
      expect(imported.map((event) => event.payload.externalMessageId)).toEqual([
        'main-stream-context:om_1',
        'om_ctx4',
        'om_ctx5',
      ]);
      expect(imported[0].payload.content).not.toContain('更早还有消息未列出');
    });

    it('treats a /new that does not mention the bot as ordinary chatter', async () => {
      client.mainStream = {
        messages: [
          recent(1),
          { ...recent(2), content: '/new' },
          { ...recent(3), content: '@Someone /new', mentionedOpenIds: ['ou_other'] },
        ],
        moreAvailable: false,
      };
      await gateway.handleInbound(
        makeMsg({ mentionedOpenIds: [BOT], text: 'summarize', createTime: 10_000_000 })
      );

      const session = (await sessionService.listBySpace('sp_group'))[0];
      const imported = await importedMessages(session.id);
      expect(imported.map((event) => event.payload.externalMessageId)).toEqual([
        'main-stream-context:om_1',
        'om_ctx1',
        'om_ctx2',
        'om_ctx3',
      ]);
    });

    // The production dispatch committer records a chat turn as a `user_message` event; the
    // in-memory dispatch path used here records a plain message, so record it explicitly.
    async function recordTurn(sessionId: string, sentAt?: number) {
      await transcriptService.appendEvent(sessionId, 'user_message', {
        role: 'user',
        content: 'earlier turn',
        timestamp: 1,
        sentAt,
      });
    }

    const groupReply = (id: string, createTime: number) =>
      makeMsg({ messageId: id, mentionedOpenIds: [BOT], rootId: 'om_root', createTime });

    it('records when the platform created the message behind a turn', async () => {
      await gateway.handleInbound(groupReply('om_a', 5_000_000));
      const session = (await sessionService.listBySpace('sp_group'))[0];
      const turn = (await events(session.id)).find((event) =>
        event.payload.content?.includes('hello')
      );
      expect(turn?.payload).toMatchObject({ sentAt: 5_000_000 });
    });

    it('continues a running group session after the message behind its last turn', async () => {
      client.mainStream = { messages: [recent(1)], moreAvailable: false };
      await gateway.handleInbound(groupReply('om_a', 5_000_000));
      const session = (await sessionService.listBySpace('sp_group'))[0];
      await recordTurn(session.id, 5_000_000);

      client.mainStreamCalls.length = 0;
      sender.sent.length = 0;
      client.mainStream = { messages: [recent(2), recent(3)], moreAvailable: false };
      await gateway.handleInbound(groupReply('om_b', 5_600_000));

      expect(client.mainStreamCalls).toHaveLength(1);
      expect(client.mainStreamCalls[0].range).toMatchObject({
        since: 5_000_001,
        before: 5_600_000,
        excludeMessageId: 'om_b',
      });
      const imported = await importedMessages(session.id);
      expect(imported.map((event) => event.payload.externalMessageId)).toEqual([
        'main-stream-context:om_a',
        'om_ctx1',
        'main-stream-context:om_b',
        'om_ctx2',
        'om_ctx3',
      ]);
      expect(imported[2].payload.content).toContain('自上一次对话触发之后');
    });

    it('tells a warm worker about the continuation without starting a turn', async () => {
      await gateway.handleInbound(groupReply('om_a', 5_000_000));
      const session = (await sessionService.listBySpace('sp_group'))[0];
      await recordTurn(session.id, 5_000_000);

      sender.sent.length = 0;
      client.mainStream = { messages: [recent(2)], moreAvailable: false };
      await gateway.handleInbound(groupReply('om_b', 5_600_000));

      const appends = sender.sent.filter(
        (item) => item.frame.kind === 'notification' && item.frame.event === 'context.append'
      );
      expect(appends).toHaveLength(1);
      const payload = (
        appends[0].frame as { payload: { sessionId: string; events: { type: string }[] } }
      ).payload;
      expect(payload.sessionId).toBe(session.id);
      expect(payload.events.map((event) => event.type)).toEqual(['system_note', 'message']);
      // The turn itself still goes out as its own dispatch, after the context.
      expect(sender.dispatches()).toHaveLength(1);
      expect(sender.sent.indexOf(appends[0])).toBeLessThan(
        sender.sent.findIndex(
          (item) => 'event' in item.frame && item.frame.event === 'turn.dispatch'
        )
      );
    });

    it('cuts a continuation to the time window and says earlier messages were left out', async () => {
      await gateway.handleInbound(groupReply('om_a', 1_000));
      const session = (await sessionService.listBySpace('sp_group'))[0];
      await recordTurn(session.id, 1_000);

      const before = 100_000_000;
      client.mainStream = {
        messages: [
          { ...recent(1), timestamp: 2_000 },
          { ...recent(2), timestamp: before - 1_000 },
        ],
        moreAvailable: false,
      };
      await gateway.handleInbound(groupReply('om_b', before));

      const imported = await importedMessages(session.id);
      expect(imported.map((event) => event.payload.externalMessageId)).toEqual([
        'main-stream-context:om_b',
        'om_ctx2',
      ]);
      expect(imported[0].payload.content).toContain('更早还有消息未列出');
    });

    it('does not guess a cursor for a running session whose turns carry no send time', async () => {
      await gateway.handleInbound(groupReply('om_a', 5_000_000));
      const session = (await sessionService.listBySpace('sp_group'))[0];
      await recordTurn(session.id);

      client.mainStreamCalls.length = 0;
      await gateway.handleInbound(groupReply('om_b', 5_600_000));
      expect(client.mainStreamCalls).toHaveLength(0);
    });

    it('imports nothing for a continuation with no newer message', async () => {
      await gateway.handleInbound(groupReply('om_a', 5_000_000));
      const session = (await sessionService.listBySpace('sp_group'))[0];
      await recordTurn(session.id, 5_000_000);
      client.mainStreamCalls.length = 0;
      await gateway.handleInbound(groupReply('om_b', 5_000_001));
      expect(client.mainStreamCalls).toHaveLength(0);
    });

    it('does not seed private chats or engaged threads', async () => {
      client.mainStream = { messages: [recent(1)], moreAvailable: false };
      await gateway.handleInbound(makeMsg({ chatType: 'p2p', chatId: 'oc_p2p', text: 'hi' }));
      await gateway.handleInbound(makeMsg({ messageId: 'om_t', mentionedOpenIds: [BOT] }));
      await gateway.handleInbound(
        makeMsg({ messageId: 'om_t2', threadId: 'omt_prewarm', text: 'follow up' })
      );
      // Only the fresh group @ asked for context.
      expect(client.mainStreamCalls).toHaveLength(1);
      expect(client.mainStreamCalls[0].range.excludeMessageId).toBe('om_t');
    });

    it('imports nothing when the window is empty', async () => {
      await gateway.handleInbound(makeMsg({ mentionedOpenIds: [BOT] }));
      const session = (await sessionService.listBySpace('sp_group'))[0];
      expect(await importedMessages(session.id)).toHaveLength(0);
      expect(sender.dispatches()).toHaveLength(1);
    });

    it('still answers when the main stream cannot be listed', async () => {
      client.failMainStream = true;
      await gateway.handleInbound(makeMsg({ mentionedOpenIds: [BOT], text: 'hello' }));
      expect(sender.dispatches()).toHaveLength(1);
      expect(errors).toHaveLength(1);
    });
  });

  it('answers unsupported message types in private chats with a notice instead of a turn', async () => {
    await gateway.handleInbound(
      makeMsg({ chatType: 'p2p', chatId: 'oc_p2p', text: '', unsupportedType: 'file' })
    );
    expect(sender.dispatches()).toHaveLength(0);
    expect(client.replies).toHaveLength(1);
    expect(client.replies[0].text).toContain('「file」');
    // A redelivered event must not produce a second notice on Feishu's side.
    expect(client.replies[0].opts?.uuid).toBeTruthy();
  });

  it('forwards post images with the turn', async () => {
    await gateway.handleInbound(
      makeMsg({
        chatType: 'p2p',
        chatId: 'oc_p2p',
        text: 'look [Image]',
        images: [{ messageId: 'om_1', fileKey: 'img_1' }],
      })
    );
    expect(sender.dispatches()[0].images).toEqual([{ messageId: 'om_1', fileKey: 'img_1' }]);
  });

  describe('backfill after downtime', () => {
    const textEvent = (id: string, text: string, extra?: Partial<FeishuMessageEvent['message']>) =>
      makeEvent({
        message_id: id,
        content: JSON.stringify({ text }),
        mentions: text.includes('@_user_1')
          ? [{ key: '@_user_1', name: 'bot', id: { open_id: BOT } }]
          : undefined,
        ...extra,
      });

    it('answers missed @bot messages, skips chatter and commands, and does not repeat', async () => {
      client.recentMessages = [
        textEvent('om_missed', '@_user_1 missed question'),
        textEvent('om_chatter', 'people talking'),
        textEvent('om_new', '@_user_1 /new'),
      ];

      await gateway.backfill();
      await gateway.backfill();

      const dispatches = sender.dispatches();
      expect(dispatches).toHaveLength(1);
      expect(dispatches[0].prompt).toContain('missed question');
      expect(client.replies.every((reply) => !reply.text.includes('/new'))).toBe(true);
      expect(errors).toEqual([]);
    });

    it('answers missed messages of an engaged thread without a mention', async () => {
      await gateway.handleInbound(makeMsg({ mentionedOpenIds: [BOT] }));
      client.recentMessages = [
        textEvent('om_late', 'follow up while down', { thread_id: 'omt_prewarm', root_id: 'om_1' }),
      ];

      await gateway.backfill();

      expect(sender.dispatches()).toHaveLength(2);
      expect(sender.dispatches()[1].prompt).toContain('follow up while down');
    });
  });

  describe('when no worker is online', () => {
    const offlineNotices = () =>
      client.replies.filter((reply) => reply.text.includes('没有在线的 worker'));

    it('tells a thread user once, retries quietly and processes the message on return', async () => {
      sender.connected.delete('w1');
      const message = makeMsg({ mentionedOpenIds: [BOT] });

      await expect(gateway.handleInbound(message)).rejects.toBeInstanceOf(NoOnlineWorkerError);
      await gateway.recover();
      await gateway.recover();

      expect(offlineNotices()).toHaveLength(1);
      expect(offlineNotices()[0].opts?.replyInThread).toBe(true);
      expect(errors).toEqual([]);
      expect(sender.dispatches()).toHaveLength(0);

      // Retries reuse the thread spawned by the first attempt instead of searching Feishu again.
      expect(client.findReplyCalls).toBe(1);
      expect(client.cardReplies).toHaveLength(1);

      sender.connected.add('w1');
      await gateway.recover();
      expect(sender.dispatches()).toHaveLength(1);
      expect(inbox.size).toBe(0);
      expect(offlineNotices()).toHaveLength(1);
    });

    it('tells a private-chat user that the queued message waits for the worker', async () => {
      sender.connected.delete('w1');
      await gateway.handleInbound(makeMsg({ chatType: 'p2p', chatId: 'oc_p2p', text: 'hi' }));

      expect(offlineNotices()).toHaveLength(1);
      expect(offlineNotices()[0].opts?.replyInThread).toBe(false);
      expect(sender.dispatches()).toHaveLength(0);
    });
  });
});

function makeEvent(
  overrides: Partial<FeishuMessageEvent['message']> & { content: string }
): FeishuMessageEvent {
  return {
    sender: { sender_id: { open_id: 'ou_user' }, sender_type: 'user' },
    message: {
      message_id: 'om_1',
      chat_id: 'oc_group',
      chat_type: 'group',
      message_type: 'text',
      ...overrides,
    },
  };
}

describe('normalizeMessage', () => {
  const text = (value: string) => JSON.stringify({ text: value });

  it('drops the implicit thread-root parent_id but keeps real quotes', () => {
    const implicit = normalizeMessage(
      makeEvent({
        content: text('hi'),
        thread_id: 'omt_1',
        root_id: 'om_root',
        parent_id: 'om_root',
      })
    );
    expect(implicit).toMatchObject({ threadId: 'omt_1', rootId: 'om_root', parentId: undefined });

    const quote = normalizeMessage(
      makeEvent({
        content: text('hi'),
        thread_id: 'omt_1',
        root_id: 'om_root',
        parent_id: 'om_other',
      })
    );
    expect(quote?.parentId).toBe('om_other');

    const mainStreamReply = normalizeMessage(
      makeEvent({ content: text('hi'), root_id: 'om_root', parent_id: 'om_root' })
    );
    expect(mainStreamReply?.parentId).toBe('om_root');
  });

  it('flattens post messages into text, mentions and images', () => {
    const post = {
      title: 'Report',
      content: [
        [
          { tag: 'at', user_id: '@_user_1', user_name: 'TestBot' },
          { tag: 'text', text: ' please read ' },
          { tag: 'a', text: 'the doc', href: 'https://example.com/doc' },
        ],
        [{ tag: 'img', image_key: 'img_a' }],
        [{ tag: 'md', text: '**bold** <at user_id="@_user_1">TestBot</at>' }],
        [{ tag: 'code_block', language: 'TS', text: 'const a = 1;' }],
      ],
    };
    const msg = normalizeMessage(
      makeEvent({
        message_type: 'post',
        content: JSON.stringify(post),
        mentions: [{ key: '@_user_1', name: 'TestBot', id: { open_id: 'ou_bot' } }],
      })
    );

    expect(msg?.mentionedOpenIds).toEqual(['ou_bot']);
    expect(msg?.images).toEqual([{ messageId: 'om_1', fileKey: 'img_a' }]);
    expect(msg?.text).toBe(
      [
        'Report',
        '@TestBot please read [the doc](https://example.com/doc)',
        '[Image]',
        '**bold** @TestBot',
        '```ts\nconst a = 1;\n```',
      ].join('\n')
    );
  });

  it("strips the bot's own mention but keeps other people's and bare mentions", () => {
    const mentions = [
      { key: '@_user_1', name: 'TestBot', id: { open_id: 'ou_bot' } },
      { key: '@_user_2', name: 'Alice', id: { open_id: 'ou_alice' } },
    ];
    const withText = normalizeMessage(
      makeEvent({ content: text('@_user_1 ask @_user_2 about it'), mentions }),
      'ou_bot'
    );
    expect(withText?.text).toBe('ask @Alice about it');
    expect(withText?.mentionedOpenIds).toEqual(['ou_bot', 'ou_alice']);

    const bare = normalizeMessage(makeEvent({ content: text('@_user_1'), mentions }), 'ou_bot');
    expect(bare?.text).toBe('@TestBot');

    const unknownBot = normalizeMessage(makeEvent({ content: text('@_user_1 hi'), mentions }));
    expect(unknownBot?.text).toBe('@TestBot hi');
  });

  it('names post mentions that carry a real id instead of a mention key', () => {
    const post = {
      content: [
        [
          { tag: 'at', user_id: 'ou_alice', user_name: 'Alice' },
          { tag: 'text', text: ' hi' },
        ],
      ],
    };
    const msg = normalizeMessage(
      makeEvent({ message_type: 'post', content: JSON.stringify(post) })
    );
    expect(msg?.text).toBe('@Alice hi');
  });

  it('accepts post content wrapped in a locale key and rejects empty posts', () => {
    const wrapped = normalizeMessage(
      makeEvent({
        message_type: 'post',
        content: JSON.stringify({
          zh_cn: { title: '', content: [[{ tag: 'text', text: 'hello' }]] },
        }),
      })
    );
    expect(wrapped?.text).toBe('hello');
    expect(
      normalizeMessage(
        makeEvent({ message_type: 'post', content: JSON.stringify({ content: [] }) })
      )
    ).toBeNull();
  });

  it('marks unreadable message types instead of dropping them', () => {
    const msg = normalizeMessage(
      makeEvent({ message_type: 'file', content: JSON.stringify({ file_key: 'f' }) })
    );
    expect(msg).toMatchObject({ unsupportedType: 'file', text: '' });
  });

  it('rejects malformed bodies of readable types', () => {
    expect(normalizeMessage(makeEvent({ content: 'not json' }))).toBeNull();
    expect(normalizeMessage(makeEvent({ content: 'null' }))).toBeNull();
    expect(normalizeMessage(makeEvent({ message_type: 'image', content: '{}' }))).toBeNull();
  });
});
