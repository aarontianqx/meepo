#!/usr/bin/env node
// Real-provider smoke test for a running Rust meepo-server. It drives the models registered in
// the server's registry (PUT /api/providers, PUT /api/models; keys live encrypted in the server,
// never in this script or its environment) through five turns each: plain reply, file tools,
// shell timezone, image input (when the model accepts images), journal continuity.
//
// Environment: MEEPO_ADMIN_TOKEN (required), MEEPO_HTTP_URL (default http://127.0.0.1:8080),
// MEEPO_WORKER_BIN (default target/release/meepo-worker), MEEPO_SMOKE_DIR (default a temp dir).
// Arguments: model ids to test (default: every registered model).
//
// Run: node scripts/smoke-real.mjs [model-id ...]

import { spawn } from 'node:child_process';
import { mkdirSync, mkdtempSync, readFileSync, writeFileSync, existsSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { deflateSync } from 'node:zlib';

const http = process.env.MEEPO_HTTP_URL ?? 'http://127.0.0.1:8080';
const adminToken = required('MEEPO_ADMIN_TOKEN');
const workerBin = process.env.MEEPO_WORKER_BIN ?? 'target/release/meepo-worker';
const workDir = process.env.MEEPO_SMOKE_DIR ?? mkdtempSync(join(tmpdir(), 'meepo-smoke-'));
const wanted = process.argv.slice(2);

function required(name) {
  const value = process.env[name];
  if (!value) throw new Error(`${name} is required`);
  return value;
}

async function api(method, path, body) {
  const response = await fetch(`${http}${path}`, {
    method,
    headers: { authorization: `Bearer ${adminToken}`, 'content-type': 'application/json' },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const text = await response.text();
  if (!response.ok) throw new Error(`${method} ${path} -> ${response.status} ${text}`);
  return text ? JSON.parse(text) : {};
}

const registered = await api('GET', '/api/model-options');
const models = wanted.length === 0 ? registered : registered.filter((m) => wanted.includes(m.id));
if (models.length === 0) {
  console.error('no model to test: register providers and models first (see README)');
  process.exit(2);
}

const space = await api('POST', '/api/spaces', { name: `smoke-${Date.now()}` });
await api('PATCH', `/api/spaces/${space.id}`, { timezone: 'Asia/Shanghai' });
const { token } = await api('POST', `/api/spaces/${space.id}/worker-tokens`, {});
const worker = startWorker(token);
const results = [];

try {
  for (const model of models) await exercise(model);
} finally {
  worker.kill('SIGINT');
}

const failed = results.filter((result) => !result.ok);
console.log(`\n${results.length - failed.length}/${results.length} checks passed`);
process.exit(failed.length === 0 ? 0 : 1);

function startWorker(enrollment) {
  const dataDir = join(workDir, 'worker');
  mkdirSync(dataDir, { recursive: true });
  const child = spawn(workerBin, [], {
    env: {
      ...process.env,
      MEEPO_SERVER_URL: http.replace(/^http/, 'ws'),
      MEEPO_WORKER_TOKEN: enrollment,
      MEEPO_WORKER_DIR: dataDir,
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
  await api('PUT', `/api/spaces/${space.id}/model`, { model: { modelId: model.id } });
  const session = await api('POST', `/api/spaces/${space.id}/sessions`, {});
  const sessionDir = join(workDir, 'worker', 'sessions', session.id);
  const image = model.imageInput;
  console.log(`\n== ${model.id} (${model.providerName}: ${model.model}) session ${session.id}`);

  const turn = (prompt) => runTurn(session.id, prompt);
  await check(kind, 'plain reply', async () => {
    const run = await turn('Reply with exactly the word PONG and nothing else.');
    return expect(run.text.includes('PONG'), `got: ${run.text.slice(0, 120)}`);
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
      `tools=${run.tools} file=${onDisk} text=${run.text.slice(0, 120)}`
    );
  });
  await check(kind, 'shell timezone', async () => {
    const run = await turn('Run `date +%z` with your shell tool and report the exact output.');
    return expect(run.text.includes('+0800'), `got: ${run.text.slice(0, 120)}`);
  });
  if (image) {
    await check(kind, 'image input', async () => {
      writeFileSync(join(sessionDir, 'square.png'), solidPng(64, 64, [220, 20, 20]));
      const run = await turn(
        'Read the file square.png and tell me its dominant color in one English word.'
      );
      return expect(/red/i.test(run.text), `got: ${run.text.slice(0, 120)}`);
    });
  }
  await check(kind, 'journal continuity', async () => {
    const run = await turn('Without using tools: what did hello.txt contain?');
    return expect(run.text.includes('meepo-ok'), `got: ${run.text.slice(0, 120)}`);
  });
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

/** Posts one message and waits for its run to end; returns the assistant text and tool names. */
async function runTurn(sessionId, prompt) {
  const { run } = await api('POST', `/api/sessions/${sessionId}/messages`, { text: prompt });
  const deadline = Date.now() + 240_000;
  for (;;) {
    const current = await api('GET', `/api/runs/${run.id}`);
    if (['completed', 'failed', 'dropped', 'merged'].includes(current.status)) {
      const events = (await api('GET', `/api/runs/${run.id}/events`)).map((stored) => stored.event);
      const failure = events.find((event) => event.type === 'run_failed');
      if (current.status !== 'completed') {
        throw new Error(
          `run ${current.status}: ${failure ? `${failure.code}: ${failure.error}` : current.errorCode}`
        );
      }
      return {
        text: events
          .filter((event) => event.type === 'assistant_text')
          .map((event) => event.content)
          .join('\n'),
        tools: events.filter((event) => event.type === 'tool_call').map((event) => event.toolName),
      };
    }
    if (Date.now() > deadline) throw new Error(`run ${run.id} still ${current.status} after 240 s`);
    await new Promise((resolve) => setTimeout(resolve, 1000));
  }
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
