import type { SpaceView, WorkerNode } from '../../api/contract.generated';
import { useState, type ReactNode } from 'react';
import { MaintenanceModal } from './MaintenanceModal';
import { Button } from '../../ui/Button';

import { absoluteTime } from '../../lib/format';
import { workerStatus } from '../../lib/status';
import { Badge, Chip, StatusBadge } from '../../ui/Badge';
import { Icon } from '../../ui/Icon';
import { Time } from '../../ui/Misc';

/** One worker as a card row: identity, health, load, tags and serving spaces. */
export function WorkerRow({
  worker,
  spaces,
  label,
  badge,
  actions,
  spaceId,
}: {
  worker: WorkerNode;
  /** Name given to the join token this worker used; several workers can share a hostname. */
  label?: string | null;
  /** Used to name the spaces this worker serves; unknown ids (other users' spaces) are counted. */
  spaces: SpaceView[];
  badge?: ReactNode;
  actions?: ReactNode;
  spaceId?: string;
}): React.JSX.Element {
  const [open, setOpen] = useState(false);
  const m = worker.maintenance;
  const live = m.processes.filter(
    (p) => p.endedAt == null && (!spaceId || p.spaceId === spaceId)
  ).length;
  const known = worker.spaceIds
    .map((id) => spaces.find((s) => s.id === id))
    .filter((s): s is SpaceView => s !== undefined);
  const hidden = worker.spaceIds.length - known.length;
  const offline = worker.status === 'offline';
  const load = worker.maxSlots > 0 ? worker.activeSlots / worker.maxSlots : 0;
  return (
    <li className={`worker-row ${offline ? 'worker-offline' : ''}`}>
      <span className='worker-icon'>
        <Icon name='server' size={18} />
      </span>
      <div className='worker-main'>
        <div className='worker-title'>
          <strong className='truncate'>{label ?? worker.hostname}</strong>
          <StatusBadge status={workerStatus(worker.status)} size='sm' />
          {badge}
          {!offline && live > 0 && (
            <Badge size='sm'>
              {live} background {live === 1 ? 'process' : 'processes'}
            </Badge>
          )}
          {worker.version !== worker.serverVersion && (
            <Badge tone='warn' size='sm'>
              Build mismatch
            </Badge>
          )}
          {m.ownerPaused || m.adminPaused ? (
            <Badge tone='warn' size='sm'>
              {m.idleConfirmed ? 'Paused · idle' : offline ? 'Paused' : 'Draining'}
            </Badge>
          ) : spaceId && m.pausedSpaces.includes(spaceId) ? (
            <Badge tone='warn' size='sm'>
              Dispatch paused
            </Badge>
          ) : null}
        </div>
        <div className='worker-sub'>
          {label ? (
            <>
              <span>{worker.hostname}</span>
              <span className='faint'>·</span>
            </>
          ) : null}
          <span title={absoluteTime(worker.lastHeartbeatAt)}>
            {offline ? 'Last seen ' : 'Heartbeat '}
            <Time at={worker.lastHeartbeatAt} />
          </span>
          <span className='faint'>·</span>
          <span className='truncate' title={worker.version}>
            {worker.version}
          </span>
          {!offline &&
            Object.entries(worker.extensionFailures).map(([name, reason]) => (
              <span key={name} className='text-danger'>
                {name} unavailable · {reason}
              </span>
            ))}
          {worker.cleanupWarnings > 0 ? (
            <span className='text-danger'>
              {worker.cleanupWarnings} workspace waits since restart
            </span>
          ) : null}
          {known.length > 0 || hidden > 0 ? (
            <>
              <span className='faint'>·</span>
              <span className='truncate'>
                Serves {known.map((s) => s.name).join(', ')}
                {hidden > 0
                  ? `${known.length > 0 ? ' and ' : ''}${hidden} other space${hidden === 1 ? '' : 's'}`
                  : ''}
              </span>
            </>
          ) : null}
        </div>
        {worker.tags.length > 0 ? (
          <div className='row-wrap' style={{ marginTop: 6 }}>
            {worker.tags.map((tag) => (
              <Chip key={tag} mono>
                {tag}
              </Chip>
            ))}
          </div>
        ) : null}
      </div>
      <div
        className='worker-load'
        title={`${worker.activeSlots} of ${worker.maxSlots} slots in use`}
      >
        <div className='worker-load-label'>
          <span className='tabular'>
            {worker.activeSlots}/{worker.maxSlots}
          </span>{' '}
          slots
        </div>
        <div className='progress progress-sm' aria-hidden='true'>
          <span
            style={{ width: `${Math.round(load * 100)}%` }}
            className={load >= 1 ? 'progress-full' : ''}
          />
        </div>
      </div>
      <div className='worker-actions row-wrap'>
        {actions}
        <Button size='sm' onClick={() => setOpen(true)}>
          Maintenance
        </Button>
      </div>
      {open && (
        <MaintenanceModal
          worker={worker}
          spaces={spaces}
          spaceId={spaceId}
          onClose={() => setOpen(false)}
        />
      )}
    </li>
  );
}
