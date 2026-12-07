import type { Question } from '@meepo/core';
import { describe, expect, it } from 'vitest';

import {
  buildOpenQuestionCard,
  buildSettledQuestionCard,
  selectionOfCallback,
} from '../question-card.js';

const base: Question = {
  id: 'q_1',
  sessionId: 's_1',
  runId: 'run_1',
  idempotencyKey: 'k',
  prompt: 'Which environment?',
  options: [{ label: 'staging' }, { label: 'prod', description: 'live traffic' }],
  multiSelect: false,
  allowOther: false,
  status: 'open',
  createdAt: 0,
  expiresAt: 24 * 60 * 60_000,
  cardId: 'card_1',
  cardMessageId: 'om_1',
};

function elementsOf(json: string): Record<string, unknown>[] {
  return (JSON.parse(json) as { body: { elements: Record<string, unknown>[] } }).body.elements;
}

describe('question cards', () => {
  it('offers one button per option for a plain single choice', () => {
    const buttons = elementsOf(buildOpenQuestionCard(base)).filter((e) => e.tag === 'button');

    expect(buttons).toHaveLength(2);
    expect(buttons[1]).toMatchObject({
      text: { content: 'prod' },
      behaviors: [
        { type: 'callback', value: { action: 'answer_question', questionId: 'q_1', options: '1' } },
      ],
    });
  });

  it('describes options that have a description and states how long the question is valid', () => {
    const text = JSON.stringify(elementsOf(buildOpenQuestionCard(base)));

    expect(text).toContain('**prod**：live traffic');
    expect(text).toContain('1 天内有效');
  });

  it('uses a form with a multi-select and an input for several options and free text', () => {
    const form = elementsOf(
      buildOpenQuestionCard({ ...base, multiSelect: true, allowOther: true })
    ).find((e) => e.tag === 'form') as { elements: { tag: string }[] };

    expect(form.elements.map((e) => e.tag)).toEqual(['multi_select_static', 'input', 'button']);
  });

  it('uses a single select in the form when only free text is added', () => {
    const form = elementsOf(buildOpenQuestionCard({ ...base, allowOther: true })).find(
      (e) => e.tag === 'form'
    ) as { elements: { tag: string }[] };

    expect(form.elements.map((e) => e.tag)).toEqual(['select_static', 'input', 'button']);
  });

  it('shows the outcome and no way to answer once settled', () => {
    const answered = buildSettledQuestionCard({
      ...base,
      status: 'answered',
      answer: {
        selected: ['prod'],
        other: 'asap',
        answeredByOpenId: 'ou_a',
        answeredBy: 'Alice',
        answeredAt: 1,
      },
    });
    const expired = buildSettledQuestionCard({ ...base, status: 'expired' });

    expect(answered).toContain('Alice 已回答：prod、asap');
    expect(expired).toContain('已超时');
    for (const json of [answered, expired])
      expect(elementsOf(json).some((e) => e.tag === 'button' || e.tag === 'form')).toBe(false);
  });

  describe('selectionOfCallback', () => {
    it('reads a button click', () => {
      expect(selectionOfCallback({ action: 'answer_question', options: '1' }, undefined)).toEqual({
        optionIndexes: [1],
        other: undefined,
      });
    });

    it('reads a form submission with several options and text', () => {
      expect(
        selectionOfCallback({ action: 'answer_question' }, { options: ['0', '2'], other: 'x' })
      ).toEqual({ optionIndexes: [0, 2], other: 'x' });
    });

    it('reads a submission with nothing selected', () => {
      expect(selectionOfCallback({ action: 'answer_question' }, { other: '' })).toEqual({
        optionIndexes: [],
        other: '',
      });
    });
  });
});
