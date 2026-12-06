import type { CanonicalEvent } from '@meepo/protocol';
import type { Database } from 'better-sqlite3';

import {
  outboundTranscriptMessage,
  type ImOutboundMessage,
  type ImOutboundRepository,
  type ImOutboundWindow,
} from '../../domain/outbound/im-outbound-repository.js';
import { MESSAGE_EVENT_TYPE } from '../../domain/sessions/transcript-service.js';
import type { SqliteSessionEventRepository } from './session-event-sqlite.js';

interface OutboundRow {
  idempotency_key: string;
  channel_id: string;
  chat_id: string;
  sub_id: string;
  external_message_id: string;
  author: string;
  text: string;
  created_at: number;
}

function rowToMessage(row: OutboundRow): ImOutboundMessage {
  return {
    idempotencyKey: row.idempotency_key,
    channelId: row.channel_id,
    chatId: row.chat_id,
    subId: row.sub_id,
    externalMessageId: row.external_message_id,
    author: row.author,
    text: row.text,
    createdAt: row.created_at,
  };
}

export class SqliteImOutboundRepository implements ImOutboundRepository {
  constructor(
    private readonly db: Database,
    private readonly events: SqliteSessionEventRepository
  ) {}

  async getByIdempotencyKey(key: string): Promise<ImOutboundMessage | undefined> {
    const row = this.db
      .prepare('SELECT * FROM im_outbound_messages WHERE idempotency_key=?')
      .get(key) as OutboundRow | undefined;
    return row ? rowToMessage(row) : undefined;
  }

  TxRecord(message: ImOutboundMessage, deliverTo?: string): CanonicalEvent | undefined {
    return this.db.transaction(() => {
      this.db
        .prepare(
          `INSERT INTO im_outbound_messages (
             idempotency_key, channel_id, chat_id, sub_id, external_message_id, author, text,
             created_at, delivered_session_id
           ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)`
        )
        .run(
          message.idempotencyKey,
          message.channelId,
          message.chatId,
          message.subId,
          message.externalMessageId,
          message.author,
          message.text,
          message.createdAt,
          deliverTo ?? null
        );
      return deliverTo ? this.appendTo(deliverTo, message) : undefined;
    })();
  }

  TxDeliverBacklog(window: ImOutboundWindow, sessionId: string): CanonicalEvent[] {
    return this.db.transaction(() => {
      const rows = this.db
        .prepare(
          `UPDATE im_outbound_messages SET delivered_session_id=?
           WHERE channel_id=? AND chat_id=? AND sub_id=? AND delivered_session_id IS NULL
           RETURNING *`
        )
        .all(sessionId, window.channelId, window.chatId, window.subId) as OutboundRow[];
      return rows
        .map(rowToMessage)
        .sort((a, b) => a.createdAt - b.createdAt)
        .map((message) => this.appendTo(sessionId, message));
    })();
  }

  private appendTo(sessionId: string, message: ImOutboundMessage): CanonicalEvent {
    const { seq, type, payload, timestamp } = this.events.appendSync(
      sessionId,
      MESSAGE_EVENT_TYPE,
      outboundTranscriptMessage(message),
      message.createdAt
    );
    return { seq, type, payload, timestamp };
  }
}
