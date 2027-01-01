import { useState } from 'react';
import type { Change, Dashboard, Provider } from '../../api/contract.generated';
import { Badge } from '../../ui/Badge';
import { Button } from '../../ui/Button';
import { Checkbox, Input, Field, Select } from '../../ui/Form';
import { Callout, Time } from '../../ui/Misc';
import { useConfirm } from '../../ui/Modal';

export function AccountsDashboard({
  data,
  admin,
  error,
  busy,
  refresh,
}: {
  data: Dashboard | undefined;
  admin: boolean;
  error: string;
  busy: boolean;
  refresh: (body?: Change) => Promise<void>;
}): React.JSX.Element {
  const granted = new Set(data?.bindings.filter((b) => b.connection).map((b) => b.provider));
  const sections = admin
    ? [{ title: '', items: data?.providers }]
    : [
        {
          title: 'Authorized for ' + (data?.space ?? ''),
          items: data?.providers.filter((p) => granted.has(p.id)),
        },
        { title: 'Available services', items: data?.providers.filter((p) => !granted.has(p.id)) },
      ];
  return (
    <div className='stack'>
      {error && <Callout tone='danger'>{error}</Callout>}
      <section className='stack-sm'>
        <div className='row account-heading'>
          <h3 className='card-title'>
            {admin ? 'Tool accounts' : 'Space'} · {data?.space}
          </h3>
          <Button size='sm' onClick={() => void refresh()} loading={busy}>
            Refresh
          </Button>
        </div>
        <p className='muted'>
          {admin
            ? 'Enable services for this space. Shared accounts can be used for requests without a personal binding.'
            : 'Connect an account, then choose whether this space may use it for your requests. Only authorize a space if you trust its current and future workers. Machine owners can access credentials used by their processes.'}
        </p>
        {data && !data.providers.length && (
          <p>
            {admin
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
      {data &&
        sections.map(({ title, items }) =>
          items?.length ? (
            <section className='stack-sm' key={title}>
              {title && <h2 className='card-title'>{title}</h2>}
              {items.map((p) => (
                <AccountCard
                  key={JSON.stringify([p.id, data.bindings.find((b) => b.provider === p.id)])}
                  provider={p}
                  data={data}
                  admin={admin}
                  busy={busy}
                  change={refresh}
                />
              ))}
            </section>
          ) : null
        )}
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
        <details className='card card-pad account-details'>
          <summary>Recent authorization decisions</summary>
          <div className='stack-sm'>
            <p className='muted'>
              This records access to credentials. The service may still reject the command.
            </p>
            {data.audit.map((e, i) => (
              <div key={i} className='row'>
                <span className='muted'>{new Date(e.at).toLocaleString()}</span>
                <strong>{e.command}</strong>
                <span>
                  {e.provider} · {e.operation} · {e.outcome}
                </span>
                {admin && <small>{e.worker}</small>}
              </div>
            ))}
          </div>
        </details>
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
          title: 'Remove this connection from all spaces?',
          message:
            'All spaces using this connection will lose access. Managed processes will stop. This does not delete your external account or revoke the token at the service.',
          tone: 'danger',
        }).then((ok) => (ok ? change({ action: 'delete', connection: id }) : undefined))
      }
    >
      Remove from all spaces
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
    allowShared: false,
    automationOnly: true,
    allowExec: false,
  };
  const [replace, setReplace] = useState('');
  const [token, setToken] = useState('');
  const [exec, setExec] = useState(b?.exec ?? false);
  const confirm = useConfirm();
  const canExec = p.allowExec && policy.allowExec;
  const accounts = data.connections.filter((c) => c.provider === provider);
  const current = accounts.find((c) => c.id === b?.connection);
  const [expanded, setExpanded] = useState(admin || (!current && accounts.length > 0));
  const coverage = data.workers.filter((m) => m.adapters[provider]?.length);
  const commands = [...new Set(coverage.flatMap((m) => m.adapters[provider] ?? []))].filter(
    (c) => c !== 'auth exec'
  );
  const hosts = [...new Set(coverage.map((m) => m.name))];
  const recent = data.audit.find(
    (e) =>
      e.provider === provider &&
      e.outcome === (admin ? (p.channel ? 'application' : 'shared') : 'personal')
  );
  const canGrant = policy.enabled && (!admin || policy.allowShared);
  async function grant(connection: string): Promise<void> {
    if (
      await confirm({
        title: 'Grant access to ' + data.space + '?',
        message:
          'Eligible workers in this space can use the account for all operations permitted by the service. Changing access stops existing managed processes.' +
          (exec && canExec ? ' Any program launched via auth exec can read your credentials.' : ''),
      })
    ) {
      await change({ action: 'grant', provider, connection, exec: canExec && exec });
    }
  }
  return (
    <section className='card card-pad stack account-card'>
      <div className='row-wrap'>
        <h3 className='card-title'>{p.name}</h3>
        {current && (
          <Badge tone={canGrant ? 'ok' : 'neutral'}>{canGrant ? 'Authorized' : 'Paused'}</Badge>
        )}
        <span className='spacer' />
        {!admin && (
          <Button
            size='sm'
            aria-expanded={expanded}
            onClick={() => {
              setToken('');
              setReplace('');
              setExec(b?.exec ?? false);
              setExpanded(!expanded);
            }}
          >
            {expanded
              ? 'Close'
              : current
                ? 'Manage access'
                : accounts.length
                  ? 'Choose account'
                  : 'Connect account'}
          </Button>
        )}
      </div>
      <div className='stack-sm'>
        {current ? (
          <div className='row-wrap'>
            <strong>{current.label}</strong>
            {b?.exec && <Badge tone='warn'>Custom programs allowed</Badge>}
          </div>
        ) : (
          p.description && <p className='muted'>{p.description}</p>
        )}
        <div className='row-wrap muted'>
          {commands.map((c) => (
            <code key={c}>{c}</code>
          ))}
          <span>
            {coverage.length
              ? coverage.length + ' ' + (coverage.length === 1 ? 'worker' : 'workers')
              : 'No worker has reported support yet'}
          </span>
          {recent && <Time at={recent.at} prefix='Last authorized request ' />}
        </div>
      </div>
      {expanded && (
        <div className='stack account-options'>
          {hosts.length > 0 && <small className='muted'>Reported by {hosts.join(', ')}</small>}
          {admin && p.channel && (
            <Callout tone='warn'>
              Enabling this service lets all admitted participants and background tasks use the
              space bot. Trusted workers receive short-lived credentials with the bot’s permissions.
              Personal access requires a separate grant.
            </Callout>
          )}
          {admin &&
            (['enabled', 'allowShared', 'automationOnly', 'allowExec'] as const)
              .filter(
                (k) =>
                  k === 'enabled' ||
                  (policy.enabled &&
                    (k === 'allowExec'
                      ? p.allowExec
                      : !p.oauth && (k !== 'automationOnly' || policy.allowShared)))
              )
              .map((k) => (
                <Checkbox
                  key={k}
                  checked={policy[k]}
                  label={
                    {
                      enabled: 'Enable in this space',
                      allowShared: 'Allow a shared account for this space',
                      automationOnly: 'Restrict shared access to unattended automation',
                      allowExec: 'Allow grants for custom programs',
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
          {canGrant && accounts.length > 0 && !(admin && p.oauth) && (
            <Field
              label='Save credentials to'
              hint={
                replace
                  ? 'Replacing updates all spaces using this connection.'
                  : 'A new connection needs a separate grant. Existing access stays unchanged.'
              }
            >
              <Select
                value={replace}
                disabled={busy}
                onChange={(e) => {
                  setReplace(e.target.value);
                  setToken('');
                }}
              >
                <option value=''>New connection</option>
                {accounts.map((c) => (
                  <option key={c.id} value={c.id}>
                    {c.label} · {c.id.slice(-8)}
                    {current?.id === c.id ? ' (this space)' : ''}
                  </option>
                ))}
              </Select>
            </Field>
          )}
          {canGrant &&
            (p.oauth ? (
              admin ? (
                <p>OAuth connections are personal.</p>
              ) : (
                <Button
                  disabled={busy}
                  onClick={() =>
                    void change({ action: 'oauth', provider, replace: replace || undefined })
                  }
                >
                  {replace ? 'Reconnect selected account' : 'Continue with ' + p.name}
                </Button>
              )
            ) : (
              <form
                className='stack'
                onSubmit={(e) => {
                  e.preventDefault();
                  setToken('');
                  void change({
                    action: 'connect',
                    provider,
                    token,
                    replace: replace || undefined,
                  });
                  setReplace('');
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
                    {replace ? 'Verify and replace' : 'Verify and save'}
                  </Button>
                </div>
              </form>
            ))}
          {canExec && (
            <Checkbox
              checked={exec}
              onChange={setExec}
              label='Allow custom programs to receive credentials when granting access'
            />
          )}
          {accounts.map((c) => (
            <div className='row-wrap' key={c.id}>
              <strong>{c.label}</strong>
              {accounts.length > 1 && <span className='muted mono'>{c.id.slice(-8)}</span>}
              {c.id === b?.connection && (
                <>
                  <span>
                    {canGrant ? 'Authorized for ' : 'Paused in '}
                    {data.space}
                  </span>
                  <Button
                    size='sm'
                    disabled={busy}
                    onClick={() => void change({ action: 'revoke', provider })}
                  >
                    Revoke for this space
                  </Button>
                </>
              )}
              {canGrant && (c.id !== b?.connection || b.exec !== (exec && canExec)) && (
                <Button
                  size='sm'
                  variant='primary'
                  disabled={busy}
                  onClick={() => void grant(c.id)}
                >
                  {c.id === b?.connection
                    ? 'Update permissions'
                    : current
                      ? 'Switch account'
                      : 'Authorize for ' + data.space}
                </Button>
              )}
              <DeleteAccount id={c.id} busy={busy} change={change} />
            </div>
          ))}
        </div>
      )}
    </section>
  );
}
