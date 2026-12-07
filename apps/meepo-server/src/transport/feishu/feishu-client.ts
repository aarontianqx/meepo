import * as lark from '@larksuiteoapi/node-sdk';

import type { FeishuConfig } from '../../config.js';
import { botAuthorName } from '../../domain/im/bot-author.js';
import type { MainStreamMessage } from '../../domain/im/main-stream-context.js';
import { parsePostContent } from './post-content.js';

const USER_NAME_TTL_MS = 60 * 60 * 1000;
const USER_NAME_MISS_TTL_MS = 5 * 60 * 1000;
const MAX_RECENT_MESSAGE_PAGES = 20;
const MAX_MAIN_STREAM_PAGES = 3;
export const IMAGE_PLACEHOLDER = '[图片]';
export const CARD_PLACEHOLDER = '[卡片消息]';

export interface ReplyResult {
  messageId: string;
  threadId?: string;
  /** Card entity of an interactive reply, when the lookup resolved it */
  cardId?: string;
}

/** Raw `im.message.receive_v1` event, reduced to the fields the gateway reads. */
export interface FeishuMessageEvent {
  sender?: {
    sender_id?: { open_id?: string; user_id?: string; union_id?: string };
    sender_type?: string;
  };
  message: {
    message_id: string;
    chat_id: string;
    chat_type: string;
    thread_id?: string;
    root_id?: string;
    parent_id?: string;
    message_type: string;
    content: string;
    /** Epoch ms, as a string */
    create_time?: string;
    mentions?: { key: string; name?: string; id?: { open_id?: string } }[];
  };
}

/** A message in a thread's history, reduced for transcript seeding. */
export interface ThreadHistoryMessage {
  messageId: string;
  authorName: string;
  content: string;
  timestamp: number;
  /** Posted by this app itself (as opposed to a person or another app's bot). */
  isSelf: boolean;
}

/** Raw `card.action.trigger` event, reduced to the fields the handler reads. */
export interface FeishuCardActionEvent {
  operator?: { open_id?: string };
  action?: {
    tag?: string;
    value?: Record<string, string>;
    /** Fields of a submitted card form; a multi-select holds an array. */
    form_value?: Record<string, string | string[]>;
  };
}

/** What a card callback answers with: a short notice shown to the person who clicked. */
export interface CardActionResponse {
  toast: { type: 'info' | 'success' | 'warning' | 'error'; content: string };
}

/**
 * Narrow port over the Feishu OpenAPI surface used by the gateway and the
 * card streamer. Implemented by the lark SDK adapter; faked in tests.
 */
export interface FeishuClient {
  findReply?(input: {
    chatId: string;
    threadId?: string;
    parentId: string;
    since: number;
    cardId?: string;
    text?: string;
    /** Match the first card this app replied with under `parentId`, whatever its entity */
    anyCard?: boolean;
  }): Promise<ReplyResult | undefined>;
  replyText(
    messageId: string,
    text: string,
    opts?: { replyInThread?: boolean; uuid?: string }
  ): Promise<ReplyResult>;
  replyCard(
    messageId: string,
    cardId: string,
    opts?: { replyInThread?: boolean; uuid?: string }
  ): Promise<ReplyResult>;
  createCard(cardJson: string): Promise<string>;
  updateCard(cardId: string, cardJson: string, sequence: number, uuid: string): Promise<void>;
  updateCardSettings(cardId: string, settings: string, sequence: number): Promise<void>;
  listThreadMessages(threadId: string, limit?: number): Promise<ThreadHistoryMessage[]>;
  getChatName(chatId: string): Promise<string>;
  getMessage?(
    messageId: string
  ): Promise<{ sender: string; text: string; chatId: string; imageKeys: string[] } | undefined>;
  /**
   * Main-stream messages of a group created in `[since, before)` (epoch ms), oldest first: no
   * thread replies and no messages from this app itself. Stops once more than `limit` are found;
   * `moreAvailable` says it stopped with more messages inside the window.
   */
  listMainStreamMessages?(
    chatId: string,
    range: { since: number; before: number; excludeMessageId: string; limit: number }
  ): Promise<{ messages: MainStreamMessage[]; moreAvailable: boolean }>;
  /** Group messages created since `since` (epoch ms), oldest first, shaped like live events. */
  listRecentMessages?(chatId: string, since: number): Promise<FeishuMessageEvent[]>;
  /** Display name of a user by open_id; the open_id itself when it cannot be resolved. */
  getUserName?(openId: string): Promise<string>;
}

/** lark.Client adapter for {@link FeishuClient}. */
export class LarkFeishuClient implements FeishuClient {
  private readonly chatNames = new Map<string, string>();
  private readonly userNames = new Map<string, { name: string; expiresAt: number }>();

  constructor(
    private readonly client: lark.Client,
    /** This app's id: the sender id of its own messages in listings. */
    private readonly appId: string
  ) {}

  async findReply(input: {
    chatId: string;
    threadId?: string;
    parentId: string;
    since: number;
    cardId?: string;
    text?: string;
    anyCard?: boolean;
  }): Promise<ReplyResult | undefined> {
    let pageToken: string | undefined;
    do {
      const response = await this.client.im.v1.message.list({
        params: {
          container_id_type: input.threadId ? 'thread' : 'chat',
          container_id: input.threadId ?? input.chatId,
          start_time: String(Math.floor(input.since / 1000) - 60),
          sort_type: 'ByCreateTimeAsc',
          page_size: 50,
          page_token: pageToken,
        },
      });
      if (response.code)
        throw new Error(`Outbound reconciliation failed: ${response.code} ${response.msg}`);
      for (const message of response.data?.items ?? []) {
        if (
          message.sender?.sender_type !== 'app' ||
          message.sender.id !== this.client.appId ||
          message.deleted
        )
          continue;
        const wantsCard = input.cardId !== undefined || input.anyCard;
        if (
          wantsCard &&
          message.msg_type === 'interactive' &&
          message.message_id &&
          (!input.anyCard || message.parent_id === input.parentId)
        ) {
          const converted = await this.client.cardkit.v1.card.idConvert({
            data: { message_id: message.message_id },
          });
          if (converted.code)
            throw new Error(`Card reconciliation failed: ${converted.code} ${converted.msg}`);
          const cardId = converted.data?.card_id;
          if (cardId && (input.anyCard || cardId === input.cardId))
            return { messageId: message.message_id, threadId: message.thread_id, cardId };
        }
        if (
          input.text !== undefined &&
          message.msg_type === 'text' &&
          message.parent_id === input.parentId
        ) {
          const body = JSON.parse(message.body?.content ?? '{}') as { text?: string };
          if (body.text === input.text)
            return { messageId: message.message_id ?? '', threadId: message.thread_id };
        }
      }
      pageToken = response.data?.has_more ? response.data.page_token : undefined;
    } while (pageToken);
    return undefined;
  }

  async replyText(
    messageId: string,
    text: string,
    opts?: { replyInThread?: boolean; uuid?: string }
  ): Promise<ReplyResult> {
    const res = await this.client.im.v1.message.reply({
      path: { message_id: messageId },
      data: {
        content: JSON.stringify({ text }),
        msg_type: 'text',
        reply_in_thread: opts?.replyInThread,
        uuid: opts?.uuid,
      },
    });
    if (res.code) throw new Error(`im message.reply failed: ${res.code} ${res.msg}`);
    return { messageId: res.data?.message_id ?? '', threadId: res.data?.thread_id };
  }

  async sendText(
    receiveId: string,
    text: string,
    opts?: { receiveIdType?: 'chat_id' | 'open_id'; uuid?: string }
  ): Promise<ReplyResult> {
    const res = await this.client.im.v1.message.create({
      params: { receive_id_type: opts?.receiveIdType ?? 'chat_id' },
      data: {
        receive_id: receiveId,
        msg_type: 'text',
        content: JSON.stringify({ text }),
        uuid: opts?.uuid,
      },
    });
    if (res.code) throw new Error(`im message.create failed: ${res.code} ${res.msg}`);
    return { messageId: res.data?.message_id ?? '', threadId: res.data?.thread_id };
  }

  async replyCard(
    messageId: string,
    cardId: string,
    opts?: { replyInThread?: boolean; uuid?: string }
  ): Promise<ReplyResult> {
    const res = await this.client.im.v1.message.reply({
      path: { message_id: messageId },
      data: {
        msg_type: 'interactive',
        content: JSON.stringify({ type: 'card', data: { card_id: cardId } }),
        reply_in_thread: opts?.replyInThread,
        uuid: opts?.uuid,
      },
    });
    if (res.code) throw new Error(`im message.reply (card) failed: ${res.code} ${res.msg}`);
    return { messageId: res.data?.message_id ?? '', threadId: res.data?.thread_id };
  }

  async createCard(cardJson: string): Promise<string> {
    const res = await this.client.cardkit.v1.card.create({
      data: { type: 'card_json', data: cardJson },
    });
    if (res.code || !res.data?.card_id) {
      throw new Error(`cardkit card.create failed: ${res.code} ${res.msg}`);
    }
    return res.data.card_id;
  }

  async updateCard(
    cardId: string,
    cardJson: string,
    sequence: number,
    uuid: string
  ): Promise<void> {
    const res = await this.client.cardkit.v1.card.update({
      path: { card_id: cardId },
      data: { card: { type: 'card_json', data: cardJson }, sequence, uuid },
    });
    if (res.code) throw new Error(`cardkit card.update failed: ${res.code} ${res.msg}`);
  }

  async updateCardSettings(cardId: string, settings: string, sequence: number): Promise<void> {
    const res = await this.client.cardkit.v1.card.settings({
      path: { card_id: cardId },
      data: { settings, sequence },
    });
    if (res.code) throw new Error(`cardkit settings failed: ${res.code} ${res.msg}`);
  }

  async listThreadMessages(threadId: string, limit = 50): Promise<ThreadHistoryMessage[]> {
    const res = await this.client.im.v1.message.list({
      params: {
        container_id_type: 'thread',
        container_id: threadId,
        page_size: Math.min(limit, 50),
        sort_type: 'ByCreateTimeAsc',
      },
    });
    if (res.code) throw new Error(`im message.list failed: ${res.code} ${res.msg}`);
    const items = res.data?.items ?? [];
    const out: ThreadHistoryMessage[] = [];
    for (const item of items.slice(-limit)) {
      const content = messageText(item);
      if (!content.trim()) continue;
      const senderId = item.sender?.id;
      const isApp = item.sender?.sender_type === 'app';
      out.push({
        messageId: item.message_id ?? '',
        authorName: !senderId
          ? 'unknown'
          : isApp
            ? botAuthorName(senderId)
            : await this.getUserName(senderId),
        content: content.trim(),
        timestamp: Number(item.create_time ?? 0) || Date.now(),
        isSelf: isApp && senderId === this.appId,
      });
    }
    return out;
  }

  async getMessage(
    messageId: string
  ): Promise<{ sender: string; text: string; chatId: string; imageKeys: string[] } | undefined> {
    const res = await this.client.im.v1.message.get({ path: { message_id: messageId } });
    if (res.code) return undefined;
    const item = res.data?.items?.[0];
    const body = item && readableBody(item);
    if (!item || !body) return undefined;
    const senderId = item.sender?.id;
    return {
      sender:
        senderId && item.sender?.sender_type !== 'app'
          ? await this.getUserName(senderId)
          : (senderId ?? 'unknown'),
      text: body.text,
      chatId: item.chat_id ?? '',
      imageKeys: body.imageKeys,
    };
  }

  async listMainStreamMessages(
    chatId: string,
    range: { since: number; before: number; excludeMessageId: string; limit: number }
  ): Promise<{ messages: MainStreamMessage[]; moreAvailable: boolean }> {
    const newestFirst: MainStreamMessage[] = [];
    let pageToken: string | undefined;
    let moreAvailable = false;
    for (let page = 0; page < MAX_MAIN_STREAM_PAGES; page++) {
      const res = await this.client.im.v1.message.list({
        params: {
          container_id_type: 'chat',
          container_id: chatId,
          start_time: String(Math.floor(range.since / 1000)),
          end_time: String(Math.ceil(range.before / 1000)),
          sort_type: 'ByCreateTimeDesc',
          page_size: 50,
          page_token: pageToken,
        },
      });
      if (res.code) throw new Error(`im message.list failed: ${res.code} ${res.msg}`);
      for (const item of res.data?.items ?? []) {
        const timestamp = Number(item.create_time ?? 0);
        if (
          !item.message_id ||
          item.message_id === range.excludeMessageId ||
          item.deleted ||
          !item.sender?.id ||
          (item.sender.sender_type === 'app' && item.sender.id === this.appId) ||
          // A reply inside a thread belongs to that thread's own session.
          (item.thread_id && item.root_id) ||
          timestamp >= range.before ||
          timestamp < range.since
        )
          continue;
        newestFirst.push({
          messageId: item.message_id,
          // Other apps' bots are listed by app id: their open_id and name are not available here.
          authorName:
            item.sender.sender_type === 'app'
              ? botAuthorName(item.sender.id)
              : await this.getUserName(item.sender.id),
          authorOpenId: item.sender.id,
          content: contextContent(item),
          timestamp,
          hasThread: Boolean(item.thread_id),
          mentionedOpenIds: (item.mentions ?? []).map((mention) => mention.id),
        });
      }
      if (
        newestFirst.length > range.limit ||
        (res.data?.has_more && page === MAX_MAIN_STREAM_PAGES - 1)
      ) {
        moreAvailable = true;
        break;
      }
      if (!res.data?.has_more) break;
      pageToken = res.data.page_token;
    }
    return { messages: newestFirst.reverse(), moreAvailable };
  }

  async listRecentMessages(chatId: string, since: number): Promise<FeishuMessageEvent[]> {
    const events: FeishuMessageEvent[] = [];
    let pageToken: string | undefined;
    for (let page = 0; page < MAX_RECENT_MESSAGE_PAGES; page++) {
      const res = await this.client.im.v1.message.list({
        params: {
          container_id_type: 'chat',
          container_id: chatId,
          start_time: String(Math.floor(since / 1000)),
          sort_type: 'ByCreateTimeAsc',
          page_size: 50,
          page_token: pageToken,
        },
      });
      if (res.code) throw new Error(`im message.list failed: ${res.code} ${res.msg}`);
      for (const item of res.data?.items ?? []) {
        if (item.deleted || !item.message_id || !item.msg_type || !item.sender?.id) continue;
        events.push({
          sender: { sender_id: { open_id: item.sender.id }, sender_type: item.sender.sender_type },
          message: {
            message_id: item.message_id,
            chat_id: chatId,
            chat_type: 'group',
            thread_id: item.thread_id,
            root_id: item.root_id,
            parent_id: item.parent_id,
            message_type: item.msg_type,
            content: item.body?.content ?? '',
            create_time: item.create_time,
            mentions: item.mentions?.map((m) => ({
              key: m.key,
              name: m.name,
              id: { open_id: m.id },
            })),
          },
        });
      }
      if (!res.data?.has_more) break;
      pageToken = res.data.page_token;
    }
    return events;
  }

  /** Resolves a user's display name (needs the contact read scope); caches misses briefly. */
  async getUserName(openId: string): Promise<string> {
    const cached = this.userNames.get(openId);
    if (cached && cached.expiresAt > Date.now()) return cached.name;
    let name: string | undefined;
    try {
      const res = await this.client.contact.v3.user.get({
        path: { user_id: openId },
        params: { user_id_type: 'open_id' },
      });
      name = res.data?.user?.name || undefined;
    } catch {
      // Missing scope or user outside the app's visibility: keep the open_id.
    }
    this.userNames.set(openId, {
      name: name ?? openId,
      expiresAt: Date.now() + (name ? USER_NAME_TTL_MS : USER_NAME_MISS_TTL_MS),
    });
    return name ?? openId;
  }

  /** Resolves a chat's display name with a small in-process cache (falls back to the id). */
  async getChatName(chatId: string): Promise<string> {
    const cached = this.chatNames.get(chatId);
    if (cached) return cached;
    try {
      const res = await this.client.im.v1.chat.get({ path: { chat_id: chatId } });
      const name = res.data?.name || chatId;
      this.chatNames.set(chatId, name);
      return name;
    } catch {
      return chatId;
    }
  }
}

export function createLarkClient(config: FeishuConfig): lark.Client {
  return new lark.Client({
    appId: config.appId,
    appSecret: config.appSecret,
    appType: lark.AppType.SelfBuild,
    domain: lark.Domain.Feishu,
  });
}

/** Fetches and caches the bot's own open_id (used to detect @mentions of the bot). */
export async function fetchBotOpenId(client: lark.Client): Promise<string> {
  const res = await client.request<{
    bot?: { open_id?: string };
    data?: { bot?: { open_id?: string } };
  }>({
    method: 'GET',
    url: '/open-apis/bot/v3/info',
  });
  const openId = res?.bot?.open_id ?? res?.data?.bot?.open_id;
  if (!openId) throw new Error('bot/v3/info returned no open_id');
  return openId;
}

/** Starts the WS long connection; events are forwarded to `onEvent`. */
export function startFeishuWs(
  config: FeishuConfig,
  onEvent: (event: FeishuMessageEvent) => Promise<void>,
  onCardAction?: (event: FeishuCardActionEvent) => Promise<CardActionResponse | undefined>
): lark.WSClient {
  const wsClient = new lark.WSClient({
    appId: config.appId,
    appSecret: config.appSecret,
    domain: lark.Domain.Feishu,
    loggerLevel: lark.LoggerLevel.info,
  });
  const eventDispatcher = new lark.EventDispatcher({}).register({
    'im.message.receive_v1': async (data: unknown) => {
      await onEvent(data as FeishuMessageEvent);
    },
    'card.action.trigger': async (data: unknown) => {
      return onCardAction?.(data as FeishuCardActionEvent);
    },
  });
  wsClient.start({ eventDispatcher });
  return wsClient;
}

export interface ReadableItem {
  msg_type?: string;
  body?: { content?: string };
  mentions?: { key: string; name: string }[];
}

/**
 * Text and image keys of a fetched `text`, `post` or `image` message, with mention keys replaced
 * by names; undefined for other types and malformed bodies.
 */
export function readableBody(
  item: ReadableItem
): { text: string; imageKeys: string[] } | undefined {
  let content: { text?: string; image_key?: string };
  try {
    content = JSON.parse(item.body?.content ?? '{}') as { text?: string; image_key?: string };
  } catch {
    return undefined;
  }
  if (item.msg_type === 'image')
    return typeof content.image_key === 'string' && content.image_key
      ? { text: '', imageKeys: [content.image_key] }
      : undefined;
  if (item.msg_type !== 'text' && item.msg_type !== 'post') return undefined;
  const post = item.msg_type === 'post' ? parsePostContent(content) : undefined;
  let text = post ? post.text : (content.text ?? '');
  for (const mention of item.mentions ?? []) {
    text = text.split(mention.key).join(mention.name ? `@${mention.name}` : mention.key);
  }
  return { text, imageKeys: post?.imageKeys ?? [] };
}

/** Plain text of a fetched `text` or `post` message with mention keys replaced by names; '' for anything else. */
export function messageText(item: ReadableItem): string {
  return readableBody(item)?.text ?? '';
}

/** One line of context for a message: its text, with images and unreadable types as placeholders. */
function contextContent(item: ReadableItem): string {
  // A card's text is not readable through the API (streaming cards return an upgrade notice).
  if (item.msg_type === 'interactive') return CARD_PLACEHOLDER;
  const body = readableBody(item);
  if (!body) return `[${item.msg_type ?? 'unknown'}]`;
  return [body.text.trim(), ...body.imageKeys.map(() => IMAGE_PLACEHOLDER)]
    .filter(Boolean)
    .join(' ');
}
