import type { Session } from '@meepo/core';
import type { QuestionAskParams } from '@meepo/protocol';
import Database from 'better-sqlite3';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import { runMigrations } from '../../../store/sqlite/migrations.js';
import { SqliteQuestionRepository } from '../../../store/sqlite/question-sqlite.js';
import { SqliteSessionEventRepository } from '../../../store/sqlite/session-event-sqlite.js';
import { NoOnlineWorkerError } from '../../errors.js';
import type { SessionService } from '../../sessions/session-service.js';
import type { DispatchService } from '../../dispatch/dispatch-service.js';
import { QuestionService, type QuestionCards } from '../question-service.js';

const NOW = 1_000_000;

function session(patch: Partial<Session> = {}): Session {
  return {
    id: 's_1',
    channelId: 'ch_1',
    spaceId: 'sp_1',
    kind: 'thread',
    chatId: 'chat_1',
    threadId: 'omt_1',
    anchorMessageId: 'om_anchor',
    status: 'active',
    createdAt: 1,
    lastActiveAt: 1,
    ...patch,
  };
}

describe('QuestionService', () => {
  const sessions = new Map<string, Session>();
  let db: Database.Database;
  let repo: SqliteQuestionRepository;
  let cards: { post: ReturnType<typeof vi.fn>; show: ReturnType<typeof vi.fn> };
  let dispatch: { dispatchSessionTurn: ReturnType<typeof vi.fn> };
  let errors: unknown[];
  let now: number;
  let service: QuestionService;

  beforeEach(() => {
    sessions.clear();
    sessions.set('s_1', session());
    sessions.set('s_2', session({ id: 's_2', kind: 'main', threadId: '_group' }));
    db = new Database(':memory:');
    runMigrations(db);
    repo = new SqliteQuestionRepository(db, new SqliteSessionEventRepository(db));
    cards = {
      post: vi.fn(async () => ({ cardId: 'card_1', messageId: 'om_q' })),
      show: vi.fn(async () => undefined),
    };
    dispatch = { dispatchSessionTurn: vi.fn(async () => ({ dispatched: true, queued: false })) };
    errors = [];
    now = NOW;
    service = new QuestionService(
      repo,
      { getSession: async (id: string) => sessions.get(id)! } as unknown as SessionService,
      dispatch as unknown as DispatchService,
      cards as QuestionCards,
      (err) => errors.push(err),
      () => now
    );
  });

  const ask = (patch: Partial<QuestionAskParams> = {}) =>
    service.ask({
      runId: 'run_1',
      sessionId: 's_1',
      question: 'Which environment?',
      options: [{ label: 'staging' }, { label: 'prod', description: 'live traffic' }],
      idempotencyKey: 'k1',
      ...patch,
    });

  const answer = (questionId: string, optionIndexes: number[], other?: string, who = 'ou_a') =>
    service.answer({
      questionId,
      operatorOpenId: who,
      operatorName: `name of ${who}`,
      selection: { optionIndexes, other },
    });

  const statusOf = async (id: string) => (await repo.getById(id))?.status;
  const eventTypes = (sessionId = 's_1') =>
    (
      db
        .prepare('SELECT type FROM session_events WHERE session_id=? ORDER BY seq')
        .all(sessionId) as {
        type: string;
      }[]
    ).map((row) => row.type);

  describe('ask', () => {
    it('posts the card under the thread anchor and records an open question', async () => {
      const { questionId, expiresAt } = await ask();

      expect(expiresAt).toBe(NOW + 24 * 60 * 60_000);
      expect(cards.post).toHaveBeenCalledWith(
        'ch_1',
        { anchorMessageId: 'om_anchor', replyInThread: true },
        expect.objectContaining({ id: questionId, prompt: 'Which environment?' }),
        expect.any(String)
      );
      expect(await repo.getById(questionId)).toMatchObject({
        status: 'open',
        cardId: 'card_1',
        cardMessageId: 'om_q',
        runId: 'run_1',
      });
      expect(eventTypes()).toEqual(['question']);
    });

    it('replies in the chat, not in a thread, for a main session', async () => {
      await ask({ sessionId: 's_2' });

      expect(cards.post.mock.calls[0][1]).toEqual({
        anchorMessageId: 'om_anchor',
        replyInThread: false,
      });
    });

    it('never posts twice for the same idempotency key', async () => {
      const first = await ask();
      const second = await ask();

      expect(second).toEqual(first);
      expect(cards.post).toHaveBeenCalledTimes(1);
    });

    it('rejects malformed questions before posting anything', async () => {
      await expect(ask({ options: [{ label: 'only' }] })).rejects.toThrow('options');
      await expect(ask({ options: [{ label: 'a' }, { label: 'a' }] })).rejects.toThrow('distinct');
      await expect(ask({ question: ' ' })).rejects.toThrow('characters');
      await expect(ask({ timeoutMinutes: 10_081 })).rejects.toThrow('timeoutMinutes');
      await expect(ask({ sessionId: '' })).rejects.toThrow('session');
      expect(cards.post).not.toHaveBeenCalled();
    });

    it('rejects a closed session and one without a chat window', async () => {
      sessions.set('s_1', session({ status: 'closed' }));
      await expect(ask()).rejects.toThrow('closed');
      sessions.set('s_1', session({ anchorMessageId: undefined }));
      await expect(ask({ idempotencyKey: 'k2' })).rejects.toThrow('chat window');
    });

    it('limits how many questions one session may ask per hour', async () => {
      for (let i = 0; i < 10; i++) await ask({ idempotencyKey: `k_${i}` });

      await expect(ask({ idempotencyKey: 'k_over' })).rejects.toThrow('limit reached');
      await expect(ask({ sessionId: 's_2', idempotencyKey: 'k_other' })).resolves.toBeDefined();
    });

    it('leaves no question behind when the card cannot be posted', async () => {
      cards.post.mockRejectedValueOnce(new Error('platform refused'));

      await expect(ask()).rejects.toThrow('platform refused');
      expect(await repo.getByIdempotencyKey('k1')).toBeUndefined();
    });

    it("supersedes the session's previous open question and shows its card as settled", async () => {
      const first = await ask();
      await ask({ idempotencyKey: 'k2' });

      expect(await statusOf(first.questionId)).toBe('superseded');
      await vi.waitFor(() =>
        expect(cards.show).toHaveBeenCalledWith(
          'ch_1',
          expect.objectContaining({ id: first.questionId, status: 'superseded' })
        )
      );
      expect(dispatch.dispatchSessionTurn).not.toHaveBeenCalled();
    });
  });

  describe('answer', () => {
    it('hands a chosen option to the agent as the next turn and settles the card', async () => {
      const { questionId } = await ask();

      expect(await answer(questionId, [1])).toEqual({ kind: 'accepted' });

      expect(await repo.getById(questionId)).toMatchObject({
        status: 'answered',
        answer: { selected: ['prod'], answeredByOpenId: 'ou_a', answeredBy: 'name of ou_a' },
      });
      await vi.waitFor(() => expect(dispatch.dispatchSessionTurn).toHaveBeenCalledTimes(1));
      expect(dispatch.dispatchSessionTurn).toHaveBeenCalledWith(
        expect.objectContaining({
          sessionId: 's_1',
          ingress: { channelId: 'ch_1', messageId: `question:${questionId}` },
          source: { kind: 'user_message', messageId: `question:${questionId}` },
          author: 'name of ou_a',
          authorOpenId: 'ou_a',
          prompt: 'Answer to your question "Which environment?":\nSelected: prod',
        })
      );
      await vi.waitFor(() =>
        expect(cards.show).toHaveBeenCalledWith(
          'ch_1',
          expect.objectContaining({ status: 'answered' })
        )
      );
      expect(eventTypes()).toEqual(['question', 'question_resolved']);
    });

    it('takes several options and free text when the question allows them', async () => {
      const { questionId } = await ask({
        options: [{ label: 'a' }, { label: 'b' }, { label: 'c' }],
        multiSelect: true,
        allowOther: true,
      });

      await answer(questionId, [0, 2], ' something else ');

      expect((await repo.getById(questionId))?.answer).toMatchObject({
        selected: ['a', 'c'],
        other: 'something else',
      });
    });

    it('accepts only the first of several simultaneous answers', async () => {
      const { questionId } = await ask();

      const outcomes = await Promise.all([
        answer(questionId, [0], undefined, 'ou_a'),
        answer(questionId, [1], undefined, 'ou_b'),
      ]);

      expect(outcomes.filter((o) => o.kind === 'accepted')).toHaveLength(1);
      expect(outcomes.find((o) => o.kind !== 'accepted')).toEqual({
        kind: 'resolved',
        status: 'answered',
      });
      await vi.waitFor(() => expect(dispatch.dispatchSessionTurn).toHaveBeenCalledTimes(1));
    });

    it('refuses submissions the question does not allow', async () => {
      const { questionId } = await ask();

      expect(await answer(questionId, [])).toEqual({ kind: 'invalid', reason: 'nothing_selected' });
      expect(await answer(questionId, [7])).toEqual({
        kind: 'invalid',
        reason: 'invalid_selection',
      });
      expect(await answer(questionId, [0, 1])).toEqual({
        kind: 'invalid',
        reason: 'invalid_selection',
      });
      expect(await answer(questionId, [0], 'free')).toEqual({
        kind: 'invalid',
        reason: 'text_not_allowed',
      });
      expect(await statusOf(questionId)).toBe('open');
    });

    it('refuses an unknown question and one that already ended', async () => {
      const { questionId } = await ask();
      service.supersedeOpen('s_1');

      expect(await answer('nope', [0])).toEqual({ kind: 'unknown' });
      expect(await answer(questionId, [0])).toEqual({ kind: 'resolved', status: 'superseded' });
      expect(dispatch.dispatchSessionTurn).not.toHaveBeenCalled();
    });

    it('cancels the question when its session has ended', async () => {
      const { questionId } = await ask();
      sessions.set('s_1', session({ status: 'closed' }));

      expect(await answer(questionId, [0])).toEqual({ kind: 'resolved', status: 'cancelled' });
      expect(await statusOf(questionId)).toBe('cancelled');
      expect(dispatch.dispatchSessionTurn).not.toHaveBeenCalled();
    });
  });

  describe('supersedeOpen', () => {
    it('ends the open question without waking the agent', async () => {
      const { questionId } = await ask();

      service.supersedeOpen('s_1');

      expect(await statusOf(questionId)).toBe('superseded');
      await vi.waitFor(() => expect(cards.show).toHaveBeenCalledTimes(1));
      expect(dispatch.dispatchSessionTurn).not.toHaveBeenCalled();
    });
  });

  describe('sweep', () => {
    it('expires a question, wakes the agent with a note and settles the card', async () => {
      const { questionId } = await ask({ timeoutMinutes: 5 });

      now = NOW + 5 * 60_000;
      await service.sweep();

      expect(await statusOf(questionId)).toBe('expired');
      await vi.waitFor(() => expect(dispatch.dispatchSessionTurn).toHaveBeenCalledTimes(1));
      expect(dispatch.dispatchSessionTurn).toHaveBeenCalledWith(
        expect.objectContaining({
          sessionId: 's_1',
          eventType: 'system_note',
          source: { kind: 'system' },
          sourceId: `question:${questionId}:expired`,
          prompt: 'The question you asked timed out without an answer: Which environment?',
        })
      );
      await vi.waitFor(() => expect(cards.show).toHaveBeenCalledTimes(1));
    });

    it('leaves an open question alone before its time', async () => {
      const { questionId } = await ask({ timeoutMinutes: 5 });

      now = NOW + 5 * 60_000 - 1;
      await service.sweep();

      expect(await statusOf(questionId)).toBe('open');
    });

    it('cancels questions of sessions that have been closed', async () => {
      const { questionId } = await ask();
      db.prepare(
        `INSERT INTO sessions (id, space_id, kind, chat_id, thread_id, status, created_at, last_active_at)
         VALUES ('s_1', 'sp_1', 'thread', 'chat_1', 'omt_1', 'closed', 1, 1)`
      ).run();

      await service.sweep();

      expect(await statusOf(questionId)).toBe('cancelled');
      expect(dispatch.dispatchSessionTurn).not.toHaveBeenCalled();
    });

    it('retries a card update and a wake-up that failed, each until it succeeds', async () => {
      const { questionId } = await ask();
      cards.show.mockRejectedValueOnce(new Error('card update failed'));
      dispatch.dispatchSessionTurn.mockRejectedValueOnce(new NoOnlineWorkerError('sp_1'));
      await answer(questionId, [0]);
      await vi.waitFor(() => expect(errors.length).toBeGreaterThan(0));
      await vi.waitFor(async () => expect((await repo.listPendingEffects()).length).toBe(1));

      await service.sweep();

      await vi.waitFor(async () => expect(await repo.listPendingEffects()).toEqual([]));
      expect(cards.show).toHaveBeenCalledTimes(2);
      expect(dispatch.dispatchSessionTurn).toHaveBeenCalledTimes(2);
    });
  });
});
