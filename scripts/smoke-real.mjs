#!/usr/bin/env node
// Real-provider smoke test for a running meepo-server. It drives the models registered in
// the server's registry (PUT /api/providers, PUT /api/models; keys live encrypted in the server,
// never in this script or its environment) through five turns each: plain reply, file tools,
// shell timezone, image input (when the model accepts images), journal continuity.
//
// Environment: MEEPO_ADMIN_TOKEN (required), MEEPO_HTTP_URL (default http://127.0.0.1:8080),
// MEEPO_WORKER_BIN (default target/release/meepo-worker), MEEPO_SMOKE_DIR (default a temp dir).
// Arguments: model ids to test (default: every registered model).
//
// Run: node scripts/smoke-real.mjs [model-id ...]

import { setTimeout as sleep } from 'node:timers/promises';
import { spawn } from 'node:child_process';
import { mkdirSync, mkdtempSync, readFileSync, writeFileSync, existsSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { deflateSync } from 'node:zlib';

const base = new URL(process.env.MEEPO_HTTP_URL ?? 'http://127.0.0.1:8080');
const auth = process.env.MEEPO_ADMIN_TOKEN;
if (!auth) throw new Error('Set MEEPO_ADMIN_TOKEN');
if (
  base.protocol !== 'https:' &&
  !(base.protocol === 'http:' && ['localhost', '127.0.0.1', '[::1]'].includes(base.hostname))
)
  throw new Error('Use HTTPS or a loopback server.');

const workerBin = process.env.MEEPO_WORKER_BIN ?? 'target/release/meepo-worker';
const workDir = mkdtempSync(join(process.env.MEEPO_SMOKE_DIR ?? tmpdir(), 'meepo-smoke-'));
const wanted = process.argv.slice(2);

const registered = await api('model-options');
const models = wanted.length === 0 ? registered : registered.filter((m) => wanted.includes(m.id));
if (models.length === 0) {
  console.error('no model to test: register providers and models first (see README)');
  process.exit(2);
}

const space = await api('spaces', { name: 'Smoke test', timezone: 'Asia/Shanghai' });
const { token } = await api('enrollments', { spaceIds: [space.id] });
const worker = startWorker(token);
const results = [];

try {
  const until = Date.now() + 30000;
  while (!(await api('spaces/' + space.id)).boundWorkerId) {
    if (worker.exitCode !== null || Date.now() > until)
      throw new Error('Smoke worker did not bind');
    await sleep(300);
  }
  for (const model of models) await exercise(model);
} finally {
  worker.kill('SIGINT');
}

const failed = results.filter((result) => !result.ok);
console.log(`\n${results.length - failed.length}/${results.length} checks passed`);
process.exitCode = failed.length === 0 ? 0 : 1;

async function api(path, body, method = body ? 'POST' : 'GET') {
  const res = await fetch(new URL('/api/' + path, base), {
    method,
    redirect: 'error',
    signal: AbortSignal.timeout(20000),
    headers: { Authorization: 'Bearer ' + auth, 'Content-Type': 'application/json' },
    body: JSON.stringify(body),
  });
  if (!res.ok) throw new Error('Smoke test API HTTP ' + res.status);
  const text = await res.text();
  return text ? JSON.parse(text) : null;
}
async function runSession(session, prompt) {
  const path = 'sessions/' + session;
  const { run } = await api(path + '/turns', { prompt });
  const until = Date.now() + 240000;
  while (Date.now() < until) {
    const current = (await api(path + '/runs')).find((r) => r.id === run.id);
    if (!current) throw new Error('Run missing');
    if (['queued', 'dispatched', 'running'].includes(current.status)) {
      await sleep(500);
      continue;
    }
    const events = [];
    for (;;) {
      const batch = await api(path + '/events?afterSeq=' + (events.at(-1)?.seq ?? 0));
      events.push(...batch);
      if (batch.length < 500) break;
    }
    return { current, events: events.filter((e) => e.runId === run.id) };
  }
  await api(path + '/runs/' + run.id + '/abort', {});
  throw new Error('Smoke test timeout');
}

function startWorker(enrollment) {
  const dataDir = join(workDir, 'worker');
  mkdirSync(dataDir, { recursive: true });
  const child = spawn(workerBin, [], {
    env: {
      ...Object.fromEntries(
        Object.entries(process.env).filter(([name]) => !name.startsWith('MEEPO_'))
      ),
      MEEPO_SERVER_URL: base.origin.replace(/^http/, 'ws'),
      MEEPO_WORKER_TOKEN: enrollment,
      MEEPO_WORKER_DIR: dataDir,
      MEEPO_SKILL_DIRS: '',
      MEEPO_INSTRUCTIONS_FILE: '',
      RUST_LOG: process.env.RUST_LOG ?? 'meepo_worker=info',
    },
    stdio: ['ignore', 'inherit', 'inherit'],
  });
  child.on('exit', (code) => {
    if (code !== null && code !== 0 && code !== 130) console.error(`worker exited with ${code}`);
  });
  return child;
}

async function exercise(model) {
  const kind = model.id;
  await api(`spaces/${space.id}/model`, { model: { modelId: model.id } }, 'PUT');
  const session = await api('sessions', { spaceId: space.id });
  const sessionDir = join(workDir, 'worker', 'sessions', session.id);
  const image = model.imageInput;
  console.log('Model ' + (models.indexOf(model) + 1));

  const turn = async (prompt) => {
    const { current, events } = await runSession(session.id, prompt);
    if (current.status !== 'completed') throw new Error('Run ' + current.status);
    const text = events
      .filter((e) => e.type === 'assistant_text')
      .map((e) => e.payload.content)
      .join('\n');
    const tools = events.filter((e) => e.type === 'tool_call').map((e) => e.payload.toolName);
    return { text, tools };
  };
  await check(kind, 'plain reply', async () => {
    const run = await turn('Reply with exactly the word PONG and nothing else.');
    return expect(run.text.includes('PONG'), 'unexpected answer');
  });
  await check(kind, 'file tools', async () => {
    const run = await turn(
      'Use your tools: create a file named hello.txt containing exactly meepo-ok, then read it back and tell me its content.'
    );
    const onDisk =
      existsSync(join(sessionDir, 'hello.txt')) &&
      readFileSync(join(sessionDir, 'hello.txt'), 'utf8').includes('meepo-ok');
    return expect(
      run.tools.length >= 2 && onDisk && run.text.includes('meepo-ok'),
      `tools=${run.tools.length} file=${onDisk}`
    );
  });
  await check(kind, 'shell timezone', async () => {
    const run = await turn('Run `date +%z` with your shell tool and report the exact output.');
    return expect(run.text.includes('+0800'), 'unexpected answer');
  });
  if (image) {
    await check(kind, 'image input', async () => {
      writeFileSync(join(sessionDir, 'square.png'), solidPng(64, 64, [220, 20, 20]));
      const run = await turn(
        'Read the file square.png and tell me its dominant color in one English word.'
      );
      return expect(/red/i.test(run.text), 'unexpected answer');
    });
  }
  await check(kind, 'journal continuity', async () => {
    const run = await turn('Without using tools: what did hello.txt contain?');
    return expect(run.tools.length === 0 && run.text.includes('meepo-ok'), 'unexpected answer');
  });
  await api('sessions/' + session.id + '/close', {});
}

async function check(kind, name, body) {
  let outcome;
  try {
    outcome = await body();
  } catch (error) {
    outcome = { ok: false, detail: String(error.message ?? error) };
  }
  results.push({ kind, name, ...outcome });
  console.log(`${outcome.ok ? 'PASS' : 'FAIL'}  ${name}${outcome.ok ? '' : `  ${outcome.detail}`}`);
}

function expect(ok, detail) {
  return { ok, detail };
}

/** A solid-colour PNG, built by hand so the script needs no dependencies. */
function solidPng(width, height, [r, g, b]) {
  const row = Buffer.concat([
    Buffer.from([0]),
    Buffer.from(Array.from({ length: width }, () => [r, g, b]).flat()),
  ]);
  const raw = Buffer.concat(Array.from({ length: height }, () => row));
  const header = Buffer.alloc(13);
  header.writeUInt32BE(width, 0);
  header.writeUInt32BE(height, 4);
  header.set([8, 2, 0, 0, 0], 8);
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    chunk('IHDR', header),
    chunk('IDAT', deflateSync(raw)),
    chunk('IEND', Buffer.alloc(0)),
  ]);
}

function chunk(type, data) {
  const body = Buffer.concat([Buffer.from(type), data]);
  const out = Buffer.alloc(body.length + 8);
  out.writeUInt32BE(data.length, 0);
  body.copy(out, 4);
  out.writeUInt32BE(crc32(body), body.length + 4);
  return out;
}

function crc32(bytes) {
  let crc = 0xffffffff;
  for (const byte of bytes) {
    crc ^= byte;
    for (let bit = 0; bit < 8; bit++) crc = crc & 1 ? (crc >>> 1) ^ 0xedb88320 : crc >>> 1;
  }
  return (crc ^ 0xffffffff) >>> 0;
}
