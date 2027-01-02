import type {
  ScheduleAction,
  ScheduleTiming,
  ScheduleItem,
  SchedulePolicy,
  SessionItem,
} from '../../api/contract.generated';
import { useState } from 'react';

import { errorMessage } from '../../api/client';
import { api } from '../../api/endpoints';
import { keys } from '../../api/keys';
import { invalidate } from '../../api/query';
import { useSpace } from '../../app/context';
import { CRON_PRESETS, describeCron } from '../../lib/cron';
import { oneLine } from '../../lib/format';
import { sessionName, sessionWhere } from '../../lib/session';
import { timezoneOptions } from '../../lib/timezone';
import { Button } from '../../ui/Button';
import { Field, Input, Segmented, Select, TagInput, Textarea } from '../../ui/Form';
import { Callout } from '../../ui/Misc';
import { Modal } from '../../ui/Modal';
import { useAction } from '../../ui/useAction';

type ActionKind = ScheduleAction['kind'];
type WhenKind = ScheduleTiming['kind'];

const CUSTOM = 'custom';

/** `datetime-local` value (browser-local) for a timestamp. */
function toLocalInput(ms: number): string {
  const d = new Date(ms);
  const pad = (n: number): string => String(n).padStart(2, '0');
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

export function ScheduleModal({
  existing,
  sessions,
  more,
  load,
  onClose,
}: {
  existing?: ScheduleItem;
  sessions: SessionItem[];
  more: boolean;
  load: () => void;
  onClose: () => void;
}): React.JSX.Element {
  const space = useSpace();
  const { run, pending, error } = useAction();
  const target = existing?.action;
  const initial = existing?.timing;
  const [actionKind, setActionKind] = useState<ActionKind>(target?.kind ?? 'create_ticket');
  const [objective, setObjective] = useState(
    target?.kind === 'create_ticket' ? target.objective : ''
  );
  const [context, setContext] = useState('');
  const [tags, setTags] = useState<string[]>([]);
  const [pickedSession, setPickedSession] = useState('');
  // Until the user picks one (or while the list is still loading) the first conversation applies,
  // matching what the native select displays.
  const sessionId =
    target?.kind === 'resume_session'
      ? target.sessionId
      : sessions.some((s) => s.id === pickedSession)
        ? pickedSession
        : (sessions[0]?.id ?? '');
  const [prompt, setPrompt] = useState(
    target && target.kind !== 'create_ticket' ? target.prompt : ''
  );

  const [whenKind, setWhenKind] = useState<WhenKind>(initial?.kind ?? 'cron');
  const [at, setAt] = useState(
    toLocalInput(initial?.kind === 'at' ? initial.at : Date.now() + 3600000)
  );
  const [seconds, setSeconds] = useState(
    String(initial?.kind === 'interval' ? initial.seconds : 3600)
  );
  const [preset, setPreset] = useState(initial?.kind === 'cron' ? CUSTOM : CRON_PRESETS[1].id);
  const [custom, setCustom] = useState(
    initial?.kind === 'cron' ? initial.expression : '0 9 * * 1-5'
  );
  const [timezone, setTimezone] = useState(
    initial?.kind === 'cron' ? (initial.timezone ?? space.timezone) : space.timezone
  );
  const [busy, setBusy] = useState<SchedulePolicy['busyPolicy']>(
    existing?.policy.busyPolicy ?? null
  );
  const [conditional, setConditional] = useState(existing?.policy.notification === 'when_needed');
  const [limit, setLimit] = useState(String(existing?.policy.maxFires ?? ''));
  const [end, setEnd] = useState(existing?.policy.endAt ? toLocalInput(existing.policy.endAt) : '');
  const recurring = whenKind !== 'at';

  const expression =
    preset === CUSTOM
      ? custom.trim()
      : (CRON_PRESETS.find((p) => p.id === preset)?.expression ?? '');
  // Preserve seconds and the original UTC offset when a local value was not edited.
  const instant = (value: string, original?: number | null) =>
    original && value === toLocalInput(original) ? original : new Date(value).getTime();
  const atMs = instant(at, initial?.kind === 'at' ? initial.at : null);
  const atInvalid = whenKind === 'at' && (Number.isNaN(atMs) || atMs <= Date.now());

  const ready =
    !atInvalid &&
    (whenKind !== 'interval' || Number(seconds) >= 60) &&
    (whenKind === 'cron' ? expression.length > 0 : true) &&
    (actionKind === 'create_ticket'
      ? objective.trim().length > 0
      : (sessionId !== '' || target?.kind === 'resume_window') && prompt.trim().length > 0);

  const submit = async (): Promise<void> => {
    const timing: ScheduleTiming =
      whenKind === 'at'
        ? { kind: 'at', at: atMs }
        : whenKind === 'interval'
          ? { kind: 'interval', seconds: Number(seconds) }
          : { kind: 'cron', expression, timezone };
    const action: ScheduleAction =
      actionKind === 'create_ticket'
        ? {
            kind: 'create_ticket',
            objective: objective.trim(),
            contextSummary: context.trim() || undefined,
            requiredTags: tags.length > 0 ? tags : undefined,
          }
        : actionKind === 'resume_window'
          ? {
              kind: 'resume_window',
              windowId:
                target?.kind === 'resume_window'
                  ? target.windowId
                  : (sessions.find((s) => s.id === sessionId)?.windowId ?? ''),
              prompt: prompt.trim(),
            }
          : { kind: 'resume_session', sessionId, prompt: prompt.trim() };
    const policy: SchedulePolicy = {
      busyPolicy: busy,
      notification: conditional ? 'when_needed' : 'always',
      endAt: recurring && end ? instant(end, existing?.policy.endAt) : null,
      maxFires: recurring && limit ? Number(limit) : null,
    };
    const created = await run(
      () =>
        existing
          ? api.changeSchedule(existing.id, {
              revision: existing.revision,
              change: {
                kind: 'update',
                timing,
                policy,
                instruction: action.kind === 'create_ticket' ? action.objective : action.prompt,
              },
            })
          : api.createSchedule({ spaceId: space.id, timing, action, policy }),
      {
        success: existing ? 'Schedule updated' : 'Schedule created',
        toastError: false,
      }
    );
    if (!created) return;
    invalidate(keys.schedules(space.id));
    onClose();
  };

  return (
    <Modal
      title={existing ? 'Edit schedule' : 'New schedule'}
      description='Choose what the agent should do, and when.'
      wide
      locked={pending}
      onClose={onClose}
      onSubmit={(event) => {
        event.preventDefault();
        void submit();
      }}
      footer={
        <>
          <Button onClick={onClose} disabled={pending}>
            Cancel
          </Button>
          <Button type='submit' variant='primary' loading={pending} disabled={!ready}>
            {existing ? 'Save changes' : 'Create schedule'}
          </Button>
        </>
      }
    >
      {existing ? (
        <Callout>
          Editing future triggers only. The execution context and destination stay the same.
        </Callout>
      ) : (
        <div className='field'>
          <span className='field-label'>What should happen?</span>
          <Segmented
            label='Action'
            value={actionKind}
            onChange={setActionKind}
            options={[
              { value: 'create_ticket', label: 'Start a background ticket' },
              { value: 'resume_session', label: 'Conversation' },
              { value: 'resume_window', label: 'Window' },
            ]}
          />
        </div>
      )}

      {actionKind === 'create_ticket' ? (
        <>
          <Field
            label='Task for the agent'
            hint='Use @memory(path) to include a shared note when the task runs.'
          >
            <Textarea
              value={objective}
              onChange={(e) => setObjective(e.target.value)}
              rows={4}
              data-autofocus
            />
          </Field>
          {!existing && (
            <>
              <Field label='Background' optional>
                <Textarea value={context} onChange={(e) => setContext(e.target.value)} rows={2} />
              </Field>
              <Field label='Required worker tags' optional>
                <TagInput value={tags} onChange={setTags} mono />
              </Field>
            </>
          )}
        </>
      ) : !existing && sessions.length === 0 ? (
        <Callout tone='warn'>
          There are no open conversations to continue yet. Start one in a connected chat first.
        </Callout>
      ) : (
        <>
          {!existing && (
            <>
              {more ? (
                <Button type='button' size='sm' onClick={load}>
                  Load more conversations
                </Button>
              ) : null}
              <Field
                label='Conversation'
                hint='The agent wakes up in this conversation; its reply goes to that chat.'
              >
                <Select value={sessionId} onChange={(e) => setPickedSession(e.target.value)}>
                  {sessions.map((s) => (
                    <option key={s.id} value={s.id}>
                      {oneLine(sessionName(s), 60)} - {sessionWhere(s)}
                    </option>
                  ))}
                </Select>
              </Field>
            </>
          )}
          <Field
            label='Message to the agent'
            hint={
              actionKind === 'resume_window'
                ? 'Survives conversation resets. Include any required notes with @memory(path).'
                : 'Closing the conversation cancels follow-ups. Include notes with @memory(path).'
            }
          >
            <Textarea value={prompt} onChange={(e) => setPrompt(e.target.value)} rows={3} />
          </Field>
        </>
      )}

      <div className='divider' />

      <div className='field'>
        <span className='field-label'>When?</span>
        <Segmented
          label='Timing'
          value={whenKind}
          onChange={setWhenKind}
          options={[
            { value: 'cron', label: 'Calendar' },
            { value: 'interval', label: 'Fixed interval' },
            { value: 'at', label: 'Once' },
          ]}
        />
      </div>

      {whenKind === 'at' ? (
        <Field
          label='Date and time'
          hint={`In your browser time (${Intl.DateTimeFormat().resolvedOptions().timeZone}).`}
          error={atInvalid ? 'Pick a time in the future.' : undefined}
        >
          <Input type='datetime-local' value={at} onChange={(e) => setAt(e.target.value)} />
        </Field>
      ) : whenKind === 'interval' ? (
        <Field
          label='Interval in seconds'
          hint='At least 60 seconds. Measured from creation, a timing change or resume.'
        >
          <Input
            type='number'
            min={60}
            required
            value={seconds}
            onChange={(e) => setSeconds(e.target.value)}
          />
        </Field>
      ) : (
        <>
          <div className='grid-2'>
            <Field label='Repeats'>
              <Select value={preset} onChange={(e) => setPreset(e.target.value)}>
                {CRON_PRESETS.map((p) => (
                  <option key={p.id} value={p.id}>
                    {p.label}
                  </option>
                ))}
                <option value={CUSTOM}>Custom (cron)…</option>
              </Select>
            </Field>
            <Field label='Timezone'>
              <Select value={timezone} onChange={(e) => setTimezone(e.target.value)}>
                {timezoneOptions(space.timezone).map((zone) => (
                  <option key={zone} value={zone}>
                    {zone}
                  </option>
                ))}
              </Select>
            </Field>
          </div>
          {preset === CUSTOM ? (
            <Field
              label='Cron expression'
              hint={
                expression
                  ? describeCron(expression)
                  : 'Five fields: minute hour day month weekday.'
              }
            >
              <Input
                mono
                value={custom}
                onChange={(e) => setCustom(e.target.value)}
                placeholder='0 9 * * 1-5'
              />
            </Field>
          ) : null}
        </>
      )}

      <div className='grid-2'>
        <Field label='When busy'>
          <Select
            value={busy ?? ''}
            onChange={(e) => setBusy((e.target.value || null) as SchedulePolicy['busyPolicy'])}
          >
            <option value=''>{recurring ? 'Default · Keep one pending' : 'Default · Queue'}</option>
            <option value='wait'>Queue each trigger</option>
            <option value='coalesce'>Keep one pending</option>
            <option value='if_idle'>Skip if busy</option>
          </Select>
        </Field>
        <Field
          label='Report results'
          hint={conditional ? 'Describe what deserves a report in the instructions.' : undefined}
        >
          <Select
            value={conditional ? 'when_needed' : 'always'}
            onChange={(e) => setConditional(e.target.value === 'when_needed')}
          >
            <option value='always'>Always</option>
            <option value='when_needed'>Only when needed</option>
          </Select>
        </Field>
        {recurring && (
          <>
            <Field
              label='End time'
              optional
              hint='In browser time. Leave empty to continue indefinitely.'
            >
              <Input type='datetime-local' value={end} onChange={(e) => setEnd(e.target.value)} />
            </Field>
            <Field
              label='Total triggers'
              optional
              hint='Includes previous, skipped and merged triggers.'
            >
              <Input
                type='number'
                min={(existing?.fireCount ?? 0) + 1}
                value={limit}
                onChange={(e) => setLimit(e.target.value)}
              />
            </Field>
          </>
        )}
      </div>
      {error ? (
        <Callout tone='danger' title='Could not save the schedule'>
          {errorMessage(error)}
        </Callout>
      ) : null}
    </Modal>
  );
}
