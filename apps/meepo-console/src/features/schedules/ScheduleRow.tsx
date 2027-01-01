import { useState } from 'react';

import type { ScheduleItem, SessionItem, WindowInfo } from '../../api/contract.generated';
import { useSpace } from '../../app/context';
import { spaceHref } from '../../app/router';
import { oneLine } from '../../lib/format';
import {
  actionKindLabel,
  actionLabel,
  scheduleTime,
  scheduleTitle,
  timingLabel,
} from '../../lib/schedule';
import { sessionName } from '../../lib/session';
import { Button } from '../../ui/Button';
import { Icon } from '../../ui/Icon';
import { Time } from '../../ui/Misc';
import { WindowButton, Transfer } from '../conversations/WindowButton';

interface Props {
  schedule: ScheduleItem;
  windows: ReadonlyMap<string, WindowInfo>;
  sessions: SessionItem[];
  pending: boolean;
  onEdit: () => void;
  onToggle: () => void;
  onCancel: () => void;
}

export function ScheduleRow({
  schedule,
  windows,
  sessions,
  pending,
  onEdit,
  onToggle,
  onCancel,
}: Props): React.JSX.Element {
  const space = useSpace();
  const [expanded, setExpanded] = useState(false);
  const { action, timing, policy, status, nextFireAt, lastFiredAt, lastOutcome } = schedule;
  const target = action.kind === 'resume_window' ? windows.get(action.windowId) : undefined;
  const title = scheduleTitle(action, target?.internal ? target.title : undefined);
  const sessionId =
    action.kind === 'resume_session'
      ? action.sessionId
      : action.kind === 'create_ticket'
        ? action.originSessionId
        : target?.sessionId;
  const session = sessions.find((s) => s.id === sessionId);
  const zone = timing.kind === 'cron' ? timing.timezone : null;
  const busy = policy.busyPolicy ?? (timing.kind === 'at' ? 'wait' : 'coalesce');
  const next = status === 'active' ? nextFireAt : null;
  const stamp = (ms: number) => scheduleTime(ms, space.timezone);
  return (
    <li className='sched-row'>
      <button
        type='button'
        className='sched-summary'
        aria-expanded={expanded}
        onClick={() => setExpanded(!expanded)}
      >
        <span className='sched-icon'>
          <Icon name={timing.kind === 'at' ? 'clock' : 'refresh'} size={16} />
        </span>
        <span className='sched-main'>
          <span className='sched-title truncate'>{title}</span>
          <span className='sched-sub'>
            {timing.kind === 'at' ? 'Once' : timingLabel(timing)}
            {zone && zone !== space.timezone && ` (${zone})`}
          </span>
        </span>
        <span className='sched-when tabular'>
          {next !== null ? (
            <>
              <time dateTime={new Date(next).toISOString()} title={stamp(next)}>
                {scheduleTime(next, space.timezone, true)}
              </time>
              <span className='sched-sub'>
                {next <= Date.now() + 10_000 ? (
                  'Due now'
                ) : next - Date.now() < 30 * 86400000 ? (
                  <Time at={next} prefix='Next ' />
                ) : (
                  'Next trigger'
                )}
              </span>
            </>
          ) : (
            <>
              {status === 'active'
                ? 'No next trigger'
                : status === 'paused'
                  ? 'Paused'
                  : 'Finished'}
              {lastFiredAt != null && (
                <span className='sched-sub'>
                  Last <Time at={lastFiredAt} />
                </span>
              )}
            </>
          )}
        </span>
        <Icon name={expanded ? 'chevronDown' : 'chevronRight'} size={16} />
      </button>
      {expanded && (
        <div className='sched-details'>
          {(action.kind === 'resume_window' || status !== 'done') && (
            <div className='sched-actions'>
              {action.kind === 'resume_window' && <WindowButton id={action.windowId} />}
              {status !== 'done' && (
                <>
                  <Button size='sm' onClick={onEdit}>
                    Edit
                  </Button>
                  <Button size='sm' disabled={pending} onClick={onToggle}>
                    {status === 'paused' ? 'Resume' : 'Pause'}
                  </Button>
                  {!schedule.team && <Transfer schedule={schedule} />}
                  <Button variant='danger' size='sm' disabled={pending} onClick={onCancel}>
                    Cancel schedule
                  </Button>
                </>
              )}
            </div>
          )}
          <dl className='sched-facts'>
            <div>
              <dt>Action</dt>
              <dd>
                {actionKindLabel(action)}
                {sessionId && (
                  <>
                    {' '}
                    ·{' '}
                    <a href={spaceHref(space.id, 'conversations', sessionId)}>
                      {action.kind === 'create_ticket'
                        ? 'Result destination'
                        : target?.title ||
                          (session ? oneLine(sessionName(session), 50) : 'Open conversation')}
                    </a>
                  </>
                )}
              </dd>
            </div>
            <div>
              <dt>Access</dt>
              <dd>
                {schedule.team ? 'Team' : 'Personal'}
                {schedule.transferredBy && ` · Transferred by ${schedule.transferredBy}`}
              </dd>
            </div>
            <div>
              <dt>Timing</dt>
              <dd>
                {timing.kind === 'cron' ? (
                  <>
                    <code>{timing.expression}</code> {zone}
                  </>
                ) : timing.kind === 'at' ? (
                  `Once, ${stamp(timing.at)}`
                ) : (
                  timingLabel(timing)
                )}
                {policy.endAt && <> · Ends {stamp(policy.endAt)}</>}
              </dd>
            </div>
            <div>
              <dt>When busy</dt>
              <dd>{{ wait: 'Queue', if_idle: 'Skip', coalesce: 'Keep one pending' }[busy]}</dd>
            </div>
            <div>
              <dt>Reporting</dt>
              <dd>
                {policy.notification === 'when_needed' ? 'Only when needed' : 'Always'}
                {schedule.reportTo && (
                  <> · {windows.get(schedule.reportTo)?.title || schedule.reportTo}</>
                )}
              </dd>
            </div>
            <div>
              <dt>Triggers</dt>
              <dd>
                {schedule.fireCount}
                {policy.maxFires != null && ` of ${policy.maxFires}`}
              </dd>
            </div>
            <div className='sched-wide'>
              <dt>Last trigger</dt>
              <dd>
                {lastFiredAt == null ? (
                  'Has not run yet'
                ) : (
                  <>
                    {lastOutcome?.replaceAll('_', ' ') ?? 'Triggered'} · Processed{' '}
                    {stamp(lastFiredAt)}
                    {schedule.lastScheduledAt != null && (
                      <> · Due {stamp(schedule.lastScheduledAt)}</>
                    )}
                  </>
                )}
              </dd>
            </div>
          </dl>
          <div>
            <h3>Instructions</h3>
            <p className='sched-instructions' tabIndex={0}>
              {actionLabel(action)}
            </p>
          </div>
        </div>
      )}
    </li>
  );
}
