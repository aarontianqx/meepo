//! Shows runs as streaming cards: follows the runs of the channel's sessions, folds their
//! events into a card state and keeps the Feishu card in step with it.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::{StreamExt, future::join_all, stream::FuturesUnordered};
use meepo_core::{Clock, RunStatus, Session, SessionKind};
use meepo_protocol::delta::DeltaChannel;
use meepo_server_domain::{CardRecord, Channel, LiveBus, LiveRun, ShareCardUpdate, Store};
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::sync::{broadcast, watch};
use tokio::time::{MissedTickBehavior, interval};
use tokio_util::sync::CancellationToken;

use crate::api::{ApiError, CardMatch, FeishuApi, ReplyQuery};
use crate::card::{CardState, Phase, ShareRetry, fixed_bytes, no_output_text, page_of, render};

const TICK: Duration = Duration::from_millis(500);
const FLUSH_EVERY: Duration = Duration::from_millis(500);

/// The platform code for a card past its limits (size, or syntax tokens of highlighted code).
const CARD_TOO_COMPLEX: i64 = 200_860;
const DELIVERY_MS: i64 = 72 * 3600 * 1000;

/// Cards for the runs of one channel.
pub struct Streamer {
    pub channel: watch::Receiver<Channel>,
    pub api: Arc<FeishuApi>,
    pub store: Arc<dyn Store>,
    pub clock: Arc<dyn Clock>,
    pub live: LiveBus,
}

struct Tracked {
    worker: Option<String>,
    user_initiated: bool,
    card: CardState,
    session: Session,
    flushed_at: Instant,
    busy: bool,
    deadline: Option<i64>,
}

#[derive(Debug, thiserror::Error)]
enum FlushError {
    #[error(transparent)]
    Api(#[from] ApiError),
    #[error(transparent)]
    Domain(#[from] meepo_core::DomainError),
}

impl Streamer {
    /// Follows runs until `shutdown` fires.
    pub async fn run(self, shutdown: CancellationToken) {
        // Never put a slow cosmetic update on the answer card's flush path.
        tokio::select! {
            () = self.follow_runs(shutdown) => {},
            () = self.refresh_offers() => {},
        }
    }

    async fn refresh_offers(&self) {
        let mut ticks = interval(Duration::from_secs(1));
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            ticks.tick().await;
            let channel = self.channel.borrow().id.clone();
            match self
                .store
                .share_card_updates(&channel, self.clock.now_ms())
                .await
            {
                Ok(updates) => {
                    join_all(updates.into_iter().map(|update| self.refresh_offer(update))).await;
                }
                Err(_) => tracing::warn!("could not load pending share card updates"),
            }
        }
    }

    async fn refresh_offer(&self, update: ShareCardUpdate) {
        const BACKOFF_MS: [i64; 4] = [2_000, 8_000, 30_000, 120_000];
        let channel = update.card.channel_id;
        let Ok(mut card) = serde_json::from_value::<CardState>(update.card.state) else {
            tracing::warn!("invalid share card state");
            return;
        };
        let Some(id) = card.card_id.clone() else {
            return;
        };
        let attempts = card.share_retry.as_ref().map_or(0, |r| r.attempts);
        // Reserve a higher sequence and the next retry before network I/O.
        // A lost response or a restart can repeat only the same in-place edit.
        card.sequence += 1;
        card.share_retry = Some(ShareRetry {
            attempts: attempts + 1,
            next_at: BACKOFF_MS
                .get(attempts)
                .map(|delay| self.clock.now_ms() + delay),
        });
        if self.persist(&channel, &card, true).await.is_err() {
            tracing::warn!("could not reserve share card update");
            return;
        }
        card.offer_share = false;
        card.share_retry = None;
        card.text = if update.confirmed {
            "✓ 已确认分享"
        } else {
            "已过期。如需分享，请重新提问。"
        }
        .into();
        let page = page_of(&card.text, 0, fixed_bytes(&card));
        let body = render(&card, &page, Phase::Completed);
        let uuid = format!("{id}_{}", card.sequence);
        let call = self.api.update_card(&id, &body, card.sequence, &uuid);
        match tokio::time::timeout(Duration::from_secs(5), call).await {
            Ok(Ok(())) => {
                if self.persist(&channel, &card, true).await.is_err() {
                    tracing::warn!("could not record share card update");
                }
            }
            _ => tracing::warn!(attempt = attempts + 1, "share card update failed"),
        }
    }

    async fn follow_runs(&self, shutdown: CancellationToken) {
        let mut tracked: HashMap<String, Tracked> = HashMap::new();
        let mut deltas = self.live.subscribe();
        let channel_id = self.channel.borrow().id.clone();
        let mut sends: FuturesUnordered<futures::future::BoxFuture<'_, (String, CardState)>> =
            FuturesUnordered::new();
        let mut ticks = interval(TICK);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = shutdown.cancelled() => return,
                delta = deltas.recv() => match delta {
                    Ok(delta) => {
                        if let Some(run) = tracked.get_mut(&delta.run_id)
                            && run.worker.as_ref()==Some(&delta.worker_id)
                            && run.card.phase==Phase::Streaming {
                            match delta.channel {
                                DeltaChannel::Text{text} => run.card.push_live_text(&text),
                                DeltaChannel::Generating => {
                                    run.card.generating=true;
                                    run.card.dirty=true;
                                }
                            }
                        }
                    }
                    // A lagging reader misses deltas; the durable events repair the card.
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => return,
                },
                Some((id,mut card))=sends.next(),if !sends.is_empty()=>{
                    if let Some(entry)=tracked.get_mut(&id){
                        entry.busy=false;
                        entry.flushed_at=Instant::now();
                        if entry.card.dirty && card.phase==Phase::Streaming{
                            card.tail=std::mem::take(&mut entry.card.tail);
                            card.generating=entry.card.generating;
                            card.dirty=true;
                        }
                        entry.card=card;
                    }
                }
                _=ticks.tick()=>{
                    if let Err(error)=self.cycle(&mut tracked).await{
                        tracing::warn!(%error,"feishu card cycle failed");continue;
                    }
                    let now=self.clock.now_ms();
                    for entry in tracked.values_mut(){
                        let expired=entry.deadline.is_some_and(|d|d<=now);
                        if entry.busy || sends.len()>=16 || (!expired && (!entry.card.dirty ||
                            entry.card.retry_at.is_some_and(|at|at>now) ||
                            entry.card.phase==Phase::Streaming && entry.flushed_at.elapsed()<FLUSH_EVERY)){continue;}
                        entry.busy=true;
                        sends.push(Box::pin(self.flush(&channel_id,entry.card.clone(),entry.session.clone(),entry.user_initiated,expired)));
                        entry.card.dirty=false;
                    }
                }
            }
        }
    }

    async fn cycle(&self, tracked: &mut HashMap<String, Tracked>) -> Result<(), FlushError> {
        let channel_id = self.channel.borrow().id.clone();
        let live = self.store.live_runs(&channel_id).await?;
        let alive: std::collections::HashSet<_> =
            live.iter().map(|item| item.run.id.clone()).collect();
        tracked.retain(|run_id, entry| entry.busy || alive.contains(run_id));
        // Ordinary inputs can merge. A queued compaction has its own card
        // immediately, but only the head can stop the window.
        let mut occupied: HashSet<_> = live
            .iter()
            .filter(|r| r.run.status.is_held())
            .map(|r| r.session.id.clone())
            .collect();
        for LiveRun {
            final_only,
            mail,
            manual_compact,
            card_model,
            user_initiated,
            run,
            session,
            offer_share,
        } in live
        {
            let head = run.status != RunStatus::Queued || occupied.insert(session.id.clone());
            if !tracked.contains_key(&run.id) {
                let card = match self.store.load_card(&run.id).await? {
                    Some(record) => serde_json::from_value(record.state)
                        .unwrap_or_else(|_| CardState::new(&run.id)),
                    None => CardState::new(&run.id),
                };
                tracked.insert(
                    run.id.clone(),
                    Tracked {
                        worker: None,
                        user_initiated,
                        card,
                        session: session.clone(),
                        flushed_at: Instant::now() - FLUSH_EVERY,
                        busy: false,
                        deadline: None,
                    },
                );
            }
            let Some(entry) = tracked.get_mut(&run.id) else {
                continue;
            };
            if entry.busy {
                continue;
            }
            entry.deadline = run.completed_at.map(|at| at.saturating_add(DELIVERY_MS));
            entry.worker = run.worker_id;
            entry.card.offer_share = offer_share;
            entry.card.details.mail = mail;
            entry.card.details.final_only = final_only;
            if final_only && run.acked_seq == 0 {
                entry.card.phase = Phase::Silent;
                entry.card.dirty = true;
            }
            entry.card.details.manual = manual_compact;
            if entry.card.details.waiting == head {
                entry.card.details.waiting = !head;
                entry.card.dirty |= entry.card.replied;
            }
            entry.card.details.model = card_model.as_deref().and_then(crate::card::display_model);
            let end = run.completed_at.unwrap_or_else(|| self.clock.now_ms());
            let start = run.started_at.unwrap_or(end);
            entry.card.details.elapsed = end.saturating_sub(start).max(0) as u64 / 1000;
            entry.card.details.queued = start.saturating_sub(run.created_at).max(0) as u64 / 1000;
            entry.session = session;
            if run.acked_seq > entry.card.last_seq {
                let events = self
                    .store
                    .run_events_after(&run.id, entry.card.last_seq)
                    .await?;
                if final_only {
                    entry.card.details.minimal = true;
                    entry.card.last_seq = run.acked_seq;
                    entry.card.dirty = true;
                    let answer = events
                        .iter()
                        .rev()
                        .find(|e| {
                            matches!(
                                e.event["type"].as_str(),
                                Some("assistant_text" | "tool_call")
                            )
                        })
                        .filter(|e| e.event["type"] == "assistant_text")
                        .and_then(|e| e.event["content"].as_str())
                        .filter(|text| !text.trim().is_empty());
                    if let Some(answer) = answer.filter(|_| run.status == RunStatus::Completed) {
                        entry.card.text = answer.to_owned();
                        entry.card.phase = Phase::Completed;
                    } else {
                        entry.card.phase = Phase::Silent;
                    }
                } else {
                    for stored in events {
                        entry.card.apply(stored.seq, &stored.event);
                    }
                }
            }
            if !manual_compact
                && run.status == RunStatus::Dropped
                && entry.card.phase == Phase::Silent
                && entry.session.prewarm_card_id.is_some()
                && user_initiated
                && head
            {
                entry.card.phase = Phase::Completed;
                entry.card.text = "本次执行已取消。".into();
            }
            let elapsed = self.clock.now_ms().saturating_sub(run.created_at);
            if user_initiated
                && (head || manual_compact)
                && (run.status.is_held()
                    || (run.status == RunStatus::Queued
                        && (manual_compact || elapsed >= 2000 || entry.card.card_id.is_some())))
            {
                entry.card.update_progress(run.status, elapsed);
            }
        }
        Ok(())
    }

    async fn flush(
        &self,
        channel_id: &str,
        mut card: CardState,
        session: Session,
        user_initiated: bool,
        expired: bool,
    ) -> (String, CardState) {
        if expired {
            card.delivery_error = Some("expired".into());
            card.dirty = false;
            if self.persist(channel_id, &card, true).await.is_err() {
                card.dirty = true;
            }
        } else if !user_initiated
            && card.card_id.is_none()
            && card.part == 0
            && (card.phase == Phase::Failed || (card.text.is_empty() && card.tail.is_empty()))
        {
            // A background wakeup may use tools without having anything to say.
            let settled = card.phase != Phase::Streaming;
            if self.finish(channel_id, &mut card, settled).await.is_err() {
                card.dirty = true;
            }
        } else if let Err(error) = self.flush_inner(channel_id, &mut card, &session).await {
            let (reason, terminal) = match error {
                FlushError::Api(ref api) if api.permanent_target() => ("target_recalled", true),
                FlushError::Api(_) => ("platform_unavailable", false),
                FlushError::Domain(_) => ("store_unavailable", false),
            };
            tracing::warn!(reason, attempt = card.attempts, "card delivery failed");
            card.delivery_error = Some(reason.into());
            card.dirty = !terminal;
            card.retry_at =
                Some(self.clock.now_ms() + (2000_i64 << card.attempts.min(8)).min(300000));
            card.attempts = card.attempts.saturating_add(1);
            if self.persist(channel_id, &card, terminal).await.is_err() {
                card.dirty = true;
            }
        }
        (card.run_id.clone(), card)
    }

    async fn flush_inner(
        &self,
        channel_id: &str,
        card: &mut CardState,
        session: &Session,
    ) -> Result<(), FlushError> {
        let ending = card.phase != Phase::Streaming;
        // A restart loses the transient progress label, but a visible card still needs closure.
        let settles_visible = ending
            && (card.card_id.is_some() || (card.part == 0 && session.prewarm_card_id.is_some()));
        if card.phase == Phase::Silent || (card.is_blank() && !settles_visible) {
            return self.finish(channel_id, card, ending).await;
        }
        if !card.details.manual
            && card.card_id.is_none()
            && card.part == 0
            && session.prewarm_card_id.is_some()
            && !card.details.final_only
        {
            // The thread-spawning card is the first reply: stream into it instead.
            if let Some(prewarm) = self.store.claim_prewarm_card(&session.id).await? {
                card.card_id = Some(prewarm);
                card.replied = true;
                self.persist(channel_id, card, false).await?;
            }
        }
        let shown = match card.shown_text() {
            text if text.is_empty() && ending => no_output_text().to_owned(),
            text => text,
        };
        let mut offset = card.offset.min(shown.len());
        while !shown.is_char_boundary(offset) {
            offset -= 1;
        }
        loop {
            let page = page_of(&shown, offset, fixed_bytes(card));
            let page_phase = if page.continues {
                Phase::Completed
            } else {
                card.phase
            };
            let json = render(card, &page, page_phase);
            let card_id = match card.card_id.clone() {
                Some(id) => id,
                None => {
                    let created = self.api.create_card(&json).await;
                    if self.retry_plain(channel_id, card, &created).await? {
                        continue;
                    }
                    let id = created?;
                    card.card_id = Some(id.clone());
                    self.persist(channel_id, card, false).await?;
                    id
                }
            };
            if card.details.pages.last() != Some(&card_id) {
                card.details.pages.push(card_id.clone());
            }
            if !card.replied {
                self.send_card(channel_id, card, session, &card_id).await?;
            }
            // The reserved sequence is recorded before sending: a retry uses a larger one.
            card.sequence += 1;
            self.persist(channel_id, card, false).await?;
            let updated = self
                .api
                .update_card(
                    &card_id,
                    &json,
                    card.sequence,
                    &format!("{card_id}_{}", card.sequence),
                )
                .await;
            if self.retry_plain(channel_id, card, &updated).await? {
                continue;
            }
            updated?;
            if page_phase != Phase::Streaming {
                card.sequence += 1;
                self.persist(channel_id, card, false).await?;
                let settings = json!({ "config": { "streaming_mode": false } }).to_string();
                self.api
                    .update_card_settings(&card_id, &settings, card.sequence)
                    .await?;
            }
            if !page.continues {
                break;
            }
            offset = page.end;
            card.offset = page.end;
            card.part += 1;
            card.card_id = None;
            card.replied = false;
            card.send_started_at = None;
            card.sequence = 0;
            self.persist(channel_id, card, false).await?;
        }
        self.finish(channel_id, card, ending).await
    }

    /// Whether a refused page is worth another try without highlighted code: the platform caps
    /// the syntax tokens of a card, which no page size avoids. Remembered for the run's cards.
    async fn retry_plain<T>(
        &self,
        channel_id: &str,
        card: &mut CardState,
        outcome: &Result<T, ApiError>,
    ) -> Result<bool, FlushError> {
        if card.phase != Phase::Streaming
            && !card.details.minimal
            && !card.offer_share
            && outcome.as_ref().err().is_some_and(|e| {
                matches!(e.code(), Some(200_000..=200_999))
                    && (card.plain_code || e.code() != Some(CARD_TOO_COMPLEX))
            })
        {
            card.details.minimal = true;
            self.persist(channel_id, card, false).await?;
            return Ok(true);
        }
        let refused = outcome
            .as_ref()
            .err()
            .and_then(ApiError::code)
            .is_some_and(|code| code == CARD_TOO_COMPLEX);
        if !refused || card.plain_code {
            return Ok(false);
        }
        card.plain_code = true;
        self.persist(channel_id, card, false).await?;
        Ok(true)
    }

    /// Sends the card entity into the chat once; a send of unknown outcome is looked up first.
    async fn send_card(
        &self,
        channel_id: &str,
        card: &mut CardState,
        session: &Session,
        card_id: &str,
    ) -> Result<(), FlushError> {
        let uuid = card_uuid(channel_id, &card.run_id, card.part);
        let already_sent = match card.send_started_at {
            Some(since) => self
                .api
                .find_card_reply(&ReplyQuery {
                    chat_id: &session.chat_id,
                    thread_id: (session.kind == SessionKind::Thread)
                        .then_some(session.thread_id.as_str()),
                    since,
                    card: CardMatch::Entity(card_id),
                })
                .await?
                .is_some(),
            None => false,
        };
        if !already_sent {
            card.send_started_at.get_or_insert(self.clock.now_ms());
            self.persist(channel_id, card, false).await?;
            let target = self.store.run_target(&card.run_id).await?;
            self.api.post_card(&target, card_id, &uuid).await?;
        }
        card.replied = true;
        self.persist(channel_id, card, false).await?;
        Ok(())
    }

    /// Settling ends streaming. Only a share offer may later need its control removed.
    async fn finish(
        &self,
        channel_id: &str,
        card: &mut CardState,
        settled: bool,
    ) -> Result<(), FlushError> {
        card.dirty = false;
        card.delivery_error = None;
        card.attempts = 0;
        card.retry_at = None;
        self.persist(channel_id, card, settled).await
    }

    async fn persist(
        &self,
        channel_id: &str,
        card: &CardState,
        settled: bool,
    ) -> Result<(), FlushError> {
        let record = CardRecord {
            run_id: card.run_id.clone(),
            channel_id: channel_id.to_owned(),
            settled,
            state: serde_json::to_value(card).unwrap_or_default(),
        };
        self.store.save_card(record, self.clock.now_ms()).await?;
        Ok(())
    }
}

/// The reply uuid of a card page: the same run and page always send once.
fn card_uuid(channel_id: &str, run_id: &str, part: u32) -> String {
    let digest = Sha256::digest(format!("{channel_id}:{run_id}:{part}"));
    digest
        .iter()
        .take(20)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}
