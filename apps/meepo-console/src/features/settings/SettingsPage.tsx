import { useSpaceOwner } from '../../app/useSpaceOwner';
// Space settings, split into small tabs so each screen answers one question.
import { IdentitySettings } from './IdentitySettings';

import { spaceHref, type SectionProps } from '../../app/router';
import { useSpace } from '../../app/context';
import { Page, PageHeader, Tabs } from '../../ui/Misc';
import { AgentSettings } from './AgentSettings';
import { ExtensionSettings } from './ExtensionSettings';
import { ChatSettings } from './ChatSettings';
import { GeneralSettings } from './GeneralSettings';
import { MemberSettings } from './MemberSettings';
import { WebhookSettings } from './WebhookSettings';

const TABS = [
  { id: 'general', label: 'General' },
  { id: 'agent', label: 'Agent' },
  { id: 'extensions', label: 'Extensions' },
  { id: 'identity', label: 'Tool accounts' },
  { id: 'chats', label: 'Chats' },
  { id: 'members', label: 'Members' },
  { id: 'webhook', label: 'Webhook' },
] as const;

type TabId = (typeof TABS)[number]['id'];

export function SettingsPage({ item }: SectionProps): React.JSX.Element {
  const space = useSpace();
  const owner = useSpaceOwner();
  const available = TABS.filter((t) => owner || (t.id !== 'identity' && t.id !== 'webhook'));
  const tab: TabId = available.find((t) => t.id === item)?.id ?? 'general';
  return (
    <div className='view'>
      <PageHeader title='Settings' subtitle={`Configure ${space.name}.`} />
      <div className='tabs-bar'>
        <Tabs
          label='Settings sections'
          value={tab}
          tabs={available.map((t) => ({
            id: t.id,
            label: t.label,
            href: spaceHref(space.id, 'settings', t.id),
          }))}
        />
      </div>
      <Page narrow>
        {tab === 'general' ? <GeneralSettings /> : null}
        {tab === 'agent' ? <AgentSettings /> : null}
        {tab === 'extensions' ? <ExtensionSettings /> : null}
        {tab === 'identity' ? <IdentitySettings key={space.id} space={space.id} /> : null}
        {tab === 'chats' ? <ChatSettings key={space.id} /> : null}
        {tab === 'members' ? <MemberSettings /> : null}
        {tab === 'webhook' ? <WebhookSettings /> : null}
      </Page>
    </div>
  );
}
