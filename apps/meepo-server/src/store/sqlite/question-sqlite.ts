import type { Question, QuestionAnswer, QuestionOption, QuestionStatus } from '@meepo/core';
import type { Database } from 'better-sqlite3';

import {
  QUESTION_EVENT_TYPE,
  QUESTION_RESOLVED_EVENT_TYPE,
  type QuestionEffects,
  type QuestionRepository,
  type QuestionResolution,
} from '../../domain/questions/question-repository.js';
import type { SqliteSessionEventRepository } from './session-event-sqlite.js';

interface QuestionRow {
  id: string;
  session_id: string;
  run_id: string;
  idempotency_key: string;
  status: string;
  created_at: number;
  expires_at: number;
  resolved_at: number | null;
  card_id: string;
  card_message_id: string;
  definition: string;
  answer: string | null;
  wake_pending: number;
  card_pending: number;
}

interface Definition {
  prompt: string;
  options: QuestionOption[];
  multiSelect: boolean;
  allowOther: boolean;
}

function rowToQuestion(row: QuestionRow): Question {
  const definition = JSON.parse(row.definition) as Definition;
  return {
    id: row.id,
    sessionId: row.session_id,
    runId: row.run_id,
    idempotencyKey: row.idempotency_key,
    ...definition,
    status: row.status as QuestionStatus,
    createdAt: row.created_at,
    expiresAt: row.expires_at,
    resolvedAt: row.resolved_at ?? undefined,
    answer: row.answer ? (JSON.parse(row.answer) as QuestionAnswer) : undefined,
    cardId: row.card_id,
    cardMessageId: row.card_message_id,
  };
}

export class SqliteQuestionRepository implements QuestionRepository {
  constructor(
    private readonly db: Database,
    private readonly events: SqliteSessionEventRepository
  ) {}

  async getById(id: string): Promise<Question | undefined> {
    return this.one('SELECT * FROM questions WHERE id=?', id);
  }

  async getByIdempotencyKey(key: string): Promise<Question | undefined> {
    return this.one('SELECT * FROM questions WHERE idempotency_key=?', key);
  }

  TxOpen(question: Question): Question[] {
    return this.db.transaction(() => {
      const previous = this.db
        .prepare("SELECT id FROM questions WHERE session_id=? AND status='open'")
        .all(question.sessionId) as { id: string }[];
      const superseded = previous.map(({ id }) =>
        this.resolveOpen(id, { status: 'superseded' }, question.createdAt)
      );
      const { prompt, options, multiSelect, allowOther } = question;
      const definition: Definition = { prompt, options, multiSelect, allowOther };
      this.db
        .prepare(
          `INSERT INTO questions (
             id, session_id, run_id, idempotency_key, status, created_at, expires_at,
             card_id, card_message_id, definition
           ) VALUES (?, ?, ?, ?, 'open', ?, ?, ?, ?, ?)`
        )
        .run(
          question.id,
          question.sessionId,
          question.runId,
          question.idempotencyKey,
          question.createdAt,
          question.expiresAt,
          question.cardId,
          question.cardMessageId,
          JSON.stringify(definition)
        );
      this.events.appendSync(
        question.sessionId,
        QUESTION_EVENT_TYPE,
        { questionId: question.id, ...definition, expiresAt: question.expiresAt },
        question.createdAt
      );
      return superseded.filter((q): q is Question => q !== undefined);
    })();
  }

  TxResolve(id: string, resolution: QuestionResolution, now: number): Question | undefined {
    return this.db.transaction(() => this.resolveOpen(id, resolution, now))();
  }

  TxSupersedeOpen(sessionId: string, now: number): Question | undefined {
    return this.db.transaction(() => {
      const open = this.db
        .prepare("SELECT id FROM questions WHERE session_id=? AND status='open'")
        .get(sessionId) as { id: string } | undefined;
      return open ? this.resolveOpen(open.id, { status: 'superseded' }, now) : undefined;
    })();
  }

  async listExpired(now: number): Promise<Question[]> {
    return this.many("SELECT * FROM questions WHERE status='open' AND expires_at<=?", now);
  }

  async listOfClosedSessions(): Promise<Question[]> {
    return this.many(
      `SELECT q.* FROM questions q JOIN sessions s ON s.id=q.session_id
       WHERE q.status='open' AND s.status='closed'`
    );
  }

  async listPendingEffects(): Promise<QuestionEffects[]> {
    const rows = this.db
      .prepare('SELECT * FROM questions WHERE wake_pending=1 OR card_pending=1')
      .all() as QuestionRow[];
    return rows.map((row) => ({
      question: rowToQuestion(row),
      wake: row.wake_pending === 1,
      card: row.card_pending === 1,
    }));
  }

  async markEffectDone(id: string, effect: 'wake' | 'card'): Promise<void> {
    const column = effect === 'wake' ? 'wake_pending' : 'card_pending';
    this.db.prepare(`UPDATE questions SET ${column}=0 WHERE id=?`).run(id);
  }

  /** Must run inside a transaction. */
  private resolveOpen(
    id: string,
    resolution: QuestionResolution,
    now: number
  ): Question | undefined {
    const wake = resolution.status === 'answered' || resolution.status === 'expired';
    const changed = this.db
      .prepare(
        `UPDATE questions SET status=?, resolved_at=?, answer=?, wake_pending=?, card_pending=1
         WHERE id=? AND status='open'`
      )
      .run(
        resolution.status,
        now,
        resolution.status === 'answered' ? JSON.stringify(resolution.answer) : null,
        wake ? 1 : 0,
        id
      ).changes;
    if (changed === 0) return undefined;
    const question = rowToQuestion(
      this.db.prepare('SELECT * FROM questions WHERE id=?').get(id) as QuestionRow
    );
    this.events.appendSync(
      question.sessionId,
      QUESTION_RESOLVED_EVENT_TYPE,
      { questionId: id, status: resolution.status, answer: question.answer },
      now
    );
    return question;
  }

  private one(sql: string, ...params: unknown[]): Question | undefined {
    const row = this.db.prepare(sql).get(...params) as QuestionRow | undefined;
    return row ? rowToQuestion(row) : undefined;
  }

  private many(sql: string, ...params: unknown[]): Question[] {
    return (this.db.prepare(sql).all(...params) as QuestionRow[]).map(rowToQuestion);
  }
}
