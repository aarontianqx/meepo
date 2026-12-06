import type { AgentEvent, AgentMessage } from '@earendil-works/pi-agent-core';
import type { AssistantMessage, ImageContent } from '@earendil-works/pi-ai';
import { boundedPayload, type DeliveryMode, type WorkerStreamEvent } from '@meepo/protocol';

import type { RunnerJournal } from './journal.js';
import type { SlotSemaphore } from './slot-semaphore.js';

const RESULT_SUMMARY_MAX_CHARS = 2_000;
/** Messages kept when compaction is unavailable and history must be truncated. */
export const FALLBACK_KEEP_RECENT_MESSAGES = 20;

/**
 * Structural subset of pi's `Agent` used by {@link SessionRunner}. The real
 * `Agent` satisfies this interface; tests substitute a fake.
 */
export interface RunnerAgent {
  subscribe(listener: (event: AgentEvent) => void): () => void;
  prompt(input: string, images?: ImageContent[]): Promise<void>;
  steer(message: AgentMessage): void;
  abort(): void;
  readonly state: { messages: AgentMessage[] };
}

/** Pre-turn history compaction, implemented over pi's harness/compaction helpers. */
export interface SessionCompactor {
  /** Estimated context tokens for the current messages. */
  estimate(messages: AgentMessage[]): number;
  /** Whether the estimated usage crosses the compaction threshold. */
  shouldCompact(tokens: number): boolean;
  /**
   * Produce a compacted replacement for `messages` (summary + retained tail),
   * or undefined when summarization is unavailable — the runner then falls
   * back to keeping only the most recent messages.
   */
  compact(messages: AgentMessage[]): Promise<AgentMessage[] | undefined>;
  fallback?(messages: AgentMessage[]): AgentMessage[];
}

/** Keep only the last `count` messages (crude truncation fallback). */
export function keepRecentMessages(messages: AgentMessage[], count: number): AgentMessage[] {
  let start = Math.max(0, messages.length - count);
  const required = new Set(
    messages
      .slice(start)
      .filter((m) => m.role === 'toolResult')
      .map((m) => (m.role === 'toolResult' ? m.toolCallId : ''))
  );
  for (let i = 0; i < start; i++) {
    const message = messages[i];
    if (
      message.role === 'assistant' &&
      message.content.some((c) => c.type === 'toolCall' && required.has(c.id))
    )
      start = i;
  }
  return messages.slice(start);
}

interface RunContext {
  workerId: string;
  sessionId?: string;
  ticketId?: string;
}

/**
 * Maps pi agent events to Meepo stream events and tracks per-run outcome
 * (final assistant text, token usage, failure) so the owner can emit
 * `run_completed` / `run_failed` when a run settles.
 */
export class StreamForwarder {
  private runId?: string;
  private lastAssistantText = '';
  private inputTokens = 0;
  private outputTokens = 0;
  private failure?: { error: string; code?: string };

  constructor(private readonly emit: (event: WorkerStreamEvent) => void) {}

  get currentRunId(): string | undefined {
    return this.runId;
  }

  get failed(): { error: string; code?: string } | undefined {
    return this.failure;
  }

  beginRun(runId: string, context: RunContext): void {
    this.runId = runId;
    this.lastAssistantText = '';
    this.inputTokens = 0;
    this.outputTokens = 0;
    this.failure = undefined;
    this.emit({
      type: 'run_started',
      runId,
      workerId: context.workerId,
      sessionId: context.sessionId,
      ticketId: context.ticketId,
    });
  }

  handleEvent(event: AgentEvent): void {
    if (!this.runId) return;
    const runId = this.runId;
    switch (event.type) {
      case 'message_update': {
        const e = event.assistantMessageEvent;
        if (e.type === 'text_delta') this.emit({ type: 'text_delta', runId, delta: e.delta });
        if (e.type === 'thinking_delta') {
          this.emit({ type: 'thinking_delta', runId, delta: e.delta });
        }
        break;
      }
      case 'tool_execution_start':
        this.emit({
          type: 'tool_execution_start',
          runId,
          toolName: event.toolName,
          toolCallId: event.toolCallId,
          args: boundedPayload(event.args),
        });
        break;
      case 'tool_execution_update':
        this.emit({
          type: 'tool_execution_update',
          runId,
          toolCallId: event.toolCallId,
          partialResult: boundedPayload(event.partialResult),
        });
        break;
      case 'tool_execution_end':
        this.emit({
          type: 'tool_execution_end',
          runId,
          toolCallId: event.toolCallId,
          result: boundedPayload(event.result),
          isError: event.isError,
        });
        break;
      case 'message_end':
        if (event.message.role === 'assistant') this.trackAssistantMessage(event.message);
        break;
      default:
        break;
    }
  }

  /** Emit the terminal event for the current run: failed if it errored/aborted, else completed. */
  completeRun(): void {
    if (!this.runId) return;
    if (this.failure) {
      this.emit({ type: 'run_failed', runId: this.runId, ...this.failure });
    } else {
      this.emit({
        type: 'run_completed',
        runId: this.runId,
        resultSummary: this.lastAssistantText.slice(0, RESULT_SUMMARY_MAX_CHARS) || undefined,
        usage: { inputTokens: this.inputTokens, outputTokens: this.outputTokens },
      });
    }
    this.runId = undefined;
  }

  /** Unconditionally fail the current run (timeout, abort before any assistant output, ...). */
  failRun(error: string, code?: string): void {
    if (!this.runId) return;
    this.emit({ type: 'run_failed', runId: this.runId, error, code });
    this.runId = undefined;
  }

  /** Fail a run that never started (dropped from a queue); does not touch the current run. */
  failPendingRun(runId: string, error: string, code?: string): void {
    this.emit({ type: 'run_failed', runId, error, code });
  }

  private trackAssistantMessage(message: AssistantMessage): void {
    const text = message.content
      .filter((block) => block.type === 'text')
      .map((block) => block.text)
      .join('');
    if (text) {
      this.lastAssistantText = text;
      if (this.runId) this.emit({ type: 'assistant_text', runId: this.runId, content: text });
    }
    this.inputTokens += message.usage.input;
    this.outputTokens += message.usage.output;
    if (message.stopReason === 'error') {
      this.failure = { error: message.errorMessage ?? 'model request failed', code: 'error' };
    } else if (message.stopReason === 'aborted') {
      this.failure = { error: message.errorMessage ?? 'turn aborted', code: 'aborted' };
    }
  }
}

export interface QueuedTurn {
  images?: ImageContent[];
  /** Transcript `seq` of every user input this turn answers; recorded with its user message. */
  seqs?: number[];
  urgent?: boolean;
  runId: string;
  prompt: string;
  timeoutSeconds?: number;
}

/**
 * Merge queued `wait` turns into a single turn: several chat messages that
 * arrived while the agent was busy are answered together. Each prompt keeps
 * its speaker metadata and is annotated with its position; the merged turn
 * takes the first runId, which identifies all stream events.
 */
export function mergeQueuedTurns(turns: QueuedTurn[]): QueuedTurn | undefined {
  if (turns.length === 0) return undefined;
  if (turns.length === 1) return turns[0];
  const first = turns[0];
  const prompt = turns
    .map((turn, index) => `[${index + 1}/${turns.length}] ${turn.prompt}`)
    .join('\n\n');
  return {
    runId: first.runId,
    prompt,
    images: turns.flatMap((t) => t.images ?? []),
    seqs: turns.flatMap((t) => t.seqs ?? []),
    timeoutSeconds: first.timeoutSeconds,
  };
}

export interface SessionRunnerOptions {
  agent: RunnerAgent;
  sessionId: string;
  workerId: string;
  emit: (event: WorkerStreamEvent) => void;
  now?: () => number;
  /** Pre-turn history compaction; omit to disable (tickets, tests). */
  compactor?: SessionCompactor;
  /**
   * Adjusts the compacted history before it replaces the live one, e.g. to carry project
   * instructions into the summary note. A failure keeps the history unadjusted.
   */
  afterCompaction?: (compacted: AgentMessage[]) => Promise<AgentMessage[]>;
  /** Worker-global run concurrency limit; omit for unbounded (tests). */
  slots?: SlotSemaphore;
  checkpoint?: (runId?: string) => Promise<void>;
  /** Records the context verbatim for cold-start recovery; omit to disable (tests). */
  journal?: RunnerJournal;
}

/** Messages applied to the context together, with the transcript `seq`s they were built from. */
interface HistoryBatch {
  messages: AgentMessage[];
  seqs: number[];
}

/** How many trailing messages of `before` survive unchanged at the end of `after`. */
function retainedCount(before: AgentMessage[], after: AgentMessage[]): number {
  let count = 0;
  while (
    count < before.length &&
    count < after.length &&
    before[before.length - 1 - count] === after[after.length - 1 - count]
  )
    count += 1;
  return count;
}

/**
 * Wraps one pi Agent (one Meepo session). Turns are executed serially:
 * - `urgent` aborts the current turn and starts a separate run ahead of queued waits;
 * - `wait` queues behind the current turn; queued waits are merged into one
 *   turn when drained (chat bursts produce a single reply);
 * - `if_idle` is dropped while busy.
 * Before each turn the history is compacted when it crosses the context
 * threshold (see {@link SessionCompactor}).
 */
export class SessionRunner {
  private readonly agent: RunnerAgent;
  private readonly sessionId: string;
  private readonly workerId: string;
  private readonly forwarder: StreamForwarder;
  private readonly emit: (event: WorkerStreamEvent) => void;
  private readonly now: () => number;
  private readonly compactor?: SessionCompactor;
  private readonly afterCompaction?: SessionRunnerOptions['afterCompaction'];
  private readonly slots?: SlotSemaphore;
  private readonly journal?: RunnerJournal;
  private readonly pendingHistory: HistoryBatch[] = [];
  /** `seqs` of the running turn, recorded with the first user message pi appends for it. */
  private userSeqs: number[] = [];
  private readonly queue: QueuedTurn[] = [];
  private current?: QueuedTurn;
  private running = false;
  private slotWait?: AbortController;
  private timedOut = false;
  private abortedCurrent = false;
  private timeoutTimer?: NodeJS.Timeout;
  /** Last time this runner had no active or queued work. */
  idleSince: number;

  constructor(options: SessionRunnerOptions) {
    this.agent = options.agent;
    this.emit = options.emit;
    this.sessionId = options.sessionId;
    this.workerId = options.workerId;
    this.now = options.now ?? Date.now;
    this.compactor = options.compactor;
    this.afterCompaction = options.afterCompaction;
    this.slots = options.slots;
    this.journal = options.journal;
    this.forwarder = new StreamForwarder(options.emit);
    this.idleSince = this.now();
    this.agent.subscribe((event) => {
      // Recorded before the event reaches the server, so every assistant event it sees has a journal entry.
      if (event.type === 'message_end') this.recordMessage(event.message);
      this.onAgentEvent(event);
      if (
        options.checkpoint &&
        event.type !== 'message_update' &&
        event.type !== 'tool_execution_update'
      )
        return options.checkpoint(this.current?.runId);
    });
  }

  appendHistory(messages: AgentMessage[], seqs: number[]): void {
    if (this.running) this.pendingHistory.push({ messages, seqs });
    else this.applyHistory({ messages, seqs });
  }

  private applyHistory(batch: HistoryBatch): void {
    this.agent.state.messages = [...this.agent.state.messages, ...batch.messages];
    this.journal?.history(batch.messages, batch.seqs);
  }

  private recordMessage(message: AgentMessage): void {
    if (!this.journal) return;
    const seqs = message.role === 'user' ? this.userSeqs.splice(0) : [];
    this.journal.message(this.current?.runId, message, seqs.length ? seqs : undefined);
  }

  get currentRunId(): string | undefined {
    return this.current?.runId;
  }

  get busy(): boolean {
    return this.running || this.queue.length > 0;
  }

  runTurn(
    runId: string,
    prompt: string,
    delivery: DeliveryMode,
    timeoutSeconds?: number,
    images?: ImageContent[],
    seqs?: number[]
  ): void {
    const turn: QueuedTurn = {
      runId,
      prompt,
      timeoutSeconds,
      images,
      seqs,
      urgent: delivery === 'urgent',
    };
    if (!this.running) {
      void this.startTurn(turn);
      return;
    }
    switch (delivery) {
      case 'urgent':
        this.abortedCurrent = true;
        this.slotWait?.abort();
        this.queue.unshift(turn);
        this.agent.abort();
        break;
      case 'wait':
        this.queue.push(turn);
        break;
      case 'if_idle':
        this.emit({ type: 'run_dropped', runId });
        break;
    }
  }

  /** Inject a free-form steering message into the in-flight run. */
  steer(message: string): void {
    this.agent.steer({ role: 'user', content: message, timestamp: this.now() });
  }

  /**
   * Abort a run: the running turn via the agent's abort signal; queued or
   * not-started runs are failed immediately. Returns false when
   * the run is unknown to this runner.
   */
  abort(runId: string, reason?: string): boolean {
    if (this.current?.runId === runId) {
      this.abortedCurrent = true;
      this.slotWait?.abort();
      this.agent.abort();
      return true;
    }
    const queued = this.removePending(this.queue, runId);
    if (queued) {
      this.forwarder.failPendingRun(runId, reason ?? 'aborted before execution', 'aborted');
      return true;
    }
    return false;
  }

  private removePending(list: QueuedTurn[], runId: string): QueuedTurn | undefined {
    const index = list.findIndex((turn) => turn.runId === runId);
    if (index < 0) return undefined;
    return list.splice(index, 1)[0];
  }

  private onAgentEvent(event: AgentEvent): void {
    this.forwarder.handleEvent(event);
  }

  private async startTurn(turn: QueuedTurn): Promise<void> {
    for (const batch of this.pendingHistory.splice(0)) this.applyHistory(batch);
    this.running = true;
    this.current = turn;
    this.userSeqs = [...(turn.seqs ?? [])];
    this.timedOut = false;
    this.abortedCurrent = false;
    this.armTimeout(turn);
    // Awaited only when configured, keeping prompt() same-tick otherwise.
    let acquired = false;
    this.slotWait = new AbortController();
    try {
      if (this.slots) {
        await this.slots.acquire('session', this.slotWait.signal);
        acquired = true;
      }
      if (this.timedOut || this.abortedCurrent) {
        // Aborted or timed out while queued for a slot: never started.
        this.forwarder.failPendingRun(
          turn.runId,
          this.timedOut ? 'turn timed out' : 'turn aborted',
          this.timedOut ? 'timeout' : 'aborted'
        );
      } else {
        this.forwarder.beginRun(turn.runId, { workerId: this.workerId, sessionId: this.sessionId });
        if (this.compactor) await this.maybeCompactHistory();
        if (this.abortedCurrent || this.timedOut) {
          this.completeCurrent();
          return;
        }
        await this.agent.prompt(turn.prompt, turn.images);
        this.completeCurrent();
      }
    } catch (err) {
      if (!this.forwarder.currentRunId)
        this.forwarder.failPendingRun(
          turn.runId,
          this.timedOut
            ? 'turn timed out'
            : this.abortedCurrent
              ? 'turn aborted'
              : (err as Error).message,
          this.timedOut ? 'timeout' : this.abortedCurrent ? 'aborted' : 'internal'
        );
      else this.forwarder.failRun((err as Error).message, 'internal');
    } finally {
      if (acquired) this.slots!.release();
      this.slotWait = undefined;
      this.clearTimeout();
      this.current = undefined;
      this.running = false;
      this.idleSince = this.now();
      const queued = this.queue[0]?.urgent
        ? this.queue.splice(0, 1)
        : this.queue.splice(
            0,
            this.queue.findIndex((t) => t.urgent) < 0
              ? this.queue.length
              : this.queue.findIndex((t) => t.urgent)
          );
      const next = mergeQueuedTurns(queued);
      if (next)
        for (const merged of queued.slice(1)) {
          this.emit({ type: 'run_merged', runId: merged.runId, mergedIntoRunId: next.runId });
        }
      if (next) void this.startTurn(next);
    }
  }

  /** Compact the transcript before the turn when it crosses the context threshold. */
  private async maybeCompactHistory(): Promise<void> {
    if (!this.compactor) return;
    const messages = this.agent.state.messages;
    if (messages.length === 0) return;
    if (!this.compactor.shouldCompact(this.compactor.estimate(messages))) return;
    let compacted: AgentMessage[] | undefined;
    try {
      compacted = await this.compactor.compact(messages);
    } catch (error) {
      console.warn('history compaction failed; truncating instead', error);
      compacted = undefined;
    }
    if (!compacted) {
      const content = '历史摘要生成失败，部分早期上下文已截断。原始事件仍可在 Console 查询。';
      if (this.current) this.emit({ type: 'context_note', runId: this.current.runId, content });
      compacted = [
        { role: 'user', content: `<system_note>${content}</system_note>`, timestamp: this.now() },
        ...(this.compactor.fallback?.(messages) ??
          keepRecentMessages(messages, FALLBACK_KEEP_RECENT_MESSAGES)),
      ];
    }
    if (this.afterCompaction) {
      try {
        compacted = await this.afterCompaction(compacted);
      } catch (error) {
        console.warn('compaction follow-up failed; keeping the compacted history as is', error);
      }
    }
    this.agent.state.messages = compacted;
    const keep = retainedCount(messages, compacted);
    this.journal?.compaction(compacted.slice(0, compacted.length - keep), keep);
  }

  private completeCurrent(): void {
    if (this.timedOut) {
      this.forwarder.failRun(`turn timed out`, 'timeout');
    } else if (this.abortedCurrent && !this.forwarder.failed) {
      this.forwarder.failRun('turn aborted', 'aborted');
    } else {
      this.forwarder.completeRun();
    }
  }

  private armTimeout(turn: QueuedTurn): void {
    if (!turn.timeoutSeconds) return;
    this.timeoutTimer = setTimeout(() => {
      this.timedOut = true;
      this.slotWait?.abort();
      this.agent.abort();
    }, turn.timeoutSeconds * 1000);
    this.timeoutTimer.unref();
  }

  private clearTimeout(): void {
    if (this.timeoutTimer) clearTimeout(this.timeoutTimer);
    this.timeoutTimer = undefined;
  }
}
