//! After a restart the channel replays the last day of its bound groups through the normal
//! inbound pipeline, so mentions that arrived while the server was down still get an answer.
//! Messages handled before are skipped by the pipeline's own deduplication.

use crate::api::{Container, ListQuery};
use crate::content::is_new_command;
use crate::gateway::Gateway;
use crate::history::is_own;
use crate::listing::{ListedMessage, ListedSender};

const BACKFILL_WINDOW_MS: i64 = 24 * 60 * 60 * 1000;
/// Messages replayed per group; a busier group loses its oldest.
const BACKFILL_MESSAGES: usize = 200;

impl Gateway {
    /// Feeds the recent messages of every bound group into the inbox, oldest first.
    pub async fn backfill(&self) {
        let channel = self.channel.borrow().clone();
        let now = self.clock.now_ms();
        for chat_id in &channel.bound_chat_ids {
            let query = ListQuery {
                container: Container::Chat(chat_id),
                start_ms: Some(now - BACKFILL_WINDOW_MS),
                end_ms: Some(now),
                newest_first: true,
                limit: BACKFILL_MESSAGES,
            };
            let listing = match self.api.list_messages(&query).await {
                Ok(listing) => listing,
                Err(error) => {
                    tracing::warn!(%error, %chat_id, "backfill could not read the group");
                    continue;
                }
            };
            for message in listing.messages {
                // A replayed `/new` would reset a session that has moved on since; stickers and
                // the like were answered with a notice when they arrived.
                let readable = matches!(
                    message.message_type.as_str(),
                    "text" | "post" | "image" | "interactive" | "merge_forward"
                );
                let reset = is_new_command(&message.read().0);
                if message.deleted
                    || is_own(&channel, &message)
                    || (!readable && !is_bot(&message))
                    || reset
                {
                    continue;
                }
                if self.inbox.send(message.into_event()).await.is_err() {
                    return;
                }
            }
        }
    }
}

/// Messages of other bots are replayed too: they become history, whatever their type.
fn is_bot(message: &ListedMessage) -> bool {
    matches!(message.sender, ListedSender::App { .. })
}
