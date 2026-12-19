import type { RunActivity, Measurement } from '../../api/contract.generated';
import { compactNumber, duration } from '../../lib/format';

function input(m: Measurement): number {
  return m.input + m.cacheRead + m.cacheWrite;
}

export function UsageDetails({ events }: { events: RunActivity[] }): React.JSX.Element {
  const model = events.filter((e) => e.activity === 'model').at(-1)?.measurement;
  const summaries = events.filter((e) => e.activity === 'summary');
  const summaryCost = summaries.reduce(
    (n, e) => n + input(e.measurement) + e.measurement.output,
    0
  );
  const cache = events.reduce((n, e) => n + e.measurement.cacheRead, 0);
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
          Cache reads <b>{compactNumber(cache)}</b>
        </span>
        <span>
          Compactions <b>{summaries.length}</b> · {compactNumber(summaryCost)} tokens
        </span>
        {events.some((e) => e.measurement.degraded) ? (
          <strong className='text-danger'>Partial context</strong>
        ) : null}
      </div>
      {events.map(({ activity, measurement: m }, index) => {
        const tokens = input(m) + m.output;
        return (
          <div className='run-sample' key={index}>
            <span>{duration(m.elapsedMs)}</span>
            <b>{activity}</b>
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
