import { api } from '../../api/endpoints';
import { replaceSpace } from '../../api/spaceCache';
import { useSpace } from '../../app/context';
import { Page, PageHeader } from '../../ui/Misc';
import { InstructionsForm } from './InstructionsForm';

export function SpaceInstructionsPage(): React.JSX.Element {
  const space = useSpace();
  return (
    <div className='view'>
      <PageHeader
        title='Instructions'
        subtitle={`Rules for ${space.name}, applied after global instructions.`}
      />
      <Page narrow>
        <InstructionsForm
          label='Space instructions'
          hint='Describe how the agent should work in this space, including team conventions and constraints.'
          saved={space.instructions ?? ''}
          onSave={async (instructions) => {
            const updated = await api.updateSpace(space.id, { instructions });
            replaceSpace(updated);
            return updated.instructions ?? '';
          }}
        />
      </Page>
    </div>
  );
}
