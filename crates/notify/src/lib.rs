//! Human-communication seam: `Notifier` trait, `SpyNotifier` test double,
//! and `NotificationRouter` for severity-gated, deduplicating fan-out.

pub mod describe;
pub mod file_logger;
pub mod notifier;
pub mod router;
pub mod spy;
pub mod telegram;

pub use file_logger::FileLoggerNotifier;
