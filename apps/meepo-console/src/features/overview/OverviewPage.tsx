import { acceptsWork } from '../../lib/workers';
// Space landing page: what needs attention, what is running, and how to get set up.

import type {
  SpaceOverview,
  ScheduleItem,
  SessionItem,
  SpaceUsage,
  SpaceView,
  Ticket,
  WorkerNode,
} from '../../api/contract.generated';
import type { ReactNode } from 'react';

import { api } from '../../api/endpoints';
import { keys } from '../../api/keys';
import { useQuery } from '../../api/query';
import { QueryNotice } from '../../ui/QueryNotice';
import { useMe, useSpace } from '../../app/context';
import { spaceHref } from '../../app/router';
import { compactNumber, oneLine } from '../../lib/format';
import { actionLabel, timingLabel } from '../../lib/schedule';
import { sessionName, sessionWhere } from '../../lib/session';
import { ACTIVE_TICKET, sessionStatus, ticketStatus } from '../../lib/status';
import { Badge, StatusBadge, StatusDot } from '../../ui/Badge';
import { Button } from '../../ui/Button';
import { Icon, type IconName } from '../../ui/Icon';
import { EmptyState, Page, PageHeader, SectionTitle, Skeleton, Time } from '../../ui/Misc';

const DAY_MS = 24 * 60 * 60 * 1000;

export function OverviewPage(): React.JSX.Element {
  const space = useSpace();
  const tickets = useQuery(keys.tickets(space.id), () => api.listTickets(space.id), {
    interval: 5_000,
  });
  const overview = useQuery(keys.overview(space.id), () => api.overview(space.id), {
    interval: 5_000,
  });
  const workers = useQuery(keys.workers(space.id), () => api.listWorkers(space.id), {
    interval: 10_000,
  });
  const schedules = useQuery(keys.schedules(space.id), () => api.listSchedules(space.id), {
    interval: 15_000,
  });
  const usage = useQuery(keys.usage(space.id), () => api.spaceUsage(space.id), {
    interval: 30_000,
  });

  const state = overview.data;
  return (
    <div className='view'>
      <PageHeader
        title={space.name}
        subtitle={space.description || 'Space overview'}
        actions={
          <Button
            icon='plus'
            onClick={() =>
              (window.location.hash = spaceHref(space.id, 'tickets', undefined, { new: '1' }))
            }
          >
            New ticket
          </Button>
        }
      />
      <Page>
        <QueryNotice query={overview} label='Space status' />
        <QueryNotice query={workers} label='Workers' />
        <QueryNotice query={tickets} label='Tickets' />
        <QueryNotice query={usage} label='Usage' />
        <QueryNotice query={schedules} label='Schedules' />
        {state && <SetupChecklist space={space} state={state} workers={workers.data} />}
        {tickets.data && workers.data && (
          <Attention space={space} tickets={tickets.data} workers={workers.data} />
        )}
        <Stats tickets={tickets.data} state={state} workers={workers.data} usage={usage.data} />
        <div className='grid-2 grid-2-wide'>
          {state ? (
            <RecentConversations space={space} sessions={state.recent} />
          ) : overview.loading ? (
            <Skeleton height={120} />
          ) : null}
          {tickets.data ? (
            <RecentTickets space={space} tickets={tickets.data} />
          ) : tickets.loading ? (
            <Skeleton height={120} />
          ) : null}
        </div>
        {schedules.data && <UpcomingSchedules space={space} schedules={schedules.data} />}
      </Page>
    </div>
  );
}

// ---------- Setup ----------

interface Step {
  done: boolean;
  title: string;
  detail: string;
  action?: { label: string; href: string };
}

function SetupChecklist({
  space,
  state,
  workers,
}: {
  space: SpaceView;
  state: SpaceOverview;
  workers?: WorkerNode[];
}): React.JSX.Element | null {
  const me = useMe();
  const available = workers?.filter((w) => acceptsWork(w, space.id));
  const main = available?.some((w) => w.id === space.boundWorkerId);
  const ticket = available?.some((w) => space.requiredTags.every((tag) => w.tags.includes(tag)));
  const workerAction = { label: 'Workers', href: spaceHref(space.id, 'workers') };
  const steps: Step[] = [
    {
      done: state.modelReady,
      title: 'Model ready',
      detail:
        'A space manager can select a model. A platform administrator manages provider credentials and the default model.',
      action: me.isAdmin
        ? { label: 'Models', href: '#/models' }
        : { label: 'Settings', href: spaceHref(space.id, 'settings') },
    },
    {
      done: Boolean(main || ticket),
      title: 'Worker ready',
      detail: workers
        ? 'Check the primary worker for conversations or an eligible worker for tickets. Check for active pauses before restarting a worker.'
        : 'Checking worker status…',
      action: workerAction,
    },
    {
      done: state.firstSuccess,
      title: 'Complete a first task',
      detail: 'Finish a conversation turn or complete a ticket. Only one entry point is needed.',
      action: ticket
        ? { label: 'New ticket', href: spaceHref(space.id, 'tickets', undefined, { new: '1' }) }
        : undefined,
    },
  ];
  const issues = [
    ...(!state.modelReady && state.firstSuccess
      ? ['Model unavailable. Ask a platform administrator to check the registry.']
      : []),
    ...(workers && !main
      ? ['Primary worker offline. Ask its owner to reconnect it or choose another worker.']
      : []),
    ...(workers && !ticket ? ['No online worker matches the space tags for tickets.'] : []),
    ...(state.channels > state.connected
      ? [
          `${state.channels - state.connected} chat connection(s) offline. Ask the space owner to check the channel.`,
        ]
      : []),
    ...(state.pendingInbox || state.failedInbox
      ? [
          `Inbox · ${state.pendingInbox} pending · ${state.failedInbox} failed${state.lastFailure ? ' · ' + state.lastFailure.replaceAll('_', ' ') : ''}${state.nextRetry ? ' · retry ' + new Date(state.nextRetry).toLocaleTimeString() : ''}`,
        ]
      : []),
    ...(state.pendingDelivery || state.failedDelivery
      ? [`Replies · ${state.pendingDelivery} pending · ${state.failedDelivery} undeliverable`]
      : []),
  ];
  const status = issues.length ? (
    <section className='card card-pad stack-sm'>
      <strong>Operating status</strong>
      {issues.map((issue) => (
        <div key={issue} className='muted'>
          {issue}
        </div>
      ))}
      {workers && !main ? <a href={workerAction.href}>Manage workers</a> : null}
      {state.channels > state.connected ? (
        <a href={spaceHref(space.id, 'settings', 'chats')}>Manage channels</a>
      ) : null}
    </section>
  ) : null;
  if (state.firstSuccess) return status;
  const doneCount = steps.filter((s) => s.done).length;

  const nextIndex = steps.findIndex((s) => !s.done);

  return (
    <>
      {status}
      <section className='card'>
        <div className='card-head'>
          <h2>Get started</h2>
          <span className='muted' style={{ fontSize: 12.5 }}>
            {doneCount} of {steps.length} done
          </span>
          <div
            className='progress'
            role='progressbar'
            aria-valuemin={0}
            aria-valuemax={steps.length}
            aria-valuenow={doneCount}
          >
            <span style={{ width: `${(doneCount / steps.length) * 100}%` }} />
          </div>
        </div>
        <ol className='steps'>
          {steps.map((step, index) => (
            <li
              key={step.title}
              className={`step ${step.done ? 'step-done' : ''} ${index === nextIndex ? 'step-next' : ''}`}
            >
              <span className='step-mark'>
                {step.done ? <Icon name='check' size={13} strokeWidth={2.6} /> : index + 1}
              </span>
              <div className='step-text'>
                <div className='step-title'>{step.title}</div>
                {!step.done ? <div className='muted step-detail'>{step.detail}</div> : null}
              </div>
              {!step.done && step.action ? (
                <a
                  className={`btn btn-sm ${index === nextIndex ? 'btn-primary' : ''}`}
                  href={step.action.href}
                >
                  {step.action.label}
                </a>
              ) : null}
            </li>
          ))}
        </ol>
        <div className='card-pad muted'>
          Choose a way to start ·{' '}
          {state.connected
            ? 'Message the bot privately if allowed, or mention it in a bound group. '
            : 'A platform administrator can connect a chat bot for private or group messages. '}
          Use the console to create a ticket or leave a note in an open conversation. Webhooks can
          also submit tickets.
        </div>
      </section>
    </>
  );
}

// ---------- Attention ----------

function Attention({
  space,
  tickets,
  workers,
}: {
  space: SpaceView;
  tickets: Ticket[];
  workers: WorkerNode[];
}): React.JSX.Element | null {
  const items: Array<{
    key: string;
    tone: 'warn' | 'danger';
    icon: IconName;
    text: ReactNode;
    href: string;
    cta: string;
  }> = [];

  const review = tickets.filter((t) => t.status === 'manual_review').length;
  if (review > 0)
    items.push({
      key: 'review',
      tone: 'warn',
      icon: 'eye',
      text: (
        <>
          <strong>{review}</strong> {review === 1 ? 'ticket needs' : 'tickets need'} your review.
          The outcome of an interrupted run is unknown.
        </>
      ),
      href: spaceHref(space.id, 'tickets', undefined, { filter: 'review' }),
      cta: 'Review',
    });

  const recentFailures = tickets.filter(
    (t) => t.status === 'failed' && Date.now() - t.updatedAt < DAY_MS
  ).length;
  if (recentFailures > 0)
    items.push({
      key: 'failed',
      tone: 'danger',
      icon: 'xCircle',
      text: (
        <>
          <strong>{recentFailures}</strong> {recentFailures === 1 ? 'ticket' : 'tickets'} failed in
          the last 24 hours.
        </>
      ),
      href: spaceHref(space.id, 'tickets', undefined, { filter: 'failed' }),
      cta: 'See failures',
    });

  if (workers.length > 0 && !workers.some((w) => acceptsWork(w, space.id)))
    items.push({
      key: 'offline',
      tone: 'danger',
      icon: 'server',
      text: <>No worker can receive tasks. Check connections and dispatch pauses.</>,
      href: spaceHref(space.id, 'workers'),
      cta: 'Open workers',
    });

  const queuedLong = tickets.filter(
    (t) => t.status === 'pending' && Date.now() - t.pendingSince > 10 * 60_000
  ).length;
  if (queuedLong > 0 && workers.some((w) => acceptsWork(w, space.id)))
    items.push({
      key: 'queued',
      tone: 'warn',
      icon: 'clock',
      text: (
        <>
          <strong>{queuedLong}</strong> {queuedLong === 1 ? 'ticket has' : 'tickets have'} waited
          over 10 minutes. Check that a worker carries the required tags.
        </>
      ),
      href: spaceHref(space.id, 'tickets', undefined, { filter: 'active' }),
      cta: 'View queue',
    });

  if (items.length === 0) return null;
  return (
    <section className='stack-sm' aria-label='Needs attention'>
      {items.map((item) => (
        <div key={item.key} className={`attention attention-${item.tone}`}>
          <Icon name={item.icon} size={16} />
          <div className='attention-text'>{item.text}</div>
          <a className='btn btn-sm' href={item.href}>
            {item.cta}
          </a>
        </div>
      ))}
    </section>
  );
}

// ---------- Stats ----------

function Stats({
  tickets: loadedTickets,
  state,
  workers: loadedWorkers,
  usage,
}: {
  tickets?: Ticket[];
  state?: SpaceOverview;
  workers?: WorkerNode[];
  usage?: SpaceUsage;
}): React.JSX.Element {
  const tickets = loadedTickets ?? [];
  const workers = loadedWorkers ?? [];
  const running = tickets.filter((t) => ACTIVE_TICKET.has(t.status));
  const queued = running.filter((t) => t.status === 'pending').length;
  const activeNow = state?.active ?? 0;
  const online = workers.filter((w) => w.status !== 'offline').length;
  const slotsUsed = workers.reduce((sum, w) => sum + w.activeSlots, 0);
  const slotsMax = workers
    .filter((w) => w.status !== 'offline')
    .reduce((sum, w) => sum + w.maxSlots, 0);

  return (
    <div className='stat-grid'>
      <Stat
        label='Tickets in progress'
        value={loadedTickets ? String(running.length) : '–'}
        sub={
          !loadedTickets
            ? 'Awaiting data'
            : queued > 0
              ? `${queued} waiting in queue`
              : 'Nothing waiting'
        }
      />
      <Stat
        label='Open conversations'
        value={state ? String(state.open) : '–'}
        sub={!state ? 'Awaiting data' : activeNow > 0 ? `${activeNow} active now` : 'All quiet'}
      />
      <Stat
        label='Workers online'
        value={loadedWorkers ? `${online}/${workers.length}` : '–'}
        sub={
          !loadedWorkers
            ? 'Awaiting data'
            : workers.length === 0
              ? 'None connected'
              : `${slotsUsed} of ${slotsMax} slots busy`
        }
        tone={workers.length > 0 && online === 0 ? 'danger' : undefined}
      />
      <Stat
        label='Agent runs'
        value={usage ? compactNumber(usage.runCount) : '–'}
        sub={
          usage
            ? usage.inputTokens + usage.outputTokens > 0
              ? `${compactNumber(usage.inputTokens)} in · ${compactNumber(usage.outputTokens)} out tokens${usage.costReportedRunCount > 0 ? ` · $${usage.costUsd.toFixed(2)}` : ''}`
              : 'No usage reported yet'
            : 'Awaiting data'
        }
      />
    </div>
  );
}

function Stat({
  label,
  value,
  sub,
  tone,
}: {
  label: string;
  value: string;
  sub: string;
  tone?: 'danger';
}): React.JSX.Element {
  return (
    <div className='card card-pad stat'>
      <div className='stat-label'>{label}</div>
      <div className={`stat-value tabular ${tone === 'danger' ? 'text-danger' : ''}`}>{value}</div>
      <div className='stat-sub'>{sub}</div>
    </div>
  );
}

// ---------- Lists ----------

function RecentConversations({
  space,
  sessions,
}: {
  space: SpaceView;
  sessions: SessionItem[];
}): React.JSX.Element {
  const recent = [...sessions].sort((a, b) => b.lastActiveAt - a.lastActiveAt).slice(0, 5);
  return (
    <section className='card'>
      <div className='card-head'>
        <h2>Recent conversations</h2>
        <a href={spaceHref(space.id, 'conversations')} className='card-head-link'>
          View all
        </a>
      </div>
      {recent.length === 0 ? (
        <EmptyState icon='message' title='No conversations yet'>
          Conversations appear here as soon as someone talks to the agent in a bound chat.
        </EmptyState>
      ) : (
        <ul className='mini-list'>
          {recent.map((session) => (
            <li key={session.id}>
              <a className='mini-row' href={spaceHref(space.id, 'conversations', session.id)}>
                <StatusDot status={sessionStatus(session.status)} />
                <span className='mini-main'>
                  <span className='mini-title truncate'>{oneLine(sessionName(session), 90)}</span>
                  <span className='mini-sub truncate'>{sessionWhere(session)}</span>
                </span>
                <span className='faint mini-time'>
                  <Time at={session.lastActiveAt} />
                </span>
              </a>
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}

function RecentTickets({
  space,
  tickets,
}: {
  space: SpaceView;
  tickets: Ticket[];
}): React.JSX.Element {
  const recent = [...tickets].sort((a, b) => b.updatedAt - a.updatedAt).slice(0, 5);
  return (
    <section className='card'>
      <div className='card-head'>
        <h2>Recent tickets</h2>
        <a href={spaceHref(space.id, 'tickets')} className='card-head-link'>
          View all
        </a>
      </div>
      {recent.length === 0 ? (
        <EmptyState icon='tickets' title='No tickets yet'>
          Tickets are background tasks the agent works on by itself and reports back.
        </EmptyState>
      ) : (
        <ul className='mini-list'>
          {recent.map((ticket) => (
            <li key={ticket.id}>
              <a className='mini-row' href={spaceHref(space.id, 'tickets', ticket.id)}>
                <span className='mini-main'>
                  <span className='mini-title truncate'>{ticket.title}</span>
                  <span className='mini-sub'>
                    <Time at={ticket.updatedAt} />
                  </span>
                </span>
                <StatusBadge status={ticketStatus(ticket.status)} size='sm' />
              </a>
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}

function UpcomingSchedules({
  space,
  schedules,
}: {
  space: SpaceView;
  schedules: ScheduleItem[] | undefined;
}): React.JSX.Element | null {
  const active = (schedules ?? [])
    .filter((s) => s.status === 'active' && s.nextFireAt !== null)
    .sort((a, b) => (a.nextFireAt ?? 0) - (b.nextFireAt ?? 0))
    .slice(0, 4);
  if (active.length === 0) return null;
  return (
    <section>
      <SectionTitle
        action={
          <a href={spaceHref(space.id, 'schedules')} className='card-head-link'>
            Manage
          </a>
        }
      >
        Coming up
      </SectionTitle>
      <div className='card'>
        <ul className='mini-list'>
          {active.map((schedule) => (
            <li key={schedule.id}>
              <a className='mini-row' href={spaceHref(space.id, 'schedules')}>
                <Icon name='clock' size={15} />
                <span className='mini-main'>
                  <span className='mini-title truncate'>
                    {oneLine(actionLabel(schedule.action), 100)}
                  </span>
                  <span className='mini-sub'>{timingLabel(schedule.timing)}</span>
                </span>
                <Badge tone='info' size='sm'>
                  {schedule.nextFireAt !== null ? <Time at={schedule.nextFireAt} /> : null}
                </Badge>
              </a>
            </li>
          ))}
        </ul>
      </div>
    </section>
  );
}
