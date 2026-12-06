import { describe, expect, it, vi } from 'vitest';
import type { AgentMessage } from '@earendil-works/pi-agent-core';
import { generateSummary } from '@earendil-works/pi-coding-agent';
import type { ModelConfig } from '@meepo/protocol';

import { createCompactor } from '../compaction.js';

vi.mock('@earendil-works/pi-coding-agent', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@earendil-works/pi-coding-agent')>()),
  generateSummary: vi.fn(),
}));

const config: ModelConfig = {
  provider: 'p',
  model: 'm',
  baseUrl: 'http://127.0.0.1:1/v1',
  apiKey: 'secret-key',
  contextWindow: 10000,
  maxTokens: 4000,
  reasoningEfforts: ['low'],
  defaultEffort: 'low',
  imageInput: false,
};

function user(text: string): AgentMessage {
  return { role: 'user', content: text, timestamp: 1 };
}

describe('pre-turn compaction', () => {
  it('summarizes the whole older prefix in one request over the real messages', async () => {
    vi.mocked(generateSummary).mockResolvedValue('the summary');
    const compactor = createCompactor(config);
    const messages = Array.from({ length: 6 }, (_, i) => user('x'.repeat(3000) + i));

    const compacted = await compactor.compact(messages);

    expect(generateSummary).toHaveBeenCalledTimes(1);
    const [sent, model, , apiKey] = vi.mocked(generateSummary).mock.calls[0];
    // Messages, not a JSON dump: pi serializes them compactly and cuts tool results itself.
    expect(sent.length).toBeGreaterThan(0);
    expect(sent.length).toBeLessThan(messages.length);
    expect(sent[0]).toBe(messages[0]);
    expect(model.id).toBe('m');
    expect(apiKey).toBe('secret-key');
    expect(compacted?.[0]).toMatchObject({
      role: 'user',
      content: '[Summary of the earlier conversation]\nthe summary',
    });
    expect(compacted?.slice(1)).toEqual(messages.slice(sent.length));
  });

  it('fails instead of keeping an empty summary', async () => {
    vi.mocked(generateSummary).mockResolvedValue('  ');
    await expect(
      createCompactor(config).compact([user('a'.repeat(9000)), user('b')])
    ).rejects.toThrow('Empty summary');
  });

  it('lets a failed summary reach the caller with its cause', async () => {
    vi.mocked(generateSummary).mockRejectedValue(
      new Error('Summarization failed: generation hit the token cap and the summary is incomplete')
    );
    await expect(
      createCompactor(config).compact([user('a'.repeat(9000)), user('b')])
    ).rejects.toThrow('token cap');
  });

  it('compacts above 80% of the window, counting the last reported usage', () => {
    const compactor = createCompactor(config);
    const assistant = {
      role: 'assistant',
      content: [{ type: 'text', text: 'hi' }],
      stopReason: 'stop',
      usage: { input: 8200, output: 10, cacheRead: 0, cacheWrite: 0, totalTokens: 8210, cost: {} },
      timestamp: 2,
    } as unknown as AgentMessage;
    expect(compactor.estimate([user('hello'), assistant])).toBeGreaterThanOrEqual(8210);
    expect(compactor.shouldCompact(compactor.estimate([user('hello'), assistant]))).toBe(true);
    expect(compactor.shouldCompact(compactor.estimate([user('hello')]))).toBe(false);
  });
});
