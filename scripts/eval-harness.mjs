// Run against a dedicated, enrolled evaluation Space. No provider keys or tool transcripts in reports.
import { randomUUID } from 'node:crypto';
import { writeFileSync } from 'node:fs';
import { api, turn } from './eval-client.mjs';
import { cases } from './eval-cases.mjs';
import { grade, summarize, totals } from './eval-grade.mjs';

const space = process.env.MEEPO_EVAL_SPACE;
const trials = Number(process.env.MEEPO_EVAL_TRIALS ?? 1);
const suite = process.argv.slice(2);
if (!space || !suite.length || !Number.isSafeInteger(trials) || trials < 1)
  throw new Error(
    'Set MEEPO_EVAL_SPACE, MEEPO_ADMIN_TOKEN, positive MEEPO_EVAL_TRIALS and pass suite names.'
  );
const rows = [];
const selected = cases('sample').filter((c) => suite.includes(c.suite) || suite.includes(c.name));
if (suite.some((s) => !selected.some((c) => s === c.suite || s === c.name)))
  throw new Error('Unknown evaluation case');
for (let trial = 0; trial < trials; trial++) {
  const tasks = cases(randomUUID().slice(0, 8)).filter((c) =>
    selected.some((s) => s.name === c.name)
  );
  if (trial % 2) tasks.reverse();
  for (const t of tasks) {
    const { id } = await api('sessions', { spaceId: space });
    const turns = [];
    const state = {};
    try {
      for (const step of t.steps) {
        const r = await turn(id, step.prompt);
        const metrics = grade(step, r, state);
        turns.push(metrics);
        if (!metrics.completed) break;
      }
    } finally {
      await api('sessions/' + id + '/close', {});
    }
    const row = summarize(t, turns, trial + 1);
    rows.push(row);
    console.log(JSON.stringify(row));
  }
}
if (process.env.MEEPO_EVAL_REPORT)
  writeFileSync(process.env.MEEPO_EVAL_REPORT, JSON.stringify(rows, null, 2) + '\n', {
    flag: 'wx',
    mode: 0o600,
  });
console.error(JSON.stringify(totals(rows)));
if (rows.some((r) => !r.passed)) process.exitCode = 1;
