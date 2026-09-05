//! Core notification vocabulary: [`Severity`], [`NotificationKind`],
//! [`Notification`], [`Channel`], [`NotifyError`], and the [`Notifier`] trait.

use async_trait::async_trait;
use signal::engine::Signal;
use thiserror::Error;

/// Importance level of a [`Notification`]. Ordered from least (Debug) to most
/// (Error) severe; `PartialOrd`/`Ord` implementations follow this ordering so
/// that route min-severity comparisons (`notification.severity >= route.min_severity`)
/// work without a match arm.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Severity {
    /// Verbose diagnostic — normally suppressed in production routing.
    Debug,
    /// Informational — signal fired, state change. Default channel threshold.
    Info,
    /// Degraded condition — feed latency, reconnect. Worth human attention.
    Warn,
    /// Actionable failure — requires immediate response.
    Error,
}

/// The event carried by a [`Notification`]. Keeps the structured data intact
/// so each channel's formatter can render it appropriately (Telegram markdown,
/// plain-text email, etc.) rather than receiving a pre-baked string.
#[derive(Debug, Clone)]
pub enum NotificationKind {
    /// A fired dislocation signal from [`signal::engine::SignalEngine`].
    Signal(Signal),
    /// A free-form system message (startup, errors, heartbeat copy).
    System(String),
}

/// A message destined for the human operator. Carries the [`Severity`] needed
/// for routing and the structured [`NotificationKind`] payload.
#[derive(Debug, Clone)]
pub struct Notification {
    /// How urgent this notification is. Used by [`crate::router::NotificationRouter`]
    /// to decide which channels receive it.
    pub severity: Severity,
    /// The event payload. Formatters in concrete [`Notifier`] implementations
    /// render this into channel-appropriate text.
    pub kind: NotificationKind,
}

impl Notification {
    /// Returns the key used for deduplication: a `(Severity, String)` pair where
    /// the string is formatted as `"system:{msg}"` for System events, or
    /// `"signal:{pair}:{recommendation}"` for trading Signal events.
    ///
    /// Two notifications with the same dedup key are considered the same event for
    /// suppression purposes. Severity is part of the key so that an INFO and an
    /// ERROR about the same event are delivered independently.
    ///
    /// # Returns
    /// A `(Severity, String)` tuple uniquely identifying the event type and context for deduplication.
    pub fn dedup_key(&self) -> (Severity, String) {
        let kind_tag = match &self.kind {
            NotificationKind::Signal(s) => format!("signal:{}:{:?}", s.pair.0, s.recommendation),
            NotificationKind::System(msg) => format!("system:{}", msg),
        };
        (self.severity, kind_tag)
    }
}

/// The output channel a [`Notifier`] sends to. Used by [`SpyNotifier`] to
/// identify which channel it represents in tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    /// Telegram bot message.
    Telegram,
    /// Email via SMTP.
    Email,
    /// File log sink.
    File,
}

/// Errors from attempting to deliver a [`Notification`].
#[derive(Error, Debug)]
pub enum NotifyError {
    /// The underlying transport (Telegram API, SMTP server) returned an error.
    /// The string carries the provider-specific message.
    #[error("send failed: {0}")]
    Send(String),
}

/// Sends a [`Notification`] to a human. Implementors include live transports
/// (Telegram, SMTP — deferred) and [`crate::spy::SpyNotifier`] for tests.
///
/// # Contract
/// Implementations must be `Send + Sync` so they can be held behind a
/// `Box<dyn Notifier>` in a [`crate::router::NotificationRouter`] that may
/// cross thread boundaries. The `async fn send` signature means every impl
/// must `await`-able — a test double that simply records the call is still
/// an async fn, it just resolves immediately.
#[async_trait]
pub trait Notifier: Send + Sync {
    /// Delivers `msg` to this notifier's channel.
    ///
    /// # Arguments
    /// * `msg` — the notification to deliver.
    ///
    /// # Errors
    /// [`NotifyError::Send`] if the underlying transport fails. Transient
    /// failures should be retried by the caller (the router logs them per §3).
    async fn send(&self, msg: &Notification) -> Result<(), NotifyError>;

    /// The channel this notifier delivers to. Used by the router for
    /// per-channel logging once live transports exist; stable public API
    /// even though the current [`crate::router::NotificationRouter`] does
    /// not call it (routing is by route list position, not channel identity).
    ///
    /// # Returns
    /// A [`Channel`] variant identifying the transport.
    fn channel(&self) -> Channel;
}
