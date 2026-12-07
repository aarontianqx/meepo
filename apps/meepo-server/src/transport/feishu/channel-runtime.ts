import { createHash } from 'node:crypto';
import type { Channel, ChannelService } from '../../domain/channels/channel-service.js';
import type { ImSendTarget } from '../../domain/outbound/im-send-service.js';
import type { QuestionCardTarget } from '../../domain/questions/question-service.js';
import type { StreamRenderHook } from '../../domain/sessions/stream-processor.js';
import type { SessionService } from '../../domain/sessions/session-service.js';

export interface ChannelConnection {
  stop(): void;
  render: StreamRenderHook;
  notify(sessionId: string, text: string): Promise<void>;
  sendText(target: ImSendTarget, text: string, uuid: string): Promise<{ messageId: string }>;
  /** Creates a card and replies with it under the target's anchor message. */
  postCard(
    target: QuestionCardTarget,
    cardJson: string,
    uuid: string
  ): Promise<{ cardId: string; messageId: string }>;
  updateCard(cardId: string, cardJson: string, sequence: number, uuid: string): Promise<void>;
}

/** Owns exactly one Feishu long connection per registered app. */
export class ChannelRuntime {
  private readonly live = new Map<string, { fingerprint: string; connection: ChannelConnection }>();
  private syncing?: Promise<void>;
  constructor(
    private readonly channels: ChannelService,
    private readonly sessions: SessionService,
    private readonly create: (channel: Channel) => Promise<ChannelConnection>,
    private readonly onError: (err: unknown) => void
  ) {}

  sync(): Promise<void> {
    if (this.syncing) return this.syncing;
    this.syncing = this.syncOnce().finally(() => {
      this.syncing = undefined;
    });
    return this.syncing;
  }
  private async syncOnce(): Promise<void> {
    const channels = this.channels.list();
    for (const [id, active] of this.live) {
      if (!channels.some((c) => c.id === id)) {
        active.connection.stop();
        this.live.delete(id);
      }
    }
    for (const channel of channels) {
      const fingerprint = createHash('sha256').update(JSON.stringify(channel)).digest('hex');
      const existing = this.live.get(channel.id);
      if (existing?.fingerprint === fingerprint) continue;
      existing?.connection.stop();
      this.live.delete(channel.id);
      try {
        this.live.set(channel.id, { fingerprint, connection: await this.create(channel) });
      } catch (error) {
        this.onError(error);
      }
    }
  }
  readonly render: StreamRenderHook = (event, ref) => {
    if (ref.kind !== 'session') return;
    void this.sessions
      .getSession(ref.sessionId)
      .then((session) => {
        if (session.channelId) this.live.get(session.channelId)?.connection.render(event, ref);
      })
      .catch(this.onError);
  };
  async notify(sessionId: string, text: string): Promise<void> {
    const session = await this.sessions.getSession(sessionId);
    if (session.channelId)
      await this.live.get(session.channelId)?.connection.notify(sessionId, text);
  }
  async sendText(
    channelId: string,
    target: ImSendTarget,
    text: string,
    uuid: string
  ): Promise<{ messageId: string }> {
    return this.online(channelId).sendText(target, text, uuid);
  }
  async postCard(
    channelId: string,
    target: QuestionCardTarget,
    cardJson: string,
    uuid: string
  ): Promise<{ cardId: string; messageId: string }> {
    return this.online(channelId).postCard(target, cardJson, uuid);
  }
  async updateCard(
    channelId: string,
    cardId: string,
    cardJson: string,
    sequence: number,
    uuid: string
  ): Promise<void> {
    await this.online(channelId).updateCard(cardId, cardJson, sequence, uuid);
  }
  private online(channelId: string): ChannelConnection {
    const live = this.live.get(channelId);
    if (!live) throw new Error(`Channel is not online: ${channelId}`);
    return live.connection;
  }
  stop(): void {
    for (const entry of this.live.values()) entry.connection.stop();
    this.live.clear();
  }
}
