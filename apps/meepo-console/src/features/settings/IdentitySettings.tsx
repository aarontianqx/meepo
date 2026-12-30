import { useEffect, useState, useCallback } from 'react';
import { errorMessage, request } from '../../api/client';
import type { Change, Dashboard, Provider } from '../../api/contract.generated';
import { Button } from '../../ui/Button';
import { Checkbox, Input, Field } from '../../ui/Form';
import { Callout } from '../../ui/Misc';
import { useConfirm } from '../../ui/Modal';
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
    <div className='stack'>
      {error && <Callout tone='danger'>{error}</Callout>}
      <section className='card card-pad stack'>
        <div className='row'>
          <h3 className='card-title'>
            {space ? 'Shared accounts' : 'Personal access'} · {data?.space}
          </h3>
          <Button size='sm' onClick={() => void refresh()} loading={busy}>
            Refresh
          </Button>
        </div>
        <p className='muted'>
          {space
            ? 'Choose which installed providers people can connect to. Shared access applies to eligible requests without a personal binding.'
            : 'Connect an account, then grant this space access. Only grant access if you trust its current and future workers. Machine owners can access credentials used by their processes.'}
        </p>
        {data && !data.providers.length && (
          <p>
            {space
              ? 'No providers installed for this space.'
              : 'No providers enabled in this space.'}
          </p>
        )}
        {!!data?.pending.length && (
          <Callout tone='warn'>
            Waiting for {data.pending.join(', ')}. Granting access can resume unfinished requests in
            their original chats.{' '}
            <Button size='sm' disabled={busy} onClick={() => void refresh({ action: 'cancel' })}>
              Cancel all pending requests
            </Button>
          </Callout>
        )}
      </section>
      {data?.providers.map((p) => (
        <AccountCard
          key={p.id}
          provider={p}
          data={data}
          admin={!!space}
          busy={busy}
          change={refresh}
        />
      ))}
      {data &&
        data.connections
          .filter((c) => !data.providers.some((p) => p.id === c.provider))
          .map((c) => (
            <section className='card card-pad row' key={c.id}>
              {c.label} · {c.provider} (unavailable)
              <DeleteAccount id={c.id} change={refresh} busy={busy} />
            </section>
          ))}
      {!!data?.audit.length && (
        <section className='card card-pad stack'>
          <h3 className='card-title'>Recent access decisions</h3>
          {data.audit.map((e, i) => (
            <div key={i} className='row'>
              <span className='muted'>{new Date(e.at).toLocaleString()}</span>
              <strong>{e.command}</strong>
              <span>
                {e.provider} · {e.operation} · {e.outcome}
              </span>
              <small>{e.worker}</small>
            </div>
          ))}
        </section>
      )}
    </div>
  );
}

type Actions = { busy: boolean; change: (c: Change) => Promise<void> };
function DeleteAccount({ id, busy, change }: Actions & { id: string }): React.JSX.Element {
  const confirm = useConfirm();
  return (
    <Button
      variant='danger'
      size='sm'
      disabled={busy}
      onClick={() =>
        void confirm({
          title: 'Delete account?',
          message:
            'This removes access in every space using this connection and stops managed processes. Revoke the token upstream as well.',
          tone: 'danger',
        }).then((ok) => (ok ? change({ action: 'delete', connection: id }) : undefined))
      }
    >
      Delete
    </Button>
  );
}

function AccountCard({
  data,
  provider: p,
  admin,
  change,
  busy,
}: Actions & { data: Dashboard; provider: Provider; admin: boolean }): React.JSX.Element {
  const provider = p.id;
  const b = data.bindings.find((v) => v.provider === provider);
  const policy = b?.policy ?? {
    enabled: false,
    sharedRead: false,
    sharedWrite: false,
    allowExec: false,
  };
  const [token, setToken] = useState('');
  const [exec, setExec] = useState(false);
  const confirm = useConfirm();
  const canExec = !admin && p.allowExec && policy.allowExec;
  const machines = data.workers.flatMap((m) =>
    m.adapters[provider]?.length ? [m.name + ' · ' + m.adapters[provider].join(', ')] : []
  );
  async function grant(connection: string): Promise<void> {
    if (
      await confirm({
        title: 'Grant access to ' + data.space + '?',
        message:
          'Trusted workers in this space can use this account. Changing a grant stops existing managed processes.' +
          (exec && canExec ? ' Any program launched via auth exec can read your credentials.' : ''),
      })
    ) {
      await change({ action: 'grant', provider, connection, exec: canExec && exec });
      setExec(false);
    }
  }
  return (
    <section className='card card-pad stack'>
      <h3 className='card-title'>{p.name}</h3>
      <p className='muted'>{machines.join(' / ') || 'No worker has reported an adapter.'}</p>
      {admin &&
        (['enabled', 'sharedRead', 'sharedWrite', 'allowExec'] as const)
          .filter(
            (k) =>
              k === 'enabled' || (policy.enabled && (k === 'allowExec' ? p.allowExec : !p.oauth))
          )
          .map((k) => (
            <Checkbox
              key={k}
              checked={policy[k]}
              label={
                {
                  enabled: 'Enable in this space',
                  sharedRead: 'Allow shared reads',
                  sharedWrite: 'Allow shared writes',
                  allowExec: 'Allow personal grants for arbitrary programs',
                }[k]
              }
              onChange={(value) => {
                if (!busy)
                  void change({
                    action: 'configure',
                    provider,
                    policy: {
                      ...policy,
                      [k]: value,
                      allowExec: p.allowExec && (k === 'allowExec' ? value : policy.allowExec),
                    },
                  });
              }}
            />
          ))}
      {policy.enabled &&
        (p.oauth ? (
          admin ? (
            <p>OAuth connections are personal.</p>
          ) : (
            <Button disabled={busy} onClick={() => void change({ action: 'oauth', provider })}>
              Connect with {p.name}
            </Button>
          )
        ) : (
          <form
            className='stack'
            onSubmit={(e) => {
              e.preventDefault();
              setToken('');
              void change({ action: 'connect', provider, token });
            }}
          >
            <Field label='Access token'>
              <Input
                type='password'
                autoComplete='off'
                required
                value={token}
                onChange={(e) => setToken(e.target.value)}
              />
            </Field>
            <div className='row'>
              <Button type='submit' disabled={busy || !token}>
                Verify and save
              </Button>
              <span className='muted'>
                Saving replaces credentials for the same account across spaces.
              </span>
            </div>
          </form>
        ))}
      {canExec && (
        <Checkbox
          checked={exec}
          onChange={setExec}
          label='Include arbitrary programs in the next grant'
        />
      )}
      {data.connections
        .filter((c) => c.provider === provider)
        .map((c) => (
          <div className='row' key={c.id}>
            <strong>{c.label}</strong>
            {c.id === b?.connection && (
              <>
                <span>{b.exec ? 'Granted with exec' : 'Granted'}</span>
                <Button
                  size='sm'
                  disabled={busy}
                  onClick={() => void change({ action: 'revoke', provider })}
                >
                  Revoke
                </Button>
              </>
            )}
            {policy.enabled && (c.id !== b?.connection || b.exec !== (exec && canExec)) && (
              <Button size='sm' variant='primary' disabled={busy} onClick={() => void grant(c.id)}>
                Grant access
              </Button>
            )}
            <DeleteAccount id={c.id} busy={busy} change={change} />
          </div>
        ))}
    </section>
  );
}
