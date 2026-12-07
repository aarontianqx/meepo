// Feishu cards for structured questions, and the adapter that posts and rewrites them.

import { createHash } from 'node:crypto';

import type { Question } from '@meepo/core';

import type {
  QuestionCardTarget,
  QuestionCards,
  QuestionDraft,
  QuestionSelection,
} from '../../domain/questions/question-service.js';
import type { ChannelRuntime } from './channel-runtime.js';

/** The `action` value of every answer callback; the card carries the question id next to it. */
export const ANSWER_QUESTION_ACTION = 'answer_question';

/** Form fields of a card that takes several options or free text. */
const OPTIONS_FIELD = 'options';
const OTHER_FIELD = 'other';

/** The only update a question card ever gets, when the question stops being open. */
const SETTLED_CARD_SEQUENCE = 1;

/** Posts question cards under the session's anchor message and rewrites them once settled. */
export class FeishuQuestionCards implements QuestionCards {
  constructor(private readonly runtime: Pick<ChannelRuntime, 'postCard' | 'updateCard'>) {}

  post(
    channelId: string,
    target: QuestionCardTarget,
    question: QuestionDraft,
    uuid: string
  ): Promise<{ cardId: string; messageId: string }> {
    return this.runtime.postCard(channelId, target, buildOpenQuestionCard(question), uuid);
  }

  show(channelId: string, question: Question): Promise<void> {
    return this.runtime.updateCard(
      channelId,
      question.cardId,
      buildSettledQuestionCard(question),
      SETTLED_CARD_SEQUENCE,
      createHash('sha256').update(`question:${question.id}`).digest('hex').slice(0, 36)
    );
  }
}

/** The card people answer on: one button per option, or a form when several or free text apply. */
export function buildOpenQuestionCard(question: QuestionDraft): string {
  const elements: Record<string, unknown>[] = [
    { tag: 'markdown', content: question.prompt },
    ...optionDescriptions(question),
    ...(question.multiSelect || question.allowOther
      ? [answerForm(question)]
      : question.options.map((option, index) => optionButton(question, option.label, index))),
    {
      tag: 'markdown',
      text_size: 'notation',
      content: `${validFor(question.expiresAt - question.createdAt)}；也可以直接回复消息作答。`,
    },
  ];
  return card('需要你的选择', 'blue', elements);
}

/** The card after the question stopped being open: what happened, and no way to answer. */
export function buildSettledQuestionCard(question: Question): string {
  const elements: Record<string, unknown>[] = [
    { tag: 'markdown', content: question.prompt },
    { tag: 'markdown', content: settledLine(question) },
  ];
  return card('提问', question.status === 'answered' ? 'green' : 'grey', elements);
}

/** The option positions and free text in the form value or button value of an answer callback. */
export function selectionOfCallback(
  value: Record<string, string> | undefined,
  formValue: Record<string, string | string[]> | undefined
): QuestionSelection {
  const picked = formValue?.[OPTIONS_FIELD] ?? value?.[OPTIONS_FIELD];
  const optionIndexes = (picked === undefined ? [] : [picked].flat()).map(Number);
  const other = formValue?.[OTHER_FIELD];
  return { optionIndexes, other: typeof other === 'string' ? other : undefined };
}

function card(title: string, template: string, elements: Record<string, unknown>[]): string {
  return JSON.stringify({
    schema: '2.0',
    config: { update_multi: true },
    header: { title: { tag: 'plain_text', content: title }, template },
    body: { elements },
  });
}

function optionDescriptions(question: QuestionDraft): Record<string, unknown>[] {
  const described = question.options.filter((o) => o.description);
  if (!described.length) return [];
  return [
    {
      tag: 'markdown',
      content: described.map((o) => `**${o.label}**：${o.description}`).join('\n'),
    },
  ];
}

function optionButton(question: QuestionDraft, label: string, index: number) {
  return {
    tag: 'button',
    name: `option_${index}`,
    width: 'fill',
    text: { tag: 'plain_text', content: label },
    type: 'default',
    behaviors: [
      {
        type: 'callback',
        value: {
          action: ANSWER_QUESTION_ACTION,
          questionId: question.id,
          [OPTIONS_FIELD]: String(index),
        },
      },
    ],
  };
}

function answerForm(question: QuestionDraft): Record<string, unknown> {
  const choices = {
    name: OPTIONS_FIELD,
    placeholder: {
      tag: 'plain_text',
      content: question.multiSelect ? '选择一项或多项' : '选择一项',
    },
    options: question.options.map((option, index) => ({
      text: { tag: 'plain_text', content: option.label },
      value: String(index),
    })),
  };
  return {
    tag: 'form',
    name: 'answer_form',
    elements: [
      question.multiSelect
        ? { tag: 'multi_select_static', ...choices }
        : { tag: 'select_static', ...choices },
      ...(question.allowOther
        ? [
            {
              tag: 'input',
              name: OTHER_FIELD,
              max_length: 500,
              placeholder: { tag: 'plain_text', content: '其他（自由输入）' },
            },
          ]
        : []),
      {
        tag: 'button',
        name: 'submit',
        text: { tag: 'plain_text', content: '提交' },
        type: 'primary',
        form_action_type: 'submit',
        behaviors: [
          { type: 'callback', value: { action: ANSWER_QUESTION_ACTION, questionId: question.id } },
        ],
      },
    ],
  };
}

function settledLine(question: Question): string {
  switch (question.status) {
    case 'answered': {
      const answer = question.answer;
      const parts = [...(answer?.selected ?? []), ...(answer?.other ? [answer.other] : [])];
      return `✅ ${answer?.answeredBy ?? ''} 已回答：${parts.join('、')}`;
    }
    case 'expired':
      return '⌛ 已超时，没有收到回答。';
    case 'superseded':
      return '该提问已失效：已有新的消息或提问。';
    case 'cancelled':
      return '该提问已失效：会话已结束。';
    case 'open':
      return '';
  }
}

function validFor(durationMs: number): string {
  const minutes = Math.round(durationMs / 60_000);
  if (minutes % (24 * 60) === 0) return `${minutes / (24 * 60)} 天内有效`;
  if (minutes % 60 === 0) return `${minutes / 60} 小时内有效`;
  return `${minutes} 分钟内有效`;
}
