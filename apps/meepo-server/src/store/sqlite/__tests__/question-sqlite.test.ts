import type { Question } from '@meepo/core';
import Database from 'better-sqlite3';
import { beforeEach, describe, expect, it } from 'vitest';

import { runMigrations } from '../migrations.js';
import { SqliteQuestionRepository } from '../question-sqlite.js';
import { SqliteSessionEventRepository } from '../session-event-sqlite.js';

function question(patch: Partial<Question> = {}): Question {
  return {
    id: 'q_1',
    sessionId: 's_1',
    runId: 'run_1',
    idempotencyKey: 'k_1',
    prompt: 'Which environment?',
    options: [{ label: 'staging' }, { label: 'prod', description: 'live' }],
    multiSelect: false,
    allowOther: false,
    status: 'open',
    createdAt: 100,
    expiresAt: 500,
    cardId: 'card_1',
    cardMessageId: 'om_1',
    ...patch,
  };
}

const answer = {
  selected: ['prod'],
  answeredByOpenId: 'ou_a',
  answeredBy: 'Alice',
  answeredAt: 200,
};

describe('SqliteQuestionRepository', () => {
  let db: Database.Database;
  let repo: SqliteQuestionRepository;

  const events = (sessionId = 's_1') =>
    db
      .prepare('SELECT type, payload FROM session_events WHERE session_id=? ORDER BY seq')
      .all(sessionId) as { type: string; payload: string }[];

  beforeEach(() => {
    db = new Database(':memory:');
    runMigrations(db);
    repo = new SqliteQuestionRepository(db, new SqliteSessionEventRepository(db));
  });

  it('stores a question with its definition and records it in the transcript', async () => {
    repo.TxOpen(question());

    expect(await repo.getById('q_1')).toEqual(question());
    expect(await repo.getByIdempotencyKey('k_1')).toEqual(question());
    expect(events()).toHaveLength(1);
    expect(JSON.parse(events()[0].payload)).toMatchObject({
      questionId: 'q_1',
      prompt: 'Which environment?',
      expiresAt: 500,
    });
  });

  it('keeps one open question per session by superseding the previous one', async () => {
    repo.TxOpen(question());
    const superseded = repo.TxOpen(question({ id: 'q_2', idempotencyKey: 'k_2', createdAt: 150 }));

    expect(superseded.map((q) => [q.id, q.status])).toEqual([['q_1', 'superseded']]);
    expect((await repo.getById('q_2'))?.status).toBe('open');
    expect(events().map((e) => e.type)).toEqual(['question', 'question_resolved', 'question']);
    // Another session is untouched.
    repo.TxOpen(question({ id: 'q_3', sessionId: 's_2', idempotencyKey: 'k_3' }));
    expect((await repo.getById('q_2'))?.status).toBe('open');
  });

  it('lets exactly one resolution win', async () => {
    repo.TxOpen(question());

    const first = repo.TxResolve('q_1', { status: 'answered', answer }, 200);
    const second = repo.TxResolve('q_1', { status: 'expired' }, 300);

    expect(first).toMatchObject({ status: 'answered', answer, resolvedAt: 200 });
    expect(second).toBeUndefined();
    expect((await repo.getById('q_1'))?.status).toBe('answered');
    expect(events().map((e) => e.type)).toEqual(['question', 'question_resolved']);
  });

  it('owes a wake-up and a card update for answers and expiries, only a card update otherwise', async () => {
    repo.TxOpen(question());
    repo.TxOpen(question({ id: 'q_2', sessionId: 's_2', idempotencyKey: 'k_2' }));
    repo.TxResolve('q_1', { status: 'answered', answer }, 200);
    repo.TxSupersedeOpen('s_2', 210);

    const effects = await repo.listPendingEffects();
    expect(effects.map((e) => [e.question.id, e.wake, e.card]).sort()).toEqual([
      ['q_1', true, true],
      ['q_2', false, true],
    ]);

    await repo.markEffectDone('q_1', 'wake');
    await repo.markEffectDone('q_1', 'card');
    await repo.markEffectDone('q_2', 'card');
    expect(await repo.listPendingEffects()).toEqual([]);
  });

  it('lists open questions past their expiry', async () => {
    repo.TxOpen(question());
    repo.TxOpen(question({ id: 'q_2', sessionId: 's_2', idempotencyKey: 'k_2', expiresAt: 900 }));

    expect((await repo.listExpired(500)).map((q) => q.id)).toEqual(['q_1']);
    repo.TxResolve('q_1', { status: 'expired' }, 500);
    expect(await repo.listExpired(500)).toEqual([]);
  });
});
