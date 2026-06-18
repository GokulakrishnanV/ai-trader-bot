//! [`SpyNotifier`] — a test double that records every [`Notification`] it
//! receives instead of sending it anywhere. Cloneable: all clones share the
//! same call log via [`Arc`], so you can pass one clone to the router and
//! keep the original to inspect after routing.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;

use crate::notifier::{Channel, Notification, Notifier, NotifyError};

/// A [`Notifier`] that records calls instead of delivering them. Use in tests
/// to assert which notifications were routed to which channel, and how many
/// times.
///
/// Constructed with [`SpyNotifier::new`] and cloned to share state between the
/// caller and the router. All clones record into the same underlying `Vec`.
#[derive(Clone)]
pub struct SpyNotifier {
    channel: Channel,
    calls: Arc<Mutex<Vec<Notification>>>,
}

impl SpyNotifier {
    /// Creates a spy for the given `channel`.
    ///
    /// # Arguments
    /// * `channel` — the [`Channel`] variant this spy reports itself as
    ///   (used by the router to identify the channel for logging; does not
    ///   affect which notifications it records — it records everything sent
    ///   to it).
    pub fn new(channel: Channel) -> Self {
        SpyNotifier {
            channel,
            calls: Arc::new(Mutex::new(vec![])),
        }
    }

    /// Returns a snapshot of all notifications received so far.
    ///
    /// # Returns
    /// A `Vec` of cloned [`Notification`]s in the order they were received.
    /// The snapshot is independent: subsequent deliveries don't affect it.
    pub fn calls(&self) -> Vec<Notification> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl Notifier for SpyNotifier {
    async fn send(&self, msg: &Notification) -> Result<(), NotifyError> {
        self.calls.lock().unwrap().push(msg.clone());
        Ok(())
    }

    fn channel(&self) -> Channel {
        self.channel
    }
}
