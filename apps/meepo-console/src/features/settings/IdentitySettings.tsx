import { useEffect, useState, useCallback } from 'react';
import { errorMessage, request } from '../../api/client';
import type { Change, Dashboard } from '../../api/contract.generated';
import { AccountsDashboard } from './AccountsDashboard';
import { personal } from './personalApi';

export function IdentitySettings({ space }: { space?: string }): React.JSX.Element {
  const [data, setData] = useState<Dashboard>();
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const call = useCallback(
    <T,>(body?: Change): Promise<T> =>
      space
        ? request<T>(
            body ? 'POST' : 'GET',
            '/api/spaces/' + encodeURIComponent(space) + '/identity',
            body
          )
        : personal<T>('accounts', body),
    [space]
  );
  const refresh = useCallback(
    async (body?: Change): Promise<void> => {
      setError('');
      setBusy(true);
      try {
        if (body) {
          const { url } = await call<{ url?: string }>(body);
          if (url) {
            location.assign(url);
            return;
          }
        }
        setData(await call<Dashboard>());
      } catch (e) {
        setError(errorMessage(e));
      } finally {
        setBusy(false);
      }
    },
    [call]
  );
  useEffect(() => {
    void refresh();
  }, [refresh]);
  return (
    <AccountsDashboard data={data} admin={!!space} error={error} busy={busy} refresh={refresh} />
  );
}
