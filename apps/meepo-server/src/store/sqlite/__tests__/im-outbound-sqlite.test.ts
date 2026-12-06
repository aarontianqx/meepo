import Database from 'better-sqlite3';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';

import type { ImOutboundMessage } from '../../../domain/outbound/im-outbound-repository.js';
import { runMigrations } from '../migrations.js';
import { SqliteImOutboundRepository } from '../im-outbound-sqlite.js';
import { SqliteSessionEventRepository } from '../session-event-sqlite.js';

function outbound(key: string, patch: Partial<ImOutboundMessage> = {}): ImOutboundMessage {
  return {
    idempotencyKey: key,
    channelId: 'ch_1',
    chatId: 'chat_1',
    subId: '_group',
    externalMessageId: `om_${key}`,
    author: 'TestBot (bot)',
    text: `text ${key}`,
    createdAt: 1000,
    ...patch,
  };
}

describe('SqliteImOutboundRepository', () => {
  let db: Database.Database;
  let events: SqliteSessionEventRepository;
  let repo: SqliteImOutboundRepository;

  beforeEach(() => {
    db = new Database(':memory:');
    runMigrations(db);
    events = new SqliteSessionEventRepository(db);
    repo = new SqliteImOutboundRepository(db, events);
  });

  afterEach(() => db.close());

  it('records a message and appends it to the target transcript in one step', async () => {
    const event = repo.TxRecord(outbound('k1', { createdAt: 2000 }), 's_target');

    expect(event).toMatchObject({ seq: 1, type: 'message', timestamp: 2000 });
    expect(event?.payload).toMatchObject({
      externalMessageId: 'om_k1',
      role: 'user',
      author: 'TestBot (bot)',
      content: 'text k1',
    });
    expect(await events.listBySession('s_target')).toHaveLength(1);
    expect(await repo.getByIdempotencyKey('k1')).toMatchObject({ externalMessageId: 'om_k1' });
  });

  it('rolls the record back when the transcript write fails', async () => {
    repo.TxRecord(outbound('k1'));
    expect(() => repo.TxRecord(outbound('k1'), 's_target')).toThrow();
    expect(await events.listBySession('s_target')).toHaveLength(0);
  });

  it('keeps a message without a target session for its window', async () => {
    expect(repo.TxRecord(outbound('k1'))).toBeUndefined();
    expect(await repo.getByIdempotencyKey('k1')).toBeDefined();
  });

  it('delivers the window backlog once, oldest first', async () => {
    repo.TxRecord(outbound('late', { createdAt: 3000 }));
    repo.TxRecord(outbound('early', { createdAt: 1000 }));
    repo.TxRecord(outbound('elsewhere', { chatId: 'chat_2' }));
    repo.TxRecord(outbound('delivered'), 's_old');
    const window = { channelId: 'ch_1', chatId: 'chat_1', subId: '_group' };

    const delivered = repo.TxDeliverBacklog(window, 's_new');

    expect(delivered.map((e) => (e.payload as { content: string }).content)).toEqual([
      'text early',
      'text late',
    ]);
    expect(await events.listBySession('s_new')).toHaveLength(2);
    expect(repo.TxDeliverBacklog(window, 's_other')).toEqual([]);
    expect(await events.listBySession('s_old')).toHaveLength(1);
  });

  it('does not duplicate a message the session already holds', async () => {
    repo.TxRecord(outbound('k1'));
    await events.append('s_new', 'message', { externalMessageId: 'om_k1', content: 'x' });

    repo.TxDeliverBacklog({ channelId: 'ch_1', chatId: 'chat_1', subId: '_group' }, 's_new');

    expect(await events.listBySession('s_new')).toHaveLength(1);
  });
});
