import type { AgentMessage } from '@earendil-works/pi-agent-core';
import { describe, expect, it } from 'vitest';
import type { CanonicalEvent, ModelConfig } from '@meepo/protocol';
import { missingToolResults, restoreEvents } from '../history.js';
import { keepRecentMessages } from '../session-runner.js';
import { SlotSemaphore } from '../slot-semaphore.js';
const model: ModelConfig = {
  provider: 'test',
  model: 'test',
  apiKey: 'unused',
  baseUrl: 'http://localhost',
  contextWindow: 1_048_576,
  maxTokens: 128_000,
  reasoningEfforts: ['low', 'high', 'max'],
  defaultEffort: 'max',
  imageInput: false,
};
const event = (seq: number, type: string, payload: unknown): CanonicalEvent => ({
  seq,
  type,
  payload,
  timestamp: seq,
});
describe('user messages in history', () => {
  it('tells speakers apart by name, open_id and time, and leaves anonymous text alone', () => {
    const at = Date.UTC(2026, 10, 15, 2, 1, 5);
    const messages = restoreEvents(
      [
        {
          ...event(1, 'message', {
            role: 'user',
            author: 'Alice',
            authorOpenId: 'ou_a',
            content: 'ship it?',
            timestamp: at,
          }),
          timestamp: at,
        },
        {
          ...event(2, 'message', {
            role: 'user',
            author: 'Bob',
            content: 'not yet',
            timestamp: at + 60_000,
          }),
          timestamp: at + 60_000,
        },
        {
          ...event(3, 'message', { role: 'user', content: 'plain', timestamp: at }),
          timestamp: at,
        },
      ],
      model
    );
    expect(messages.map((m) => ('content' in m ? m.content : undefined))).toEqual([
      '<message sender="Alice" open_id="ou_a" time="2026-11-15T02:01:05Z">\nship it?\n</message>',
      '<message sender="Bob" time="2026-11-15T02:02:05Z">\nnot yet\n</message>',
      'plain',
    ]);
  });

  it('renders message times in the session timezone, and in UTC when none was frozen', () => {
    const at = Date.UTC(2026, 10, 15, 2, 1, 5);
    const events = [
      {
        ...event(1, 'message', { role: 'user', author: 'Alice', content: 'hi', timestamp: at }),
        timestamp: at,
      },
    ];
    const timeOf = (timezone?: string) =>
      String(
        restoreEvents(events, model, timezone).map((m) => ('content' in m ? m.content : ''))[0]
      );
    expect(timeOf('Asia/Shanghai')).toContain('time="2026-11-15T10:01:05+08:00"');
    expect(timeOf()).toContain('time="2026-11-15T02:01:05Z"');
  });
});
describe('cold recovery and scheduling contracts', () => {
  it('preserves tool IDs, pairs parallel calls, and marks unconfirmed outcomes unknown', () => {
    const messages = restoreEvents(
      [
        event(1, 'tool_call', { toolCallId: 'a', toolName: 'write', args: {} }),
        event(2, 'tool_call', { toolCallId: 'b', toolName: 'read', args: {} }),
        event(3, 'tool_result', { toolCallId: 'b', result: 'ok', isError: false }),
      ],
      model
    );
    expect(messages.map((m) => m.role)).toEqual([
      'assistant',
      'toolResult',
      'assistant',
      'toolResult',
    ]);
    expect(messages[1]).toMatchObject({
      toolCallId: 'a',
      isError: true,
      content: [{ text: expect.stringContaining('Do not blindly repeat') }],
    });
    expect(messages[3]).toMatchObject({ toolCallId: 'b', isError: false });
    expect(keepRecentMessages(messages, 1)).toHaveLength(2);
  });
  it('does not join tool results from separate runs that reuse a provider toolCallId', () => {
    const messages = restoreEvents(
      [
        {
          ...event(1, 'tool_call', { toolCallId: 'same', toolName: 'write', args: {} }),
          runId: 'r1',
        },
        {
          ...event(2, 'tool_call', { toolCallId: 'same', toolName: 'read', args: {} }),
          runId: 'r2',
        },
        {
          ...event(3, 'tool_result', {
            toolCallId: 'same',
            result: 'second result',
            isError: false,
          }),
          runId: 'r2',
        },
      ],
      model
    );
    expect(messages).toHaveLength(4);
    expect(messages[1]).toMatchObject({
      toolCallId: 'same',
      isError: true,
      content: [{ text: expect.stringContaining('Outcome unknown') }],
    });
    expect(messages[3]).toMatchObject({
      toolCallId: 'same_2',
      isError: false,
      content: [{ text: 'second result' }],
    });
    expect(messages[2]).toMatchObject({ content: [{ id: 'same_2' }] });
  });

  it('restores a tool result as the text the model saw live, not as wrapped JSON', () => {
    const messages = restoreEvents(
      [
        event(1, 'tool_call', { toolCallId: 'a', toolName: 'CronList', args: {} }),
        event(2, 'tool_result', {
          toolCallId: 'a',
          result: {
            content: [{ type: 'text', text: '[\n  { "id": "s1" }\n]' }],
            details: undefined,
          },
          isError: false,
        }),
      ],
      model
    );
    expect(messages[1]).toMatchObject({
      content: [{ type: 'text', text: '[\n  { "id": "s1" }\n]' }],
    });
  });

  it('gives queued interactive sessions priority over tickets without exceeding slots', async () => {
    const slots = new SlotSemaphore(1),
      order: string[] = [];
    await slots.acquire();
    const ticket = slots.acquire('ticket').then(() => order.push('ticket'));
    const session = slots.acquire('session').then(() => order.push('session'));
    slots.release();
    await session;
    expect(order).toEqual(['session']);
    expect(slots.activeCount).toBe(1);
    slots.release();
    await ticket;
    expect(order).toEqual(['session', 'ticket']);
    slots.release();
    expect(slots.activeCount).toBe(0);
  });
});

describe('missingToolResults', () => {
  const call = (id: string) => ({ type: 'toolCall' as const, id, name: 'bash', arguments: {} });
  const assistant = (...ids: string[]): AgentMessage => ({
    role: 'assistant',
    content: ids.map(call),
    api: 'openai-completions',
    provider: 'test',
    model: 'test',
    usage: {
      input: 0,
      output: 0,
      cacheRead: 0,
      cacheWrite: 0,
      totalTokens: 0,
      cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 },
    },
    stopReason: 'toolUse',
    timestamp: 5,
  });
  const answered = (id: string): AgentMessage => ({
    role: 'toolResult',
    toolCallId: id,
    toolName: 'bash',
    content: [{ type: 'text', text: 'done' }],
    isError: false,
    timestamp: 6,
  });

  it('pairs only the tool calls of the last assistant message that have no result', () => {
    const results = missingToolResults(
      [assistant('old'), assistant('a', 'b'), answered('a')],
      [event(9, 'tool_result', { toolCallId: 'b', result: 'from server' })]
    );
    expect(results).toHaveLength(1);
    expect(results[0]).toMatchObject({
      toolCallId: 'b',
      isError: false,
      content: [{ type: 'text', text: expect.stringContaining('from server') }],
    });
  });

  it('marks the outcome unknown when the server never got the result', () => {
    const results = missingToolResults([assistant('a')], []);
    expect(results[0]).toMatchObject({
      toolCallId: 'a',
      isError: true,
      content: [{ type: 'text', text: expect.stringContaining('Outcome unknown') }],
    });
  });

  it('adds nothing when every call is answered or there is no assistant message', () => {
    expect(missingToolResults([assistant('a'), answered('a')], [])).toEqual([]);
    expect(missingToolResults([], [])).toEqual([]);
  });
});
