import { existsSync } from 'node:fs';
import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

import type { AgentEvent, AgentMessage, AgentOptions } from '@earendil-works/pi-agent-core';
import type { ModelConfig, TicketDispatchEnvelope, WorkerStreamEvent } from '@meepo/protocol';
import { afterAll, beforeAll, describe, expect, it, vi } from 'vitest';

import type { RunnerAgent } from '../session-runner.js';
import { SlotSemaphore } from '../slot-semaphore.js';
import {
  TicketRunner,
  buildTicketPrompt,
  buildTicketSystemPrompt,
  type TicketRunnerDeps,
} from '../ticket-runner.js';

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

class StubAgent implements RunnerAgent {
  readonly state: { messages: AgentMessage[] } = { messages: [] };
  readonly prompts: string[] = [];
  subscribe(_listener: (event: AgentEvent) => void): () => void {
    return () => undefined;
  }
  prompt(input: string): Promise<void> {
    this.prompts.push(input);
    return Promise.resolve();
  }
  steer(_message: AgentMessage): void {}
  abort(): void {}
}

function envelope(partial: Partial<TicketDispatchEnvelope> = {}): TicketDispatchEnvelope {
  return {
    runId: 'task-1',
    ticketId: 'ticket-1',
    spaceId: 'space-1',
    objective: 'Fix the flaky login test',
    source: { kind: 'system' },
    model,
    ...partial,
  };
}

describe('buildTicketSystemPrompt', () => {
  it('contains the working directory without mandatory worktree rules, and contribution', () => {
    const prompt = buildTicketSystemPrompt('/tmp/ticket-1', 'Space memory: prefers pnpm.');
    expect(prompt).toContain('/tmp/ticket-1');
    expect(prompt).not.toContain('git worktree');
    expect(prompt).toContain('Space memory: prefers pnpm.');
  });

  it('omits the contribution when absent', () => {
    expect(buildTicketSystemPrompt('/tmp/ticket-1')).not.toContain('Space memory');
  });
});

describe('buildTicketPrompt', () => {
  it('combines objective and contextSummary', () => {
    const prompt = buildTicketPrompt(envelope({ contextSummary: 'Fails on CI only' }));
    expect(prompt).toContain('# Objective\nFix the flaky login test');
    expect(prompt).toContain('# Context\nFails on CI only');
    expect(prompt).toContain('MEEPO_IDEMPOTENCY_KEY=ticket-1-1');
  });

  it('omits the context section when absent', () => {
    expect(buildTicketPrompt(envelope())).toContain('# Objective\nFix the flaky login test');
  });

  it('shows the current time in the space timezone with its offset', () => {
    const at = Date.UTC(2026, 10, 15, 2, 18, 0);
    expect(buildTicketPrompt(envelope({ currentTime: at }), 'Asia/Shanghai')).toContain(
      'Current time: 2026-11-15T10:18:00+08:00'
    );
    expect(buildTicketPrompt(envelope({ currentTime: at }))).toContain(
      'Current time: 2026-11-15T02:18:00Z'
    );
  });
});

describe('TicketRunner', () => {
  let ticketsDir: string;

  beforeAll(async () => {
    ticketsDir = await mkdtemp(join(tmpdir(), 'meepo-tickets-test-'));
  });

  afterAll(async () => {
    await rm(ticketsDir, { recursive: true, force: true });
  });

  function setup(deps: Partial<TicketRunnerDeps> = {}) {
    const captured: AgentOptions[] = [];
    const agents: StubAgent[] = [];
    const events: WorkerStreamEvent[] = [];
    const runner = new TicketRunner({
      workerId: 'w1',
      emit: (event) => events.push(event),
      ticketsDir,
      createAgent: (options) => {
        captured.push(options);
        const agent = new StubAgent();
        agents.push(agent);
        return agent;
      },
      ...deps,
    });
    return { runner, captured, agents, events };
  }

  it('runs the ticket in a neutral per-ticket directory with coding tools only', async () => {
    const { runner, captured, agents, events } = setup();

    await runner.handleDispatch(envelope({ contextSummary: 'Fails on CI only' }));

    const workDir = join(ticketsDir, 'ticket-1');
    expect(existsSync(workDir)).toBe(true);
    expect(captured).toHaveLength(1);
    const initial = captured[0].initialState;
    expect(initial?.systemPrompt).toContain(workDir);
    expect(initial?.systemPrompt).not.toContain('git worktree');
    const toolNames = (initial?.tools ?? []).map((tool) => tool.name);
    expect(toolNames).toEqual(expect.arrayContaining(['read', 'bash', 'edit', 'write']));
    expect(toolNames).not.toContain('CronCreate');
    expect(toolNames).not.toContain('ImSend');

    expect(agents[0].prompts[0]).toContain('# Objective\nFix the flaky login test');
    expect(agents[0].prompts[0]).toContain('# Context\nFails on CI only');
    expect(events).toContainEqual({
      type: 'run_started',
      runId: 'task-1',
      workerId: 'w1',
      sessionId: undefined,
      ticketId: 'ticket-1',
    });
    expect(events).toContainEqual(
      expect.objectContaining({ type: 'run_completed', runId: 'task-1' })
    );
  });

  it('appends the server systemPromptContribution verbatim', async () => {
    const { runner, captured } = setup();

    await runner.handleDispatch(
      envelope({ systemPromptContribution: 'Space memory: prefers pnpm.' })
    );

    expect(captured[0].initialState?.systemPrompt).toContain('Space memory: prefers pnpm.');
  });

  it('aborts the in-flight ticket by runId', async () => {
    let aborted = 0;
    let resolvePrompt!: () => void;
    let markPromptStarted!: () => void;
    const promptStarted = new Promise<void>((resolve) => {
      markPromptStarted = resolve;
    });
    const slots = new SlotSemaphore(1);
    const { runner, events } = setup({
      slots,
      createAgent: () => {
        const agent = new StubAgent();
        agent.prompt = () => {
          markPromptStarted();
          return new Promise<void>((resolve) => {
            resolvePrompt = resolve;
          });
        };
        agent.abort = () => {
          aborted += 1;
          resolvePrompt();
        };
        return agent;
      },
    });

    const dispatch = runner.handleDispatch(envelope());
    await promptStarted;
    runner.handleAbort({ runId: 'task-1' });

    expect(aborted).toBe(1);
    await dispatch;
    expect(events.some((event) => event.type === 'run_completed')).toBe(false);
    expect(events).toContainEqual(expect.objectContaining({ type: 'run_failed', runId: 'task-1' }));
    // Cancellation must release capacity for subsequent work.
    const releaseCheck = slots.acquire('ticket');
    await releaseCheck;
    slots.release();
    runner.handleAbort({ runId: 'task-1' });
    expect(aborted).toBe(1);
  });

  it('queues tickets behind the shared slot semaphore', async () => {
    const slots = new SlotSemaphore(1);
    const resolvers: Array<() => void> = [];
    const agents: StubAgent[] = [];
    const events: WorkerStreamEvent[] = [];
    const runner = new TicketRunner({
      workerId: 'w1',
      emit: (event) => events.push(event),
      ticketsDir,
      slots,
      createAgent: () => {
        const agent = new StubAgent();
        agent.prompt = () => new Promise<void>((resolve) => resolvers.push(resolve));
        agents.push(agent);
        return agent;
      },
    });

    const first = runner.handleDispatch(envelope({ runId: 'run-1', ticketId: 'ticket-1' }));
    await vi.waitFor(() => expect(agents).toHaveLength(1));

    const second = runner.handleDispatch(envelope({ runId: 'run-2', ticketId: 'ticket-2' }));
    // Second ticket waits for the slot: no agent, no run_started yet.
    await new Promise((resolve) => setImmediate(resolve));
    expect(agents).toHaveLength(1);
    expect(events.some((e) => e.type === 'run_started' && e.runId === 'run-2')).toBe(false);

    resolvers.shift()?.();
    await first;
    await vi.waitFor(() => expect(agents).toHaveLength(2));
    expect(events).toContainEqual(
      expect.objectContaining({ type: 'run_started', runId: 'run-2', ticketId: 'ticket-2' })
    );

    resolvers.shift()?.();
    await second;
  });

  it('injects ImSend tool when rpc is provided', async () => {
    const { runner, captured } = setup({
      rpc: vi.fn(),
    });

    await runner.handleDispatch(envelope({ runId: 'run-rpc', ticketId: 'ticket-rpc' }));

    const toolNames = (captured[0].initialState?.tools ?? []).map((tool) => tool.name);
    expect(toolNames).toContain('ImSend');
  });
});
