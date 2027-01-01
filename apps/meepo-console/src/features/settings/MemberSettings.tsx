import { QueryNotice } from '../../ui/QueryNotice';
import { useState } from 'react';

import type { RetrievalChange } from '../../api/contract.generated';
import { api } from '../../api/endpoints';
import { keys } from '../../api/keys';
import { invalidate, useQuery } from '../../api/query';
import { useMe, useSpace } from '../../app/context';
import { Avatar, Badge } from '../../ui/Badge';
import { Button } from '../../ui/Button';
import { Field, Input, Select, Switch } from '../../ui/Form';
import { ErrorState, ListSkeleton, Time } from '../../ui/Misc';
import { useConfirm } from '../../ui/Modal';
import { useAction } from '../../ui/useAction';

export function MemberSettings(): React.JSX.Element {
  const space = useSpace();
  const me = useMe();
  const confirm = useConfirm();
  const { run, pending, pendingKey } = useAction();
  const members = useQuery(keys.members(space.id), () => api.listMembers(space.id));
  const [userId, setUserId] = useState('');
  const [operator, setOperator] = useState(false);

  const settings = useQuery(keys.retrieval(space.id), () => api.retrieval(space.id));
  const [person, setPerson] = useState('');
  const [target, setTarget] = useState('');
  if (settings.error && !settings.data)
    return <ErrorState message={settings.error} onRetry={() => void settings.refresh()} />;
  if (members.error && !members.data)
    return <ErrorState message={members.error} onRetry={() => void members.refresh()} />;
  if (!members.data || !settings.data) return <ListSkeleton rows={3} />;

  const isOwner = members.data.some((m) => m.userId === me.userId && m.role === 'owner');
  const refresh = (): void => {
    invalidate(keys.members(space.id));
    invalidate(keys.retrieval(space.id));
  };
  const { people, webhookEnabled } = settings.data;
  const suspended = new Set(settings.data.suspended);
  const available = people.filter((p) => !p.member && !(p.principal && suspended.has(p.principal)));
  const selected = available.find((p) => p.id === person);
  const selectedId = selected?.principal;
  const display = (id: string): string => people.find((p) => p.member === id)?.name ?? id;
  const change = async (body: RetrievalChange): Promise<void> => {
    const result = await run(() => api.changeRetrieval(space.id, body), {
      success: 'Retrieval permissions updated',
      key: body.action,
    });
    if (result) {
      setPerson('');
      setTarget('');
      refresh();
    }
  };

  const membership = async (id: string, action: 'member' | 'operator' | 'suspend' | 'restore') => {
    const label = {
      member: 'Make member',
      operator: 'Make operator',
      suspend: 'Suspend access',
      restore: 'Restore access',
    }[action];
    const message = {
      member: 'Remove management rights and keep workspace access.',
      operator: 'Allow management of conversations, memory and team automation.',
      suspend:
        'Block all linked identities in this space, stop personal work and revoke tool permissions.',
      restore: 'Allow chat access again. Membership, tasks and grants stay inactive.',
    }[action];
    if (!(await confirm({ title: label + ' · ' + display(id), message, confirmLabel: label })))
      return;
    if (await run(() => api.membership(space.id, id, action), { success: 'Access updated' }))
      refresh();
  };
  const add = async (): Promise<void> => {
    const id = userId.trim();
    if (!id) return;
    const added = await run(() => api.membership(space.id, id, operator ? 'operator' : 'member'), {
      success: `${id} added`,
    });
    if (added) {
      setUserId('');
      refresh();
    }
  };

  const remove = async (id: string): Promise<void> => {
    const ok = await confirm({
      title: `Remove ${id}?`,
      message:
        'They lose workspace access. Chat admission and personal grants remain. To revoke both, suspend access instead.',
      confirmLabel: 'Remove',
      tone: 'danger',
    });
    if (!ok) return;
    const done = await run(() => api.removeMember(space.id, id), {
      success: `${id} removed`,
      key: `rm:${id}`,
    });
    if (done) refresh();
  };

  const transfer = async (id: string): Promise<void> => {
    const ok = await confirm({
      title: `Make ${id} the owner?`,
      message:
        'You become an operator. Only the owner can delete the space, remove members or transfer ownership.',
      confirmLabel: 'Transfer ownership',
      tone: 'danger',
    });
    if (!ok) return;
    const done = await run(() => api.transferOwner(space.id, id), {
      success: `${id} is now the owner`,
      key: `tx:${id}`,
    });
    if (done) refresh();
  };

  return (
    <>
      {members.data && <QueryNotice query={members} label='Members' />}
      {settings.data && <QueryNotice query={settings} label='Settings' />}
      {isOwner ? (
        <section className='card card-pad stack'>
          <div>
            <h3 className='card-title'>Link a chat identity</h3>
            <p className='muted'>
              Members can search recorded messages across all current and future groups in this
              space, even groups they have not joined. Removing access cannot recall shared answers.
              Verified members can also use the workspace. Linking an owner or operator also allows
              that identity to activate groups with this bot.
            </p>
          </div>
          {available.length ? (
            <>
              <Field
                label='Chat identity'
                hint='Check the sender ID before linking accounts with similar names.'
              >
                <Select value={person} onChange={(e) => setPerson(e.target.value)}>
                  <option value=''>Choose a sender</option>
                  {available.map((p) => (
                    <option key={p.id} value={p.id}>
                      {p.name} · {p.channel} · {p.sender}
                    </option>
                  ))}
                </Select>
              </Field>
              <Field label='Space member'>
                <Select value={target} onChange={(e) => setTarget(e.target.value)}>
                  <option value=''>Create a new member</option>
                  {members.data.map((m) => (
                    <option key={m.userId} value={m.userId}>
                      {display(m.userId)} · {m.role} · {m.userId}
                    </option>
                  ))}
                </Select>
              </Field>
              <div className='row'>
                <Button
                  variant='primary'
                  icon='plus'
                  loading={pendingKey === 'link'}
                  disabled={pending || !selected}
                  onClick={() => void change({ action: 'link', person, member: target || null })}
                >
                  {target ? 'Link identity' : 'Add member'}
                </Button>
                {selectedId && selectedId !== me.userId && (
                  <Button disabled={pending} onClick={() => void membership(selectedId, 'suspend')}>
                    Suspend access
                  </Button>
                )}
              </div>
            </>
          ) : (
            <p className='faint'>
              No unlinked senders. Send a message to a connected bot, then refresh.
            </p>
          )}
          <div className='row'>
            <Button size='sm' variant='ghost' onClick={refresh}>
              Refresh senders
            </Button>
          </div>
        </section>
      ) : null}
      {isOwner && (
        <form
          className='card card-pad stack'
          onSubmit={(event) => {
            event.preventDefault();
            void add();
          }}
        >
          <div>
            <h3 className='card-title'>Add a workspace member</h3>
            <p className='muted'>
              Members can use conversations and read shared memory. Operators can also manage
              settings and team tasks.
            </p>
          </div>
          <Switch checked={operator} onChange={setOperator} label='Operator access' />
          <div className='row-end'>
            <div style={{ flex: 1 }}>
              <Field label='User id'>
                <Input
                  value={userId}
                  onChange={(e) => setUserId(e.target.value)}
                  placeholder='User ID'
                  autoComplete='off'
                />
              </Field>
            </div>
            <Button
              type='submit'
              variant='primary'
              icon='plus'
              loading={pending && pendingKey === undefined}
              disabled={!userId.trim()}
            >
              {operator ? 'Add operator' : 'Add member'}
            </Button>
          </div>
        </form>
      )}

      <section className='card'>
        <div className='card-head'>
          <h3>Members ({members.data.length})</h3>
        </div>
        <ul className='member-list'>
          {members.data.map((m) => (
            <li key={m.userId} className='member-row'>
              <Avatar name={display(m.userId)} round />
              <div className='member-main'>
                <strong className='truncate'>{display(m.userId)}</strong>
                {display(m.userId) !== m.userId ? (
                  <div className='faint truncate'>{m.userId}</div>
                ) : null}
                {people
                  .filter((p) => p.member === m.userId)
                  .map((p) => (
                    <div className='row' key={p.id}>
                      <span className='muted truncate' title={p.sender}>
                        {p.channel} · {p.name} · {p.sender}
                      </span>
                      {isOwner ? (
                        <Button
                          disabled={pending}
                          size='sm'
                          variant='ghost'
                          onClick={() => void change({ action: 'unlink', person: p.id })}
                        >
                          Unlink
                        </Button>
                      ) : null}
                    </div>
                  ))}
                {m.userId === me.userId ? <span className='faint'> (you)</span> : null}
                <div className='faint' style={{ fontSize: 12 }}>
                  Joined <Time at={m.createdAt} />
                </div>
              </div>
              <Badge tone={m.role === 'owner' ? 'accent' : 'neutral'} size='sm'>
                {m.role === 'owner' ? 'Owner' : m.role === 'operator' ? 'Operator' : 'Member'}
              </Badge>
              {isOwner && m.role !== 'owner' ? (
                <div className='row'>
                  <Button
                    size='sm'
                    onClick={() =>
                      void membership(m.userId, m.role === 'member' ? 'operator' : 'member')
                    }
                  >
                    {m.role === 'member' ? 'Promote' : 'Demote'}
                  </Button>
                  <Button
                    size='sm'
                    variant='ghost'
                    onClick={() => void membership(m.userId, 'suspend')}
                  >
                    Suspend
                  </Button>
                  {m.role === 'operator' ? (
                    <Button
                      size='sm'
                      variant='ghost'
                      loading={pendingKey === `tx:${m.userId}`}
                      onClick={() => void transfer(m.userId)}
                    >
                      Make owner
                    </Button>
                  ) : null}
                  <Button
                    size='sm'
                    variant='ghost'
                    icon='trash'
                    aria-label={`Remove ${m.userId}`}
                    loading={pendingKey === `rm:${m.userId}`}
                    onClick={() => void remove(m.userId)}
                  />
                </div>
              ) : null}
            </li>
          ))}
        </ul>
      </section>
      {isOwner && settings.data.suspended.length > 0 && (
        <section className='card card-pad stack'>
          <h3>Suspended</h3>
          {settings.data.suspended.map((id) => (
            <div key={id} className='row'>
              <code>{id}</code>
              <Button onClick={() => void membership(id, 'restore')}>Restore access</Button>
            </div>
          ))}
        </section>
      )}
      {webhookEnabled !== null ? (
        <section className='card card-pad stack'>
          <h3 className='card-title'>Webhook tickets</h3>
          <Switch
            checked={webhookEnabled}
            label='Allow cross-group search'
            disabled={!isOwner || pending}
            onChange={(enabled) => void change({ action: 'webhook', enabled })}
          />
          <p className='muted'>
            Applies to new tickets created with the current webhook token. Disabling access or
            replacing the token revokes future reads for existing tickets.
          </p>
        </section>
      ) : null}
    </>
  );
}
