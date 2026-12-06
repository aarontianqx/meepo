import type { DispatchCommitter } from '../dispatch-committer.js';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import type { Session, Space, Ticket, WorkerNode } from '@meepo/core';
import type { TurnDispatchEnvelope, WorkerChannelDownstream } from '@meepo/protocol';

import { DispatchService } from '../dispatch-service.js';
import { DomainError } from '../../errors.js';
import { MemoryDispatchQueueRepository } from '../../../store/memory/dispatch-queue-memory.js';
import { MemoryRunRepository } from '../../../store/memory/run-memory.js';
import { MemorySessionEventRepository } from '../../../store/memory/session-event-memory.js';
import { MemorySessionRepository } from '../../../store/memory/session-memory.js';
import { MemorySpaceRepository } from '../../../store/memory/space-memory.js';
import { MemoryTicketRepository } from '../../../store/memory/ticket-memory.js';
import { MemoryWorkerRepository } from '../../../store/memory/worker-memory.js';
import { TranscriptService } from '../../sessions/transcript-service.js';
import type { WorkerSender } from '../worker-sender.js';

const MODEL_REGISTRY = {
  providers: [
    { id: 'p', name: 'x', kind: 'openai-completions', baseUrl: 'https://x', apiKey: 'k' },
  ],
  entries: [
    {
      id: 'm',
      providerId: 'p',
      model: 'm',
      contextWindow: 128_000,
      maxTokens: 16_384,
      reasoningEfforts: [],
      imageInput: false,
    },
  ],
  defaultModelId: 'm',
};
const MODEL = { modelId: 'm' };

class FakeSender implements WorkerSender {
  readonly connected = new Set<string>();
  readonly sent: { workerId: string; frame: WorkerChannelDownstream }[] = [];

  isConnected(workerId: string): boolean {
    return this.connected.has(workerId);
  }

  sendToWorker(workerId: string, frame: WorkerChannelDownstream): void {
    this.sent.push({ workerId, frame });
  }
}

function makeSpace(id: string, boundWorkerId?: string): Space {
  return {
    id,
    name: id,
    repoUrl: 'https://example.com/repo',
    defaultBranch: 'main',
    timezone: 'UTC',
    model: MODEL,
    boundWorkerId,
    boundChatIds: [],
    requiredTags: [],
    longTermMemory: '',
    createdAt: 0,
    updatedAt: 0,
  };
}

function makeWorker(id: string, spaceIds: string[], overrides?: Partial<WorkerNode>): WorkerNode {
  return {
    id,
    spaceIds,
    hostname: id,
    tags: [],
    maxSlots: 2,
    activeSlots: 0,
    status: 'online',
    lastHeartbeatAt: 0,
    version: '0',
    ...overrides,
  };
}

function makeSession(id: string, spaceId: string, kind: Session['kind']): Session {
  return {
    id,
    spaceId,
    kind,
    chatId: 'chat',
    threadId: 'thread',
    status: 'active',
    createdAt: 0,
    lastActiveAt: 0,
  };
}

function makeTicket(id: string, spaceId: string): Ticket {
  return {
    id,
    spaceId,
    title: id,
    objective: 'do it',
    requiredTags: [],
    status: 'pending',
    pendingSince: 0,
    createdAt: 0,
    updatedAt: 0,
  };
}

describe('DispatchService', () => {
  let sessions: MemorySessionRepository;
  let spaces: MemorySpaceRepository;
  let workers: MemoryWorkerRepository;
  let tickets: MemoryTicketRepository;
  let runs: MemoryRunRepository;
  let queue: MemoryDispatchQueueRepository;
  let sender: FakeSender;
  let service: DispatchService;

  beforeEach(() => {
    sessions = new MemorySessionRepository();
    spaces = new MemorySpaceRepository();
    workers = new MemoryWorkerRepository();
    tickets = new MemoryTicketRepository();
    runs = new MemoryRunRepository();
    queue = new MemoryDispatchQueueRepository();
    sender = new FakeSender();
    const transcripts = new TranscriptService(new MemorySessionEventRepository(), sessions);
    service = new DispatchService(
      sessions,
      spaces,
      workers,
      tickets,
      runs,
      queue,
      sender,
      transcripts,
      MODEL_REGISTRY
    );
  });

  const turn = {
    prompt: 'hi',
    source: { kind: 'user_message', messageId: 'm1' } as const,
    delivery: 'wait' as const,
  };

  it('rejects a main session when the space has no bound worker', async () => {
    await spaces.save(makeSpace('sp1'));
    await sessions.save(makeSession('se1', 'sp1', 'main'));
    await expect(service.dispatchSessionTurn({ sessionId: 'se1', ...turn })).rejects.toThrow(
      DomainError
    );
  });

  it('routes a main session to the space bound worker and records a run', async () => {
    await spaces.save(makeSpace('sp1', 'w1'));
    await workers.save(makeWorker('w1', ['sp1']));
    await sessions.save(makeSession('se1', 'sp1', 'main'));
    sender.connected.add('w1');

    const outcome = await service.dispatchSessionTurn({ sessionId: 'se1', ...turn });
    expect(outcome).toMatchObject({ dispatched: true, queued: false, workerId: 'w1' });
    const frame = sender.sent[0].frame;
    if (frame.kind !== 'notification' || frame.event !== 'turn.dispatch') {
      throw new Error('expected turn.dispatch');
    }
    const envelope = frame.payload as TurnDispatchEnvelope;
    expect(envelope.sessionKind).toBe('main');

    const run = await runs.getById(envelope.runId);
    expect(run).toMatchObject({
      work: { kind: 'turn', turnRef: { sessionId: 'se1', sourceId: 'm1' } },
      attempt: 1,
      workerId: 'w1',
      status: 'dispatched',
    });
  });

  describe('announceContext', () => {
    const note = { seq: 3, type: 'system_note', payload: { content: 'n' }, timestamp: 5 };

    it('sends history-only events to the connected bound worker, stripped to canonical fields', async () => {
      await spaces.save(makeSpace('sp1', 'w1'));
      await workers.save(makeWorker('w1', ['sp1']));
      await sessions.save({ ...makeSession('se1', 'sp1', 'main'), boundWorkerId: 'w1' });
      sender.connected.add('w1');

      await service.announceContext('se1', [{ ...note, sessionId: 'se1' } as typeof note]);
      expect(sender.sent).toEqual([
        {
          workerId: 'w1',
          frame: {
            kind: 'notification',
            event: 'context.append',
            payload: { sessionId: 'se1', events: [note] },
          },
        },
      ]);
    });

    it('sends nothing without events, without a bound worker, or to an offline worker', async () => {
      await spaces.save(makeSpace('sp1', 'w1'));
      await sessions.save(makeSession('se1', 'sp1', 'main'));
      await sessions.save({ ...makeSession('se2', 'sp1', 'main'), boundWorkerId: 'w1' });

      await service.announceContext('se1', [note]);
      await service.announceContext('se2', [note]);
      await service.announceContext('se2', []);
      expect(sender.sent).toHaveLength(0);
    });
  });

  describe('resetContext', () => {
    async function dispatchedEnvelope(): Promise<TurnDispatchEnvelope> {
      const frame = sender.sent[sender.sent.length - 1].frame;
      if (frame.kind !== 'notification') throw new Error('expected notification');
      return frame.payload as TurnDispatchEnvelope;
    }

    beforeEach(async () => {
      await spaces.save(makeSpace('sp1', 'w1'));
      await workers.save(makeWorker('w1', ['sp1']));
      await workers.save(makeWorker('w2', ['sp1']));
      await sessions.save(makeSession('se1', 'sp1', 'main'));
      sender.connected.add('w1');
      sender.connected.add('w2');
    });

    it('is absent for a session that never ran and for the worker it last ran on', async () => {
      await service.dispatchSessionTurn({ sessionId: 'se1', ...turn });
      expect((await dispatchedEnvelope()).resetContext).toBeUndefined();

      await runs.save({
        id: 'ran',
        work: { kind: 'turn', turnRef: { sessionId: 'se1', sourceId: 'x' } },
        attempt: 1,
        workerId: 'w1',
        status: 'completed',
        createdAt: 1,
        startedAt: 2,
      });
      await service.dispatchSessionTurn({ sessionId: 'se1', ...turn });
      expect((await dispatchedEnvelope()).resetContext).toBeUndefined();
    });

    it('is set when the session last ran on another worker, even if a later run was only queued there', async () => {
      await runs.save({
        id: 'ran',
        work: { kind: 'turn', turnRef: { sessionId: 'se1', sourceId: 'x' } },
        attempt: 1,
        workerId: 'w2',
        status: 'completed',
        createdAt: 1,
        startedAt: 2,
      });
      await runs.save({
        id: 'queued-on-w1',
        work: { kind: 'turn', turnRef: { sessionId: 'se1', sourceId: 'y' } },
        attempt: 1,
        workerId: 'w1',
        status: 'queued',
        createdAt: 3,
      });

      await service.dispatchSessionTurn({ sessionId: 'se1', ...turn });
      expect((await dispatchedEnvelope()).resetContext).toBe(true);
    });

    it('is not repeated while an earlier run of the session is in flight on the target', async () => {
      await runs.save({
        id: 'ran',
        work: { kind: 'turn', turnRef: { sessionId: 'se1', sourceId: 'x' } },
        attempt: 1,
        workerId: 'w2',
        status: 'completed',
        createdAt: 1,
        startedAt: 2,
      });

      await service.dispatchSessionTurn({ sessionId: 'se1', ...turn });
      expect((await dispatchedEnvelope()).resetContext).toBe(true);
      await service.dispatchSessionTurn({ sessionId: 'se1', ...turn, prompt: 'next' });
      expect((await dispatchedEnvelope()).resetContext).toBeUndefined();
    });

    it('survives a flush of queued turns, merged with every input seq', async () => {
      await workers.save(makeWorker('w1', ['sp1'], { status: 'offline' }));
      sender.connected.delete('w1');
      await runs.save({
        id: 'ran',
        work: { kind: 'turn', turnRef: { sessionId: 'se1', sourceId: 'x' } },
        attempt: 1,
        workerId: 'w2',
        status: 'completed',
        createdAt: 1,
        startedAt: 2,
      });
      await service.dispatchSessionTurn({ sessionId: 'se1', ...turn });
      await service.dispatchSessionTurn({ sessionId: 'se1', ...turn, prompt: 'second' });
      for (const [index, item] of (await queue.listBySession('se1')).entries()) {
        await queue.enqueue({
          ...item,
          envelope: { ...item.envelope, snapshotBeforeSeq: 10 + index },
        });
      }

      sender.connected.add('w1');
      await service.flushWorkerQueues('w1');
      const envelope = await dispatchedEnvelope();
      expect(envelope.resetContext).toBe(true);
      expect(envelope.inputSeqs).toEqual([10, 11]);
    });
  });

  it('pins a thread session to its dispatch target across turns', async () => {
    await spaces.save(makeSpace('sp1'));
    await workers.save(makeWorker('w1', ['sp1']));
    await sessions.save(makeSession('se1', 'sp1', 'thread'));
    sender.connected.add('w1');

    await service.dispatchSessionTurn({ sessionId: 'se1', ...turn });
    const first = (await sessions.getById('se1'))?.boundWorkerId;
    expect(first).toBe('w1');

    sender.connected.delete('w1');
    const outcome = await service.dispatchSessionTurn({ sessionId: 'se1', ...turn });
    expect(outcome).toMatchObject({ dispatched: false, queued: true, workerId: 'w1' });
  });

  it('queues turns for an offline bound worker and flushes coalesced on reconnect', async () => {
    await spaces.save(makeSpace('sp1', 'w1'));
    await workers.save(makeWorker('w1', ['sp1'], { status: 'offline' }));
    await sessions.save(makeSession('se1', 'sp1', 'main'));

    await service.dispatchSessionTurn({ sessionId: 'se1', ...turn });
    await service.dispatchSessionTurn({ sessionId: 'se1', ...turn, prompt: 'second' });
    const queued = await queue.listBySession('se1');
    expect(queued).toHaveLength(2);
    for (const item of queued) {
      expect((await runs.getById(item.envelope.runId))?.status).toBe('queued');
    }

    sender.connected.add('w1');
    const flushed = await service.flushWorkerQueues('w1');
    expect(flushed).toBe(2);
    expect((await queue.listBySession('se1')).length).toBe(1);
    const frame = sender.sent[sender.sent.length - 1].frame;
    if (frame.kind !== 'notification') throw new Error('expected notification');
    const envelope = frame.payload as TurnDispatchEnvelope;
    expect(envelope.prompt).toContain('hi');
    expect(envelope.prompt).toContain('second');
    expect((await runs.getById(queued[0].envelope.runId))?.status).toBe('dispatched');
    expect(await runs.getById(queued[1].envelope.runId)).toMatchObject({
      status: 'merged',
      mergedIntoRunId: queued[0].envelope.runId,
    });
  });

  it('keeps a broken space queue pending without starving another session', async () => {
    await spaces.save(makeSpace('bad', 'w1'));
    await spaces.save(makeSpace('good', 'w1'));
    await workers.save(makeWorker('w1', ['bad', 'good']));
    for (const id of ['bad', 'good']) {
      await sessions.save(makeSession(id, id, 'main'));
      await service.dispatchSessionTurn({ sessionId: id, ...turn });
    }
    await spaces.save({ ...makeSpace('bad', 'w1'), model: { modelId: 'deleted-model' } });
    sender.connected.add('w1');
    const log = vi.spyOn(console, 'error').mockImplementation(() => {});
    try {
      await service.flushConnectedQueues();
      expect(log).toHaveBeenCalledOnce();
      expect(sender.sent).toHaveLength(1);
      const frame = sender.sent[0].frame;
      expect(frame).toMatchObject({ payload: { sessionId: 'good' } });
      expect(await queue.listBySession('bad')).toHaveLength(1);
    } finally {
      log.mockRestore();
    }
  });

  it('tries another worker when the least-loaded heartbeat hides reserved slots', async () => {
    await spaces.save(makeSpace('sp1'));
    await workers.save(makeWorker('w1', ['sp1']));
    await workers.save(makeWorker('w2', ['sp1']));
    await tickets.save(makeTicket('t1', 'sp1'));
    sender.connected.add('w1').add('w2');
    const TxClaimTicket = vi.fn((_ticket, run) => run.workerId === 'w2');
    const committer = {
      TxClaimTicket,
      TxEnqueueTurn: vi.fn(),
      TxMergeQueue: vi.fn(),
      hasProcessedMessage: () => false,
    } satisfies DispatchCommitter;
    const service = new DispatchService(
      sessions,
      spaces,
      workers,
      tickets,
      runs,
      queue,
      sender,
      new TranscriptService(new MemorySessionEventRepository(), sessions),
      MODEL_REGISTRY,
      committer
    );
    expect(await service.dispatchTicket('t1')).toMatchObject({ dispatched: true, workerId: 'w2' });
    expect(TxClaimTicket.mock.calls.map(([, run]) => run.workerId)).toEqual(['w1', 'w2']);
    expect(sender.sent).toHaveLength(1);
    expect(sender.sent[0].workerId).toBe('w2');
  });

  it('dispatches a ticket to the least-loaded eligible worker and claims it', async () => {
    await spaces.save(makeSpace('sp1'));
    await workers.save(makeWorker('w1', ['sp1'], { activeSlots: 1 }));
    await workers.save(makeWorker('w2', ['sp1']));
    await tickets.save(makeTicket('t1', 'sp1'));
    sender.connected.add('w1').add('w2');

    const outcome = await service.dispatchTicket('t1');
    expect(outcome).toMatchObject({ dispatched: true, workerId: 'w2' });
    const ticket = await tickets.getById('t1');
    expect(ticket?.status).toBe('claimed');
    expect(ticket?.assignedWorkerId).toBe('w2');

    const frame = sender.sent[0].frame;
    if (frame.kind !== 'notification' || frame.event !== 'ticket.dispatch') {
      throw new Error('expected ticket.dispatch');
    }
    const run = await runs.getById((frame.payload as { runId: string }).runId);
    expect(run).toMatchObject({
      work: { kind: 'ticket', ticketId: 't1' },
      attempt: 1,
      workerId: 'w2',
      status: 'dispatched',
    });
  });

  it('increments the run attempt on ticket redispatch', async () => {
    await spaces.save(makeSpace('sp1'));
    await workers.save(makeWorker('w1', ['sp1']));
    await tickets.save(makeTicket('t1', 'sp1'));
    sender.connected.add('w1');

    await service.dispatchTicket('t1');
    const ticket = await tickets.getById('t1');
    await tickets.save({ ...ticket!, status: 'pending', assignedWorkerId: undefined });

    await service.dispatchTicket('t1');
    const ticketRuns = await runs.listByTicket('t1');
    expect(ticketRuns).toHaveLength(2);
    expect(ticketRuns.map((run) => run.attempt)).toEqual([1, 2]);
    expect(await runs.latestAttempt('t1')).toBe(2);
  });

  it('leaves a ticket pending without a run when no worker is eligible', async () => {
    await spaces.save(makeSpace('sp1'));
    await tickets.save(makeTicket('t1', 'sp1'));
    const outcome = await service.dispatchTicket('t1');
    expect(outcome.dispatched).toBe(false);
    expect((await tickets.getById('t1'))?.status).toBe('pending');
    expect(await runs.listByTicket('t1')).toHaveLength(0);
  });

  it('retries pending tickets once a worker becomes eligible', async () => {
    await spaces.save(makeSpace('sp1'));
    await tickets.save(makeTicket('t1', 'sp1'));
    expect(await service.dispatchPendingTickets()).toBe(0);

    await workers.save(makeWorker('w1', ['sp1']));
    sender.connected.add('w1');
    expect(await service.dispatchPendingTickets()).toBe(1);
    expect((await tickets.getById('t1'))?.status).toBe('claimed');
  });

  it('applies a thinking level to the registry default model when the space picks no model', async () => {
    await spaces.save({ ...makeSpace('sp1', 'w1'), model: { thinkingLevel: 'high' } });
    await workers.save(makeWorker('w1', ['sp1']));
    await sessions.save(makeSession('se1', 'sp1', 'main'));
    sender.connected.add('w1');
    const reasoning = new DispatchService(
      sessions,
      spaces,
      workers,
      tickets,
      runs,
      queue,
      sender,
      new TranscriptService(new MemorySessionEventRepository(), sessions),
      {
        ...MODEL_REGISTRY,
        entries: [
          { ...MODEL_REGISTRY.entries[0], reasoningEfforts: ['low', 'high'], defaultEffort: 'low' },
        ],
      }
    );
    await reasoning.dispatchSessionTurn({ sessionId: 'se1', ...turn });
    expect(sender.sent[0].frame).toMatchObject({
      payload: { model: { model: 'm', thinkingLevel: 'high', defaultEffort: 'low' } },
    });
  });

  it('rejects dispatch when no model is configured', async () => {
    await spaces.save({ ...makeSpace('sp1', 'w1'), model: undefined });
    await workers.save(makeWorker('w1', ['sp1']));
    await sessions.save(makeSession('se1', 'sp1', 'main'));
    sender.connected.add('w1');
    const noModel = new DispatchService(
      sessions,
      spaces,
      workers,
      tickets,
      runs,
      queue,
      sender,
      new TranscriptService(new MemorySessionEventRepository(), sessions),
      { providers: [], entries: [] }
    );
    await expect(noModel.dispatchSessionTurn({ sessionId: 'se1', ...turn })).rejects.toThrow(
      DomainError
    );
  });
});
