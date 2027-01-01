/** Plain-language summaries of schedules. */

import type { Schedule } from '../api/contract.generated';
import { describeCron } from './cron';
import { absoluteTime, oneLine } from './format';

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

/** A heading is a useful fallback for unnamed tasks. Keep the original text for details and edits. */
export function scheduleTitle(action: Schedule['action'], windowTitle?: string): string {
  if (action.kind === 'resume_window' && windowTitle?.trim()) return oneLine(windowTitle, 60);
  const line = actionLabel(action).trim().split(/\r?\n/, 1)[0];
  const heading = /^【([^】]+)】/.exec(line)?.[1] ?? line.split(/。|[.:]\s|：/, 1)[0];
  return oneLine(heading.trim() || line, 60) || actionKindLabel(action);
}

/** List and detail times must agree even when the browser is in another zone. */
export function scheduleTime(ms: number, timeZone: string, compact = false): string {
  const date = new Date(ms);
  return date.toLocaleString('en-GB', {
    timeZone,
    day: 'numeric',
    month: 'short',
    year: compact && date.getUTCFullYear() === new Date().getUTCFullYear() ? undefined : 'numeric',
    hour: '2-digit',
    minute: '2-digit',
    second: compact ? undefined : '2-digit',
  });
}
