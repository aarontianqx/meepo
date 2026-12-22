import type {
  MaintenanceChange,
  PauseScope,
  SpaceView,
  WorkerNode,
} from '../../api/contract.generated';
import { api } from '../../api/endpoints';
import { invalidate } from '../../api/query';
import { shortId } from '../../lib/format';
import { Button } from '../../ui/Button';
import { Time } from '../../ui/Misc';
import { Modal, useConfirm } from '../../ui/Modal';
import { useAction } from '../../ui/useAction';

export function MaintenanceModal({
  worker,
  spaces,
  spaceId,
  onClose,
}: {
  worker: WorkerNode;
  spaces: SpaceView[];
  spaceId?: string;
  onClose: () => void;
}): React.JSX.Element {
  const m = worker.maintenance;
  const confirm = useConfirm();
  const { run, pending } = useAction();
  const tasks = m.tasks.filter((t) => !spaceId || t.spaceId === spaceId);
  const scopes: { scope: PauseScope; label: string; paused: boolean }[] = [];
  if (spaceId)
    scopes.push({ scope: 'space', label: 'This space', paused: m.pausedSpaces.includes(spaceId) });
  else {
    if (m.owner) scopes.push({ scope: 'owner', label: 'Worker owner', paused: m.ownerPaused });
    if (m.admin) scopes.push({ scope: 'admin', label: 'Administrator', paused: m.adminPaused });
  }
  const paused = scopes.find((s) => s.paused);
  const name = (id: string) => spaces.find((s) => s.id === id)?.name ?? shortId(id);
  async function change(input: MaintenanceChange): Promise<void> {
    const cancel = input.action === 'cancel' || input.action === 'cancel_all';
    if (
      cancel &&
      !(await confirm({
        title: input.runId ? 'Cancel this task?' : 'Cancel all active tasks?',
        message: `This stops ${input.runId ? 'the selected task' : 'all active tasks'} ${spaceId ? 'in this space' : 'on this worker across all spaces'}. Changes already made may persist. Queued work stays in the queue.`,
        tone: 'danger',
        confirmLabel: input.runId ? 'Cancel task' : 'Cancel all tasks',
      }))
    )
      return;
    const result = await run(() => api.maintainWorker(worker.id, { ...input, spaceId }));
    if (result) invalidate('workers:');
  }
  return (
    <Modal
      wide
      title={`Maintenance · ${worker.hostname}`}
      onClose={onClose}
      locked={pending}
      description={
        spaceId
          ? 'Control dispatch for this space only. Machine-wide maintenance is available in All workers.'
          : 'A pause stops new dispatches. Running tasks can finish. Each pause must be lifted separately.'
      }
      footer={
        <Button onClick={onClose} disabled={pending}>
          Done
        </Button>
      }
    >
      <div className='stack'>
        <div className='stack-sm'>
          <dl className='kv'>
            <dt>Server build</dt>
            <dd className='mono'>{worker.serverVersion}</dd>
            <dt>Worker build</dt>
            <dd className='mono'>{worker.version}</dd>
            <dt>Spaces</dt>
            <dd>{worker.spaceIds.map(name).join(', ')}</dd>
            <dt>Paused by</dt>
            <dd>
              {[
                m.ownerPaused ? 'Worker owner' : '',
                m.adminPaused ? 'Administrator' : '',
                ...m.pausedSpaces.map(name),
              ]
                .filter(Boolean)
                .join(', ') || 'No active pauses'}
            </dd>
          </dl>
          {worker.version !== worker.serverVersion && (
            <div className='waiting'>
              Build mismatch. Install the matching worker build and reconnect to resume service.
            </div>
          )}
          {(m.ownerPaused || m.adminPaused) && (
            <div className='waiting' role='status'>
              {m.idleConfirmed
                ? 'Worker confirmed idle. Dispatch stays paused during the upgrade.'
                : worker.status === 'offline'
                  ? 'Worker offline. Local activity is unconfirmed.'
                  : 'Draining. Waiting for all tasks to finish and the worker to confirm it is idle.'}
            </div>
          )}
        </div>
        {scopes.length === 0 && (
          <p className='hint-text'>Open a space’s Workers page to pause dispatch for that space.</p>
        )}
        {scopes.map(({ scope, label, paused }) => (
          <div key={scope} className='maintenance-control'>
            <strong>{label}</strong>
            <Button
              size='sm'
              disabled={pending}
              onClick={() => void change({ action: paused ? 'resume' : 'pause', scope })}
            >
              {paused ? 'Lift pause' : spaceId ? 'Pause dispatch' : 'Drain worker'}
            </Button>
          </div>
        ))}
        <section className='stack-sm'>
          <div className='maintenance-control'>
            <strong>Active tasks ({tasks.length})</strong>
            {paused && tasks.length > 1 && (
              <Button
                size='sm'
                variant='danger'
                disabled={pending}
                onClick={() => void change({ action: 'cancel_all', scope: paused.scope })}
              >
                Cancel all
              </Button>
            )}
          </div>
          {tasks.length > 0 && (
            <div className='card table-wrap'>
              <table className='table'>
                <thead>
                  <tr>
                    <th>Task</th>
                    <th>Space</th>
                    <th>Phase</th>
                    <th>Started</th>
                    {paused && <th aria-label='Actions' />}
                  </tr>
                </thead>
                <tbody>
                  {tasks.map((t) => (
                    <tr key={t.runId}>
                      <td title={t.runId}>
                        {t.ticket ? 'Ticket' : 'Turn'} · {shortId(t.runId)}
                      </td>
                      <td>{name(t.spaceId)}</td>
                      <td>{t.phase}</td>
                      <td>
                        <Time at={t.since} />
                      </td>
                      {paused && (
                        <td>
                          <Button
                            variant='danger'
                            size='sm'
                            disabled={pending}
                            onClick={() =>
                              void change({ action: 'cancel', scope: paused.scope, runId: t.runId })
                            }
                          >
                            Cancel
                          </Button>
                        </td>
                      )}
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
        </section>
      </div>
    </Modal>
  );
}
