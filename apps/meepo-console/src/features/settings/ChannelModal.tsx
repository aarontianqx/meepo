import type { Channel, SpaceView } from '../../api/contract.generated';
import { useState } from 'react';

import { api } from '../../api/endpoints';
import { keys } from '../../api/keys';
import { invalidate } from '../../api/query';
import { Button } from '../../ui/Button';
import { Field, Input, TagInput } from '../../ui/Form';
import { Callout } from '../../ui/Misc';
import { Modal } from '../../ui/Modal';
import { useAction } from '../../ui/useAction';

export function ChannelModal({
  channel,
  space,
  onClose,
}: {
  channel?: Channel;
  space: SpaceView;
  onClose: () => void;
}): React.JSX.Element {
  const { run, pending } = useAction();

  const [name, setName] = useState(channel?.name ?? '');
  const [appId, setAppId] = useState(channel?.appId ?? '');
  const [appSecret, setAppSecret] = useState('');
  const [allowed, setAllowed] = useState(channel?.allowedOpenIds ?? []);
  const [chats, setChats] = useState(channel?.boundChatIds ?? []);
  const [error, setError] = useState<string>();

  const submit = async (): Promise<void> => {
    if (!name.trim() || !appId.trim()) return setError('Name and app id are required.');
    if (channel && appId.trim() !== channel.appId && !appSecret.trim())
      return setError('Enter the secret for the new app.');
    if (!channel && !appSecret.trim())
      return setError('The app secret is required for a new channel.');
    setError(undefined);
    const base = {
      type: 'feishu' as const,
      name: name.trim(),
      appId: appId.trim(),
      spaceId: space.id,
      allowedOpenIds: allowed,
      boundChatIds: chats,
      ...(appSecret.trim() ? { appSecret: appSecret.trim() } : {}),
    };
    const saved = await run(
      () => (channel ? api.updateChannel(channel.id, base) : api.createChannel(base)),
      { success: channel ? 'Channel updated' : 'Channel added' }
    );
    if (saved) {
      invalidate(keys.spaceChannels(space.id));
      invalidate(keys.spaces);
      onClose();
    }
  };

  return (
    <Modal
      title={channel ? `Edit ${channel.name}` : 'Connect a Feishu bot'}
      onClose={onClose}
      locked={pending}
      wide
      onSubmit={(event) => {
        event.preventDefault();
        void submit();
      }}
      footer={
        <>
          <Button onClick={onClose} disabled={pending}>
            Cancel
          </Button>
          <Button type='submit' variant='primary' loading={pending}>
            {channel ? 'Save' : 'Connect bot'}
          </Button>
        </>
      }
    >
      <strong>{space.name}</strong>
      <Field label='Name' hint='How people on the platform recognize this bot.'>
        <Input value={name} onChange={(e) => setName(e.target.value)} data-autofocus />
      </Field>
      <div className='grid-2'>
        <Field label='App id'>
          <Input
            mono
            value={appId}
            onChange={(e) => setAppId(e.target.value)}
            placeholder='cli_…'
          />
        </Field>
        <Field
          label='App secret'
          hint={
            channel && appId.trim() !== channel.appId
              ? 'Enter the new app secret. Future runs will use this app. Verify chat access and reconnect personal accounts.'
              : channel
                ? 'Leave blank to keep the stored secret.'
                : undefined
          }
        >
          <Input
            type='password'
            value={appSecret}
            onChange={(e) => setAppSecret(e.target.value)}
            autoComplete='new-password'
            placeholder={channel ? '••••••••' : undefined}
          />
        </Field>
      </div>
      <Field
        label='Allowed users'
        optional
        hint='Feishu open ids (ou_…). Leave empty to let everyone message the bot.'
      >
        <TagInput
          value={allowed}
          onChange={setAllowed}
          mono
          placeholder='ou_…'
          validate={(t) => (/^ou_[A-Za-z0-9]+$/.test(t) ? undefined : 'Open ids start with ou_')}
        />
      </Field>
      <Field
        label='Group chats'
        optional
        hint='Chat ids (oc_…) of the groups the bot answers in. Add the bot to the group first. Private chats need no binding.'
      >
        <TagInput
          value={chats}
          onChange={setChats}
          mono
          placeholder='oc_…'
          validate={(t) => (/^oc_[A-Za-z0-9]+$/.test(t) ? undefined : 'Chat ids start with oc_')}
        />
      </Field>
      {!channel ? (
        <Callout tone='info' title='On the Feishu side'>
          Enable the bot capability, subscribe to message events over the long connection, and grant
          the message and contact read permissions. Add{' '}
          <code>im:message.group_msg.include_bot:read</code> if the bot should see other bots in
          groups.
        </Callout>
      ) : null}
      {error ? (
        <div className='field-error' role='alert'>
          {error}
        </div>
      ) : null}
    </Modal>
  );
}
