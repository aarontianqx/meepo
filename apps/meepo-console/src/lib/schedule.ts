/** Plain-language summaries of schedules. */

import type { Schedule } from '../api/contract.generated';
import { describeCron } from './cron';
import { absoluteTime } from './format';

export function timingLabel(timing: Schedule['timing']): string {
  if (timing.kind === 'cron') return describeCron(timing.expression);
  if (timing.kind === 'at') return `Once, ${absoluteTime(timing.at)}`;
  for (const [size, unit] of [
    [86400, 'day'],
    [3600, 'hour'],
    [60, 'minute'],
  ] as const) {
    if (timing.seconds % size === 0) {
      const count = timing.seconds / size;
      return count === 1 ? `Every ${unit}` : `Every ${count} ${unit}s`;
    }
  }
  return `Every ${timing.seconds} seconds`;
}

/** What the schedule does when it fires. */
export function actionLabel(action: Schedule['action']): string {
  return action.kind === 'create_ticket' ? action.objective : action.prompt;
}

export function actionKindLabel(action: Schedule['action']): string {
  return action.kind === 'create_ticket'
    ? 'Creates a ticket'
    : action.kind === 'resume_window'
      ? 'Follows a window'
      : 'Resumes a conversation';
}
