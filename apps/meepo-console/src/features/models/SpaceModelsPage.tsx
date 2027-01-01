import { ProviderKeys } from './ProviderKeys';
import { QueryNotice } from '../../ui/QueryNotice';
import { type ModelChoice, REASONING_EFFORTS } from '../../api/contract.generated';
import { useState } from 'react';

import { api } from '../../api/endpoints';
import { keys } from '../../api/keys';
import { useQuery } from '../../api/query';
import { replaceSpace } from '../../api/spaceCache';
import { useMe, useSpace } from '../../app/context';
import { navigate } from '../../app/router';
import { formatTokens, groupByProvider, levelFor, type Level } from '../../lib/models';
import { Button } from '../../ui/Button';
import { Field, Segmented, Select } from '../../ui/Form';
import { Callout, ErrorState, ListSkeleton, Page, PageHeader } from '../../ui/Misc';
import { useAction } from '../../ui/useAction';

export function SpaceModelsPage(): React.JSX.Element {
  const space = useSpace();
  return (
    <div className='view'>
      <PageHeader
        title='Models'
        subtitle={`Choose the model and thinking effort for ${space.name}.`}
      />
      <Page narrow>
        <ModelCard />
        <ProviderKeys />
      </Page>
    </div>
  );
}

function ModelCard(): React.JSX.Element {
  const space = useSpace();
  const me = useMe();
  const { run, pending } = useAction();
  const options = useQuery(keys.modelOptions, api.modelOptions);
  const [modelId, setModelId] = useState(space.model?.modelId ?? '');
  const savedLevel =
    REASONING_EFFORTS.find((effort) => effort === space.model?.thinkingLevel) ?? 'default';
  const [wanted, setLevel] = useState<Level>(savedLevel);

  if (options.error && !options.data)
    return <ErrorState message={options.error} onRetry={() => void options.refresh()} />;
  if (!options.data) return <ListSkeleton rows={3} />;

  const fallback = options.data.find((o) => o.isDefault);
  // The model whose capabilities apply: the picked one, else the platform default.
  const selected = modelId ? options.data.find((o) => o.id === modelId) : fallback;
  const unknown = modelId !== '' && !selected;
  // A level the model does not support is never kept: the server would ignore it.
  const level = selected ? levelFor(wanted, selected) : wanted;
  const dirty = modelId !== (space.model?.modelId ?? '') || level !== savedLevel;

  const save = async (): Promise<void> => {
    // Nothing to store when the space follows the platform default model at its default effort.
    const model: ModelChoice | undefined =
      modelId || level !== 'default'
        ? {
            ...(modelId ? { modelId } : {}),
            ...(level === 'default' ? {} : { thinkingLevel: level }),
          }
        : undefined;
    const updated = await run(() => api.updateSpaceModel(space.id, model), {
      success: 'Model saved',
    });
    if (updated) {
      replaceSpace(updated);
      // Keep the control in step with what was stored (an unsupported level was cleared).
      setLevel(level);
    }
  };

  return (
    <form
      className='card card-pad stack'
      onSubmit={(event) => {
        event.preventDefault();
        void save();
      }}
    >
      {options.data && <QueryNotice query={options} label='Models' />}
      <div>
        <h3 className='card-title'>Default model</h3>
        <p className='muted'>
          Active conversations keep their current model. New and idle conversations use the new
          selection.
        </p>
      </div>
      {options.data.length === 0 ? (
        <Callout
          tone='warn'
          title='No models are registered yet'
          action={
            me.isAdmin ? (
              <Button size='sm' onClick={() => navigate('#/models')}>
                Open global models
              </Button>
            ) : undefined
          }
        >
          {me.isAdmin ? 'Register one to let agents run.' : 'Ask a platform admin to register one.'}
        </Callout>
      ) : null}
      <Field label='Model'>
        <Select value={modelId} onChange={(e) => setModelId(e.target.value)}>
          <option value=''>Platform default{fallback ? ` (${fallback.model})` : ''}</option>
          {unknown ? <option value={modelId}>{modelId} (no longer registered)</option> : null}
          {groupByProvider(options.data).map((group) => (
            <optgroup key={group.providerId} label={group.providerName}>
              {group.models.map((o) => (
                <option key={o.id} value={o.id}>
                  {o.id === o.model ? o.id : `${o.id} · ${o.model}`}
                  {` · ${formatTokens(o.contextWindow)}`}
                  {o.isDefault ? ' · default' : ''}
                </option>
              ))}
            </optgroup>
          ))}
        </Select>
      </Field>
      <div className='field'>
        <span className='field-label'>Thinking effort</span>
        {selected && selected.reasoningEfforts.length === 0 ? (
          <span className='field-hint'>
            {selected.model} does not support thinking effort; it answers without extended
            reasoning.
          </span>
        ) : (
          <>
            <Segmented<Level>
              compact
              label='Thinking effort'
              value={level}
              onChange={setLevel}
              options={[
                { value: 'default', label: 'Default' },
                ...REASONING_EFFORTS.filter(
                  (e) => !selected || selected.reasoningEfforts.includes(e)
                ).map((e) => ({ value: e, label: e[0].toUpperCase() + e.slice(1) })),
              ]}
            />
            <span className='field-hint'>
              {selected?.defaultEffort && `The model defaults to ${selected.defaultEffort}. `}
              Higher effort can help with complex tasks but takes longer and costs more.
            </span>
          </>
        )}
      </div>
      {unknown ? (
        <Callout tone='warn' title='This model was removed from the registry'>
          Runs in this space fail until you pick another model.
        </Callout>
      ) : null}
      <div className='row'>
        <Button type='submit' variant='primary' loading={pending} disabled={!dirty}>
          Save model
        </Button>
      </div>
    </form>
  );
}
