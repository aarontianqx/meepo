// Conversations: every chat window the agent is part of, with its live transcript.

import type { SessionItem } from '../../api/contract.generated';
import { useRef, useEffect, useLayoutEffect, useState } from 'react';

import { useSessions, usePins } from './useSessions';
import { QueryNotice } from '../../ui/QueryNotice';
import { useAction } from '../../ui/useAction';
import { Button } from '../../ui/Button';
import { api } from '../../api/endpoints';
import { keys } from '../../api/keys';
import { invalidate, useQuery } from '../../api/query';
import { useSpace, useMe } from '../../app/context';
import { spaceHref, type SectionProps } from '../../app/router';
import { oneLine } from '../../lib/format';
import { sessionName, sessionWhere } from '../../lib/session';
import { FLAVOR_LABEL, sessionStatus, type SessionFlavor } from '../../lib/status';
import { StatusDot } from '../../ui/Badge';
import { Segmented, Select } from '../../ui/Form';
import { Icon } from '../../ui/Icon';
import { EmptyState, ErrorState, ListSkeleton, PageHeader, SplitView, Time } from '../../ui/Misc';
import { ConversationDetail } from './ConversationDetail';

type Scope = 'open' | 'closed';

export function ConversationsPage({ item }: SectionProps): React.JSX.Element {
  const space = useSpace();
  const { run, pending } = useAction();
  const create = async (personal: boolean) => {
    const s = await run(() => api.openSession(space.id, personal));
    if (s) {
      invalidate(keys.windows(space.id));
      invalidate(keys.sessions(space.id));
      window.location.href = spaceHref(space.id, 'conversations', s.id);
    }
  };
  const pins = usePins(useMe().userId, space.id);
  const pinned = item !== undefined && pins.ids.includes(item);
  const detail = useQuery(item ? keys.session(item) : null, () => api.getSession(item ?? ''), {
    interval: 30000,
  });
  const selected = detail.data?.spaceId === space.id ? detail.data : undefined;
  const [chosenScope, setScope] = useState<Scope>();
  const [flavor, setFlavor] = useState<SessionFlavor | 'all' | 'mine' | 'shared' | 'automation'>(
    'all'
  );
  const [search, setSearch] = useState('');

  // A deep-linked closed conversation opens the Closed list unless the user picked a tab.
  const scope: Scope = chosenScope ?? (selected?.status === 'closed' ? 'closed' : 'open');

  const [needle, setNeedle] = useState('');
  const list = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const timer = setTimeout(() => setNeedle(search.trim()), 220);
    return () => clearTimeout(timer);
  }, [search]);
  useEffect(() => {
    if (list.current) list.current.scrollTop = 0;
  }, [scope, flavor, needle]);
  const page = useSessions(space.id, {
    closed: scope === 'closed',
    source: flavor,
    search: needle,
  });
  const sessions = page.first;
  const counts = sessions.data ?? { open: 0, closed: 0 };
  const pinIds = scope === 'open' && flavor === 'all' && !needle ? pins.ids : [];
  const visible = page.rows.filter((row) => !pinIds.includes(row.id));
  // Keep the first visible conversation at its viewport offset when live rows
  // move above it. Remember a second anchor in case the first one closes.
  const anchor = useRef<{ row: Element; top: number }[]>([]);
  const remember = () => {
    const root = list.current;
    if (!root || root.scrollTop === 0) {
      anchor.current = [];
      return;
    }
    const top = root.getBoundingClientRect().top;
    anchor.current = [];
    for (const row of root.querySelectorAll('.list-row')) {
      const rect = row.getBoundingClientRect();
      if (rect.bottom <= top) continue;
      anchor.current.push({ row, top: rect.top });
      if (anchor.current.length === 2) break;
    }
  };
  useLayoutEffect(() => {
    const root = list.current;
    const held = anchor.current.find((a) => root?.contains(a.row));
    if (root && held) root.scrollTop += held.row.getBoundingClientRect().top - held.top;
    remember();
  }, [visible]);
  return (
    <div className='view'>
      <PageHeader
        actions={
          <div className='row'>
            <Button loading={pending} onClick={() => void create(false)}>
              New shared
            </Button>
            <Button
              variant='primary'
              icon='plus'
              loading={pending}
              onClick={() => void create(true)}
            >
              New private
            </Button>
          </div>
        }
        title='Conversations'
        subtitle='Private chats are visible only to you in the workspace. Workers can access local files. Memory is shared.'
      />
      <SplitView
        detailOpen={Boolean(item)}
        listWidth={348}
        list={
          <>
            <div className='list-toolbar'>
              <div className='input-group'>
                <Icon name='search' size={14} />
                <input
                  className='input'
                  placeholder='Search conversations'
                  aria-label='Search conversations'
                  value={search}
                  onChange={(e) => setSearch(e.target.value)}
                />
              </div>
              <div className='row'>
                <Segmented
                  label='Conversation state'
                  value={scope}
                  onChange={setScope}
                  options={[
                    { value: 'open', label: 'Open', count: counts.open },
                    { value: 'closed', label: 'Closed', count: counts.closed },
                  ]}
                />
                <span className='spacer' />
                <Select
                  aria-label='Source'
                  value={flavor}
                  onChange={(e) =>
                    setFlavor(
                      e.target.value as SessionFlavor | 'all' | 'mine' | 'shared' | 'automation'
                    )
                  }
                  style={{ width: 'auto' }}
                >
                  <option value='all'>All conversations</option>
                  <option value='mine'>My private chats</option>
                  <option value='shared'>Shared</option>
                  {space.role !== 'member' && <option value='automation'>Automation</option>}
                  {(Object.keys(FLAVOR_LABEL) as SessionFlavor[]).map((f) => (
                    <option key={f} value={f}>
                      {FLAVOR_LABEL[f]}
                    </option>
                  ))}
                </Select>
              </div>
            </div>
            <div
              className='list-scroll'
              ref={list}
              onScroll={({ currentTarget: el }) => {
                remember();
                if (el.scrollHeight - el.scrollTop - el.clientHeight < 180 && !page.error)
                  void page.load();
              }}
            >
              {sessions.data && <QueryNotice query={sessions} label='Conversations' />}
              {sessions.data &&
                pinIds.map((id) => (
                  <PinnedRow
                    key={id}
                    id={id}
                    spaceId={space.id}
                    selected={id === item}
                    loaded={page.rows.find((row) => row.id === id)}
                  />
                ))}
              {sessions.error && !sessions.data ? (
                <div style={{ padding: 14 }}>
                  <ErrorState message={sessions.error} onRetry={() => void sessions.refresh()} />
                </div>
              ) : !sessions.data ? (
                <ListSkeleton />
              ) : page.rows.length === 0 ? (
                <EmptyState
                  icon='message'
                  title={
                    counts.open + counts.closed === 0 ? 'No conversations yet' : 'Nothing matches'
                  }
                >
                  {counts.open + counts.closed === 0
                    ? 'A conversation starts when someone messages the agent in a connected chat.'
                    : 'Try another filter or search term.'}
                </EmptyState>
              ) : (
                visible.map((session) => (
                  <ConversationRow
                    key={session.id}
                    session={session}
                    spaceId={space.id}
                    selected={session.id === item}
                  />
                ))
              )}
              {page.error ? (
                <ErrorState message={page.error} onRetry={() => void page.load()} />
              ) : page.more ? (
                <Button loading={page.busy} onClick={() => void page.load()}>
                  Load more
                </Button>
              ) : null}
            </div>
          </>
        }
        detail={
          item ? (
            selected ? (
              <>
                <QueryNotice query={detail} label='Conversation' />
                <ConversationDetail
                  key={selected.id}
                  session={selected}
                  pinned={pinned}
                  pinsFull={pins.full}
                  onPin={() => pins.toggle(selected.id)}
                />
              </>
            ) : detail.error ? (
              <QueryNotice query={detail} label='Conversation' />
            ) : detail.data ? (
              <div className='detail-placeholder'>
                <EmptyState icon='ban' title='Conversation not found'>
                  It may belong to another space or was removed.
                </EmptyState>
              </div>
            ) : (
              <ListSkeleton />
            )
          ) : (
            <div className='detail-placeholder'>
              <EmptyState icon='message' title='Select a conversation'>
                Pick one on the left to read the transcript.
              </EmptyState>
            </div>
          )
        }
      />
    </div>
  );
}

function PinnedRow({
  id,
  spaceId,
  selected,
  loaded,
}: {
  id: string;
  spaceId: string;
  selected: boolean;
  loaded?: SessionItem;
}) {
  const detail = useQuery(loaded ? null : keys.session(id), () => api.getSession(id), {
    interval: 60000,
  });
  const session = loaded ?? detail.data;
  if (!session || session.spaceId !== spaceId || session.status === 'closed' || detail.error)
    return null;
  return <ConversationRow session={session} spaceId={spaceId} selected={selected} pinned />;
}

function ConversationRow({
  pinned,
  session,
  spaceId,
  selected,
}: {
  session: SessionItem;
  spaceId: string;
  selected: boolean;
  pinned?: boolean;
}): React.JSX.Element {
  const status = sessionStatus(session.status);
  return (
    <a
      className='list-row'
      href={spaceHref(spaceId, 'conversations', session.id)}
      aria-current={selected}
    >
      <div className='list-row-top'>
        {pinned && <Icon name='pin' size={13} />}
        <span className='list-row-title truncate'>{oneLine(sessionName(session), 100)}</span>
        <StatusDot status={status} />
      </div>
      <div className='list-row-meta'>
        <span className='truncate'>{sessionWhere(session)}</span>
        <span className='spacer' />
        <Time at={session.lastActiveAt} />
      </div>
    </a>
  );
}
