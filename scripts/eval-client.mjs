// Both live test runners use exactly the same session and activity APIs.
import { setTimeout as sleep } from 'node:timers/promises';
const base = new URL(process.env.MEEPO_HTTP_URL ?? 'http://127.0.0.1:8080');
const auth = process.env.MEEPO_ADMIN_TOKEN;
if (!auth) throw new Error('Set MEEPO_ADMIN_TOKEN');
if (
  base.protocol !== 'https:' &&
  !(base.protocol === 'http:' && ['localhost', '127.0.0.1', '[::1]'].includes(base.hostname))
)
  throw new Error('Use HTTPS or a loopback server.');
export async function api(path, body, method = body ? 'POST' : 'GET') {
  const res = await fetch(new URL('/api/' + path, base), {
    method,
    redirect: 'error',
    signal: AbortSignal.timeout(20000),
    headers: { Authorization: 'Bearer ' + auth, 'Content-Type': 'application/json' },
    body: JSON.stringify(body),
  });
  if (!res.ok) throw new Error('Evaluation API HTTP ' + res.status);
  const text = await res.text();
  return text ? JSON.parse(text) : null;
}
export async function turn(session, prompt) {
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
    const activity = await api('runs/' + run.id + '/activity');
    return { current, activity, events: events.filter((e) => e.runId === run.id) };
  }
  await api(path + '/runs/' + run.id + '/abort', {});
  throw new Error('Evaluation timeout');
}
