import type { Session } from '@meepo/core';

export interface SessionRepository {
  save(session: Session, expected?: Pick<Session, 'status' | 'boundWorkerId'>): Promise<void>;
  getById(id: string): Promise<Session | undefined>;
  getByThread(
    spaceId: string,
    chatId: string,
    threadId: string,
    channelId?: string
  ): Promise<Session | undefined>;
  listBySpace(spaceId: string): Promise<Session[]>;
  /** Atomically returns and clears the session's prewarm card id. */
  claimPrewarmCard(id: string): Promise<string | undefined>;
}
