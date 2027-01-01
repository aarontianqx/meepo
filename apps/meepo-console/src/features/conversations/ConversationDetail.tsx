import { WindowButton } from './WindowButton';
import { acceptsWork } from '../../lib/workers';
import { RunDetails } from '../transcript/RunDetails';
// One conversation: header, live transcript, run controls and the console note composer.

import type { SessionItem } from '../../api/contract.generated';
import { useMemo, useState, type KeyboardEvent } from 'react';

import { QueryNotice } from '../../ui/QueryNotice';
import { api } from '../../api/endpoints';
import { keys } from '../../api/keys';
import { invalidate, useQuery } from '../../api/query';
import { useSessionStream, type StreamState } from '../../api/stream';
import { useSpace } from '../../app/context';
import { spaceHref } from '../../app/router';
import { absoluteTime, compactNumber } from '../../lib/format';
import { sessionName, sessionWhere } from '../../lib/session';
import { ACTIVE_RUN, sessionStatus } from '../../lib/status';
import { Badge, StatusBadge } from '../../ui/Badge';
import { Button } from '../../ui/Button';
import { Icon } from '../../ui/Icon';
import { ErrorState, ListSkeleton, CopyButton } from '../../ui/Misc';
import { useConfirm } from '../../ui/Modal';
import { Textarea } from '../../ui/Form';
import { useAction } from '../../ui/useAction';
import { useStickToBottom } from '../../ui/useStickToBottom';
import { buildTimeline } from '../transcript/model';
import { Transcript } from '../transcript/Transcript';

const NOTE_LIMIT = 32_000;

export function ConversationDetail({
  session,
  pinned,
  pinsFull,
  onPin,
}: {
  session: SessionItem;
  pinned: boolean;
  pinsFull: boolean;
  onPin: () => void;
}): React.JSX.Element {
  const space = useSpace();
  const manage = space.role !== 'member' || session.audience === 'private';
  const confirm = useConfirm();
  const { run, pendingKey } = useAction();
  const stream = useSessionStream(session.id);
  const runs = useQuery(keys.sessionRuns(session.id), () => api.sessionRuns(session.id), {
    interval: 3_000,
  });

  const items = useMemo(() => buildTimeline(stream.events), [stream.events]);
  const activeRun =
    runs.data?.find((r) => r.status === 'dispatched' || r.status === 'running') ??
    runs.data?.find((r) => ACTIVE_RUN.has(r.status));
  const workers = useQuery(keys.workers(space.id), () => api.listWorkers(space.id), {
    enabled: space.role !== 'member' && activeRun?.status === 'queued',
    interval: 10000,
  });
  const bound = session.kind === 'main' ? space.boundWorkerId : session.boundWorkerId;
  const offline =
    workers.data &&
    !workers.data.some(
      (w) =>
        acceptsWork(w, space.id) &&
        (bound ? w.id === bound : space.requiredTags.every((t) => w.tags.includes(t)))
    );
  const { ref, atBottom, scrollToBottom } = useStickToBottom<HTMLDivElement>(
    `${items.length}:${activeRun?.id ?? ''}`
  );

  const tokens = (runs.data ?? []).reduce(
    (sum, r) => sum + (r.usage ? r.usage.inputTokens + r.usage.outputTokens : 0),
    0
  );
  const closed = session.status === 'closed';

  const close = async (): Promise<void> => {
    const ok = await confirm({
      title: 'Close this conversation?',
      message: `This stops ${session.held} dispatched or running turns, cancels ${session.queued} queued inputs and cancels its session follow-ups. Window schedules, independent tickets and historical records remain. New mail or events addressed to the window can start a fresh conversation.`,
      confirmLabel: 'Close conversation',
      tone: 'danger',
    });
    if (!ok) return;
    const done = await run(() => api.closeSession(session.id), {
      success: 'Conversation closed',
      key: 'close',
    });
    if (done) {
      invalidate(keys.session(session.id));
      invalidate(keys.sessions(space.id));
    }
  };

  const stop = async (): Promise<void> => {
    if (!activeRun) return;
    await run(() => api.abortRun(session.id, activeRun.id), {
      success: 'Stop requested',
      key: 'stop',
    });
    invalidate(keys.sessionRuns(session.id));
  };

  return (
    <>
      <div className='detail-head'>
        <a className='back-link only-mobile' href={spaceHref(space.id, 'conversations')}>
          <Icon name='arrowLeft' size={13} /> Conversations
        </a>
        <div className='detail-head-row'>
          <div className='detail-head-text'>
            <h2 className='truncate' title={session.title ?? undefined}>
              {sessionName(session)}
            </h2>
            <div className='detail-head-sub'>
              <span>{sessionWhere(session)}</span>
              <span className='faint'>·</span>
              <span title={absoluteTime(session.createdAt)}>
                started{' '}
                {new Date(session.createdAt).toLocaleDateString(undefined, {
                  month: 'short',
                  day: 'numeric',
                })}
              </span>
              {(runs.data?.length ?? 0) > 0 ? (
                <>
                  <span className='faint'>·</span>
                  <span>
                    {runs.data?.length} run{runs.data?.length === 1 ? '' : 's'}
                  </span>
                </>
              ) : null}
              {tokens > 0 ? (
                <>
                  <span className='faint'>·</span>
                  <span>{compactNumber(tokens)} tokens</span>
                </>
              ) : null}
            </div>
          </div>
          <div className='row'>
            <Badge size='sm' tone='neutral'>
              {session.audience === 'private'
                ? 'Only you'
                : session.audience === 'automation'
                  ? 'Managers'
                  : 'Space members'}
            </Badge>
            {(space.role !== 'member' || (manage && !session.channelId)) && (
              <WindowButton id={session.windowId} />
            )}
            <LiveBadge state={stream.state} closed={closed} />
            <StatusBadge status={sessionStatus(session.status)} />
            {(!closed || pinned) && (
              <Button
                variant='ghost'
                icon='pin'
                size='sm'
                aria-pressed={pinned}
                title={
                  pinned
                    ? 'Unpin conversation'
                    : pinsFull
                      ? 'Pin here and replace the oldest of 8 pins'
                      : 'Pin on this browser'
                }
                onClick={onPin}
              >
                {pinned ? 'Unpin' : 'Pin'}
              </Button>
            )}
            <CopyButton text={session.id} label='' variant='ghost' size='sm' />
            {!closed && manage ? (
              <Button
                variant='ghost'
                size='sm'
                icon='ban'
                loading={pendingKey === 'close'}
                onClick={() => void close()}
              >
                Close
              </Button>
            ) : null}
          </div>
        </div>
      </div>

      {runs.data?.length ? <RunDetails key={session.id} runs={runs.data} /> : null}
      <div className='transcript-wrap'>
        <div ref={ref} className='transcript-scroll'>
          {stream.state === 'error' && !stream.historyLoaded ? (
            <div style={{ padding: 20 }}>
              <ErrorState message={stream.error ?? 'Failed to load transcript'} />
            </div>
          ) : !stream.historyLoaded ? (
            <ListSkeleton rows={4} />
          ) : items.length === 0 ? (
            <div className='detail-placeholder'>
              <span className='muted'>No messages yet.</span>
            </div>
          ) : (
            <Transcript items={items} working={Boolean(activeRun)} />
          )}
        </div>
        {!atBottom ? (
          <button type='button' className='jump-latest' onClick={scrollToBottom}>
            <Icon name='arrowDown' size={14} /> Latest
          </button>
        ) : null}
      </div>

      <QueryNotice query={runs} label='Run status' />
      {activeRun ? (
        <div className='run-bar'>
          <span className='dot dot-live tone-accent' style={{ color: 'var(--accent)' }} />
          <span>
            {activeRun.status === 'queued'
              ? offline
                ? 'Waiting for worker'
                : 'Queued'
              : activeRun.status === 'dispatched'
                ? 'Dispatched'
                : 'Running'}{' '}
            · {session.queued} queued
          </span>
          <span className='spacer' />
          {manage && (
            <Button
              size='sm'
              icon='stop'
              loading={pendingKey === 'stop'}
              onClick={() => void stop()}
            >
              {activeRun.status === 'queued' ? 'Cancel queued turn' : 'Stop this run'}
            </Button>
          )}
        </div>
      ) : null}

      <Composer
        key={session.id}
        destination={session.channelId ? sessionWhere(session) : undefined}
        sessionId={session.id}
        disabled={closed}
        busy={Boolean(activeRun)}
      />
    </>
  );
}

function LiveBadge({
  state,
  closed,
}: {
  state: StreamState;
  closed: boolean;
}): React.JSX.Element | null {
  if (closed) return null;
  if (state === 'live')
    return (
      <Badge tone='ok' size='sm'>
        <span className='dot dot-live' />
        Live
      </Badge>
    );
  if (state === 'loading') return null;
  return (
    <Badge tone='warn' size='sm'>
      {state === 'error' ? 'Offline' : 'Reconnecting'}
    </Badge>
  );
}

function Composer({
  destination,
  sessionId,
  disabled,
  busy,
}: {
  destination: string | undefined;
  sessionId: string;
  disabled: boolean;
  busy: boolean;
}): React.JSX.Element {
  const { run, pending } = useAction();
  const [text, setText] = useState('');
  const [syncReply, setSyncReply] = useState(false);
  const trimmed = text.trim();

  const send = async (): Promise<void> => {
    if (!trimmed || pending) return;
    const sent = await run(() => api.sendMailbox(sessionId, trimmed, syncReply), { key: 'send' });
    if (sent === undefined) return;
    setText('');
    setSyncReply(false);
    invalidate(keys.sessionRuns(sessionId));
  };

  const onKeyDown = (event: KeyboardEvent<HTMLTextAreaElement>): void => {
    if (event.key === 'Enter' && (event.metaKey || event.ctrlKey)) {
      event.preventDefault();
      void send();
    }
  };

  if (disabled)
    return (
      <div className='composer composer-closed'>
        <Icon name='ban' size={14} /> This conversation is closed.
      </div>
    );

  return (
    <form
      className='composer'
      onSubmit={(event) => {
        event.preventDefault();
        void send();
      }}
    >
      <Textarea
        aria-label='Note to the agent'
        placeholder='Leave a note for the agent…'
        rows={Math.min(6, Math.max(1, text.split('\n').length))}
        value={text}
        maxLength={NOTE_LIMIT}
        onChange={(e) => setText(e.target.value)}
        onKeyDown={onKeyDown}
      />
      <div className='composer-foot'>
        <span className='faint'>
          {destination && (
            <label className='composer-destination'>
              <input
                type='checkbox'
                checked={syncReply}
                disabled={pending}
                onChange={(e) => setSyncReply(e.target.checked)}
              />
              Also send the final answer to {destination}
            </label>
          )}
          {busy && 'Queued behind current work. '}
          {destination && !syncReply && 'Console only. The conversation keeps this exchange. '}
          <kbd>⌘</kbd> <kbd>Enter</kbd> to send
        </span>
        <Button
          type='submit'
          variant='primary'
          size='sm'
          icon='send'
          loading={pending}
          disabled={!trimmed}
        >
          Send note
        </Button>
      </div>
    </form>
  );
}
