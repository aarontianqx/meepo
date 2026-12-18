import type { SessionEvent } from '../../api/contract.generated';
import { describe, expect, it } from 'vitest';

import { argsSummary, buildTimeline } from './model';

const event = (
  seq: number,
  type: string,
  payload: unknown,
  timestamp = seq * 1000
): SessionEvent => ({
  seq,
  type,
  payload,
  timestamp,
});

describe('buildTimeline', () => {
  it('maps user and assistant messages in event order', () => {
    const items = buildTimeline([
      event(1, 'user_message', {
        role: 'user',
        content: 'hi',
        author: 'Mia',
        attachments: [{}, {}],
      }),
      event(2, 'assistant_text', { content: 'hello' }),
    ]);
    expect(items).toMatchObject([
      { kind: 'user', author: 'Mia', content: 'hi', attachmentCount: 2 },
      { kind: 'assistant', content: 'hello' },
    ]);
  });

  it('shows imported chat history with the original speaker roles', () => {
    expect(
      buildTimeline([
        event(1, 'message', { role: 'user', author: 'Mia', content: 'earlier' }),
        event(2, 'message', { role: 'assistant', content: 'noted' }),
      ])
    ).toMatchObject([
      { kind: 'user', author: 'Mia', content: 'earlier' },
      { kind: 'assistant', content: 'noted' },
    ]);
  });

  it('pairs a tool result with its call and measures duration', () => {
    const items = buildTimeline([
      event(1, 'tool_call', { toolCallId: 'c1', toolName: 'bash', args: { command: 'ls' } }, 1000),
      event(2, 'tool_result', { toolCallId: 'c1', result: 'ok', isError: false }, 3500),
      event(3, 'tool_call', { toolCallId: 'c2', toolName: 'bash', args: {} }, 4000),
    ]);
    expect(items).toHaveLength(2);
    expect(items[0]).toMatchObject({
      kind: 'tool',
      tool: { name: 'bash', result: { text: 'ok', isError: false }, durationMs: 2500 },
    });
    expect(items[1]).toMatchObject({ kind: 'tool', tool: { callId: 'c2' } });
    expect(items[1].kind === 'tool' && items[1].tool.result).toBeUndefined();
  });

  it('ignores a tool result without a matching call', () => {
    expect(buildTimeline([event(1, 'tool_result', { toolCallId: 'ghost', result: 'x' })])).toEqual(
      []
    );
  });

  it('splits console notes into sender and content', () => {
    const items = buildTimeline([
      event(1, 'system_note', { content: '[Console message from Alice]\nplease retry' }),
      event(2, 'system_note', { content: 'plain note' }),
    ]);
    expect(items).toMatchObject([
      { kind: 'note', from: 'Alice', content: 'please retry' },
      { kind: 'note', content: 'plain note' },
    ]);
  });

  it('shows a question and how it ended as notes', () => {
    const items = buildTimeline([
      event(1, 'question', {
        prompt: 'Which environment?',
        options: [{ label: 'staging' }, { label: 'prod' }],
      }),
      event(2, 'question_resolved', {
        status: 'answered',
        answer: { selected: ['staging'], answeredBy: 'Alice' },
      }),
      event(3, 'question_resolved', { status: 'expired' }),
    ]);
    expect(items.map((i) => (i.kind === 'note' ? i.content : ''))).toEqual([
      'Question: Which environment? [staging / prod]',
      'Question answered by Alice: staging',
      'Question expired',
    ]);
  });

  it('reports run outcomes', () => {
    const items = buildTimeline([
      event(1, 'run_started', {}),
      event(2, 'run_failed', { error: 'boom' }),
    ]);
    expect(items).toMatchObject([
      { kind: 'run', outcome: 'started' },
      { kind: 'run', outcome: 'failed', text: 'boom' },
    ]);
  });
});

describe('buildTimeline quotes and call ids', () => {
  it('lifts a quoted parent out of the user text', () => {
    const content = `<quoted_message>\n${JSON.stringify({ sender: 'ou_1', body: 'earlier' })}\n</quoted_message>\nwhat about now?`;
    const [item] = buildTimeline([event(1, 'user_message', { role: 'user', content })]);
    expect(item).toMatchObject({
      kind: 'user',
      content: 'what about now?',
      quote: { sender: 'ou_1', body: 'earlier' },
    });
  });

  it('leaves malformed quote markup as plain text', () => {
    const content = '<quoted_message>\nnot json\n</quoted_message>\nhi';
    const [item] = buildTimeline([event(1, 'user_message', { role: 'user', content })]);
    expect(item).toMatchObject({ content, quote: undefined });
  });

  it('pairs results within their own run when call ids repeat across runs', () => {
    const withRun = (e: SessionEvent, runId: string): SessionEvent => ({ ...e, runId });
    const items = buildTimeline([
      withRun(event(1, 'tool_call', { toolCallId: 'call_0', toolName: 'a', args: {} }), 'r1'),
      withRun(event(2, 'tool_result', { toolCallId: 'call_0', result: 'one' }), 'r1'),
      withRun(event(3, 'tool_call', { toolCallId: 'call_0', toolName: 'b', args: {} }), 'r2'),
      withRun(event(4, 'tool_result', { toolCallId: 'call_0', result: 'two' }), 'r2'),
    ]);
    expect(items.map((i) => (i.kind === 'tool' ? i.tool.result?.text : undefined))).toEqual([
      'one',
      'two',
    ]);
  });
});

describe('argsSummary', () => {
  it('prefers well-known keys, then any string, then compact JSON', () => {
    expect(argsSummary({ other: 'x', command: 'git   status\n' })).toBe('git status');
    expect(argsSummary({ foo: 'bar' })).toBe('bar');
    expect(argsSummary({ n: 1 })).toBe('{"n":1}');
    expect(argsSummary({})).toBe('');
    expect(argsSummary(undefined)).toBe('');
  });
});
