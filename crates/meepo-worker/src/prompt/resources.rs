//! Server resources are fetched once per Run and staged again at compaction.
//! Only a journal commit publishes a staged view to tools and future delegates.
use super::PrepareResult;
use crate::{link::Link, run::RunHandle};
use std::sync::{Arc, Mutex, PoisonError};

#[derive(Clone)]
pub(crate) struct Resources {
    current: Arc<Mutex<Arc<PrepareResult>>>,
    remote: Option<(Arc<Link>, String, u32)>,
    delegated: bool,
}
impl From<PrepareResult> for Resources {
    fn from(value: PrepareResult) -> Self {
        Self {
            current: Arc::new(Mutex::new(Arc::new(value))),
            remote: None,
            delegated: false,
        }
    }
}
impl Resources {
    pub fn live(value: PrepareResult, link: Arc<Link>, run: &RunHandle) -> Self {
        Self {
            remote: Some((link, run.run_id.clone(), run.epoch)),
            ..value.into()
        }
    }
    pub fn current(&self) -> Arc<PrepareResult> {
        self.current
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
    pub fn commit(&self, next: Arc<PrepareResult>) {
        *self.current.lock().unwrap_or_else(PoisonError::into_inner) = next;
    }
    pub fn delegate(&self) -> Self {
        let mut child = (*self.current()).clone();
        child.skill = None;
        child.window = None;
        child.links.clear();
        child.conditional = false;
        child.memories.retain(|r| !r.task);
        Self {
            remote: self.remote.clone(),
            delegated: true,
            ..child.into()
        }
    }
    pub async fn refresh(&self) -> (Arc<PrepareResult>, bool) {
        let Some((link, id, epoch)) = &self.remote else {
            return (self.current(), false);
        };
        let mut next = (*self.current()).clone();
        match tokio::time::timeout(
            std::time::Duration::from_secs(10),
            super::prepare(link, id, *epoch),
        )
        .await
        {
            Ok(Ok(result)) => {
                next.global = result.global;
                next.instructions = result.instructions;
                next.memories = result.memories;
                if self.delegated {
                    next.memories.retain(|r| !r.task);
                } else {
                    next.links = result.links;
                    next.window = result.window;
                }
                (Arc::new(next), false)
            }
            _ => {
                for item in &mut next.memories {
                    item.value = meepo_protocol::prompt::MemoryValue::Unavailable;
                }
                (Arc::new(next), true)
            }
        }
    }
}
