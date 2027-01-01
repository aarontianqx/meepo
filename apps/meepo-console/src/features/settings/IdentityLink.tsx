import { useEffect, useState } from 'react';
import { Button } from '../../ui/Button';
import { key } from './personalApi';

interface Status {
  principal: string;
  displayName: string;
  linked: boolean;
}
interface Challenge {
  id: string;
  proof: string;
  code: string;
}

async function association<T>(input?: unknown): Promise<T> {
  const response = await fetch('/api/me/association', {
    method: input ? 'POST' : 'GET',
    credentials: 'same-origin',
    redirect: 'error',
    cache: 'no-store',
    headers: {
      'content-type': 'application/json',
      'x-meepo-personal-session': sessionStorage.getItem(key) ?? '',
    },
    body: JSON.stringify(input),
  });
  if (!response.ok)
    throw new Error(
      response.status === 409
        ? 'Overlapping permissions or active work require administrator review.'
        : 'Use /auth in a direct chat and verify both identities again.'
    );
  return (await response.json()) as T;
}

export function IdentityLink(): React.JSX.Element | null {
  const [status, setStatus] = useState<Status>();
  const [challenge, setChallenge] = useState<Challenge>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  useEffect(() => {
    void association<Status>().then(setStatus, () => undefined);
  }, []);
  if (!status) return null;
  const submit = async () => {
    setBusy(true);
    setError('');
    try {
      if (!challenge) {
        setChallenge(
          await association<Challenge>({
            action: 'start',
            unlink: status.linked,
            principal: status.principal,
          })
        );
        return;
      }
      const result = await association<{ done: boolean }>({
        action: 'finish',
        id: challenge.id,
        proof: challenge.proof,
      });
      if (!result.done) {
        setError('Confirm the matching code in your chat first.');
        return;
      }
      sessionStorage.removeItem(key);
      location.replace('/');
    } catch (e) {
      setError(e instanceof Error ? e.message : 'Please try again.');
      setChallenge(undefined);
    } finally {
      setBusy(false);
    }
  };
  return (
    <section className='card card-pad stack'>
      <h3 className='card-title'>Workspace identity</h3>
      <p>
        <strong>{status.displayName}</strong> · <code>{status.principal}</code>
      </p>
      <p>
        {status.linked
          ? 'Your chat and workspace share an identity. Disabling this chat login blocks this bot identity until an administrator restores it. Your workspace login remains active.'
          : 'Link only your own accounts. Your chat identity, tool accounts and permissions will be combined with this workspace identity.'}
      </p>
      {challenge && (
        <p>
          Confirm <strong className='mono'>{challenge.code}</strong> in your direct chat within five
          minutes, then finish here.
        </p>
      )}
      {error && <p role='alert'>{error}</p>}
      <div className='row'>
        <Button loading={busy} onClick={() => void submit()}>
          {challenge
            ? 'Finish confirmation'
            : status.linked
              ? 'Disable chat login…'
              : 'Link identities…'}
        </Button>
      </div>
    </section>
  );
}
