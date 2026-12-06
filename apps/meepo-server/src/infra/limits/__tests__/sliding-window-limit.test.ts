import { describe, expect, it } from 'vitest';

import { SlidingWindowLimit } from '../sliding-window-limit.js';

describe('SlidingWindowLimit', () => {
  it('refuses hits beyond the limit per key until the window moves on', () => {
    let now = 0;
    const limit = new SlidingWindowLimit(2, 1000, () => now);

    expect([limit.tryHit('a'), limit.tryHit('a'), limit.tryHit('a')]).toEqual([true, true, false]);
    expect(limit.tryHit('b')).toBe(true);

    now = 1001;
    expect(limit.tryHit('a')).toBe(true);
  });

  it('does not count a refused hit toward the window', () => {
    let now = 0;
    const limit = new SlidingWindowLimit(1, 1000, () => now);
    limit.tryHit('a');
    now = 900;
    limit.tryHit('a');

    now = 1001;
    expect(limit.tryHit('a')).toBe(true);
  });
});
