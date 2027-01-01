//! Public links identify a destination, never a login. Only the initiating browser
//! receives a bearer, and only after confirmation by the original IM sender.
use super::*;
use crate::{Platforms, hash_token};
use meepo_core::Clock;
use meepo_protocol::tool::{AccessReply, Operation};
use std::sync::Arc;
use tokio::sync::{Mutex, oneshot};

#[derive(Clone)]
pub struct Window {
    pub space: String,
    pub app: String,
    pub channel: String,
    pub chat: String,
    pub sender: String,
    pub anchor: String,
    pub thread: bool,
    pub direct: bool,
}
#[derive(Default)]
struct Sessions {
    links: BTreeMap<String, Invite>,
    challenges: BTreeMap<String, Challenge>,
    cookies: BTreeMap<String, (i64, Window, VerifiedIdentity)>,
    oauth: BTreeMap<String, Flow>,
}
// Dropping an unused sender on expiry settles the card. A late or failed
// platform update cannot affect the authoritative login state.
struct Invite {
    identity: VerifiedIdentity,
    until: i64,
    window: Window,
    outcome: oneshot::Sender<LoginOutcome>,
}
struct Challenge {
    association: Option<(VerifiedIdentity, bool)>,
    identity: VerifiedIdentity,
    outcome: Option<oneshot::Sender<LoginOutcome>>,
    window: Window,
    until: i64,
    proof: String,
}
impl Sessions {
    fn confirm(&mut self, channel: &str, sender: &str, id: &str, yes: bool, now: i64) -> bool {
        let Some(c) = self.challenges.get_mut(id) else {
            return false;
        };
        if c.outcome.is_none()
            || c.until <= now
            || c.window.channel != channel
            || c.window.sender != sender
        {
            return false;
        }
        if let Some(outcome) = c.outcome.take() {
            let _ = outcome.send(if yes {
                LoginOutcome::Approved
            } else {
                LoginOutcome::Rejected
            });
        }
        if !yes {
            self.challenges.remove(id);
        }
        true
    }
}
struct Flow {
    replace: Option<String>,
    application: Option<Application>,
    owner: String,
    space: String,
    provider: String,
    until: i64,
    verifier: String,
    browser: String,
}

pub struct Access {
    db: Arc<dyn Accounts>,
    providers: Arc<dyn Providers>,
    clock: Arc<dyn Clock>,
    platforms: Arc<Platforms>,
    sessions: Mutex<Sessions>,
    renew: Mutex<BTreeMap<String, std::sync::Weak<Mutex<()>>>>,
}
fn random() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}
impl Access {
    pub fn new(
        db: Arc<dyn Accounts>,
        providers: Arc<dyn Providers>,
        clock: Arc<dyn Clock>,
        platforms: Arc<Platforms>,
    ) -> Self {
        Self {
            db,
            providers,
            clock,
            platforms,
            sessions: Default::default(),
            renew: Default::default(),
        }
    }
    pub async fn invite(&self, window: Window, provider: Option<String>) -> Result<()> {
        if self.providers.base().is_empty() {
            return Err(denied());
        }
        let identity = self.db.verified_identity(window.clone()).await?;
        let id = random();
        let url = format!("{}/personal#{}", self.providers.base(), id);
        let (outcome, receipt) = oneshot::channel();
        self.sessions.lock().await.links.insert(
            id,
            Invite {
                identity,
                until: self.clock.now_ms() + 600_000,
                window: window.clone(),
                outcome,
            },
        );
        self.platforms
            .get(&window.channel)?
            .identity_card(&window, Notice::Invite { url, provider }, receipt)
            .await
    }
    pub async fn challenge(&self, link: &str) -> Result<(String, String, String)> {
        let now = self.clock.now_ms();
        let Invite {
            identity,
            until,
            window,
            outcome,
        } = self
            .sessions
            .lock()
            .await
            .links
            .remove(link)
            .ok_or_else(denied)?;
        if until <= now || self.db.verified_identity(window.clone()).await? != identity {
            return Err(denied());
        }
        let id = random();
        let _ = outcome.send(LoginOutcome::Opened);
        let (outcome, receipt) = oneshot::channel();
        let code = id[..8].to_uppercase();
        let proof = random();
        self.sessions.lock().await.challenges.insert(
            id.clone(),
            Challenge {
                association: None,
                identity,
                outcome: Some(outcome),
                until: now + 300000,
                proof: hash_token(&proof),
                window: window.clone(),
            },
        );
        self.platforms
            .get(&window.channel)?
            .identity_card(
                &window,
                Notice::Confirm {
                    association: None,
                    id: id.clone(),
                    code: code.clone(),
                },
                receipt,
            )
            .await?;
        Ok((id, code, proof))
    }
    pub async fn confirm_code(&self, channel: &str, sender: &str, code: &str) -> bool {
        if code.len() != 8 {
            return false;
        }
        let id = {
            let s = self.sessions.lock().await;
            let mut matches = s.challenges.keys().filter(|id| id.starts_with(code));
            let Some(id) = matches.next() else {
                return false;
            };
            if matches.next().is_some() {
                return false;
            }
            id.clone()
        };
        self.confirm(channel, sender, &id, true).await
    }
    pub async fn confirm(&self, channel: &str, sender: &str, id: &str, yes: bool) -> bool {
        self.sessions
            .lock()
            .await
            .confirm(channel, sender, id, yes, self.clock.now_ms())
    }
    pub async fn poll(&self, id: &str, proof: &str) -> Result<Option<String>> {
        let mut s = self.sessions.lock().await;
        let c = s.challenges.get(id).ok_or_else(denied)?;
        if c.association.is_some() || c.until <= self.clock.now_ms() || hash_token(proof) != c.proof
        {
            return Err(denied());
        }
        if c.outcome.is_some() {
            return Ok(None);
        }
        let challenge = s.challenges.remove(id).ok_or_else(denied)?;
        let bearer = random();
        s.cookies.insert(
            hash_token(&bearer),
            (
                self.clock.now_ms() + 3600000,
                challenge.window,
                challenge.identity,
            ),
        );
        Ok(Some(bearer))
    }
    pub async fn associate_start(
        &self,
        browser: &str,
        login: VerifiedIdentity,
        unlink: bool,
    ) -> Result<(String, String, String)> {
        let actor = self.user(browser).await?;
        if (actor.owner == login.principal) != unlink {
            return Err(denied());
        }
        let (expires, window, identity) = self
            .sessions
            .lock()
            .await
            .cookies
            .get(&hash_token(browser))
            .cloned()
            .ok_or_else(denied)?;
        if !window.direct {
            return Err(DomainError::Validation(
                "Start /auth in a direct chat".into(),
            ));
        }
        let id = random();
        let code = id[..8].to_uppercase();
        let proof = random();
        let (outcome, receipt) = oneshot::channel();
        self.sessions.lock().await.challenges.insert(
            id.clone(),
            Challenge {
                association: Some((login, unlink)),
                identity,
                outcome: Some(outcome),
                window: window.clone(),
                until: expires.min(self.clock.now_ms() + 300000),
                proof: hash_token(&format!("{browser}:{proof}")),
            },
        );
        self.platforms
            .get(&window.channel)?
            .identity_card(
                &window,
                Notice::Confirm {
                    association: Some(unlink),
                    id: id.clone(),
                    code: code.clone(),
                },
                receipt,
            )
            .await?;
        Ok((id, code, proof))
    }
    pub async fn associate_finish(
        &self,
        browser: &str,
        login: VerifiedIdentity,
        id: &str,
        proof: &str,
    ) -> Result<bool> {
        let actor = self.user(browser).await?;
        let unlink = {
            let mut sessions = self.sessions.lock().await;
            let challenge = sessions.challenges.get(id).ok_or_else(denied)?;
            let (expected, unlink) = challenge.association.as_ref().ok_or_else(denied)?;
            if expected != &login
                || challenge.identity.principal != actor.owner
                || challenge.until <= self.clock.now_ms()
                || hash_token(&format!("{browser}:{proof}")) != challenge.proof
            {
                return Err(denied());
            }
            if challenge.outcome.is_some() {
                return Ok(false);
            }
            let unlink = *unlink;
            sessions.challenges.remove(id);
            unlink
        };
        self.db.associate(actor, login, unlink).await?;
        self.logout(browser).await;
        Ok(true)
    }
    /// Restoring Space access must not reactivate a suspended browser or a pending approval.
    pub async fn invalidate(&self, space: &str, principal: &str) {
        let mut sessions = self.sessions.lock().await;
        let keep = |window: &Window, identity: &VerifiedIdentity| {
            window.space != space || identity.principal != principal
        };
        sessions
            .links
            .retain(|_, link| keep(&link.window, &link.identity));
        sessions.challenges.retain(|_, challenge| {
            keep(&challenge.window, &challenge.identity)
                && (challenge.window.space != space
                    || challenge
                        .association
                        .as_ref()
                        .is_none_or(|(target, _)| target.principal != principal))
        });
        sessions
            .cookies
            .retain(|_, (_, window, identity)| keep(window, identity));
        sessions
            .oauth
            .retain(|_, flow| flow.space != space || flow.owner != principal);
    }

    pub async fn logout(&self, bearer: &str) {
        self.sessions
            .lock()
            .await
            .cookies
            .remove(&hash_token(bearer));
    }
    pub async fn user(&self, bearer: &str) -> Result<Actor> {
        let (expires, w, identity) = self
            .sessions
            .lock()
            .await
            .cookies
            .get(&hash_token(bearer))
            .cloned()
            .ok_or_else(denied)?;
        if expires <= self.clock.now_ms() || self.db.verified_identity(w.clone()).await? != identity
        {
            return Err(denied());
        }
        Ok(Actor {
            space: w.space,
            owner: identity.principal,
            proof: AccountProof::ExternalGeneration(identity.generation),
        })
    }
    pub async fn dashboard(&self, a: Actor) -> Result<Dashboard> {
        let mut d = self.db.dashboard(a.clone(), self.clock.now_ms()).await?;
        d.providers = self.providers.list(&a.space);
        if !a.shared() {
            d.providers.retain(|p| {
                d.bindings
                    .iter()
                    .any(|b| b.policy.enabled && b.provider == p.id)
            });
        }
        Ok(d)
    }
    async fn client(&self, id: &str, space: &str) -> Result<Option<ClientCredentials>> {
        match self.providers.channel(id) {
            Some(kind) => self.db.client(space.into(), kind).await.map(Some),
            None => Ok(None),
        }
    }
    pub async fn change(&self, a: Actor, c: Change, browser: &str) -> Result<Option<String>> {
        let now = self.clock.now_ms();
        let d = self.dashboard(a.clone()).await?;
        let check = |id: &str| d.providers.iter().find(|p| p.id == id).ok_or_else(invalid);
        let (p, m) = match c {
            Change::Configure { provider, policy } if a.shared() => {
                let installation = check(&provider)?;
                if (policy.allow_exec && !installation.allow_exec)
                    || (policy.allow_shared && installation.oauth)
                {
                    return Err(denied());
                }
                (provider, Mutation::Configure(policy))
            }
            Change::Connect {
                provider,
                token,
                replace,
            } => {
                if check(&provider)?.oauth || token.is_empty() || token.len() > 8192 {
                    return Err(invalid());
                }
                let account = self.providers.verify(&provider, &token).await?;
                (provider, Mutation::Save(account, replace))
            }
            Change::OAuth { provider, replace } => {
                if !check(&provider)?.oauth {
                    return Err(invalid());
                }
                let state = random();
                let verifier = format!("{}{}", random(), random());
                let client = self.client(&provider, &a.space).await?;
                let url =
                    self.providers
                        .authorize_url(&provider, &state, &verifier, client.as_ref())?;
                self.sessions.lock().await.oauth.insert(
                    state,
                    Flow {
                        replace,
                        application: client.map(|c| c.application),
                        owner: a.owner,
                        space: a.space,
                        provider,
                        until: now + 600000,
                        verifier,
                        browser: hash_token(browser),
                    },
                );
                return Ok(Some(url));
            }
            Change::Grant {
                provider,
                connection,
                exec,
            } => {
                if exec && !check(&provider)?.allow_exec {
                    return Err(denied());
                }
                check(&provider)?;
                (provider, Mutation::Grant(connection, exec))
            }
            Change::Revoke { provider } => (provider, Mutation::Revoke),
            Change::Delete { connection } => (String::new(), Mutation::Delete(connection)),
            Change::Cancel => (String::new(), Mutation::Cancel),
            _ => return Err(denied()),
        };
        self.db.change(a, p, m, now).await?;
        Ok(None)
    }
    pub async fn complete(&self, a: Actor, browser: &str, state: &str, code: &str) -> Result<()> {
        let flow = self
            .sessions
            .lock()
            .await
            .oauth
            .remove(state)
            .ok_or_else(denied)?;
        let now = self.clock.now_ms();
        if flow.until <= now
            || flow.owner != a.owner
            || flow.space != a.space
            || flow.browser != hash_token(browser)
            || code.is_empty()
        {
            return Err(denied());
        }
        let client = self.client(&flow.provider, &a.space).await?;
        if client.as_ref().map(|c| &c.application) != flow.application.as_ref() {
            return Err(denied());
        }
        let account = self
            .providers
            .exchange(&flow.provider, code, &flow.verifier, now, client.as_ref())
            .await?;
        self.db
            .change(a, flow.provider, Mutation::Save(account, flow.replace), now)
            .await
    }
    pub async fn check(&self, worker: String, report: AccessCheck) -> Result<Vec<String>> {
        let mut stale = report
            .grants
            .iter()
            .cloned()
            .collect::<std::collections::BTreeSet<_>>();
        for g in self.db.check(worker, report).await? {
            if self
                .providers
                .scopes(&g.provider)
                .is_ok_and(|spaces| spaces.is_empty() || spaces.contains(&g.space))
            {
                stale.remove(&g.handle);
            }
        }
        Ok(stale.into_iter().collect())
    }

    pub async fn resolve(&self, worker: &str, r: AccessRequest) -> Result<AccessReply> {
        if r.command.len() > 128
            || r.provider.len() > 128
            || r.command.is_empty()
            || !r
                .command
                .bytes()
                .all(|v| v.is_ascii_alphanumeric() || b"_-.".contains(&v))
        {
            return Err(invalid());
        }
        let Ok(spaces) = self.providers.scopes(&r.provider) else {
            return Ok(AccessReply::Forbidden {
                reason: "provider not installed on the server".into(),
            });
        };
        let can_exec = self.providers.exec(&r.provider);
        if r.operation == Operation::Exec && !can_exec {
            return Ok(AccessReply::Forbidden {
                reason: "custom execution disabled by the deployment".into(),
            });
        }
        let channel = self.providers.channel(&r.provider);
        let mut probe = r.clone();
        if r.operation == Operation::Application {
            probe.operation = Operation::ApplicationStatus;
        }
        let mut refreshing = None;
        loop {
            let now = self.clock.now_ms();
            match self
                .db
                .authorize(worker.into(), probe.clone(), spaces.clone(), channel, now)
                .await?
            {
                Decision::Application(binding) => {
                    if r.operation == Operation::ApplicationStatus {
                        return Ok(AccessReply::ApplicationAvailable);
                    }
                    let fields = self.application_fields(&binding, &r.provider).await;
                    let Ok(fields) = fields else {
                        return Ok(AccessReply::Forbidden {
                            reason: "application credentials unavailable. Check channel connection and configuration".into(),
                        });
                    };
                    // Token renewal can outlive the lease or race a change of application.
                    let current = self
                        .db
                        .authorize(
                            worker.into(),
                            r.clone(),
                            spaces,
                            channel,
                            self.clock.now_ms(),
                        )
                        .await?;
                    if !matches!(current, Decision::Application(ref now) if now == &binding) {
                        return Err(denied());
                    }
                    return Ok(AccessReply::Granted {
                        grant: binding.handle(&r.provider, &r.run_id),
                        fields,
                    });
                }
                Decision::Missing => return Ok(AccessReply::Required),
                Decision::Block(reason) => {
                    return Ok(AccessReply::Forbidden {
                        reason: reason.into(),
                    });
                }
                Decision::Binding { shared, exec } => {
                    return Ok(AccessReply::Binding {
                        shared,
                        exec: exec && can_exec,
                    });
                }
                Decision::Allow(mut permit) => {
                    if permit.account.expires.is_none_or(|e| e > now + 60000) {
                        return Ok(AccessReply::Granted {
                            // Shared grants need the original Run to detect an individual
                            // switch without stopping other senders' processes.
                            grant: format!("{}/{}", permit.grant, r.run_id),
                            fields: permit.account.fields,
                        });
                    }
                    if refreshing.is_none() {
                        // Serialize rotating refresh tokens per account, then read the
                        // current revision and verify the execution lease again.
                        let lock = {
                            let mut locks = self.renew.lock().await;
                            locks.retain(|_, weak| weak.strong_count() > 0);
                            let slot = locks.entry(permit.connection.clone()).or_default();
                            slot.upgrade().unwrap_or_else(|| {
                                let lock = Arc::new(Mutex::new(()));
                                *slot = Arc::downgrade(&lock);
                                lock
                            })
                        };
                        refreshing = Some(lock.lock_owned().await);
                        continue;
                    }
                    let client = self.client(&r.provider, &permit.space).await?;
                    if let Some(c) = &client
                        && permit.account.fields.get("client_id") != Some(&c.application.app)
                    {
                        return Err(denied());
                    }
                    let renewed = self
                        .providers
                        .renew(&r.provider, &permit.account, now, client.as_ref())
                        .await;
                    let Some(account) = renewed
                        .ok()
                        .filter(|a| a.expires.is_some_and(|e| e > now + 60000))
                    else {
                        return Ok(AccessReply::Forbidden {reason:"account refresh failed. Reconnect via /auth if the problem persists".into()});
                    };
                    permit.account = account;
                    self.db.refresh(permit, now).await?;
                }
            }
        }
    }
    async fn application_fields(
        &self,
        binding: &Application,
        provider: &str,
    ) -> Result<BTreeMap<String, String>> {
        let client = self
            .client(provider, &binding.space)
            .await?
            .ok_or_else(denied)?;
        if &client.application != binding {
            return Err(denied());
        }
        let token = self
            .platforms
            .get(&binding.channel)?
            .application_token(&binding.app, &client.secret)
            .await?;
        Ok(BTreeMap::from([
            ("client_id".into(), binding.app.clone()),
            ("token".into(), token),
        ]))
    }
    pub async fn sweep(&self) -> Result<()> {
        let now = self.clock.now_ms();
        {
            let mut s = self.sessions.lock().await;
            s.links.retain(|_, entry| entry.until > now);
            s.challenges.retain(|_, c| c.until > now);
            s.cookies.retain(|_, (e, _, _)| *e > now);
            s.oauth.retain(|_, f| f.until > now);
        }
        if !self.providers.base().is_empty() {
            for p in self.db.advance(now).await? {
                // Claim before delivery. An ambiguous IM error must not fan out
                // duplicate public links. The user can always issue /auth.
                if self.db.notified(p.run).await? {
                    let _ = self.invite(p.window, Some(p.provider)).await;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_the_requester_can_settle_a_live_challenge_once() {
        for (yes, outcome) in [
            (true, LoginOutcome::Approved),
            (false, LoginOutcome::Rejected),
        ] {
            let (send, mut received) = oneshot::channel();
            let mut state = Sessions::default();
            state.challenges.insert(
                "one".into(),
                Challenge {
                    association: None,
                    identity: VerifiedIdentity {
                        principal: "example".into(),
                        generation: "one".into(),
                    },
                    window: Window {
                        space: "s".into(),
                        app: "app".into(),
                        channel: "chat".into(),
                        chat: "dm".into(),
                        sender: "sender".into(),
                        anchor: "msg".into(),
                        thread: false,
                        direct: true,
                    },
                    until: 100,
                    proof: "proof".into(),
                    outcome: Some(send),
                },
            );
            assert!(!state.confirm("chat", "other", "one", yes, 10));
            assert!(!state.confirm("another", "sender", "one", yes, 10));
            assert!(!state.confirm("chat", "sender", "one", yes, 100));
            assert!(received.try_recv().is_err());
            assert!(state.confirm("chat", "sender", "one", yes, 50));
            assert_eq!(received.try_recv().unwrap(), outcome);
            assert_eq!(state.challenges.contains_key("one"), yes);
            assert!(!state.confirm("chat", "sender", "one", !yes, 51));
        }
    }
}
