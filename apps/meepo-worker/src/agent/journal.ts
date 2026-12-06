// Append-only local record of the exact context a session's agent holds, so a cold start resumes it verbatim.
import { appendFileSync, mkdirSync, rmSync } from 'node:fs';
import { readFile } from 'node:fs/promises';
import { dirname, join } from 'node:path';

import type { AgentMessage } from '@earendil-works/pi-agent-core';

const JOURNAL_VERSION = 1;
const SESSION_ID = /^[a-zA-Z0-9_-]+$/;

/** One line of the journal; replaying the lines in order yields the agent's message list. */
type JournalEntry =
  /** A message pi appended to the context, exactly as sent to or received from the model. */
  | { v: 1; kind: 'message'; runId?: string; message: AgentMessage; seqs?: number[] }
  /** Messages rebuilt from transcript events (cold-start base, tail, or `context.append`). */
  | { v: 1; kind: 'history'; messages: AgentMessage[]; seqs: number[] }
  /** A compaction: the context became `head` plus the last `keep` messages it had before. */
  | { v: 1; kind: 'compaction'; head: AgentMessage[]; keep: number };

/** What a journal write needs from its owner; the runner depends on this, not on files. */
export interface RunnerJournal {
  message(runId: string | undefined, message: AgentMessage, seqs?: number[]): void;
  history(messages: AgentMessage[], seqs: number[]): void;
  compaction(head: AgentMessage[], keep: number): void;
}

/** The context a journal rebuilds, with what it already accounts for in the transcript. */
export interface JournalReplay {
  messages: AgentMessage[];
  /** Highest transcript `seq` of a user input or rebuilt event the journal contains. */
  maxSeq: number;
  /** Runs this worker executed; their transcript events are already in `messages`. */
  runIds: Set<string>;
}

/** The journal of one session, stored as `<dir>/<sessionId>.jsonl`. */
export class SessionJournal implements RunnerJournal {
  private readonly file: string;
  private ready = false;

  constructor(dir: string, sessionId: string) {
    // The id arrives on the wire and becomes a file name.
    if (!SESSION_ID.test(sessionId)) throw new Error(`Invalid session id: ${sessionId}`);
    this.file = join(dir, `${sessionId}.jsonl`);
  }

  message(runId: string | undefined, message: AgentMessage, seqs?: number[]): void {
    this.append({ v: JOURNAL_VERSION, kind: 'message', runId, message, seqs });
  }

  history(messages: AgentMessage[], seqs: number[]): void {
    this.append({ v: JOURNAL_VERSION, kind: 'history', messages, seqs });
  }

  compaction(head: AgentMessage[], keep: number): void {
    this.append({ v: JOURNAL_VERSION, kind: 'compaction', head, keep });
  }

  /** Rebuild the context from the file; undefined when it holds no usable entry. */
  async replay(): Promise<JournalReplay | undefined> {
    let source: string;
    try {
      source = await readFile(this.file, 'utf8');
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code === 'ENOENT') return undefined;
      throw error;
    }
    let messages: AgentMessage[] = [];
    let maxSeq = 0;
    let usable = false;
    const runIds = new Set<string>();
    for (const line of source.split('\n')) {
      const entry = parseEntry(line);
      if (!entry) continue;
      usable = true;
      if (entry.kind === 'message') {
        messages.push(entry.message);
        if (entry.runId) runIds.add(entry.runId);
        maxSeq = Math.max(maxSeq, ...(entry.seqs ?? []));
      } else if (entry.kind === 'history') {
        messages.push(...entry.messages);
        maxSeq = Math.max(maxSeq, ...entry.seqs);
      } else {
        messages = [...entry.head, ...messages.slice(Math.max(0, messages.length - entry.keep))];
      }
    }
    return usable ? { messages, maxSeq, runIds } : undefined;
  }

  /** Forget the recorded context; the session's next cold start rebuilds from the transcript. */
  reset(): void {
    rmSync(this.file, { force: true });
  }

  // A failed write must never stop the run: the journal only speeds and sharpens recovery.
  private append(entry: JournalEntry): void {
    try {
      if (!this.ready) {
        mkdirSync(dirname(this.file), { recursive: true });
        this.ready = true;
      }
      appendFileSync(this.file, `${JSON.stringify(entry)}\n`);
    } catch (error) {
      console.error('Session journal write failed', error);
    }
  }
}

// The file is disk input: a crash can leave a partial last line, and a newer worker may write kinds
// this one does not know.
function parseEntry(line: string): JournalEntry | undefined {
  if (!line) return undefined;
  try {
    const entry = JSON.parse(line) as JournalEntry;
    return entry.v === JOURNAL_VERSION &&
      (entry.kind === 'message' || entry.kind === 'history' || entry.kind === 'compaction')
      ? entry
      : undefined;
  } catch {
    return undefined;
  }
}
