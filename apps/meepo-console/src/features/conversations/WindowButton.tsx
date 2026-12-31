import { useState } from 'react';
import type { ScheduleItem, WindowInfo, WindowChange } from '../../api/contract.generated';
import { api } from '../../api/endpoints';
import { keys } from '../../api/keys';
import { invalidate, useQuery } from '../../api/query';
import { useSpace } from '../../app/context';
import { spaceHref } from '../../app/router';
import { Button } from '../../ui/Button';
import { Field, Input, Select, Textarea } from '../../ui/Form';
import { Modal, useConfirm } from '../../ui/Modal';
import { useAction } from '../../ui/useAction';
import { CopyButton } from '../../ui/Misc';

function useWindows() {
  const space = useSpace().id;
  const query = useQuery(keys.windows(space), () => api.windows(space));
  return { space, items: query.data ?? [], failed: !!query.error };
}

export function WindowButton({ id }: { id: string }): React.JSX.Element {
  const [open, setOpen] = useState(false);
  return (
    <>
      <Button size='sm' onClick={() => setOpen(true)}>
        Window
      </Button>
      {open && <Settings id={id} close={() => setOpen(false)} />}
    </>
  );
}

function Settings({ id, close }: { id: string; close: () => void }): React.JSX.Element {
  const { space, items, failed } = useWindows();
  const w = items.find((x) => x.id === id);
  if (!w)
    return (
      <Modal title='Window' onClose={close}>
        {failed ? 'Could not load windows.' : 'Loading window…'}
      </Modal>
    );
  return <Editor key={w.revision} space={space} w={w} items={items} close={close} />;
}

function Editor({
  space,
  w,
  items,
  close,
}: {
  space: string;
  w: WindowInfo;
  items: WindowInfo[];
  close: () => void;
}): React.JSX.Element {
  const [title, setTitle] = useState(w.title);
  const [description, setDescription] = useState(w.description);
  const [links, setLinks] = useState(w.links);
  const confirm = useConfirm();
  const { run, pendingKey } = useAction();
  async function submit(change: WindowChange) {
    if (
      change.action === 'archive' &&
      !(await confirm({
        title: 'Archive this window?',
        message:
          'Stops current work, cancels conversation follow-ups and pauses window schedules. Restoring does not resume schedules or replay mail.',
        confirmLabel: 'Archive',
        tone: 'danger',
      }))
    )
      return;
    const result = await run(() => api.changeWindow(space, w, change), {
      key: change.action,
      success: 'Window updated',
    });
    invalidate(keys.windows(space));
    if (result) {
      invalidate(keys.sessions(space));
      invalidate(keys.schedules(space));
      close();
      if (change.action === 'open') {
        const id = result.find((i) => i.id === w.id)?.sessionId;
        if (id) window.location.href = spaceHref(space, 'conversations', id);
      }
    }
  }
  return (
    <Modal
      title={w.archived ? 'Archived window' : 'Window settings'}
      onClose={close}
      footer={
        <>
          <Button onClick={close}>Cancel</Button>
          <Button
            disabled={!!pendingKey}
            variant='primary'
            onClick={() => void submit({ action: 'edit', title, description, links })}
          >
            Save
          </Button>
        </>
      }
    >
      <div className='row'>
        <code>{w.id}</code>
        <CopyButton text={w.id} />
      </div>
      {w.sessionId && (
        <a href={spaceHref(space, 'conversations', w.sessionId)} onClick={close}>
          Current conversation
        </a>
      )}
      <Field label='Name' hint='Use a name safe to show in other conversations.'>
        <Input value={title} maxLength={160} onChange={(e) => setTitle(e.target.value)} />
      </Field>
      <Field label='Description'>
        <Input
          value={description}
          maxLength={512}
          onChange={(e) => setDescription(e.target.value)}
        />
      </Field>
      <Field label='Linked windows' hint='One-way shortcuts only. No access or automatic delivery.'>
        <Select value='' onChange={(e) => setLinks([...links, e.target.value])}>
          <option value='' disabled>
            Add a link…
          </option>
          {items
            .filter((x) => x.id !== w.id && !x.archived && !links.includes(x.id))
            .map((x) => (
              <option key={x.id} value={x.id}>
                {x.title || x.id}
              </option>
            ))}
        </Select>
      </Field>
      {links.map((id) => {
        const target = items.find((x) => x.id === id);
        return (
          <div key={id} className='row'>
            {target?.sessionId ? (
              <a href={spaceHref(space, 'conversations', target.sessionId)} onClick={close}>
                {target.title || id}
              </a>
            ) : (
              target?.title || id
            )}
            <Button size='sm' onClick={() => setLinks(links.filter((v) => v !== id))}>
              Remove
            </Button>
          </div>
        );
      })}
      <div className='row'>
        {w.internal && (
          <Button
            disabled={!!pendingKey}
            onClick={() => void submit({ action: w.archived ? 'restore' : 'archive' })}
          >
            {w.archived ? 'Restore' : 'Archive'}
          </Button>
        )}
        {w.internal && !w.archived && !w.sessionId && (
          <Button onClick={() => void submit({ action: 'open' })}>Start conversation</Button>
        )}
        {!w.archived && (
          <Button onClick={() => void submit({ action: 'resume_mail' })}>
            Reset repeat protection
          </Button>
        )}
      </div>
    </Modal>
  );
}

export function Transfer({ schedule }: { schedule: ScheduleItem }): React.JSX.Element {
  const [open, setOpen] = useState(false);
  return (
    <>
      <Button size='sm' onClick={() => setOpen(true)}>
        Transfer
      </Button>
      {open && <Handover schedule={schedule} close={() => setOpen(false)} />}
    </>
  );
}
function Handover({
  schedule: s,
  close,
}: {
  schedule: ScheduleItem;
  close: () => void;
}): React.JSX.Element {
  const { space, items } = useWindows();
  const [summary, setSummary] = useState('');
  const [destination, setDestination] = useState('');
  const { run, pendingKey } = useAction();
  async function transfer() {
    const result = await run(
      () =>
        api.transfer(s.id, {
          revision: s.revision,
          summary: summary.trim() || null,
          reportTo: destination || null,
        }),
      { key: s.id, success: 'Future runs transferred to the team' }
    );
    invalidate(keys.schedules(space));
    invalidate(keys.windows(space));
    if (result) close();
  }
  return (
    <Modal
      title='Transfer future runs to the team?'
      description='This is permanent. Existing work keeps its original authorization. Check the instruction for private information before sharing it.'
      onClose={close}
      footer={
        <>
          <Button onClick={close}>Cancel</Button>
          <Button variant='primary' disabled={!!pendingKey} onClick={() => void transfer()}>
            Transfer to team
          </Button>
        </>
      }
    >
      <p>
        {s.action.kind === 'create_ticket'
          ? 'Each trigger still creates an independent ticket.'
          : 'A new internal window starts without the original conversation history.'}
      </p>
      <Field label='Handover' optional>
        <Textarea value={summary} onChange={(e) => setSummary(e.target.value)} rows={4} />
      </Field>
      <Field
        label='Report destination'
        hint='Choose a group or the original requester’s private window.'
      >
        <Select value={destination} onChange={(e) => setDestination(e.target.value)}>
          <option value=''>Console only</option>
          {items
            .filter((x) => !x.internal)
            .map((x) => (
              <option key={x.id} value={x.id}>
                {x.title || x.id}
              </option>
            ))}
        </Select>
      </Field>
    </Modal>
  );
}
