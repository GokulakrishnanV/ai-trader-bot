use crate::describe::describe_signal;
use crate::notifier::{Channel, Notification, NotificationKind, Notifier, NotifyError};
use async_trait::async_trait;
use bot_core::clock::{Clock, SystemClock};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::fs::{File, OpenOptions};
use tokio::io::{AsyncWriteExt, BufWriter};
use tokio::sync::Mutex;

/// A file-backed [`Notifier`] that writes formatted notification records to a log file.
pub struct FileLoggerNotifier<C: Clock = SystemClock> {
    filepath: PathBuf,
    signal_count: Arc<AtomicUsize>,
    writer: Arc<Mutex<Option<BufWriter<File>>>>,
    clock: C,
}

impl FileLoggerNotifier<SystemClock> {
    /// Creates a new [`FileLoggerNotifier`] with the production [`SystemClock`].
    ///
    /// # Arguments
    /// * `filepath` — path to the log file on disk.
    ///
    /// # Returns
    /// A new [`FileLoggerNotifier`] instance.
    pub fn new(filepath: PathBuf) -> Self {
        Self::new_with_clock(filepath, SystemClock)
    }
}

impl<C: Clock> FileLoggerNotifier<C> {
    /// Creates a new [`FileLoggerNotifier`] with an injected [`Clock`].
    ///
    /// # Arguments
    /// * `filepath` — path to the log file on disk.
    /// * `clock` — injected clock for timestamping log entries.
    ///
    /// # Returns
    /// A new [`FileLoggerNotifier`] instance.
    pub fn new_with_clock(filepath: PathBuf, clock: C) -> Self {
        Self {
            filepath,
            signal_count: Arc::new(AtomicUsize::new(0)),
            writer: Arc::new(Mutex::new(None)),
            clock,
        }
    }

    /// Returns the total number of signal notifications processed by this logger.
    ///
    /// # Returns
    /// Count of signal notifications as `usize`.
    pub fn signal_count(&self) -> usize {
        self.signal_count.load(Ordering::Relaxed)
    }
}

#[async_trait]
impl<C: Clock> Notifier for FileLoggerNotifier<C> {
    async fn send(&self, msg: &Notification) -> Result<(), NotifyError> {
        let timestamp = self.clock.now().to_rfc3339();

        let line = match &msg.kind {
            NotificationKind::Signal(s) => {
                self.signal_count.fetch_add(1, Ordering::Relaxed);
                // One line per signal keeps the log greppable.
                format!(
                    "[{}] SIGNAL: {}\n",
                    timestamp,
                    describe_signal(s).replace('\n', " | ")
                )
            }
            NotificationKind::System(s) => {
                format!("[{}] SYSTEM: {}\n", timestamp, s)
            }
        };

        let mut lock = self.writer.lock().await;
        if lock.is_none() {
            let file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.filepath)
                .await
                .map_err(|e| NotifyError::Send(e.to_string()))?;
            *lock = Some(BufWriter::new(file));
        }

        if let Some(w) = lock.as_mut() {
            w.write_all(line.as_bytes())
                .await
                .map_err(|e| NotifyError::Send(e.to_string()))?;
            w.flush()
                .await
                .map_err(|e| NotifyError::Send(e.to_string()))?;
        }

        Ok(())
    }

    fn channel(&self) -> Channel {
        Channel::File
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notifier::Severity;
    use bot_core::clock::{FakeClock, Timestamp};
    use chrono::{DateTime, Utc};
    use std::sync::atomic::AtomicU64;

    static FILE_COUNTER: AtomicU64 = AtomicU64::new(100);

    fn next_temp_file() -> PathBuf {
        let id = FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "test_file_logger_{}_{}.log",
            std::process::id(),
            id
        ))
    }

    #[tokio::test]
    async fn test_file_logger_buffered_writes() {
        let tmp = next_temp_file();
        let logger = FileLoggerNotifier::new(tmp.clone());

        let notif1 = Notification {
            severity: Severity::Info,
            kind: NotificationKind::System("first log line".to_string()),
        };
        let notif2 = Notification {
            severity: Severity::Info,
            kind: NotificationKind::System("second log line".to_string()),
        };

        assert!(logger.send(&notif1).await.is_ok());
        assert!(logger.send(&notif2).await.is_ok());

        let content = tokio::fs::read_to_string(&tmp).await.unwrap();
        assert!(content.contains("first log line"));
        assert!(content.contains("second log line"));

        let _ = tokio::fs::remove_file(&tmp).await;
    }

    #[tokio::test]
    async fn test_file_logger_injected_clock() {
        let tmp = next_temp_file();
        let dt = DateTime::parse_from_rfc3339("2025-06-15T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let fixed_ts = Timestamp::from_utc(dt);
        let fake_clock = FakeClock::new(fixed_ts);
        let logger = FileLoggerNotifier::new_with_clock(tmp.clone(), fake_clock);

        let notif = Notification {
            severity: Severity::Info,
            kind: NotificationKind::System("clock test message".to_string()),
        };
        assert!(logger.send(&notif).await.is_ok());

        let content = tokio::fs::read_to_string(&tmp).await.unwrap();
        assert!(content.contains("[2025-06-15T12:00:00+00:00]"));
        assert!(content.contains("clock test message"));

        let _ = tokio::fs::remove_file(&tmp).await;
    }
}
