import { expect, it, vi } from 'vitest';
import type { SessionItem } from '../../api/contract.generated';
import { mergeSessions } from './useSessions';

vi.hoisted(() => {
  vi.stubGlobal('localStorage', { getItem: () => null });
});

const filter = { closed: false, source: 'all', search: '' };
function item(id: string, revision: number): SessionItem {
  return {
    id,
    revision,
    kind: 'main',
    status: 'idle',
    chatId: 'console:test',
    threadId: id,
    spaceId: 'space',
    title: 'First',
    createdAt: 0,
    lastActiveAt: revision,
    queued: 0,
    held: 0,
    schedules: 0,
  };
}

it('reconciles overlapping pages, ties and out-of-order notifications', () => {
  const a = item('a', 4);
  const b = item('b', 4);
  const moved = item('c', 7);
  expect(mergeSessions([b, a, item('a', 2), item('c', 1)], [moved, item('c', 5)], filter)).toEqual([
    moved,
    a,
    b,
  ]);
  const closed: SessionItem = { ...b, revision: 6, status: 'closed' };
  expect(mergeSessions([a, b], [closed], filter)).toEqual([a]);
  expect(mergeSessions([], [closed], { ...filter, closed: true })).toEqual([closed]);
});

it('filters new stream rows by the active source and author', () => {
  const row = { ...item('a', 1), author: 'Example' };
  expect(mergeSessions([], [row], { ...filter, search: 'EXAM' })).toEqual([row]);
  expect(mergeSessions([], [row], { ...filter, source: 'thread' })).toEqual([]);
});
