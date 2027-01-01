import { describe, expect, it } from 'vitest';

import { scheduleTime, scheduleTitle } from './schedule';

describe('scheduleTitle', () => {
  const task = {
    kind: 'resume_window',
    windowId: 'example',
    prompt: '【Daily report】 Read the logs.',
  } as const;

  it('prefers the assigned name and falls back to an instruction heading', () => {
    expect(scheduleTitle(task, 'Daily summary')).toBe('Daily summary');
    expect(scheduleTitle(task, '  ')).toBe('Daily report');
  });

  it('extracts a short title without the rest of the instructions', () => {
    expect(scheduleTitle({ ...task, prompt: '每周简报：先统计数据。' })).toBe('每周简报');
    expect(scheduleTitle({ ...task, prompt: 'Check version 2.1 at 15:20. Report changes.' })).toBe(
      'Check version 2.1 at 15:20'
    );
    expect(
      scheduleTitle({
        kind: 'create_ticket',
        objective: 'Prepare the report\nInclude the following data',
      })
    ).toBe('Prepare the report');
    expect(scheduleTitle({ ...task, prompt: 'a'.repeat(200) })).toHaveLength(60);
  });
});

it('shows scheduled dates in the Space timezone across the date boundary', () => {
  const ms = Date.UTC(2025, 11, 31, 23, 10);
  expect(scheduleTime(ms, 'Asia/Shanghai')).toContain('1 Jan 2026');
  expect(scheduleTime(ms, 'Asia/Shanghai', true)).toContain('07:10');
});
