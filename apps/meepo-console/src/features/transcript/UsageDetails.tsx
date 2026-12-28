import type { RunActivity, Measurement, ChildActivity } from '../../api/contract.generated';
import { compactNumber, duration } from '../../lib/format';

function input(m: Measurement): number {
  return m.input + m.cacheRead + m.cacheWrite;
}

export function UsageDetails({ events: records }: { events: RunActivity[] }): React.JSX.Element {
  const events = records.filter((e) => e.type === 'run_metric');
  const children = new Map<string, ChildActivity[]>();
  for (const entry of records) {
    if (entry.type !== 'subagent') continue;
    const child = entry.progress;
    const group = children.get(child.executionId) ?? [];
    group.push(child);
    children.set(child.executionId, group);
  }
  const model = events.filter((e) => e.activity === 'model').at(-1)?.measurement;
  const summaries = events.filter((e) => e.activity === 'summary');
  const summaryCost = events
    .filter((e) => e.activity === 'summary_request' || e.activity === 'summary')
    .reduce((n, e) => n + input(e.measurement) + e.measurement.output, 0);
  const usage = records.flatMap((entry) => {
    if (entry.type === 'run_metric') return [entry.measurement];
    if (entry.type === 'subagent' && entry.progress.measurement)
      return [entry.progress.measurement];
    return [];
  });
  const cacheRead = usage.reduce((n, m) => n + m.cacheRead, 0);
  const cacheWrite = usage.reduce((n, m) => n + m.cacheWrite, 0);
  return (
    <>
      <div className='run-stats'>
        {model?.window ? (
          <span>
            Last input{' '}
            <b>
              {compactNumber(input(model) || model.estimated || 0)} / {compactNumber(model.window)}
            </b>
            {!input(model) && ' est.'}
          </span>
        ) : null}
        <span>
          Cache reads <b>{compactNumber(cacheRead)}</b> · writes <b>{compactNumber(cacheWrite)}</b>
        </span>
        <span>
          Compactions <b>{summaries.length}</b> · {compactNumber(summaryCost)} tokens
        </span>
        {events.some((e) => e.measurement.degraded) ? (
          <strong className='text-danger'>Partial context</strong>
        ) : null}
      </div>
      {[...children].map(([execution, steps]) => {
        const last = steps[steps.length - 1];
        const usage = steps.flatMap((step) => (step.measurement ? [step.measurement] : []));
        const cost = usage.reduce((n, m) => n + input(m) + m.output, 0);
        return (
          <details className='child-run' key={execution}>
            <summary>
              <b>{last.profile}</b> · {last.agentId.slice(0, 8)} · #{last.instructionSeq} ·{' '}
              {last.state}
              {last.outcome && last.outcome !== 'unknown' ? ' (' + last.outcome + ')' : ''} ·{' '}
              {cost ? compactNumber(cost) + ' tokens' : 'Usage unknown'}
            </summary>
            <div className='run-stats'>
              Queued {duration(last.queueMs)} · Execution {duration(last.elapsedMs)} ·{' '}
              {steps.filter((s) => s.activity === 'summary').length} compactions
            </div>
            {steps
              .filter((s) => s.toolName || s.measurement)
              .map((s, i) => (
                <div key={i} className='run-sample'>
                  <span>{duration(s.elapsedMs)}</span>
                  <b>{s.toolName ?? s.activity}</b>
                  {s.measurement && (
                    <span>
                      {input(s.measurement)} in · {s.measurement.output} out ·{' '}
                      {s.measurement.cacheRead}/{s.measurement.cacheWrite} cache R/W{' '}
                      {s.measurement.degraded ? '· Partial context' : ''}
                    </span>
                  )}
                </div>
              ))}
          </details>
        );
      })}
      {events.map(({ activity, measurement: m }, index) => {
        const tokens = input(m) + m.output;
        return (
          <div className='run-sample' key={index}>
            <span>{duration(m.elapsedMs)}</span>
            <b>{activity.replaceAll('_', ' ')}</b>
            <span>
              {m.estimated !== null
                ? m.after !== null
                  ? `${m.estimated} → ${m.after}`
                  : `est. ${m.estimated}`
                : null}
            </span>
            <span>
              {tokens
                ? `${input(m)} in · ${m.output} out · ${m.cacheRead}/${m.cacheWrite} cache R/W`
                : activity === 'model'
                  ? 'Usage unknown'
                  : ''}
            </span>
          </div>
        );
      })}
    </>
  );
}
