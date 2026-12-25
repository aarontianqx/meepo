import { QueryNotice } from '../../ui/QueryNotice';
import type { Channel } from '../../api/contract.generated';
import { useEffect, useState } from 'react';

import { api } from '../../api/endpoints';
import { keys } from '../../api/keys';
import { invalidate, useQuery } from '../../api/query';
import { useMe, useSpace } from '../../app/context';
import { Badge } from '../../ui/Badge';
import { Button } from '../../ui/Button';
import { Field, TagInput } from '../../ui/Form';
import { EmptyState, ErrorState, ListSkeleton } from '../../ui/Misc';
import { useAction } from '../../ui/useAction';
import { ChannelModal } from '../admin/ChannelModal';

/** IM groups the bot answers in; private chats work without binding. */
export function ChatSettings(): React.JSX.Element {
  const space = useSpace();
  const me = useMe();
  const channels = useQuery(keys.spaceChannels(space.id), () => api.spaceChannels(space.id));
  const [connecting, setConnecting] = useState(false);

  if (channels.error && !channels.data)
    return <ErrorState message={channels.error} onRetry={() => void channels.refresh()} />;
  if (!channels.data) return <ListSkeleton rows={2} />;

  const connect = (
    <Button variant='primary' icon='plus' onClick={() => setConnecting(true)}>
      Connect a Feishu bot
    </Button>
  );
  const dialog = connecting ? (
    <ChannelModal space={space} onClose={() => setConnecting(false)} />
  ) : null;

  if (channels.data.length === 0)
    return (
      <div className='card'>
        <QueryNotice query={channels} label='Channels' />
        <EmptyState
          icon='plug'
          title='No bot is connected to this space'
          action={me.isAdmin ? connect : undefined}
        >
          {me.isAdmin
            ? 'Connect a Feishu app so people can talk to this space from chat.'
            : 'A platform admin connects a Feishu bot to this space. Once done, you can bind group chats here.'}
        </EmptyState>
        {dialog}
      </div>
    );

  return (
    <>
      {channels.data && <QueryNotice query={channels} label='Channels' />}
      <div className='row'>
        <p className='muted' style={{ flex: 1, margin: 0 }}>
          Add the bot to a trusted group, then enter its chat ID here. Owners and operators with a
          linked Feishu identity can also mention the bot and send <code>/activate</code> in that
          group. All group participants can then use the assistant and its tools.
        </p>
        {me.isAdmin ? (
          <Button icon='plus' onClick={() => setConnecting(true)}>
            Connect another bot
          </Button>
        ) : null}
      </div>
      {channels.data.map((channel) => (
        <ChannelCard key={channel.id} channel={channel} />
      ))}
      {dialog}
    </>
  );
}

function ChannelCard({ channel }: { channel: Channel }): React.JSX.Element {
  const space = useSpace();
  const { run, pending } = useAction();
  const [chats, setChats] = useState(channel.boundChatIds);
  useEffect(() => setChats(channel.boundChatIds), [channel.boundChatIds]);
  const dirty = chats.join('\n') !== channel.boundChatIds.join('\n');

  const save = async (): Promise<void> => {
    const done = await run(() => api.bindChats(space.id, channel.id, chats), {
      success: 'Group chats saved',
    });
    if (done) {
      invalidate(keys.spaceChannels(space.id));
      // Space.boundChatIds is projected from channels; the overview checklist reads it.
      invalidate(keys.spaces);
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
      <div className='row'>
        <div style={{ flex: 1 }}>
          <h3 className='card-title'>{channel.name}</h3>
          <div className='muted mono' style={{ fontSize: 12 }}>
            {channel.appId}
          </div>
        </div>
        <Badge tone='info' icon='plug'>
          Feishu
        </Badge>
      </div>
      <Field
        label='Group chats'
        optional
        hint='Press Enter after each chat ID. Space members can search recorded messages from all bound groups. Removing a group clears its search index.'
      >
        <TagInput
          value={chats}
          onChange={setChats}
          mono
          placeholder='oc_…'
          validate={(tag) =>
            /^oc_[A-Za-z0-9]+$/.test(tag) ? undefined : 'Chat ids start with oc_'
          }
        />
      </Field>
      <div className='row'>
        <Button type='submit' variant='primary' loading={pending} disabled={!dirty}>
          Save chats
        </Button>
        {dirty ? <Button onClick={() => setChats(channel.boundChatIds)}>Reset</Button> : null}
      </div>
    </form>
  );
}
