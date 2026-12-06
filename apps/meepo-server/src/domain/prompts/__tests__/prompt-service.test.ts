import type { Space } from '@meepo/core';
import { describe, expect, it } from 'vitest';

import { MemorySessionEventRepository } from '../../../store/memory/session-event-memory.js';
import { MemorySessionRepository } from '../../../store/memory/session-memory.js';
import { MemorySpaceRepository } from '../../../store/memory/space-memory.js';
import type { MemoryService } from '../../memory/memory-service.js';
import { TranscriptService } from '../../sessions/transcript-service.js';
import { PromptService } from '../prompt-service.js';

const space: Space = {
  id: 'sp1',
  name: 'sp1',
  repoUrl: '',
  defaultBranch: 'main',
  timezone: 'UTC',
  boundChatIds: [],
  requiredTags: [],
  longTermMemory: '',
  createdAt: 0,
  updatedAt: 0,
};

async function service(map: () => string): Promise<PromptService> {
  const spaces = new MemorySpaceRepository();
  await spaces.save(space);
  const sessions = new MemorySessionRepository();
  const transcripts = new TranscriptService(new MemorySessionEventRepository(), sessions);
  return new PromptService(spaces, sessions, transcripts, { map } as unknown as MemoryService);
}

describe('PromptService', () => {
  it('versions the memory map by its content, so an unchanged map renders identically', async () => {
    const prompts = await service(() => 'docs/ (1): a');
    const first = await prompts.prepare('sp1');
    await new Promise((resolve) => setTimeout(resolve, 5));
    const second = await prompts.prepare('sp1');
    expect(second.memoryMapVersion).toBe(first.memoryMapVersion);
  });

  it('changes the version when the map changes', async () => {
    let map = 'docs/ (1): a';
    const prompts = await service(() => map);
    const before = await prompts.prepare('sp1');
    map = 'docs/ (2): a, b';
    expect((await prompts.prepare('sp1')).memoryMapVersion).not.toBe(before.memoryMapVersion);
  });
});
