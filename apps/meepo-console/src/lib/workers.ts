// Which of the caller's running workers could also serve a given space.

import type { EnrollmentRecord, WorkerNode } from '../api/contract.generated';

/** Connectivity and dispatch permission are independent during maintenance. */
export function acceptsWork(worker: WorkerNode, spaceId: string): boolean {
  const state = worker.maintenance;
  return (
    worker.status !== 'offline' &&
    worker.version === worker.serverVersion &&
    !state.adminPaused &&
    !state.ownerPaused &&
    !state.pausedSpaces.includes(spaceId)
  );
}

export interface ReusableWorker {
  enrollment: EnrollmentRecord;
  worker: WorkerNode;
}

/**
 * Workers behind the caller's live tokens that do not serve `spaceId` yet. A worker is only
 * listed when its token is still valid (an expired or revoked token cannot be extended) and the
 * worker itself is visible to the caller.
 */
export function reusableWorkers(
  enrollments: EnrollmentRecord[],
  workers: WorkerNode[],
  spaceId: string,
  now: number
): ReusableWorker[] {
  const found: ReusableWorker[] = [];
  for (const enrollment of enrollments) {
    if (!enrollment.workerId || enrollment.revokedAt) continue;
    if (enrollment.expiresAt != null && enrollment.expiresAt <= now) continue;
    if (enrollment.spaceIds.includes(spaceId)) continue;
    const worker = workers.find((w) => w.id === enrollment.workerId);
    if (worker && worker.version === worker.serverVersion) found.push({ enrollment, worker });
  }
  return found.sort(
    (a, b) =>
      Number(b.worker.status !== 'offline') - Number(a.worker.status !== 'offline') ||
      a.worker.hostname.localeCompare(b.worker.hostname)
  );
}

/** The worker appends its WebSocket path to the server origin. */
export function workerCommand(
  location: Pick<Location, 'protocol' | 'host'>,
  token: string
): string {
  const scheme = location.protocol === 'https:' ? 'wss' : 'ws';
  return [
    `MEEPO_SERVER_URL=${scheme}://${location.host} \\`,
    `MEEPO_WORKER_TOKEN=${token} \\`,
    'cargo run --release -p meepo-worker',
  ].join('\n');
}
