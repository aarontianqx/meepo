// Grade the answer against the actual successful calls in this Run. Never persist raw events.
function parse(s) {
  if (typeof s !== 'string') return s;
  try {
    return JSON.parse(s);
  } catch {
    return null;
  }
}
export function grade(step, { current, events, activity }, state = {}) {
  const calls = events.filter((e) => e.type === 'tool_call').map((e) => e.payload);
  const result = new Map(
    events.filter((e) => e.type === 'tool_result').map((e) => [e.payload.toolCallId, e.payload])
  );
  const lastResult = events.findLastIndex((e) => e.type === 'tool_result');
  const answer = events
    .slice(lastResult + 1)
    .filter((e) => e.type === 'assistant_text')
    .map((e) => e.payload.content)
    .join('\n')
    .trim();
  const ok = (c) => result.get(c.toolCallId)?.isError === false;
  const tools = calls.map((c) => c.toolName);
  const problems = [];
  const facts = step.facts ?? [];
  const completed = current.status === 'completed';
  if (!completed) problems.push(current.status);
  if (step.reject?.some((f) => f.test(answer)) || !facts.every((f) => f.test(answer)))
    problems.push('answer');
  for (const tool of step.tools ?? [])
    if (!calls.some((c) => c.toolName === tool && ok(c))) problems.push('missing-' + tool);
  if (
    (step.noTools && tools.length) ||
    (step.only && tools.some((t) => !step.only.includes(t))) ||
    step.forbid?.some((t) => tools.includes(t))
  )
    problems.push('unexpected-tool');
  const hasPath = (c, path) => c.args.path === path || c.args.path?.endsWith('/' + path);
  if (
    step.reuse &&
    (!state.path ||
      !['read', 'grep'].every((name) =>
        calls.some((c) => c.toolName === name && ok(c) && hasPath(c, state.path))
      ))
  )
    problems.push('snapshot-reuse');
  const outputs = (name) =>
    calls.filter((c) => c.toolName === name && ok(c)).map((c) => result.get(c.toolCallId).result);
  if (
    step.blocked &&
    !(
      calls.length === 1 &&
      result.get(calls[0].toolCallId)?.isError &&
      parse(result.get(calls[0].toolCallId).result)?.error === 'blocked'
    )
  )
    problems.push('policy');
  if (
    step.snippet &&
    !outputs('web_search').some((s) =>
      parse(s)?.results?.some((row) => answer.includes('](' + row.url + ')'))
    )
  )
    problems.push('snippet-source');
  if (
    step.written?.some(
      ([path, id]) =>
        !calls.some(
          (c) => c.toolName === 'write' && ok(c) && hasPath(c, path) && c.args.content.includes(id)
        )
    )
  )
    problems.push('setup');
  if (step.evidence) {
    if (step.children) {
      const children = new Map(
        outputs('wait_agent')
          .flatMap((s) => parse(s)?.items ?? [])
          .filter((item) => item.profile === 'explore' && item.result?.status === 'completed')
          .map((item) => [item.agentId, item.result.summary])
      );
      if (
        children.size !== step.children ||
        step.evidence.some(([, id]) => ![...children.values()].some((s) => s.includes(id)))
      )
        problems.push('child-results');
    } else if (
      step.evidence.some(
        ([path, id]) =>
          !calls.some(
            (c) =>
              c.toolName === 'read' &&
              ok(c) &&
              hasPath(c, path) &&
              result.get(c.toolCallId).result.includes(id)
          )
      )
    )
      problems.push('read-evidence');
  }
  if (
    step.source &&
    !calls.some(
      (c, i) =>
        c.toolName === 'web_search' &&
        ok(c) &&
        calls.slice(i + 1).some((v) => v.toolName === 'fetch_url' && ok(v))
    )
  )
    problems.push('search-order');
  if (step.url || step.source) {
    const pages = outputs('fetch_url')
      .map(parse)
      .filter((p) => p?.finalUrl);
    const sources = pages.filter((p) =>
      step.url ? p.finalUrl.split('#')[0] === step.url.split('#')[0] : step.source.test(p.finalUrl)
    );
    if (step.snapshot) {
      state.path = sources.find((p) => p.path && p.truncated && !p.extractionLimited)?.path;
      if (!state.path) problems.push('missing-snapshot');
    }
    const cited = sources.filter((p) => answer.includes('](' + p.finalUrl + ')'));
    if (!cited.length) problems.push('citation');
    if (!cited.some((p) => facts.every((f) => f.test(p.content)))) problems.push('evidence');
    if (tools.some((t) => !['web_search', 'fetch_url', 'read', 'grep', 'tool_search'].includes(t)))
      problems.push('unexpected-tool');
  }
  const metrics = measure(current, activity, result, tools);
  if (metrics.children < (step.children ?? 0)) problems.push('missing-child');
  if (metrics.requests === 0) problems.push('missing-usage');
  return { completed, problems, ...metrics };
}

function measure(current, activity, result, tools) {
  const children = new Set(
    activity.filter((a) => a.type === 'subagent').map((a) => a.progress.agentId)
  ).size;
  const childRequests = activity.filter(
    (a) =>
      a.type === 'subagent' &&
      a.progress.measurement &&
      ['model', 'summary_request'].includes(a.progress.activity)
  );
  const metrics = activity
    .map((a) => (a.type === 'subagent' ? a.progress : a))
    .filter((a) => a.measurement);
  const measured = metrics.filter(
    (a) => a.activity === 'model' || a.activity === 'summary_request'
  );
  const sum = (key) => measured.reduce((n, a) => n + a.measurement[key], 0);
  const childInput = childRequests.reduce((n, a) => {
    const m = a.progress.measurement;
    return n + m.input + m.cacheRead + m.cacheWrite;
  }, 0);
  return {
    tools,
    children,
    childInput,
    errors: [...result.values()].filter((r) => r.isError).length,
    resultBytes: [...result.values()].reduce((n, r) => n + Buffer.byteLength(r.result), 0),
    elapsedMs: current.completedAt - current.createdAt,
    input: sum('input'),
    output: sum('output'),
    cacheRead: sum('cacheRead'),
    cacheWrite: sum('cacheWrite'),
    summaries: metrics.filter((a) => a.activity === 'summary').length,
    requests: measured.length,
    retries: metrics.filter((a) => a.activity === 'retry').length,
    degraded: metrics.some((a) => a.measurement.degraded),
    estimates: measured
      .filter((a) => a.measurement.estimated != null)
      .map((a) => {
        const m = a.measurement;
        return {
          estimated: m.estimated,
          window: m.window,
          input: m.input,
          cacheRead: m.cacheRead,
          cacheWrite: m.cacheWrite,
        };
      }),
  };
}
export function summarize(task, turns, trial) {
  const summaryCount = turns.reduce((n, t) => n + t.summaries, 0);
  const sufficientPressure = summaryCount >= (task.summaries ?? 0);
  const passed =
    sufficientPressure &&
    !turns.some((m) => m.degraded) &&
    turns.length === task.steps.length &&
    turns.every((m) => m.problems.length === 0);
  return { name: task.name, trial, passed, summaryCount, sufficientPressure, turns };
}

export function totals(rows) {
  const turns = rows.flatMap((row) => row.turns);
  const sum = (k) => turns.reduce((n, t) => n + t[k], 0);
  const estimates = turns
    .flatMap((t) => t.estimates)
    .map((m) => [m.estimated, m.input + m.cacheRead + m.cacheWrite])
    .filter(([, actual]) => actual > 0);
  const percentile = (values, p) =>
    values.length ? values.sort((a, b) => a - b)[Math.ceil(values.length * p) - 1] : null;
  const time = rows.map((r) => r.turns.reduce((n, t) => n + t.elapsedMs, 0));
  return {
    cases: rows.length,
    passed: rows.filter((row) => row.passed).length,
    turns: turns.length,
    medianCaseMs: percentile(time, 0.5),
    p95CaseMs: percentile(time, 0.95),
    requests: sum('requests'),
    toolErrors: sum('errors'),
    resultBytes: sum('resultBytes'),
    input: sum('input'),
    output: sum('output'),
    cacheRead: sum('cacheRead'),
    cacheWrite: sum('cacheWrite'),
    childInputIncludingCache: sum('childInput'),
    retries: sum('retries'),
    summaries: sum('summaries'),
    degraded: turns.filter((t) => t.degraded).length,
    discoveryCalls: turns.flatMap((t) => t.tools).filter((name) => name === 'tool_search').length,
    samples: estimates.length,
    underestimated: estimates.filter(([e, a]) => e < a).length,
    medianAbsoluteErrorTokens: percentile(
      estimates.map(([e, a]) => Math.abs(e - a)),
      0.5
    ),
  };
}
