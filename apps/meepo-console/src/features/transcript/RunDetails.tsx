import { QueryNotice } from '../../ui/QueryNotice';
import { useState } from 'react';
import type { RunView } from '../../api/contract.generated';
import { api } from '../../api/endpoints';
import { keys } from '../../api/keys';
import { useQuery } from '../../api/query';
import { compactNumber } from '../../lib/format';
import { ACTIVE_RUN, terminalReason } from '../../lib/status';

import { UsageDetails } from './UsageDetails';

export function RunDetails({ runs }: { runs: RunView[] }): React.JSX.Element | null {
  const [open, setOpen] = useState(false);
  const [id, select] = useState('');
  const ordered = [...runs].sort((a, b) => b.createdAt - a.createdAt);
  const run = ordered.find((r) => r.id === id) ?? ordered[0];
  const activity = useQuery(run ? keys.runActivity(run.id) : null, () => api.runActivity(run.id), {
    enabled: open,
    interval: run && ACTIVE_RUN.has(run.status) ? 3000 : undefined,
  });
  if (!run) return null;
  return (
    <details className='run-details' open={open} onToggle={(e) => setOpen(e.currentTarget.open)}>
      <summary>
        Run details · {run.status}
        {run.delivery && ` · Reply ${run.delivery === 'silent' ? 'not required' : run.delivery}`}
        {run.deliveryError && ` (${run.deliveryError.replaceAll('_', ' ')})`}{' '}
        {run.terminalReason && ` · ${terminalReason(run.terminalReason)}`}
        {run.usage &&
          ` · ${compactNumber(run.usage.inputTokens + run.usage.outputTokens)} tokens total`}
      </summary>
      {open && (
        <div className='run-samples'>
          <QueryNotice query={activity} label='Measurements' />
          {ordered.length > 1 && (
            <select aria-label='Run' value={id} onChange={(e) => select(e.target.value)}>
              <option value=''>Latest run</option>
              {ordered.map((r) => (
                <option key={r.id} value={r.id}>
                  {new Date(r.createdAt).toLocaleString()} · {r.status}
                </option>
              ))}
            </select>
          )}
          {activity.error && !activity.data ? null : activity.data?.length ? (
            <UsageDetails events={activity.data} />
          ) : activity.data ? (
            'No measurements reported.'
          ) : (
            'Loading…'
          )}
        </div>
      )}
    </details>
  );
}
