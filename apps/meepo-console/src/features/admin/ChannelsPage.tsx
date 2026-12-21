import { QueryNotice } from '../../ui/QueryNotice';
// Platform admin: Feishu bot channels that connect IM chats to spaces.

import type { Channel } from '../../api/contract.generated';
import { useState } from 'react';

import { api } from '../../api/endpoints';
import { keys } from '../../api/keys';
import { invalidate, useQuery } from '../../api/query';
import { Badge } from '../../ui/Badge';
import { Button } from '../../ui/Button';
import { Icon } from '../../ui/Icon';
import { EmptyState, ErrorState, ListSkeleton, Page, PageHeader } from '../../ui/Misc';
import { useConfirm } from '../../ui/Modal';
import { useAction } from '../../ui/useAction';
import { ChannelModal } from './ChannelModal';

export function ChannelsPage(): React.JSX.Element {
  const channels = useQuery(keys.channels, api.listChannels);
  const spaces = useQuery(keys.spaces, api.listSpaces);
  const confirm = useConfirm();
  const { run, pendingKey } = useAction();
  const [editing, setEditing] = useState<Channel | 'new'>();

  const remove = async (channel: Channel): Promise<void> => {
    const ok = await confirm({
      title: `Delete ${channel.name}?`,
      message: 'The bot disconnects and stops answering in every chat it was bound to.',
      confirmLabel: 'Delete channel',
      tone: 'danger',
    });
    if (!ok) return;
    const done = await run(() => api.deleteChannel(channel.id), {
      success: 'Channel deleted',
      key: channel.id,
    });
    if (done) {
      invalidate(keys.channels);
      invalidate(keys.spaces);
      invalidate('space-channels:');
    }
  };

  return (
    <div className='view'>
      <PageHeader
        title='Channels'
        subtitle='Feishu bots that bring chats into spaces. Secrets are stored encrypted and never shown again.'
        actions={
          <Button variant='primary' icon='plus' onClick={() => setEditing('new')}>
            Add channel
          </Button>
        }
      />
      <Page>
        {channels.data && <QueryNotice query={channels} label='Channels' />}
        <QueryNotice query={spaces} label='Spaces' />
        {channels.error && !channels.data ? (
          <ErrorState message={channels.error} onRetry={() => void channels.refresh()} />
        ) : !channels.data ? (
          <ListSkeleton rows={3} />
        ) : channels.data.length === 0 ? (
          <EmptyState
            icon='plug'
            title='No channels yet'
            action={
              <Button variant='primary' icon='plus' onClick={() => setEditing('new')}>
                Add a Feishu bot
              </Button>
            }
          >
            Connect a Feishu app so people can talk to a space from chat.
          </EmptyState>
        ) : (
          <ul className='card admin-list'>
            {channels.data.map((c) => {
              const spaceName = spaces.data?.find((s) => s.id === c.spaceId)?.name;
              return (
                <li key={c.id} className='admin-row'>
                  <span className='admin-icon'>
                    <Icon name='plug' size={18} />
                  </span>
                  <div className='admin-main'>
                    <div className='admin-title'>
                      <strong className='truncate'>{c.name}</strong>
                      <Badge size='sm' tone='info'>
                        Feishu
                      </Badge>
                    </div>
                    <div className='admin-sub'>
                      <span className='mono'>{c.appId}</span>
                      <span className='faint'>·</span>
                      <span className='truncate'>
                        → {spaceName ?? <span className='mono'>{c.spaceId}</span>}
                      </span>
                      <span className='faint'>·</span>
                      <span>
                        {c.boundChatIds.length} group{c.boundChatIds.length === 1 ? '' : 's'}
                      </span>
                      <span className='faint'>·</span>
                      <span>
                        {c.allowedOpenIds.length === 0
                          ? 'Open to everyone'
                          : `${c.allowedOpenIds.length} allowed user${c.allowedOpenIds.length === 1 ? '' : 's'}`}
                      </span>
                    </div>
                  </div>
                  <div className='row'>
                    <Button size='sm' icon='pencil' onClick={() => setEditing(c)}>
                      Edit
                    </Button>
                    <Button
                      size='sm'
                      variant='ghost'
                      icon='trash'
                      aria-label={`Delete ${c.name}`}
                      loading={pendingKey === c.id}
                      onClick={() => void remove(c)}
                    />
                  </div>
                </li>
              );
            })}
          </ul>
        )}
      </Page>
      {editing ? (
        <ChannelModal
          channel={editing === 'new' ? undefined : editing}
          onClose={() => setEditing(undefined)}
        />
      ) : null}
    </div>
  );
}
