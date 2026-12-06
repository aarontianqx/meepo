import { appendFileSync, existsSync } from 'node:fs';
import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

import type { AgentMessage } from '@earendil-works/pi-agent-core';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';

import { SessionJournal } from '../journal.js';

const user = (content: string): AgentMessage => ({ role: 'user', content, timestamp: 0 });

describe('SessionJournal', () => {
  let dir: string;

  beforeEach(async () => {
    dir = await mkdtemp(join(tmpdir(), 'meepo-journal-test-'));
  });

  afterEach(async () => {
    await rm(dir, { recursive: true, force: true });
  });

  it('has nothing to replay before the first write', async () => {
    expect(await new SessionJournal(dir, 's1').replay()).toBeUndefined();
  });

  it('replays messages and history in order with the seqs and runs they cover', async () => {
    const journal = new SessionJournal(dir, 's1');
    journal.history([user('base')], [1, 2]);
    journal.message('r1', user('hi'), [5]);
    journal.message('r1', user('steered'));
    journal.message(undefined, user('no run'));

    const replay = await new SessionJournal(dir, 's1').replay();
    expect(replay?.messages.map((m) => (m as { content: string }).content)).toEqual([
      'base',
      'hi',
      'steered',
      'no run',
    ]);
    expect(replay?.maxSeq).toBe(5);
    expect([...(replay?.runIds ?? [])]).toEqual(['r1']);
  });

  it('replays a compaction as the head plus the last messages it kept', async () => {
    const journal = new SessionJournal(dir, 's1');
    for (const text of ['a', 'b', 'c', 'd']) journal.message('r1', user(text));
    journal.compaction([user('summary')], 2);
    journal.message('r2', user('e'));

    const replay = await journal.replay();
    expect(replay?.messages.map((m) => (m as { content: string }).content)).toEqual([
      'summary',
      'c',
      'd',
      'e',
    ]);
  });

  it('skips a torn last line and entries it does not understand', async () => {
    const journal = new SessionJournal(dir, 's1');
    journal.message('r1', user('ok'));
    const file = join(dir, 's1.jsonl');
    appendFileSync(file, '{"v":2,"kind":"message","message":{}}\n');
    appendFileSync(file, '{"v":1,"kind":"future"}\n');
    appendFileSync(file, '{"v":1,"kind":"mess');

    const replay = await journal.replay();
    expect(replay?.messages).toEqual([user('ok')]);
  });

  it('forgets everything on reset', async () => {
    const journal = new SessionJournal(dir, 's1');
    journal.message('r1', user('ok'));
    journal.reset();
    expect(existsSync(join(dir, 's1.jsonl'))).toBe(false);
    expect(await journal.replay()).toBeUndefined();
  });

  it('refuses session ids that are not safe file names', () => {
    expect(() => new SessionJournal(dir, '../escape')).toThrow('Invalid session id');
  });
});
