//! Bounded round-robin admission by owning run, FIFO within a run.
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};
use tokio::sync::oneshot;

#[derive(Clone)]
pub struct Pool(Arc<Mutex<State>>);
struct State {
    free: usize,
    limit: usize,
    order: VecDeque<String>,
    pending: HashMap<String, VecDeque<oneshot::Sender<Permit>>>,
}
pub struct Permit(Option<Pool>, tokio::time::Instant);

impl Permit {
    fn grant(pool: Pool) -> Self {
        Self(Some(pool), tokio::time::Instant::now())
    }

    pub fn granted_at(&self) -> tokio::time::Instant {
        self.1
    }
}

impl Pool {
    pub fn new(capacity: usize, limit: usize) -> Self {
        Self(Arc::new(Mutex::new(State {
            free: capacity,
            limit,
            order: Default::default(),
            pending: Default::default(),
        })))
    }

    pub fn enqueue(&self, owner: &str) -> Option<oneshot::Receiver<Permit>> {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let (tx, rx) = oneshot::channel();
        if state.free > 0 {
            state.free -= 1;
            let _ = tx.send(Permit::grant(self.clone()));
        } else {
            for queue in state.pending.values_mut() {
                queue.retain(|s| !s.is_closed());
            }
            state.pending.retain(|_, queue| !queue.is_empty());
            let State { order, pending, .. } = &mut *state;
            order.retain(|id| pending.contains_key(id));
            if state.pending.values().map(VecDeque::len).sum::<usize>() >= state.limit {
                return None;
            }
            if !state.pending.contains_key(owner) {
                state.order.push_back(owner.into())
            }
            state.pending.entry(owner.into()).or_default().push_back(tx);
        }
        Some(rx)
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        let Some(pool) = self.0.take() else { return };
        let mut state = pool.0.lock().unwrap_or_else(PoisonError::into_inner);
        while let Some(owner) = state.order.pop_front() {
            let Some(queue) = state.pending.get_mut(&owner) else {
                continue;
            };
            let next = queue.pop_front();
            if queue.is_empty() {
                state.pending.remove(&owner);
            } else {
                state.order.push_back(owner);
            }
            if let Some(tx) = next {
                match tx.send(Permit::grant(pool.clone())) {
                    Ok(()) => return,
                    Err(mut unused) => unused.0 = None,
                }
            }
        }
        state.free += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn cancelled_waiters_never_block_fair_backfill() {
        let pool = Pool::new(10, 3);
        let mut active = vec![];
        for _ in 0..10 {
            active.push(pool.enqueue("a").unwrap().await.unwrap())
        }
        drop(pool.enqueue("b"));
        let first = pool.enqueue("a").unwrap();
        let mut last = pool.enqueue("a").unwrap();
        let other = pool.enqueue("b").unwrap();
        assert!(pool.enqueue("c").is_none());
        active.pop();
        drop(first.await.unwrap());
        let second = other.await.unwrap();
        assert!(last.try_recv().is_err());
        drop(second);
        assert!(last.await.is_ok());
    }
}
