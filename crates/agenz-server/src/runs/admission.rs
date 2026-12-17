//! Admission control: a server-wide and a per-agent semaphore, plus a bounded queue of
//! invocations waiting for a slot. When the slots and the queue are full a reservation
//! fails and the caller answers `429` with `Retry-After`.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// The slots and the queue are full.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Full;

/// Slots held by an executing invocation; released on drop.
pub struct Permits {
    _agent: OwnedSemaphorePermit,
    _global: OwnedSemaphorePermit,
}

/// A place in the queue; released on drop.
struct QueueSlot(Arc<AtomicUsize>);

impl Drop for QueueSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A reservation: either slots right away or a place in the queue.
pub enum Ticket {
    Ready(Permits),
    Queued { agent: Arc<Semaphore>, global: Arc<Semaphore>, _slot: QueueSlotGuard },
}

/// Opaque queue-slot guard (keeps the queue count until the ticket is admitted).
pub struct QueueSlotGuard(#[allow(dead_code)] QueueSlot);

impl Ticket {
    pub fn is_queued(&self) -> bool {
        matches!(self, Ticket::Queued { .. })
    }

    /// Wait for the slots. The queue place is released once both are held.
    pub async fn admit(self) -> Permits {
        match self {
            Ticket::Ready(p) => p,
            Ticket::Queued { agent, global, _slot } => {
                // Always agent first, then global: no holder of a global slot ever waits.
                let a = agent.acquire_owned().await.expect("admission semaphores are never closed");
                let g = global.acquire_owned().await.expect("admission semaphores are never closed");
                drop(_slot);
                Permits { _agent: a, _global: g }
            }
        }
    }
}

/// Server-wide admission state.
pub struct Admission {
    global: Arc<Semaphore>,
    per_agent: HashMap<String, Arc<Semaphore>>,
    per_agent_limit: usize,
    queued: Arc<AtomicUsize>,
    max_queued: usize,
}

impl Admission {
    pub fn new(
        agents: impl IntoIterator<Item = String>,
        max_concurrent: usize,
        per_agent: usize,
        max_queued: usize,
    ) -> Self {
        Admission {
            global: Arc::new(Semaphore::new(max_concurrent)),
            per_agent: agents.into_iter().map(|a| (a, Arc::new(Semaphore::new(per_agent)))).collect(),
            per_agent_limit: per_agent,
            queued: Arc::new(AtomicUsize::new(0)),
            max_queued,
        }
    }

    fn agent_sem(&self, agent: &str) -> Arc<Semaphore> {
        // Agents are fixed at startup; an unknown name gets a private semaphore.
        self.per_agent.get(agent).cloned().unwrap_or_else(|| Arc::new(Semaphore::new(self.per_agent_limit)))
    }

    /// Reserve slots for one invocation of `agent`.
    pub fn reserve(&self, agent: &str) -> Result<Ticket, Full> {
        let a = self.agent_sem(agent);
        if let Ok(pa) = a.clone().try_acquire_owned() {
            if let Ok(pg) = self.global.clone().try_acquire_owned() {
                return Ok(Ticket::Ready(Permits { _agent: pa, _global: pg }));
            }
            drop(pa);
        }
        let prev = self.queued.fetch_add(1, Ordering::SeqCst);
        let slot = QueueSlot(self.queued.clone());
        if prev >= self.max_queued {
            drop(slot);
            return Err(Full);
        }
        Ok(Ticket::Queued { agent: a, global: self.global.clone(), _slot: QueueSlotGuard(slot) })
    }

    /// Invocations waiting for a slot now.
    pub fn queued(&self) -> usize {
        self.queued.load(Ordering::SeqCst)
    }

    /// Server-wide slots free now.
    pub fn available(&self) -> usize {
        self.global.available_permits()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn slots_then_queue_then_full() {
        let adm = Admission::new(["a".to_string(), "b".to_string()], 2, 1, 1);
        let t1 = adm.reserve("a").unwrap();
        assert!(!t1.is_queued());
        let t2 = adm.reserve("a").unwrap(); // agent slot taken: queued
        assert!(t2.is_queued());
        assert_eq!(adm.reserve("a").err(), Some(Full)); // queue full
        let t3 = adm.reserve("b").unwrap_or_else(|_| panic!("b has its own slot but the queue is full"));
        assert!(!t3.is_queued());
        let p1 = t1.admit().await;
        drop(p1);
        let _p2 = t2.admit().await;
        assert_eq!(adm.queued(), 0);
    }
}
