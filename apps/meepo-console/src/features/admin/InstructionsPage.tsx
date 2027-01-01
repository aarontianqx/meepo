import { api } from '../../api/endpoints';
import { keys } from '../../api/keys';
import { setQueryData, useQuery } from '../../api/query';
import { ErrorState, ListSkeleton, Page, PageHeader } from '../../ui/Misc';
import { QueryNotice } from '../../ui/QueryNotice';
import { InstructionsForm } from '../instructions/InstructionsForm';

export function InstructionsPage(): React.JSX.Element {
  const current = useQuery(keys.globalInstructions, api.getGlobalInstructions);

  return (
    <div className='view'>
      <PageHeader
        title='Global instructions'
        subtitle='Rules the agent follows in every space, ahead of each space’s own instructions.'
      />
      <Page narrow>
        {current.data && <QueryNotice query={current} label='Instructions' />}
        {current.error && !current.data ? (
          <ErrorState message={current.error} onRetry={() => void current.refresh()} />
        ) : !current.data ? (
          <ListSkeleton rows={3} />
        ) : (
          <InstructionsForm
            label='Global instructions'
            hint='Plain text. Use it for working style and standing rules that apply everywhere.'
            saved={current.data.instructions}
            onSave={async (text) => {
              const updated = await api.setGlobalInstructions(text);
              setQueryData(keys.globalInstructions, () => updated);
              return updated.instructions;
            }}
          />
        )}
      </Page>
    </div>
  );
}
