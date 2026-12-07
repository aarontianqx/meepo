import { createHash, randomUUID } from 'node:crypto';

import type { Question } from '@meepo/core';
import type { QuestionAskParams, QuestionAskResult } from '@meepo/protocol';

import type { DispatchService, DispatchSessionTurnInput } from '../dispatch/dispatch-service.js';
import { DomainError, NoOnlineWorkerError, validation } from '../errors.js';
import type { SessionService } from '../sessions/session-service.js';
import { SlidingWindowLimit } from '../../infra/limits/sliding-window-limit.js';
import type { QuestionRepository } from './question-repository.js';

const MAX_PROMPT_CHARS = 500;
const MIN_OPTIONS = 2;
const MAX_OPTIONS = 6;
const MAX_LABEL_CHARS = 40;
const MAX_DESCRIPTION_CHARS = 100;
const MAX_OTHER_CHARS = 500;
const DEFAULT_TIMEOUT_MINUTES = 24 * 60;
const MAX_TIMEOUT_MINUTES = 7 * 24 * 60;
/** What one session may ask per hour, so a looping agent cannot flood a chat with cards. */
const QUESTIONS_PER_HOUR = 10;

/** The question as it is when its card is posted, before the card's ids exist. */
export type QuestionDraft = Omit<
  Question,
  'status' | 'resolvedAt' | 'answer' | 'cardId' | 'cardMessageId'
>;

/** Where a question card is posted: as a reply under the session's anchor message. */
export interface QuestionCardTarget {
  anchorMessageId: string;
  replyInThread: boolean;
}

/** The chat platform's side of questions: the card people answer on. */
export interface QuestionCards {
  /** Posts the open question's card; `uuid` makes a retried post return the first message. */
  post(
    channelId: string,
    target: QuestionCardTarget,
    question: QuestionDraft,
    uuid: string
  ): Promise<{ cardId: string; messageId: string }>;

  /** Rewrites the card to show the question's current, no longer open, state. */
  show(channelId: string, question: Question): Promise<void>;
}

/** What a person picked: option positions and/or free text. */
export interface QuestionSelection {
  optionIndexes: number[];
  other?: string;
}

export interface QuestionAnswerInput {
  questionId: string;
  operatorOpenId: string;
  operatorName: string;
  selection: QuestionSelection;
}

/** Why a submission cannot be taken as an answer. */
export type QuestionRejection =
  'nothing_selected' | 'invalid_selection' | 'text_not_allowed' | 'text_too_long';

/** `resolved` carries the status the question already has. */
export type QuestionAnswerOutcome =
  | { kind: 'accepted' }
  | { kind: 'unknown' }
  | { kind: 'resolved'; status: Question['status'] }
  | { kind: 'invalid'; reason: QuestionRejection };

/**
 * Structured questions an agent puts to the people in its window. Asking ends the agent's turn:
 * the answer, or the question's timeout, comes back as the session's next turn.
 */
export class QuestionService {
  private readonly askLimit = new SlidingWindowLimit(QUESTIONS_PER_HOUR, 60 * 60 * 1000);
  /** Questions whose card update or wake-up is being carried out right now. */
  private readonly settling = new Set<string>();

  constructor(
    private readonly questions: QuestionRepository,
    private readonly sessions: Pick<SessionService, 'getSession'>,
    private readonly dispatch: Pick<DispatchService, 'dispatchSessionTurn'>,
    private readonly cards: QuestionCards,
    private readonly onError: (err: unknown) => void = () => undefined,
    private readonly now: () => number = Date.now
  ) {}

  /** Posts the question's card and records the question; a repeated key returns the first. */
  async ask(params: QuestionAskParams): Promise<QuestionAskResult> {
    // Wire input: the worker channel does not schema-check params.
    if (!params.sessionId) throw validation('Questions can only be asked from a session');
    if (!params.idempotencyKey) throw validation('idempotencyKey is required');
    const { timeoutMinutes, ...fields } = validatedFields(params);

    const prior = await this.questions.getByIdempotencyKey(params.idempotencyKey);
    if (prior) return { questionId: prior.id, expiresAt: prior.expiresAt };

    const session = await this.sessions.getSession(params.sessionId);
    if (session.status === 'closed') throw validation('Session is closed');
    if (!session.channelId || !session.anchorMessageId)
      throw validation('Session has no chat window to ask in');
    if (!this.askLimit.tryHit(session.id))
      throw validation(`Question limit reached: at most ${QUESTIONS_PER_HOUR} questions per hour`);

    const createdAt = this.now();
    const draft: QuestionDraft = {
      id: randomUUID(),
      sessionId: session.id,
      runId: params.runId,
      idempotencyKey: params.idempotencyKey,
      ...fields,
      createdAt,
      expiresAt: createdAt + timeoutMinutes * 60_000,
    };
    // Post first and record after: a refused post leaves no question that nobody can see.
    const card = await this.cards.post(
      session.channelId,
      { anchorMessageId: session.anchorMessageId, replyInThread: session.kind === 'thread' },
      draft,
      createHash('sha256').update(params.idempotencyKey).digest('hex').slice(0, 36)
    );
    const superseded = this.questions.TxOpen({
      ...draft,
      status: 'open',
      cardId: card.cardId,
      cardMessageId: card.messageId,
    });
    for (const question of superseded) this.settleInBackground(question, { card: true });
    return { questionId: draft.id, expiresAt: draft.expiresAt };
  }

  /** Records a person's answer and hands it to the agent as the session's next turn. */
  async answer(input: QuestionAnswerInput): Promise<QuestionAnswerOutcome> {
    const question = await this.questions.getById(input.questionId);
    if (!question) return { kind: 'unknown' };
    if (question.status !== 'open') return { kind: 'resolved', status: question.status };
    const session = await this.sessions.getSession(question.sessionId);
    if (session.status === 'closed') {
      const cancelled = this.questions.TxResolve(question.id, { status: 'cancelled' }, this.now());
      if (cancelled) this.settleInBackground(cancelled, { card: true });
      return { kind: 'resolved', status: 'cancelled' };
    }

    const answered = validatedAnswer(question, input.selection);
    if (typeof answered === 'string') return { kind: 'invalid', reason: answered };
    const resolved = this.questions.TxResolve(
      question.id,
      {
        status: 'answered',
        answer: {
          ...answered,
          answeredByOpenId: input.operatorOpenId,
          answeredBy: input.operatorName,
          answeredAt: this.now(),
        },
      },
      this.now()
    );
    // Someone else's submission landed first.
    if (!resolved)
      return {
        kind: 'resolved',
        status: (await this.questions.getById(question.id))?.status ?? 'answered',
      };
    this.settleInBackground(resolved, { card: true, wake: true });
    return { kind: 'accepted' };
  }

  /** A user message in the window makes an open question moot, so its buttons must stop working. */
  supersedeOpen(sessionId: string): void {
    const question = this.questions.TxSupersedeOpen(sessionId, this.now());
    if (question) this.settleInBackground(question, { card: true });
  }

  /** Ends expired questions and questions of closed sessions, then finishes pending effects. */
  async sweep(): Promise<void> {
    const now = this.now();
    for (const question of await this.questions.listExpired(now))
      this.questions.TxResolve(question.id, { status: 'expired' }, now);
    for (const question of await this.questions.listOfClosedSessions())
      this.questions.TxResolve(question.id, { status: 'cancelled' }, now);
    for (const { question, wake, card } of await this.questions.listPendingEffects())
      this.settleInBackground(question, { wake, card });
  }

  private settleInBackground(
    question: Question,
    effects: { card?: boolean; wake?: boolean }
  ): void {
    if (this.settling.has(question.id)) return;
    this.settling.add(question.id);
    void this.settle(question, effects)
      .catch(this.onError)
      .finally(() => this.settling.delete(question.id));
  }

  private async settle(
    question: Question,
    effects: { card?: boolean; wake?: boolean }
  ): Promise<void> {
    if (effects.card) {
      try {
        const session = await this.sessions.getSession(question.sessionId);
        if (session.channelId) await this.cards.show(session.channelId, question);
        await this.questions.markEffectDone(question.id, 'card');
      } catch (err: unknown) {
        // The status in storage is the truth; the sweep retries the card.
        this.onError(err);
      }
    }
    if (effects.wake) await this.wake(question);
  }

  /** Delivers the answer, or the timeout notice, as the session's next turn. */
  private async wake(question: Question): Promise<void> {
    const session = await this.sessions.getSession(question.sessionId);
    try {
      await this.dispatch.dispatchSessionTurn(wakeTurn(question, session.channelId ?? ''));
    } catch (err: unknown) {
      // A waiting worker is retried by the next sweep; a closed or vanished session never will be.
      if (err instanceof NoOnlineWorkerError || !(err instanceof DomainError)) throw err;
    }
    await this.questions.markEffectDone(question.id, 'wake');
  }
}

/** The turn that tells the agent how its question ended; its ingress key makes a retry harmless. */
function wakeTurn(question: Question, channelId: string): DispatchSessionTurnInput {
  const { answer } = question;
  if (answer) {
    const messageId = `question:${question.id}`;
    return {
      sessionId: question.sessionId,
      ingress: { channelId, messageId },
      delivery: 'wait',
      prompt: answerText(question),
      source: { kind: 'user_message', messageId },
      author: answer.answeredBy,
      authorOpenId: answer.answeredByOpenId,
      sentAt: answer.answeredAt,
    };
  }
  const messageId = `question:${question.id}:expired`;
  return {
    sessionId: question.sessionId,
    ingress: { channelId, messageId },
    delivery: 'wait',
    prompt: `The question you asked timed out without an answer: ${question.prompt}`,
    source: { kind: 'system' },
    sourceId: messageId,
    eventType: 'system_note',
  };
}

function validatedFields(params: QuestionAskParams) {
  const prompt = typeof params.question === 'string' ? params.question.trim() : '';
  if (!prompt || prompt.length > MAX_PROMPT_CHARS)
    throw validation(`The question must have 1–${MAX_PROMPT_CHARS} characters`);
  if (
    !Array.isArray(params.options) ||
    params.options.length < MIN_OPTIONS ||
    params.options.length > MAX_OPTIONS
  )
    throw validation(`A question needs ${MIN_OPTIONS}–${MAX_OPTIONS} options`);
  const options = params.options.map((option) => ({
    label: typeof option?.label === 'string' ? option.label.trim() : '',
    description: option?.description?.trim() || undefined,
  }));
  for (const option of options) {
    if (!option.label || option.label.length > MAX_LABEL_CHARS)
      throw validation(`Option labels must have 1–${MAX_LABEL_CHARS} characters`);
    if (option.description && option.description.length > MAX_DESCRIPTION_CHARS)
      throw validation(`Option descriptions are limited to ${MAX_DESCRIPTION_CHARS} characters`);
  }
  if (new Set(options.map((option) => option.label)).size !== options.length)
    throw validation('Option labels must be distinct');
  const timeoutMinutes = params.timeoutMinutes ?? DEFAULT_TIMEOUT_MINUTES;
  if (
    !Number.isInteger(timeoutMinutes) ||
    timeoutMinutes < 1 ||
    timeoutMinutes > MAX_TIMEOUT_MINUTES
  )
    throw validation(`timeoutMinutes must be a whole number from 1 to ${MAX_TIMEOUT_MINUTES}`);
  return {
    prompt,
    options,
    multiSelect: params.multiSelect === true,
    allowOther: params.allowOther === true,
    timeoutMinutes,
  };
}

/** The answer's content, or the reason it is not acceptable. */
function validatedAnswer(
  question: Question,
  selection: QuestionSelection
): { selected: string[]; other?: string } | QuestionRejection {
  const indexes = selection.optionIndexes;
  if (
    new Set(indexes).size !== indexes.length ||
    indexes.some((i) => !Number.isInteger(i) || i < 0 || i >= question.options.length) ||
    (!question.multiSelect && indexes.length > 1)
  )
    return 'invalid_selection';
  const other = selection.other?.trim() || undefined;
  if (other && !question.allowOther) return 'text_not_allowed';
  if (other && other.length > MAX_OTHER_CHARS) return 'text_too_long';
  if (indexes.length === 0 && !other) return 'nothing_selected';
  return { selected: indexes.map((i) => question.options[i].label), other };
}

function answerText(question: Question): string {
  const { answer } = question;
  const lines = [`Answer to your question "${question.prompt}":`];
  if (answer?.selected.length) lines.push(`Selected: ${answer.selected.join(', ')}`);
  if (answer?.other) lines.push(`Other: ${answer.other}`);
  return lines.join('\n');
}
