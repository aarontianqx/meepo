import type { EnrollmentRecord, WorkerNode } from '../api/contract.generated';
import { describe, expect, it } from 'vitest';

import { acceptsWork, reusableWorkers, workerCommand } from './workers';

const NOW = 1_000_000;

function enrollment(overrides: Partial<EnrollmentRecord>): EnrollmentRecord {
  return {
    id: 'e1',
    spaceIds: ['a'],
    issuedByUserId: 'me',
    workerId: 'w1',
    createdAt: 1,
    ...overrides,
  };
}

function worker(overrides: Partial<WorkerNode>): WorkerNode {
  return {
    id: 'w1',
    spaceIds: ['a'],
    hostname: 'host',
    tags: [],
    maxSlots: 1,
    activeSlots: 0,
    cleanupWarnings: 0,
    extensionFailures: {},
    status: 'online',
    lastHeartbeatAt: NOW,
    version: '1',
    serverVersion: '1',
    maintenance: {
      admin: false,
      owner: true,
      adminPaused: false,
      ownerPaused: false,
      pausedSpaces: [],
      idleConfirmed: false,
      processes: [],
      tasks: [],
    },
    ...overrides,
  };
}

describe('reusableWorkers', () => {
  it('lists workers whose live token does not cover the space yet', () => {
    const result = reusableWorkers([enrollment({})], [worker({})], 'b', NOW);
    expect(result.map((r) => r.worker.id)).toEqual(['w1']);
  });

  it('skips tokens that cannot be extended or never reached a worker', () => {
    const tokens = [
      enrollment({ id: 'covered', workerId: 'w1', spaceIds: ['a', 'b'] }),
      enrollment({ id: 'revoked', workerId: 'w2', revokedAt: 5 }),
      enrollment({ id: 'expired', workerId: 'w3', expiresAt: NOW }),
      enrollment({ id: 'unused', workerId: undefined }),
      enrollment({ id: 'hidden', workerId: 'w9' }),
    ];
    const workers = ['w1', 'w2', 'w3'].map((id) => worker({ id }));
    expect(reusableWorkers(tokens, workers, 'b', NOW)).toEqual([]);
  });

  it('puts online workers first, then sorts by hostname', () => {
    const tokens = ['w1', 'w2', 'w3'].map((id) => enrollment({ id: `e-${id}`, workerId: id }));
    const workers = [
      worker({ id: 'w1', hostname: 'a-offline', status: 'offline' }),
      worker({ id: 'w2', hostname: 'z-online' }),
      worker({ id: 'w3', hostname: 'b-online', status: 'busy' }),
    ];
    expect(reusableWorkers(tokens, workers, 'b', NOW).map((r) => r.worker.hostname)).toEqual([
      'b-online',
      'z-online',
      'a-offline',
    ]);
  });
});

it.each([
  ['https:', 'wss'],
  ['http:', 'ws'],
])('starts the worker from a %s console', (protocol, scheme) => {
  const command = workerCommand({ protocol, host: 'server.example:8080' }, 'test-token');
  expect(command.split('\\\n').map((line) => line.trim())).toEqual([
    `MEEPO_SERVER_URL=${scheme}://server.example:8080`,
    'MEEPO_WORKER_TOKEN=test-token',
    'cargo run --release -p meepo-worker',
  ]);
});

it('distinguishes a space pause from a machine-wide pause and a build mismatch', () => {
  const w = worker({ spaceIds: ['a', 'b'] });
  w.maintenance.pausedSpaces = ['a'];
  expect(acceptsWork(w, 'a')).toBe(false);
  expect(acceptsWork(w, 'b')).toBe(true);
  w.maintenance.ownerPaused = true;
  expect(acceptsWork(w, 'b')).toBe(false);
  w.maintenance.ownerPaused = false;
  w.maintenance.adminPaused = true;
  expect(acceptsWork(w, 'b')).toBe(false);
  expect(acceptsWork(worker({ version: 'dev-other' }), 'a')).toBe(false);
});
