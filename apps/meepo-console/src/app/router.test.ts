import { expect, it } from 'vitest';

import { parseRoute, spaceDestination } from './router';

it.each([
  ['#/s/example/settings/chats', '#/s/example/settings/chats'],
  ['#/s/example/conversations/selected', '#/s/example/conversations/selected'],
  ['#/s/example/memory/a/b%20c', '#/s/example/memory/a/b%20c'],
  ['#/s/example/tickets?filter=active&new=1', '#/s/example/tickets?filter=active'],
  ['#/s/example/schedules?new=1', '#/s/example/schedules'],
])('returns to %s without reopening dialogs', (hash, expected) => {
  const route = parseRoute(hash);
  expect(route.page === 'space' && spaceDestination(route)).toBe(expected);
});

it.each(['models', 'instructions'])('keeps Space and platform %s routes distinct', (section) => {
  expect(parseRoute(`#/${section}`)).toEqual({ page: section });
  const hash = `#/s/example/${section}`;
  const route = parseRoute(hash);
  expect(route).toMatchObject({ page: 'space', spaceId: 'example', section });
  expect(route.page === 'space' && spaceDestination(route)).toBe(hash);
});
