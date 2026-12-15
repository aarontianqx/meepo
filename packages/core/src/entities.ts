/**
 * Domain entity models for Meepo
 */

/** Normalized user identity, resolved from the auth layer */
export interface UserIdentity {
  userId: string;
  displayName: string;
  email?: string;
}

export type SpaceRole = 'owner' | 'operator';

/**
 * A space's model selection: an optional registry reference plus an optional effort override.
 * Without `modelId` the space follows the registry default model.
 */
export interface SpaceModelRef {
  modelId?: string;
  thinkingLevel?: 'low' | 'high' | 'max';
}

/** Space membership: the only authorization data Meepo owns */
export interface SpaceMember {
  spaceId: string;
  userId: string;
  role: SpaceRole;
  createdAt: number;
}

/**
 * Pre-shared credential authorizing a worker to serve specific spaces.
 * Issued by a space member; presented by the worker at registration time.
 */
export interface WorkerEnrollmentToken {
  revokedAt?: number;
  workerId?: string;
  id: string;
  spaceIds: string[];
  issuedByUserId: string;
  label?: string;
  /** Secret value the worker presents; only stored server-side */
  token: string;
  expiresAt?: number;
  createdAt: number;
  lastUsedAt?: number;
}

/** Sovereign workspace boundary */
export interface Space {
  promptPreset?: 'general' | 'coding';
  id: string;
  name: string;
  description?: string;
  /** How the agent should work in this space; frozen into each session's identity at creation */
  instructions?: string;
  /** Optional repository hint included in prompt context; never auto-cloned */
  repoUrl: string;
  defaultBranch: string;
  /** Worker hosting this space's main sessions; unset until the first enrolled worker registers */
  boundWorkerId?: string;
  /** IANA timezone defaulting schedule timing rules */
  timezone: string;
  /** Model registry reference and optional reasoning-effort override */
  model?: SpaceModelRef;
  /** Display projection of bound group chats; ChannelRegistry is the routing authority */
  boundChatIds: string[];
  requiredTags: string[];
  /** Legacy flat-text field retained for storage compatibility; structured MemoryEntry is authoritative */
  longTermMemory: string;
  createdAt: number;
  updatedAt: number;
}

/** Worker node metadata */
export interface WorkerNode {
  id: string;
  /** Spaces this worker is authorized to serve (resolved from its enrollment token) */
  spaceIds: string[];
  hostname: string;
  tags: string[];
  maxSlots: number;
  activeSlots: number;
  status: 'online' | 'busy' | 'offline';
  lastHeartbeatAt: number;
  version: string;
}

/** Ticket entity for async background tasks */
export interface Ticket {
  /** Start of the most recent pending interval; preserved outside pending. */
  pendingSince: number;
  idempotent?: boolean;
  attempt?: number;
  terminalReason?: string;
  id: string;
  spaceId: string;
  title: string;
  objective: string;
  contextSummary?: string;
  requiredTags: string[];
  /** Session the result reports back to, when the ticket was created from one */
  originSessionId?: string;
  status:
    'pending' | 'claimed' | 'running' | 'completed' | 'failed' | 'cancelled' | 'manual_review';
  assignedWorkerId?: string;
  result?: {
    branch?: string;
    prUrl?: string;
    commitSha?: string;
    summary: string;
  };
  createdAt: number;
  updatedAt: number;
  completedAt?: number;
}

/**
 * Session kind: `main` sessions are long-lived main-flow conversations
 * (private chat, group main window); `thread` sessions are thread-bound
 * task conversations pinned to their dispatch target.
 */
export type SessionKind = 'main' | 'thread';

/** Session descriptor mapped to a Feishu window */
export interface Session {
  channelId?: string;
  windowId?: string;
  id: string;
  spaceId: string;
  kind: SessionKind;
  chatId: string;
  threadId: string;
  /** Feishu root message used as the reply anchor for thread messages */
  anchorMessageId?: string;
  /** Card entity that created this thread; the first run streams into it (see `claimPrewarmCard`) */
  prewarmCardId?: string;
  /** Worker this session is pinned to */
  boundWorkerId?: string;
  status: 'active' | 'idle' | 'closed';
  createdAt: number;
  lastActiveAt: number;
}

/** One choice of a {@link Question}. */
export interface QuestionOption {
  label: string;
  description?: string;
}

/**
 * Terminal states of a question. `superseded` means a user message or a newer question made it
 * moot; `cancelled` means its session ended.
 */
export type QuestionStatus = 'open' | 'answered' | 'expired' | 'superseded' | 'cancelled';

/** What a person submitted for a question. */
export interface QuestionAnswer {
  /** Labels of the chosen options. */
  selected: string[];
  /** Free text, when the question allows it. */
  other?: string;
  answeredByOpenId: string;
  answeredBy: string;
  answeredAt: number;
}

/** A structured question an agent put to the people in its window (`AskUserQuestion`). */
export interface Question {
  id: string;
  sessionId: string;
  /** The run that asked. */
  runId: string;
  idempotencyKey: string;
  prompt: string;
  options: QuestionOption[];
  multiSelect: boolean;
  allowOther: boolean;
  status: QuestionStatus;
  createdAt: number;
  expiresAt: number;
  resolvedAt?: number;
  answer?: QuestionAnswer;
  /** The platform card showing the question, and the message that carries it. */
  cardId: string;
  cardMessageId: string;
}

/** Timing rule of a schedule: one-shot (`at`) or recurring (`cron`) */
export type ScheduleTiming =
  { kind: 'at'; at: number } | { kind: 'cron'; expression: string; timezone?: string };

/** What a schedule produces at fire time */
export type ScheduleAction =
  | {
      kind: 'create_ticket';
      objective: string;
      contextSummary?: string;
      requiredTags?: string[];
      /** Session the resulting ticket reports back to, when created from one */
      originSessionId?: string;
    }
  | { kind: 'resume_session'; sessionId: string; prompt: string };

export type ScheduleStatus = 'active' | 'done' | 'deleted';

/**
 * The single scheduling entity: when work gets produced.
 * `create_ticket` fires into a new ticket; `resume_session` fires a turn
 * in an existing session (with a 7-day staleness TTL).
 */
export interface Schedule {
  id: string;
  spaceId: string;
  timing: ScheduleTiming;
  action: ScheduleAction;
  status: ScheduleStatus;
  createdByUserId: string;
  createdAt: number;
  lastFiredAt?: number;
}

export type RunStatus =
  'queued' | 'dispatched' | 'running' | 'completed' | 'failed' | 'merged' | 'dropped';

export function isTerminalRun(status: RunStatus): boolean {
  return ['completed', 'failed', 'merged', 'dropped'].includes(status);
}

/** One execution attempt of a ticket or a session turn */
export interface Run {
  id: string;
  work:
    | { kind: 'ticket'; ticketId: string }
    | { kind: 'turn'; turnRef: { sessionId: string; sourceId: string } };
  attempt: number;
  /** Raised each time the run is handed out again before it started; sent by the Rust server. */
  dispatchEpoch?: number;
  /** Highest durable event sequence of the run; sent by the Rust server. */
  ackedSeq?: number;
  leaseExpiresAt?: number;
  terminalReason?: string;
  lastClientSeq?: number;
  mergedIntoRunId?: string;
  mergedSourceIds?: string[];
  initiatorIds?: string[];
  usage?: { inputTokens: number; outputTokens: number; costUsd?: number };
  workerId?: string;
  status: RunStatus;
  createdAt: number;
  startedAt?: number;
  completedAt?: number;
}
