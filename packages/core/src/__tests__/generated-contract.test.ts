import type { ReasoningEffort } from '@meepo/protocol/generated';
import { describe, expect, it } from 'vitest';

import type { SpaceModelRef } from '../entities.js';

// Generated types must stay mutually assignable with the entities they will replace at cutover.
type Mutual<A, B> = [A] extends [B] ? ([B] extends [A] ? true : false) : false;
const sameEffort: Mutual<ReasoningEffort, NonNullable<SpaceModelRef['thinkingLevel']>> = true;

describe('generated contract types', () => {
  it('ReasoningEffort equals the thinking levels of SpaceModelRef', () => {
    expect(sameEffort).toBe(true);
  });
});
