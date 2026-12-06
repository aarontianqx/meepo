import type { CanonicalEvent, TranscriptMessage } from '@meepo/protocol';

/** A message the bot posted on its own initiative (`ImSend`), kept for retries and window seeding. */
export interface ImOutboundMessage {
  /** Retry key supplied by the caller; one message per key. */
  idempotencyKey: string;
  channelId: string;
  chatId: string;
  /** The session's `threadId`: a thread id, `_group` for a group main stream, or a user's open_id. */
  subId: string;
  /** The platform's id of the posted message. */
  externalMessageId: string;
  /** Speaker name the target agent sees. */
  author: string;
  text: string;
  createdAt: number;
}

export interface ImOutboundWindow {
  channelId: string;
  chatId: string;
  subId: string;
}

/** The transcript record that tells an agent a bot message was posted in its window. */
export function outboundTranscriptMessage(message: ImOutboundMessage): TranscriptMessage {
  return {
    externalMessageId: message.externalMessageId,
    role: 'user',
    author: message.author,
    content: message.text,
    sentAt: message.createdAt,
    timestamp: message.createdAt,
  };
}

/**
 * Storage for `ImSend` messages. A message is recorded only after the platform accepted it, so a
 * failed send leaves no trace in any transcript.
 */
export interface ImOutboundRepository {
  getByIdempotencyKey(key: string): Promise<ImOutboundMessage | undefined>;

  /**
   * Stores `message`; with `deliverTo`, also appends it to that session's transcript in the same
   * transaction. Returns the appended event.
   */
  TxRecord(message: ImOutboundMessage, deliverTo?: string): CanonicalEvent | undefined;

  /**
   * Appends every message posted into `window` while it had no session to the new session's
   * transcript, once. Returns the appended events.
   */
  TxDeliverBacklog(window: ImOutboundWindow, sessionId: string): CanonicalEvent[];
}
