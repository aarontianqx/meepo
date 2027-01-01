import { useSpaceOwner } from '../../app/useSpaceOwner';
import { useState } from 'react';
import type { ProviderView } from '../../api/contract.generated';
import { api } from '../../api/endpoints';
import { keys } from '../../api/keys';
import { useQuery } from '../../api/query';
import { useSpace } from '../../app/context';
import { Button } from '../../ui/Button';
import { Input, Field } from '../../ui/Form';
import { useConfirm } from '../../ui/Modal';
import { QueryNotice } from '../../ui/QueryNotice';
import { useAction } from '../../ui/useAction';

export function ProviderKeys(): React.JSX.Element | null {
  const space = useSpace();
  const owner = useSpaceOwner();

  if (!owner) return null;
  return <ProviderList key={space.id} id={space.id} />;
}

function ProviderList({ id }: { id: string }): React.JSX.Element {
  const providers = useQuery(keys.spaceProviders(id), () => api.spaceProviders(id));
  return (
    <section className='card card-pad stack'>
      <h3 className='card-title'>Model API keys</h3>
      <p className='muted'>
        Add a key for each provider used in this space, including the platform default. Keys are
        encrypted and never displayed. Check the endpoint before saving.
      </p>
      <QueryNotice query={providers} label='Providers' />
      {providers.data?.map((provider) => (
        <ProviderKey
          key={JSON.stringify([provider.id, provider.baseUrl, provider.kind])}
          spaceId={id}
          provider={provider}
          refresh={() => void providers.refresh()}
        />
      ))}
      {providers.data?.length === 0 && <p>No providers registered.</p>}
    </section>
  );
}

function ProviderKey({
  spaceId,
  provider,
  refresh,
}: {
  spaceId: string;
  provider: ProviderView;
  refresh: () => void;
}): React.JSX.Element {
  const { id, name, kind, baseUrl, hasApiKey } = provider;
  const [value, setValue] = useState('');
  const { run, pending } = useAction();
  const confirm = useConfirm();
  const save = async (remove: boolean): Promise<void> => {
    if (
      remove &&
      !(await confirm({
        title: `Remove the key for ${name}?`,
        message: 'New runs using this provider will need a replacement key.',
        confirmLabel: 'Remove key',
        tone: 'danger',
      }))
    )
      return;
    const ok = await run(
      () =>
        remove
          ? api.removeProviderKey(spaceId, id)
          : api.saveProviderKey(spaceId, id, { kind, baseUrl, apiKey: value.trim() }),
      { success: remove ? 'Key removed' : 'Key saved' }
    );
    if (ok) {
      setValue('');
      refresh();
    }
  };
  return (
    <form
      className='stack'
      onSubmit={(event) => {
        event.preventDefault();
        if (value.trim()) void save(false);
      }}
    >
      <Field
        label={`${name} · ${hasApiKey ? 'Key saved' : 'No key'}`}
        hint={`${kind} · ${baseUrl}`}
      >
        <Input
          type='password'
          autoComplete='new-password'
          disabled={pending}
          placeholder={hasApiKey ? 'Enter a replacement key' : 'Enter API key'}
          value={value}
          onChange={(event) => setValue(event.target.value)}
        />
      </Field>
      <div className='row'>
        <Button type='submit' disabled={pending || !value.trim()}>
          {hasApiKey ? 'Replace key' : 'Save key'}
        </Button>
        {hasApiKey && (
          <Button type='button' disabled={pending} onClick={() => void save(true)}>
            Remove key
          </Button>
        )}
      </div>
    </form>
  );
}
