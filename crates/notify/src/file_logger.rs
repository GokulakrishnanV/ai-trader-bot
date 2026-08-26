use crate::notifier::{Channel, Notification, NotificationKind, Notifier, NotifyError};
use async_trait::async_trait;
use std::fs::OpenOptions;
use std::io::Write;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::path::PathBuf;
use chrono::Utc;

pub struct FileLoggerNotifier {
    filepath: PathBuf,
    signal_count: Arc<AtomicUsize>,
}

impl FileLoggerNotifier {
    pub fn new(filepath: PathBuf) -> Self {
        Self {
            filepath,
            signal_count: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub fn signal_count(&self) -> usize {
        self.signal_count.load(Ordering::Relaxed)
    }
}

#[async_trait]
impl Notifier for FileLoggerNotifier {
    async fn send(&self, msg: &Notification) -> Result<(), NotifyError> {
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.filepath)
            .map_err(|e| NotifyError::Send(e.to_string()))?;

        let timestamp = Utc::now().to_rfc3339();
        
        match &msg.kind {
            NotificationKind::Signal(s) => {
                self.signal_count.fetch_add(1, Ordering::Relaxed);
                writeln!(
                    file,
                    "[{}] SIGNAL: magnitude_pct={}, elapsed_secs={}",
                    timestamp,
                    s.magnitude_pct,
                    s.elapsed.num_seconds()
                ).map_err(|e| NotifyError::Send(e.to_string()))?;
            }
            NotificationKind::System(s) => {
                writeln!(file, "[{}] SYSTEM: {}", timestamp, s)
                    .map_err(|e| NotifyError::Send(e.to_string()))?;
            }
        }
        
        Ok(())
    }

    fn channel(&self) -> Channel {
        Channel::Telegram // We just mock it as Telegram for now
    }
}
