import { IdentityLink } from './IdentityLink';
import { useEffect, useState, useRef } from 'react';
import { Button } from '../../ui/Button';
import { Callout } from '../../ui/Misc';
import { IdentitySettings } from './IdentitySettings';

import { key, personal } from './personalApi';
interface Challenge {
  id: string;
  proof: string;
  code: string;
}
export function Personal(): React.JSX.Element {
  const [link] = useState(() => location.hash.slice(1));
  const [active, setActive] = useState(() => !link && !!sessionStorage.getItem(key));
  const [challenge, setChallenge] = useState<Challenge>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const callback = useRef(false);
  const fail = (): void => {
    setError('This request failed or expired. Send /auth again to start over.');
    setBusy(false);
    setChallenge(undefined);
  };
  useEffect(() => {
    if (callback.current) return;
    callback.current = true;
    const q = new URLSearchParams(location.search);
    history.replaceState(null, '', '/personal');
    if (link) sessionStorage.removeItem(key);
    if (q.has('state') && !link) {
      setBusy(true);
      void personal('oauth', { code: q.get('code'), state: q.get('state') }).then(
        () => setBusy(false),
        fail
      );
    }
  }, [link]);
  useEffect(() => {
    if (!challenge) return;
    let closed = false;
    let timer: number;
    const poll = (): void => {
      void personal<{ session: string | null }>('poll', {
        id: challenge.id,
        proof: challenge.proof,
      }).then(
        ({ session }) => {
          if (closed) return;
          if (!session) {
            timer = window.setTimeout(poll, 1800);
            return;
          }
          sessionStorage.setItem(key, session);
          setActive(true);
          setChallenge(undefined);
        },
        () => {
          if (!closed) fail();
        }
      );
    };
    timer = window.setTimeout(poll, 1200);
    return () => {
      closed = true;
      window.clearTimeout(timer);
    };
  }, [challenge]);
  function start(): void {
    setBusy(true);
    void personal<Challenge>('start', { link }).then((c) => {
      setChallenge(c);
      setBusy(false);
    }, fail);
  }
  async function logout(): Promise<void> {
    try {
      await personal('end', {});
      setError('Signed out. Send /auth for a new login.');
    } catch {
      setError('Signed out locally. Your server session expires automatically.');
    }
    sessionStorage.removeItem(key);
    setActive(false);
  }
  return (
    <main className='personal'>
      <div className='stack'>
        <div className='row account-heading'>
          <h1>Accounts &amp; permissions</h1>
          {active && <Button onClick={() => void logout()}>Sign out</Button>}
        </div>
        {error && <Callout tone='warn'>{error}</Callout>}
        {active ? (
          busy ? (
            <p>Verifying account…</p>
          ) : (
            <>
              <IdentityLink />
              <IdentitySettings />
            </>
          )
        ) : (
          <section className='card card-pad stack'>
            {challenge ? (
              <>
                <h3 className='card-title'>Check your Feishu confirmation</h3>
                <strong className='mono'>{challenge.code}</strong>
                <p>
                  Approve only the card showing this code. You can also send{' '}
                  <code>/auth confirm {challenge.code}</code> to the same bot within five minutes.
                </p>
              </>
            ) : link && !error ? (
              <>
                <p>
                  Continue to send a confirmation card to the chat that requested this link. Only
                  the original sender can approve it.
                </p>
                <Button variant='primary' loading={busy} onClick={start}>
                  Send confirmation
                </Button>
              </>
            ) : (
              <p>
                Send <code>/auth</code> to the bot to manage connected accounts and space
                permissions.
              </p>
            )}
          </section>
        )}
      </div>
    </main>
  );
}
