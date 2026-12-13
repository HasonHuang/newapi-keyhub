use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use tokio::sync::Notify;

use crate::collect::rate_limit::RateLimiter;

/// One long-poll waiting slot per client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitError {
    AlreadyPolling,
}

/// Remove the waiter entry when the guard drops.
pub struct WaitGuard {
    client_id: i64,
    notify: Arc<Notify>,
    waiters: Arc<Mutex<HashMap<i64, Arc<Notify>>>>,
}

impl WaitGuard {
    /// Wait for a notify. Return true on a notify and false on a timeout.
    pub async fn wait(self, timeout: Duration) -> bool {
        tokio::time::timeout(timeout, self.notify.notified())
            .await
            .is_ok()
    }
}

impl Drop for WaitGuard {
    fn drop(&mut self) {
        let mut waiters = self.waiters.lock();
        let same = waiters
            .get(&self.client_id)
            .is_some_and(|stored| Arc::ptr_eq(stored, &self.notify));
        if same {
            waiters.remove(&self.client_id);
        }
    }
}

/// One long-poll hub for all collect clients.
pub struct CollectHub {
    waiters: Arc<Mutex<HashMap<i64, Arc<Notify>>>>,
    polls: RateLimiter,
    reports: RateLimiter,
}

impl CollectHub {
    pub fn new() -> Self {
        Self {
            waiters: Arc::new(Mutex::new(HashMap::new())),
            polls: RateLimiter::new(),
            reports: RateLimiter::new(),
        }
    }

    /// Register one waiter for the client.
    ///
    /// A second waiter for the same client returns `AlreadyPolling`.
    pub fn begin_wait(&self, client_id: i64) -> Result<WaitGuard, WaitError> {
        let mut waiters = self.waiters.lock();
        if waiters.contains_key(&client_id) {
            return Err(WaitError::AlreadyPolling);
        }
        let notify = Arc::new(Notify::new());
        waiters.insert(client_id, notify.clone());
        Ok(WaitGuard {
            client_id,
            notify,
            waiters: self.waiters.clone(),
        })
    }

    /// Wake the waiter of one client. An unknown client is a no-op.
    pub fn notify(&self, client_id: i64) {
        let notify = self.waiters.lock().get(&client_id).cloned();
        if let Some(notify) = notify {
            notify.notify_one();
        }
    }

    /// Apply the poll rate limit for one client.
    pub fn allow_poll(&self, client_id: i64, limit: usize, window: Duration) -> bool {
        self.polls.allow(client_id, limit, window)
    }

    /// Apply the report rate limit for one client.
    pub fn allow_report(&self, client_id: i64, limit: usize, window: Duration) -> bool {
        self.reports.allow(client_id, limit, window)
    }
}

impl Default for CollectHub {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_one_waiter_per_client() {
        let hub = CollectHub::new();
        let first = hub.begin_wait(1).unwrap();
        assert!(matches!(hub.begin_wait(1), Err(WaitError::AlreadyPolling)));
        drop(first);
        assert!(hub.begin_wait(1).is_ok());
    }

    #[tokio::test]
    async fn notify_wakes_waiter() {
        let hub = std::sync::Arc::new(CollectHub::new());
        let guard = hub.begin_wait(1).unwrap();
        let waiter_hub = std::sync::Arc::clone(&hub);
        let waiter = tokio::spawn(async move { guard.wait(Duration::from_secs(5)).await });

        tokio::time::sleep(Duration::from_millis(20)).await;
        waiter_hub.notify(1);

        assert!(waiter.await.unwrap());
    }

    #[tokio::test]
    async fn notify_before_wait_still_wakes() {
        let hub = CollectHub::new();
        let guard = hub.begin_wait(1).unwrap();
        hub.notify(1);
        assert!(guard.wait(Duration::from_millis(200)).await);
    }

    #[tokio::test]
    async fn wait_times_out_without_notify() {
        let hub = CollectHub::new();
        let guard = hub.begin_wait(1).unwrap();
        assert!(!guard.wait(Duration::from_millis(20)).await);
    }

    #[tokio::test]
    async fn dropped_guard_removes_its_entry() {
        let hub = CollectHub::new();
        let guard = hub.begin_wait(1).unwrap();
        drop(guard);
        assert!(hub.begin_wait(1).is_ok());
    }

    #[tokio::test]
    async fn notify_for_unknown_client_is_a_no_op() {
        let hub = CollectHub::new();
        hub.notify(99);
    }
}
