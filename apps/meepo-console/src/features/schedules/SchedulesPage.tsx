// Schedules: recurring or one-off automation that creates tickets or resumes conversations.

import type { ScheduleItem } from '../../api/contract.generated';
import { useEffect, useState } from 'react';

import { useSessions } from '../conversations/useSessions';
import { api } from '../../api/endpoints';
import { keys } from '../../api/keys';
import { invalidate, useQuery } from '../../api/query';
import { useSpace } from '../../app/context';
import { navigate, spaceHref, type SectionProps } from '../../app/router';
import { QueryNotice } from '../../ui/QueryNotice';
import { Button } from '../../ui/Button';
import {
  EmptyState,
  ErrorState,
  ListSkeleton,
  Page,
  PageHeader,
  SectionTitle,
} from '../../ui/Misc';
import { useConfirm } from '../../ui/Modal';
import { useAction } from '../../ui/useAction';
import { ScheduleModal } from './ScheduleModal';
import { ScheduleRow } from './ScheduleRow';

export function SchedulesPage({ query }: SectionProps): React.JSX.Element {
  const space = useSpace();
  const confirm = useConfirm();
  const { run, pendingKey } = useAction();
  const schedules = useQuery(keys.schedules(space.id), () => api.listSchedules(space.id), {
    interval: 10_000,
  });
  const sessions = useSessions(space.id, { closed: false, source: 'all', search: '' });
  const [editing, setEditing] = useState<ScheduleItem>();
  const [creating, setCreating] = useState(Boolean(query.get('new')));

  useEffect(() => {
    if (!query.get('new')) return;
    setCreating(true);
    navigate(spaceHref(space.id, 'schedules'), { replace: true });
  }, [query, space.id]);

  const visible = (schedules.data ?? []).filter((s) => s.status !== 'deleted');
  const active = visible
    .filter((s) => s.status === 'active')
    .sort((a, b) => (a.nextFireAt ?? Infinity) - (b.nextFireAt ?? Infinity));
  const paused = visible.filter((s) => s.status === 'paused');
  const toggle = async (s: ScheduleItem) => {
    const pause = s.status === 'active';
    if (
      await run(
        () =>
          api.changeSchedule(s.id, {
            revision: s.revision,
            change: { kind: pause ? 'pause' : 'resume' },
          }),
        { success: pause ? 'Schedule paused' : 'Schedule resumed', key: s.id }
      )
    )
      invalidate(keys.schedules(space.id));
  };
  const finished = visible
    .filter((s) => s.status === 'done')
    .sort((a, b) => (b.lastFiredAt ?? 0) - (a.lastFiredAt ?? 0));

  const cancel = async (schedule: ScheduleItem): Promise<void> => {
    const ok = await confirm({
      title: 'Cancel this schedule?',
      message: 'It will not fire again. Work it has already created is not affected.',
      confirmLabel: 'Cancel schedule',
      tone: 'danger',
    });
    if (!ok) return;
    const done = await run(() => api.cancelSchedule(schedule.id), {
      success: 'Schedule cancelled',
      key: schedule.id,
    });
    if (done) invalidate(keys.schedules(space.id));
  };

  const windows = useQuery(keys.windows(space.id), () => api.windows(space.id), {
    enabled: visible.some((s) => s.action.kind === 'resume_window' || s.reportTo),
  });
  const byId = new Map(windows.data?.map((w) => [w.id, w]));
  const row = (schedule: ScheduleItem): React.JSX.Element => (
    <ScheduleRow
      key={schedule.id}
      schedule={schedule}
      windows={byId}
      sessions={sessions.rows}
      pending={pendingKey === schedule.id}
      onEdit={() => setEditing(schedule)}
      onToggle={() => void toggle(schedule)}
      onCancel={() => void cancel(schedule)}
    />
  );

  return (
    <div className='view'>
      <PageHeader
        title='Schedules'
        subtitle={`Times in ${space.timezone} unless otherwise noted.`}
        actions={
          <Button variant='primary' icon='plus' onClick={() => setCreating(true)}>
            New schedule
          </Button>
        }
      />
      <Page>
        {schedules.data && <QueryNotice query={schedules} label='Schedules' />}
        {windows.error && <QueryNotice query={windows} label='Windows' />}
        {schedules.error && !schedules.data ? (
          <ErrorState message={schedules.error} onRetry={() => void schedules.refresh()} />
        ) : !schedules.data ? (
          <ListSkeleton />
        ) : visible.length === 0 ? (
          <EmptyState
            icon='clock'
            title='Nothing scheduled'
            action={
              <Button variant='primary' icon='plus' onClick={() => setCreating(true)}>
                New schedule
              </Button>
            }
          >
            Have the agent start a task or continue a conversation on a recurring or one-time
            schedule.
          </EmptyState>
        ) : (
          <>
            <section>
              <SectionTitle>Active ({active.length})</SectionTitle>
              {active.length === 0 ? (
                <div className='card card-pad muted'>No active schedules.</div>
              ) : (
                <ul className='card sched-list'>{active.map(row)}</ul>
              )}
            </section>
            {paused.length > 0 && (
              <section>
                <SectionTitle>Paused ({paused.length})</SectionTitle>
                <ul className='card sched-list'>{paused.map(row)}</ul>
              </section>
            )}
            {finished.length > 0 ? (
              <section>
                <SectionTitle>Finished ({finished.length})</SectionTitle>
                <ul className='card sched-list'>{finished.map(row)}</ul>
              </section>
            ) : null}
          </>
        )}
      </Page>
      {creating || editing ? (
        <ScheduleModal
          existing={editing}
          onClose={() => {
            setCreating(false);
            setEditing(undefined);
          }}
          sessions={sessions.rows}
          more={!!sessions.more}
          load={() => void sessions.load()}
        />
      ) : null}
    </div>
  );
}
