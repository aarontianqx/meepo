import type { Question, QuestionAnswer } from '@meepo/core';

/** Transcript event types of a question's life; they feed the Console, never the model. */
export const QUESTION_EVENT_TYPE = 'question';
export const QUESTION_RESOLVED_EVENT_TYPE = 'question_resolved';

/** How an open question ends. */
export type QuestionResolution =
  | { status: 'answered'; answer: QuestionAnswer }
  | { status: 'expired' | 'superseded' | 'cancelled' };

/** A resolved question with work left to do: tell the agent, or show the card its final state. */
export interface QuestionEffects {
  question: Question;
  /** The agent has not been woken for this resolution yet. */
  wake: boolean;
  /** The card still shows the question as open. */
  card: boolean;
}

/**
 * Storage for structured questions. Every state change commits together with the transcript event
 * that records it, so the Console and the audit trail never disagree with the question's status.
 */
export interface QuestionRepository {
  getById(id: string): Promise<Question | undefined>;
  getByIdempotencyKey(key: string): Promise<Question | undefined>;

  /**
   * Stores a new open question and ends the session's previous open question as `superseded`
   * (a session has at most one). Returns the superseded questions.
   */
  TxOpen(question: Question): Question[];

  /**
   * Ends an open question; undefined when it is no longer open, so of several simultaneous
   * resolutions exactly one wins. An answer or an expiry leaves the agent to be woken.
   */
  TxResolve(id: string, resolution: QuestionResolution, now: number): Question | undefined;

  /** Ends the session's open question as `superseded`; returns it, if there was one. */
  TxSupersedeOpen(sessionId: string, now: number): Question | undefined;

  /** Open questions past their expiry. */
  listExpired(now: number): Promise<Question[]>;

  /** Open questions whose session has been closed. */
  listOfClosedSessions(): Promise<Question[]>;

  listPendingEffects(): Promise<QuestionEffects[]>;

  markEffectDone(id: string, effect: 'wake' | 'card'): Promise<void>;
}
