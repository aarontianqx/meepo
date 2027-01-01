import { useState } from 'react';

import { Button } from '../../ui/Button';
import { Field, Textarea } from '../../ui/Form';
import { Callout } from '../../ui/Misc';
import { useAction } from '../../ui/useAction';

export function InstructionsForm({
  saved,
  label,
  hint,
  onSave,
}: {
  saved: string;
  label: string;
  hint: string;
  onSave: (text: string) => Promise<string>;
}): React.JSX.Element {
  const { run, pending } = useAction();
  const [text, setText] = useState(saved);
  const dirty = text.trim() !== saved;

  const save = async (): Promise<void> => {
    const updated = await run(() => onSave(text), { success: 'Instructions saved' });
    if (updated !== undefined) setText(updated);
  };

  return (
    <form
      className='card card-pad stack'
      onSubmit={(event) => {
        event.preventDefault();
        void save();
      }}
    >
      <Field label={label} optional hint={hint}>
        <Textarea
          value={text}
          onChange={(e) => setText(e.target.value)}
          rows={14}
          disabled={pending}
        />
      </Field>
      <Callout>Changes apply on the next turn, including in existing conversations.</Callout>
      <div className='row'>
        <Button type='submit' variant='primary' loading={pending} disabled={!dirty}>
          Save instructions
        </Button>
        {dirty ? (
          <Button disabled={pending} onClick={() => setText(saved)}>
            Reset
          </Button>
        ) : null}
      </div>
    </form>
  );
}
