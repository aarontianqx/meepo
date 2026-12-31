import { QueryNotice } from '../../ui/QueryNotice';
import { useState } from 'react';
import type { EventSource, BindingView, ExtensionOption } from '../../api/contract.generated';
import { api } from '../../api/endpoints';
import { keys } from '../../api/keys';
import { invalidate, useQuery } from '../../api/query';
import { spaceHref } from '../../app/router';
import { useMe, useSpace } from '../../app/context';
import { Badge } from '../../ui/Badge';
import { Button } from '../../ui/Button';
import { Field, Input, Select, Checkbox } from '../../ui/Form';
import { EmptyState, ErrorState, ListSkeleton, Time } from '../../ui/Misc';
import { useAction } from '../../ui/useAction';

export function ExtensionSettings(): React.JSX.Element {
  const { id } = useSpace();
  const me = useMe();
  const query = useQuery(keys.extensions(id), () => api.extensions(id));
  const members = useQuery(keys.members(id), () => api.listMembers(id));
  if (query.error && !query.data)
    return <ErrorState message={query.error} onRetry={() => void query.refresh()} />;
  if (members.error && !members.data)
    return <ErrorState message={members.error} onRetry={() => void members.refresh()} />;
  if (!query.data || !members.data) return <ListSkeleton rows={2} />;
  const { bindings, options, degraded } = query.data;
  const aliases = [...new Set([...options, ...bindings].map((o) => o.alias))].sort();
  const owner = members.data?.some((m) => m.userId === me.userId && m.role === 'owner') ?? false;
  return (
    <>
      {query.data && <QueryNotice query={query} label='Extensions' />}
      <Sources owner={owner} />
      {members.data && <QueryNotice query={members} label='Members' />}
      {degraded ? (
        <div role='alert' className='card card-pad'>
          Reload failed. The server is using the last valid configuration with revoked tools
          excluded.
        </div>
      ) : null}
      {aliases.length === 0 ? (
        <div className='card'>
          <EmptyState icon='plug' title='No server extensions available'>
            The deployment administrator can make tools available to this space. Worker tools are
            managed on each machine.
          </EmptyState>
        </div>
      ) : (
        <p className='muted'>
          Choose one server implementation per tool. Changes apply to new runs. Disabling a tool
          requests cancellation of active calls.{' '}
          {owner ? '' : 'Only the space owner can change these settings.'}
        </p>
      )}
      {aliases.map((alias) => {
        const binding = bindings.find((b) => b.alias === alias);
        return (
          <ToolCard
            key={[id, alias, binding?.revision].join('/')}
            alias={alias}
            binding={binding}
            options={options.filter((o) => o.alias === alias)}
            owner={owner}
          />
        );
      })}
    </>
  );
}
function ToolCard({
  alias,
  binding,
  options,
  owner,
}: {
  alias: string;
  binding: BindingView | undefined;
  options: ExtensionOption[];
  owner: boolean;
}): React.JSX.Element {
  const { id } = useSpace();
  const { run, pending } = useAction();
  const saved = binding?.installationId ?? '';
  const [choice, setChoice] = useState(saved);
  const [key, setKey] = useState('');
  const [clear, setClear] = useState(false);
  const option = options.find((o) => o.installationId === choice);
  const missing =
    saved &&
    !options.some((o) => o.installationId === saved && o.exportName === binding?.exportName);
  const dirty = choice !== saved || key.length > 0 || clear;
  const change = (value: string) => {
    setChoice(value);
    setKey('');
    setClear(false);
  };
  const save = async (): Promise<void> => {
    const done = await run(
      () =>
        api.bindExtension(id, {
          alias,
          revision: binding?.revision ?? 0,
          installationId: option?.installationId ?? null,
          exportName: option?.exportName ?? null,
          credential: key || null,
          clearCredential: clear,
        }),
      { success: 'Extension saved' }
    );
    if (done) {
      setKey('');
      invalidate(keys.extensions(id));
    }
  };
  return (
    <form
      className='card card-pad stack'
      onSubmit={(e) => {
        e.preventDefault();
        void save();
      }}
    >
      <div className='row'>
        <h3 className='card-title mono' style={{ flex: 1 }}>
          {alias}
        </h3>
        <Badge tone={missing ? 'warn' : saved ? 'ok' : 'neutral'}>
          {missing ? 'Unavailable' : saved ? 'Enabled' : 'Disabled'}
        </Badge>
      </div>
      <Field
        label='Server implementation'
        hint={
          option
            ? [
                option.source === 'mcp' ? 'MCP' : 'WebAssembly',
                option.exportName,
                option.version.slice(0, 12),
                option.allowTickets ? 'Sessions and tickets' : 'Sessions only',
              ].join(' · ')
            : 'This tool is unavailable to new runs.'
        }
      >
        <Select
          disabled={!owner || pending}
          value={choice}
          onChange={(e) => change(e.target.value)}
        >
          <option value=''>Disabled</option>
          {missing ? (
            <option disabled value={saved}>
              {saved} (unavailable)
            </option>
          ) : null}
          {options.map((o) => (
            <option key={o.installationId} value={o.installationId}>
              {o.installationId}
            </option>
          ))}
        </Select>
      </Field>
      {option?.acceptsKey && owner ? (
        <>
          <Field
            label='Authorization header'
            optional
            hint='A saved credential cannot be read back. Switching implementations removes it.'
          >
            <Input
              type='password'
              autoComplete='new-password'
              disabled={clear}
              value={key}
              onChange={(e) => setKey(e.target.value)}
              placeholder={
                saved === choice && binding?.hasKey ? 'Credential saved' : 'Use deployment default'
              }
            />
          </Field>
          {saved === choice && binding?.hasKey ? (
            <Checkbox
              label='Remove saved credential'
              checked={clear}
              onChange={(v) => {
                setClear(v);
                setKey('');
              }}
            />
          ) : null}
        </>
      ) : null}
      {binding ? (
        <div className='muted'>
          {binding.calls} calls · {binding.failures} failed · {binding.truncated} truncated ·{' '}
          {binding.averageMs} ms average ({binding.averageQueueMs} ms queued)
          {binding.lastError ? ' · Last error ' + binding.lastError : ''}
        </div>
      ) : null}
      {owner ? (
        <div className='row'>
          <Button
            type='submit'
            variant='primary'
            loading={pending}
            disabled={!dirty || Boolean(choice && !option)}
          >
            Save changes
          </Button>
          {dirty ? <Button onClick={() => change(saved)}>Reset</Button> : null}
        </div>
      ) : null}
    </form>
  );
}

function Sources({ owner }: { owner: boolean }) {
  const { id } = useSpace();
  const q = useQuery(keys.eventSources(id), () => api.eventSources(id), { interval: 15000 });
  if (q.error) return <ErrorState message={q.error} onRetry={() => void q.refresh()} />;
  return (
    <>
      {q.data?.map((source) => (
        <SourceCard key={id + source.id + source.revision} source={source} owner={owner} />
      ))}
    </>
  );
}
function SourceCard({ source, owner }: { source: EventSource; owner: boolean }) {
  const { id } = useSpace();
  const { run, pending } = useAction();
  const [mode, setMode] = useState(source.mode);
  const [audience, setAudience] = useState(source.audience);
  const save = async () => {
    const ok = await run(
      () => api.updateSource(id, { id: source.id, revision: source.revision, mode, audience }),
      { success: 'Event source updated' }
    );
    if (ok) invalidate(keys.eventSources(id));
  };
  return (
    <form
      className='card card-pad stack'
      onSubmit={(e) => {
        e.preventDefault();
        void save();
      }}
    >
      <div className='row'>
        <strong>{source.id}</strong>
        <Badge>{source.mode}</Badge>
      </div>
      <div className='muted'>
        Event source · {source.pending} pending · {source.incomplete} incomplete
      </div>
      {source.recent.length > 0 && (
        <details>
          <summary>Recent deliveries</summary>
          {source.recent.map((entry, index) => (
            <div className='row' key={index}>
              <Badge>{entry.status}</Badge>
              {entry.sessionId ? (
                <a className='truncate' href={spaceHref(id, 'conversations', entry.sessionId)}>
                  {entry.route}
                </a>
              ) : (
                <span className='truncate'>{entry.route}</span>
              )}
              <span className='spacer' />
              <Time at={entry.createdAt} />
            </div>
          ))}
        </details>
      )}
      <Field label='Delivery'>
        <Select disabled={!owner || pending} value={mode} onChange={(e) => setMode(e.target.value)}>
          <option value='active'>Active</option>
          <option value='paused'>Pause delivery, keep receiving</option>
          <option value='disabled'>Disable source</option>
        </Select>
      </Field>
      <Field label='Tool access outside assigned work'>
        <Select
          disabled={!owner || pending}
          value={audience}
          onChange={(e) => setAudience(e.target.value)}
        >
          <option value='members'>Space members only</option>
          <option value='references'>Also allow individual references</option>
          <option value='all'>All participants</option>
        </Select>
      </Field>
      <p className='muted'>
        Closing a conversation keeps the source active. New events can open a fresh conversation.
        Pause delivery to prevent new work.
      </p>
      {owner && (
        <div>
          <Button
            disabled={pending || (mode === source.mode && audience === source.audience)}
            type='submit'
          >
            Save source
          </Button>
        </div>
      )}
    </form>
  );
}
