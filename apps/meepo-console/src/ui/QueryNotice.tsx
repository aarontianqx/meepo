import type { QueryResult } from '../api/query';
import { Button } from './Button';
export function QueryNotice({
  query,
  label,
}: {
  query: QueryResult<unknown>;
  label: string;
}): React.JSX.Element | null {
  if (!query.error) return null;
  return (
    <div className='card card-pad row' role='status'>
      <div className='stack-sm'>
        <strong>
          {label} ·{' '}
          {query.updatedAt
            ? `Last updated ${new Date(query.updatedAt).toLocaleTimeString()} · stale`
            : 'Unavailable'}
        </strong>
        <span className='muted'>{query.error}</span>
      </div>
      <span className='spacer' />
      <Button size='sm' loading={query.fetching} onClick={() => void query.refresh()}>
        Retry
      </Button>
    </div>
  );
}
