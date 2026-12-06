import type { Session } from '@meepo/core';
import type { CanonicalEvent } from '@meepo/protocol';
import Database from 'better-sqlite3';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import { runMigrations } from '../../../store/sqlite/migrations.js';
import { SqliteImOutboundRepository } from '../../../store/sqlite/im-outbound-sqlite.js';
import { SqliteSessionEventRepository } from '../../../store/sqlite/session-event-sqlite.js';
import type { ChannelService } from '../../channels/channel-service.js';
import type { SessionService } from '../../sessions/session-service.js';
import type { TicketService } from '../../tickets/ticket-service.js';
import { ImSendService, type ContextAnnouncer, type ImGateway } from '../im-send-service.js';

const channel = {
  id: 'ch_1',
  name: 'TestBot',
  spaceId: 'sp_1',
  boundChatIds: ['chat_main', 'chat_other'],
};

function session(patch: Partial<Session>): Session {
  return {
    id: 's',
    channelId: 'ch_1',
    spaceId: 'sp_1',
    kind: 'main',
    chatId: 'chat_main',
    threadId: '_group',
    status: 'active',
    createdAt: 1,
    lastActiveAt: 1,
    ...patch,
  };
}

describe('ImSendService', () => {
  const sessions = new Map<string, Session>();
  let db: Database.Database;
  let events: SqliteSessionEventRepository;
  let gateway: { sendText: ReturnType<typeof vi.fn> };
  let announced: [string, CanonicalEvent[]][];
  let service: ImSendService;

  beforeEach(() => {
    sessions.clear();
    for (const s of [
      session({ id: 's_main' }),
      session({
        id: 's_thread',
        kind: 'thread',
        threadId: 'omt_1',
        anchorMessageId: 'om_anchor',
      }),
      session({ id: 's_other', chatId: 'chat_other' }),
    ])
      sessions.set(s.id, s);
    db = new Database(':memory:');
    runMigrations(db);
    events = new SqliteSessionEventRepository(db);
    gateway = { sendText: vi.fn(async () => ({ messageId: 'om_sent' })) };
    announced = [];
    const sessionService = {
      getSession: async (id: string) => sessions.get(id)!,
      findByThread: async (_space: string, chatId: string, subId: string) =>
        [...sessions.values()].find((s) => s.chatId === chatId && s.threadId === subId),
    } as unknown as SessionService;
    const ticketService = {
      getTicket: async (id: string) => ({
        id,
        originSessionId: id === 't_orphan' ? undefined : 's_thread',
      }),
    } as unknown as TicketService;
    const announcer: ContextAnnouncer = {
      announceContext: async (id, evts) => void announced.push([id, evts]),
    };
    service = new ImSendService(
      new SqliteImOutboundRepository(db, events),
      { get: () => channel } as unknown as ChannelService,
      sessionService,
      ticketService,
      announcer,
      gateway as ImGateway
    );
  });

  const send = (patch: Partial<Parameters<ImSendService['send']>[0]> = {}) =>
    service.send({
      runId: 'run_1',
      sessionId: 's_main',
      text: 'hello',
      idempotencyKey: 'k1',
      ...patch,
    });

  it('rejects empty text and a missing idempotency key', async () => {
    await expect(send({ text: '  ' })).rejects.toThrow('cannot be empty');
    await expect(send({ idempotencyKey: '' })).rejects.toThrow('idempotencyKey');
    expect(gateway.sendText).not.toHaveBeenCalled();
  });

  it('replies under the anchor of a thread session without recording into itself', async () => {
    const result = await send({ sessionId: 's_thread' });

    expect(result).toEqual({ messageId: 'om_sent', chatId: 'chat_main' });
    expect(gateway.sendText).toHaveBeenCalledWith(
      'ch_1',
      { chatId: 'chat_main', anchorMessageId: 'om_anchor' },
      'hello',
      expect.any(String)
    );
    expect(await events.listBySession('s_thread')).toHaveLength(0);
    expect(announced).toEqual([]);
  });

  it('records a cross-chat post into the target session and announces it', async () => {
    await send({ targetChatId: 'chat_other', text: 'codeword 42' });

    expect(gateway.sendText).toHaveBeenCalledWith(
      'ch_1',
      { chatId: 'chat_other' },
      'codeword 42',
      expect.any(String)
    );
    const [event] = await events.listBySession('s_other');
    expect(event.payload).toMatchObject({
      role: 'user',
      author: 'TestBot (bot)',
      content: 'codeword 42',
      externalMessageId: 'om_sent',
    });
    expect(announced).toEqual([['s_other', [expect.objectContaining({ seq: event.seq })]]]);
  });

  it('keeps a post to a window without a session for the session that opens there', async () => {
    sessions.delete('s_other');

    await send({ targetChatId: 'chat_other' });

    expect(announced).toEqual([]);
    expect(await events.listBySession('s_other')).toHaveLength(0);
    const repo = new SqliteImOutboundRepository(db, events);
    const backlog = repo.TxDeliverBacklog(
      { channelId: 'ch_1', chatId: 'chat_other', subId: '_group' },
      's_new'
    );
    expect(backlog).toHaveLength(1);
  });

  it('refuses a chat the channel is not bound to', async () => {
    await expect(send({ targetChatId: 'chat_forbidden' })).rejects.toThrow('not permitted');
    expect(gateway.sendText).not.toHaveBeenCalled();
  });

  it('lets a ticket post to its origin window and records it there', async () => {
    await service.send({
      runId: 'run_1',
      ticketId: 't_1',
      text: 'done',
      idempotencyKey: 'k_ticket',
    });

    expect(gateway.sendText).toHaveBeenCalledWith(
      'ch_1',
      { chatId: 'chat_main', anchorMessageId: 'om_anchor' },
      'done',
      expect.any(String)
    );
    expect(await events.listBySession('s_thread')).toHaveLength(1);
    expect(announced.map(([id]) => id)).toEqual(['s_thread']);
  });

  it('keeps tickets to their origin window', async () => {
    const ticket = { runId: 'run_1', text: 'x', idempotencyKey: 'k_t' };
    await expect(
      service.send({ ...ticket, ticketId: 't_1', targetChatId: 'chat_other' })
    ).rejects.toThrow('origin window');
    await expect(service.send({ ...ticket, ticketId: 't_orphan' })).rejects.toThrow('no origin');
  });

  it('records nothing when the platform refuses the post', async () => {
    gateway.sendText.mockRejectedValueOnce(new Error('platform down'));

    await expect(send({ targetChatId: 'chat_other' })).rejects.toThrow('platform down');

    expect(await events.listBySession('s_other')).toHaveLength(0);
    expect(announced).toEqual([]);
    await send({ targetChatId: 'chat_other' });
    expect(gateway.sendText).toHaveBeenCalledTimes(2);
  });

  it('limits how often one session may post', async () => {
    for (let i = 0; i < 20; i++) await send({ idempotencyKey: `k_${i}` });

    await expect(send({ idempotencyKey: 'k_over' })).rejects.toThrow('limit reached');
    await expect(send({ sessionId: 's_thread', idempotencyKey: 'k_other' })).resolves.toBeDefined();
    expect(gateway.sendText).toHaveBeenCalledTimes(21);
  });

  it('never posts the same idempotency key twice', async () => {
    const first = await send();
    const second = await send();

    expect(second).toEqual(first);
    expect(gateway.sendText).toHaveBeenCalledTimes(1);
  });
});
