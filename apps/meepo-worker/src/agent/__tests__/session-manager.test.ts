import { existsSync } from 'node:fs';
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

import type { AgentEvent, AgentMessage, AgentOptions } from '@earendil-works/pi-agent-core';
import {
  WORKER_CHANNEL_METHODS,
  type CanonicalEvent,
  type ModelConfig,
  type TurnDispatchEnvelope,
  type TranscriptMessage,
} from '@meepo/protocol';
import { afterAll, beforeAll, describe, expect, it, vi } from 'vitest';

import {
  SessionManager,
  buildSessionSystemPrompt,
  transcriptToAgentMessage,
  type SessionManagerDeps,
} from '../session-manager.js';
import type { RunnerAgent } from '../session-runner.js';

const model: ModelConfig = {
  provider: 'internal-gw',
  baseUrl: 'https://gateway.example.org/v1',
  apiKey: 'sk-test',
  model: 'qwen3-coder',
  contextWindow: 1_048_576,
  maxTokens: 128_000,
  reasoningEfforts: ['low', 'high', 'max'],
  defaultEffort: 'max',
  imageInput: false,
};

function entry(
  partial: Partial<TranscriptMessage> & Pick<TranscriptMessage, 'role'>
): TranscriptMessage {
  return { content: 'content', timestamp: 0, ...partial };
}

describe('transcriptToAgentMessage', () => {
  it('prefixes user messages with the author when present', () => {
    const message = transcriptToAgentMessage(
      entry({ role: 'user', content: 'hello', author: 'Alice' }),
      0,
      model
    );
    expect(message.role).toBe('user');
    if (message.role !== 'user') throw new Error('expected user message');
    const content = message.content as string;
    expect(content).toContain('sender="Alice"');
    expect(content).toContain('hello');
    expect(content).toContain('<message');
    expect(content).toContain('</message>');
  });

  it('leaves user messages without an author untouched', () => {
    const message = transcriptToAgentMessage(entry({ role: 'user', content: 'hello' }), 0, model);
    expect(message).toEqual({ role: 'user', content: 'hello', timestamp: 0 });
  });

  it('does not prefix assistant messages even when an author is present', () => {
    const message = transcriptToAgentMessage(
      entry({ role: 'assistant', content: 'reply', author: 'meepo-bot' }),
      1,
      model
    );
    expect(message.role).toBe('assistant');
    expect(message).toMatchObject({
      content: [{ type: 'text', text: 'reply' }],
      api: 'openai-completions',
      provider: model.provider,
      model: model.model,
      stopReason: 'stop',
    });
  });

  it('maps tool entries to toolResult messages without an author prefix', () => {
    const message = transcriptToAgentMessage(
      entry({ role: 'tool', content: 'ls output' }),
      2,
      model
    );
    expect(message).toMatchObject({
      role: 'toolResult',
      toolCallId: 'restored-2',
      content: [{ type: 'text', text: 'ls output' }],
      isError: false,
    });
  });
});

class StubAgent implements RunnerAgent {
  readonly state: { messages: AgentMessage[] } = { messages: [] };
  subscribe(_listener: (event: AgentEvent) => void): () => void {
    return () => undefined;
  }
  prompt(_input: string): Promise<void> {
    return new Promise(() => undefined);
  }
  steer(_message: AgentMessage): void {}
  abort(): void {}
}

function envelope(partial: Partial<TurnDispatchEnvelope> = {}): TurnDispatchEnvelope {
  return {
    runId: 'run-1',
    sessionId: 'sess-1',
    spaceId: 'space-1',
    sessionKind: 'main',
    prompt: 'hi',
    source: { kind: 'system' },
    delivery: 'wait',
    model,
    ...partial,
  };
}

describe('buildSessionSystemPrompt', () => {
  it('contains the working directory without mandatory worktree rules, contribution, and cron note', () => {
    const prompt = buildSessionSystemPrompt('/tmp/sess-1', 'Space memory: prefers pnpm.');
    expect(prompt).toContain('/tmp/sess-1');
    expect(prompt).not.toContain('git worktree');
    expect(prompt).toContain('Space memory: prefers pnpm.');
    expect(prompt).toContain('CronCreate');
  });

  it('omits the contribution when absent', () => {
    const prompt = buildSessionSystemPrompt('/tmp/sess-1');
    expect(prompt).not.toContain('git worktree');
    expect(prompt).not.toContain('Space memory');
  });
});

describe('SessionManager runner creation', () => {
  let sessionsDir: string;

  beforeAll(async () => {
    sessionsDir = await mkdtemp(join(tmpdir(), 'meepo-sessions-test-'));
  });

  afterAll(async () => {
    await rm(sessionsDir, { recursive: true, force: true });
  });

  function setup(deps: Partial<SessionManagerDeps> = {}) {
    const captured: AgentOptions[] = [];
    const manager = new SessionManager({
      workerId: 'w1',
      rpc: (method) => {
        if (method === WORKER_CHANNEL_METHODS.sessionSnapshot) {
          return Promise.resolve({ sessionId: 'sess-1', version: 1, messages: [] });
        }
        return Promise.resolve({});
      },
      emit: () => undefined,
      sessionsDir,
      sessionTtlMs: 60_000,
      createAgent: (options) => {
        captured.push(options);
        return new StubAgent();
      },
      ...deps,
    });
    return { manager, captured };
  }

  it('cancels a dispatch while the cold-start snapshot is still loading', async () => {
    let release!: (value: unknown) => void;
    const snapshot = new Promise((resolve) => {
      release = resolve;
    });
    const prompt = vi.fn(async () => {});
    const { manager } = setup({
      rpc: () => snapshot,
      createAgent: () => ({
        subscribe: () => () => {},
        prompt,
        steer: () => {},
        abort: () => {},
        state: { messages: [] },
      }),
    });
    const pending = manager.handleDispatch(envelope({ sessionId: 'cancel-start' }));
    await new Promise((resolve) => setImmediate(resolve));
    manager.handleAbort({ runId: 'run-1' });
    release({ messages: [] });
    await expect(pending).rejects.toThrow('cancelled during startup');
    expect(prompt).not.toHaveBeenCalled();
    await manager.shutdown();
  });

  it('does not replace a closing runner until its actual prompt settles', async () => {
    vi.useFakeTimers();
    try {
      let finish!: () => void;
      const release = vi.fn();
      const { manager, captured } = setup({
        ensureSessionDir: async () => '/tmp/close-test',
        acquireTools: () => ({ tools: [], release }),
        createAgent: (options) => {
          captured.push(options);
          return {
            subscribe: () => () => {},
            prompt: () =>
              new Promise<void>((resolve) => {
                finish = resolve;
              }),
            steer: () => {},
            abort: () => {},
            state: { messages: [] },
          };
        },
      });
      await manager.handleDispatch(envelope({ sessionId: 'close-test' }));
      const closing = manager.closeSession('close-test');
      await vi.advanceTimersByTimeAsync(6000);
      expect(release).not.toHaveBeenCalled();
      expect(manager.runnerForSession('close-test')).toBeDefined();
      finish();
      await vi.advanceTimersByTimeAsync(25);
      await closing;
      expect(release).toHaveBeenCalledOnce();
      expect(manager.runnerForSession('close-test')).toBeUndefined();
    } finally {
      vi.useRealTimers();
    }
  });

  it('creates a neutral per-session directory and equips coding + cron + ticket tools', async () => {
    const { manager, captured } = setup();

    await manager.handleDispatch(envelope());

    const workDir = join(sessionsDir, 'sess-1');
    expect(existsSync(workDir)).toBe(true);
    expect(captured).toHaveLength(1);
    const initial = captured[0].initialState;
    expect(initial?.systemPrompt).toContain(workDir);
    expect(initial?.systemPrompt).not.toContain('git worktree');
    const toolNames = (initial?.tools ?? []).map((tool) => tool.name);
    expect(toolNames).toEqual(expect.arrayContaining(['read', 'bash', 'edit', 'write']));
    expect(toolNames).toEqual(expect.arrayContaining(['CronCreate', 'CronList', 'CronDelete']));
    expect(toolNames).toContain('TicketCreate');
  });

  it('appends the server systemPromptContribution verbatim', async () => {
    const { manager, captured } = setup();

    await manager.handleDispatch(
      envelope({ systemPromptContribution: 'Space memory: prefers pnpm.' })
    );

    expect(captured[0].initialState?.systemPrompt).toContain('Space memory: prefers pnpm.');
  });

  it('treats thread sessions the same: neutral directory with coding tools', async () => {
    const { manager, captured } = setup();

    await manager.handleDispatch(envelope({ sessionId: 'sess-thread', sessionKind: 'thread' }));

    const workDir = join(sessionsDir, 'sess-thread');
    expect(existsSync(workDir)).toBe(true);
    const toolNames = (captured[0].initialState?.tools ?? []).map((tool) => tool.name);
    expect(toolNames).toEqual(expect.arrayContaining(['read', 'bash', 'edit', 'write']));
  });

  it('handles images by the model the warm runner started with, not the latest envelope', async () => {
    const prompts: string[] = [];
    const { manager } = setup({
      createAgent: () => ({
        subscribe: () => () => {},
        prompt: (input: string) => {
          prompts.push(input);
          return Promise.resolve();
        },
        steer: () => {},
        abort: () => {},
        state: { messages: [] },
      }),
    });
    await manager.handleDispatch(envelope());
    await manager.handleDispatch(
      envelope({
        runId: 'run-2',
        images: [{ messageId: 'm', fileKey: 'img' }],
        model: { ...model, imageInput: true },
      })
    );
    // The runner was built for a text-only model: the image is replaced by a note, never downloaded.
    expect(prompts.at(-1)).toContain('当前模型不支持图像输入');
  });

  it('stamps the turn with the current time in UTC when the session has no frozen timezone', async () => {
    const prompts: string[] = [];
    const { manager } = setup({
      createAgent: () => ({
        subscribe: () => () => {},
        prompt: (input: string) => {
          prompts.push(input);
          return Promise.resolve();
        },
        steer: () => {},
        abort: () => {},
        state: { messages: [] },
      }),
    });
    await manager.handleDispatch(envelope({ currentTime: Date.UTC(2026, 10, 15, 2, 18, 0, 573) }));
    expect(prompts[0]).toMatch(/^<current-time>2026-11-15T02:18:00Z<\/current-time>\nhi/);
  });

  it('merges project instructions into the cached summary on cold start and announces the project once', async () => {
    const repo = join(sessionsDir, 'carry-repo');
    await mkdir(join(repo, '.git'), { recursive: true });
    await writeFile(join(repo, 'AGENTS.md'), 'RULES v2');
    const stale = `[Project instructions: ${join(repo, 'AGENTS.md')} (project ${repo}, sha256:000000000000) — applies to files under ${repo}]\nRULES v1`;
    const events: CanonicalEvent[] = [
      {
        seq: 1,
        type: 'system_note',
        payload: { content: '[Summary of earlier events]\nS' },
        timestamp: 1,
      },
      {
        seq: 2,
        type: 'tool_call',
        runId: 'r0',
        payload: { toolCallId: 'c1', toolName: 'read', args: { path: join(repo, 'x') } },
        timestamp: 2,
      },
      {
        seq: 3,
        type: 'tool_result',
        runId: 'r0',
        payload: { toolCallId: 'c1', result: { content: [{ type: 'text', text: stale }] } },
        timestamp: 3,
      },
    ];
    const prompts: string[] = [];
    const state = { messages: [] as AgentMessage[] };
    const { manager, captured } = setup({
      rpc: (method) =>
        Promise.resolve(
          method === WORKER_CHANNEL_METHODS.sessionSnapshot
            ? { sessionId: 'carry', version: 3, messages: [], events }
            : {}
        ),
      createAgent: (options) => {
        captured.push(options);
        state.messages = [...(options.initialState?.messages ?? [])];
        return {
          subscribe: () => () => {},
          prompt: (input: string) => {
            prompts.push(input);
            return Promise.resolve();
          },
          steer: () => {},
          abort: () => {},
          state,
        };
      },
    });
    await manager.handleDispatch(envelope({ sessionId: 'carry' }));
    await manager.handleDispatch(envelope({ sessionId: 'carry', runId: 'run-2' }));

    const head = state.messages[0];
    expect(head.role === 'user' && head.content).toMatch(
      /^<system_note>\[Summary of earlier events\]\nS\n\n\[Project instructions carried over\][\s\S]*RULES v2[\s\S]*<\/system_note>$/
    );
    expect(prompts[0]).toContain(`<active-project root=${JSON.stringify(repo)}/>`);
    expect(prompts[1]).not.toContain('<active-project');
  });

  it('appends context events to a warm runner as speaker-attributed history, and ignores cold ones', async () => {
    const state = { messages: [] as AgentMessage[] };
    const { manager } = setup({
      createAgent: () => ({
        subscribe: () => () => {},
        prompt: () => Promise.resolve(),
        steer: () => {},
        abort: () => {},
        state,
      }),
    });
    const events = [
      {
        seq: 2,
        type: 'system_note',
        payload: { content: 'recent messages follow' },
        timestamp: 10,
      },
      {
        seq: 3,
        type: 'message',
        payload: {
          role: 'user',
          author: 'Alice',
          authorOpenId: 'ou_a',
          content: 'ship it?',
          timestamp: 0,
        },
        timestamp: Date.UTC(2026, 10, 15, 2, 1, 5),
      },
    ];
    // No runner yet: the events reach the worker through the transcript snapshot instead.
    manager.handleContextAppend({ sessionId: 'session-1', events });
    expect(state.messages).toHaveLength(0);

    await manager.handleDispatch(envelope({ sessionId: 'session-1' }));
    state.messages = [];
    manager.handleContextAppend({ sessionId: 'session-1', events });
    expect(state.messages.map((m) => ('content' in m ? m.content : undefined))).toEqual([
      '<system_note>recent messages follow</system_note>',
      '<message sender="Alice" open_id="ou_a" time="2026-11-15T02:01:05Z">\nship it?\n</message>',
    ]);
  });

  it('does not evict an idle runner while a dispatch for it is still preparing', async () => {
    let clock = 0;
    let releaseDir!: () => void;
    let holdDir = false;
    const { manager } = setup({
      now: () => clock,
      ensureSessionDir: async () => {
        if (holdDir) await new Promise<void>((resolve) => (releaseDir = resolve));
        return '/tmp/sweep-race';
      },
      createAgent: () => ({
        subscribe: () => () => {},
        prompt: () => Promise.resolve(),
        steer: () => {},
        abort: () => {},
        state: { messages: [] },
      }),
    });
    await manager.handleDispatch(envelope({ sessionId: 'sweep-race' }));
    clock = 120_000; // past sessionTtlMs, so the runner is idle-expired

    holdDir = true;
    const second = manager.handleDispatch(envelope({ sessionId: 'sweep-race', runId: 'run-2' }));
    await vi.waitFor(() => expect(releaseDir).toBeDefined());
    manager.sweep();
    expect(manager.runnerForSession('sweep-race')).toBeDefined();

    holdDir = false;
    releaseDir();
    await second;
    clock = 240_000;
    manager.sweep();
    expect(manager.runnerForSession('sweep-race')).toBeUndefined();
  });

  it('reuses the runner (and directory) for subsequent dispatches', async () => {
    const { manager, captured } = setup();

    await manager.handleDispatch(envelope());
    await manager.handleDispatch(envelope({ runId: 'run-2', prompt: 'again' }));

    expect(captured).toHaveLength(1);
    expect(manager.runnerForSession('sess-1')).toBeDefined();
  });
});
