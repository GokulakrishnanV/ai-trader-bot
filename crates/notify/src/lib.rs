//! Human-communication seam: `Notifier` trait, `SpyNotifier` test double,
//! and `NotificationRouter` for severity-gated, deduplicating fan-out.

pub mod notifier;
pub mod router;
pub mod spy;
pub mod telegram;
