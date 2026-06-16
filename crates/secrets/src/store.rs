//! The [`SecretStore`] trait — the secret-retrieval seam — plus [`SecretKey`],
//! [`SecretError`], and [`InMemorySecretStore`], a test fixture used by every
//! other crate that needs secrets without touching the filesystem.

use std::collections::HashMap;

use secrecy::SecretString;
use thiserror::Error;

/// Identifies a specific secret. Phase 1 has three; Phase 5 adds the signing
/// key as a new variant here rather than a new architecture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SecretKey {
    /// API key for the on-chain market-data provider.
    DataProviderApiKey,
    /// Telegram bot token used to send alerts.
    TelegramBotToken,
    /// SMTP password used to send email alerts.
    SmtpPassword,
}

impl SecretKey {
    /// Parses an on-disk `KEY=value` identifier (used by
    /// [`crate::age_store::AgeFileSecretStore`]'s decrypted file format)
    /// into a [`SecretKey`].
    ///
    /// # Returns
    /// `None` if `s` doesn't match any known key name.
    pub(crate) fn parse(s: &str) -> Option<Self> {
        match s {
            "DATA_PROVIDER_API_KEY" => Some(SecretKey::DataProviderApiKey),
            "TELEGRAM_BOT_TOKEN" => Some(SecretKey::TelegramBotToken),
            "SMTP_PASSWORD" => Some(SecretKey::SmtpPassword),
            _ => None,
        }
    }
}

/// Errors from retrieving or loading secrets.
#[derive(Error, Debug, PartialEq)]
pub enum SecretError {
    /// No secret is registered for the requested key.
    #[error("no secret found for {0:?}")]
    NotFound(SecretKey),
    /// The secrets file could not be decrypted — either the passphrase was
    /// wrong, or the file was tampered with. Authenticated encryption
    /// cannot (and must not) distinguish these two cases; doing so would
    /// create an oracle that helps an attacker.
    #[error("failed to decrypt secrets file")]
    Decryption,
    /// The secrets file is accessible by a user other than its owner, or
    /// has a setuid/setgid/sticky bit set. Any owner-only permission subset
    /// (e.g. 0600, or the stricter 0400) is accepted.
    #[error(
        "secrets file must not be accessible by group or other, and must have no special bits set"
    )]
    InsecurePermissions,
    /// The secrets file could not be read.
    #[error("failed to read secrets file: {0}")]
    Io(String),
    /// The decrypted file's contents could not be parsed.
    #[error("failed to parse decrypted secrets file: {0}")]
    Malformed(String),
}

/// Retrieves a secret by [`SecretKey`]. Callers never know whether the
/// value came from an encrypted file, the environment, or (in tests) an
/// in-memory map.
pub trait SecretStore: Send + Sync {
    /// Returns the secret for `key`.
    ///
    /// # Errors
    /// [`SecretError::NotFound`] if no secret is registered for `key`.
    fn get(&self, key: SecretKey) -> Result<SecretString, SecretError>;
}

/// Looks up `key` in `secrets`, logging the access (the key name only,
/// never the value) at DEBUG. Shared by every `HashMap`-backed
/// [`SecretStore`] implementation in this crate.
pub(crate) fn lookup(
    secrets: &HashMap<SecretKey, SecretString>,
    key: SecretKey,
) -> Result<SecretString, SecretError> {
    tracing::debug!(?key, "fetching secret");
    secrets.get(&key).cloned().ok_or(SecretError::NotFound(key))
}

/// An in-memory [`SecretStore`], for tests. Never touches the filesystem.
pub struct InMemorySecretStore {
    secrets: HashMap<SecretKey, SecretString>,
}

impl InMemorySecretStore {
    /// Creates a store pre-populated with `secrets`.
    pub fn new(secrets: HashMap<SecretKey, SecretString>) -> Self {
        InMemorySecretStore { secrets }
    }
}

impl SecretStore for InMemorySecretStore {
    fn get(&self, key: SecretKey) -> Result<SecretString, SecretError> {
        lookup(&self.secrets, key)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::io;
    use std::sync::{Arc, Mutex};

    use secrecy::{ExposeSecret, SecretString};
    use tracing_subscriber::fmt::MakeWriter;

    use crate::store::{InMemorySecretStore, SecretError, SecretKey, SecretStore};

    fn store_with(key: SecretKey, value: &str) -> InMemorySecretStore {
        let mut secrets = HashMap::new();
        secrets.insert(key, SecretString::new(value.to_string()));
        InMemorySecretStore::new(secrets)
    }

    #[test]
    fn in_memory_store_returns_known_secret() {
        let store = store_with(SecretKey::TelegramBotToken, "abc123");
        let secret = store.get(SecretKey::TelegramBotToken).unwrap();
        assert_eq!(secret.expose_secret(), "abc123");
    }

    #[test]
    fn in_memory_store_errors_for_unknown_key() {
        let store = InMemorySecretStore::new(HashMap::new());
        let err = store.get(SecretKey::SmtpPassword).unwrap_err();
        assert_eq!(err, SecretError::NotFound(SecretKey::SmtpPassword));
    }

    /// Test 8 (blueprint §6): SecretString's Debug must redact the value.
    #[test]
    fn secret_debug_redacts_value() {
        let secret = SecretString::new("super-secret".to_string());
        let debug_output = format!("{:?}", secret);
        assert!(debug_output.contains("REDACTED"));
        assert!(!debug_output.contains("super-secret"));
    }

    #[derive(Clone, Default)]
    struct BufWriter(Arc<Mutex<Vec<u8>>>);

    impl io::Write for BufWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl<'a> MakeWriter<'a> for BufWriter {
        type Writer = BufWriter;
        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    /// Test 9 (blueprint §6): a secret passing through a logged code path
    /// (here, SecretStore::get) must appear in zero captured log lines.
    #[test]
    fn secret_access_via_store_never_leaks_to_logs() {
        let buf = BufWriter::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(buf.clone())
            .with_ansi(false)
            .with_max_level(tracing::Level::DEBUG)
            .finish();

        let store = store_with(SecretKey::SmtpPassword, "super-secret-value");

        tracing::subscriber::with_default(subscriber, || {
            let _ = store.get(SecretKey::SmtpPassword).unwrap();
        });

        let logs = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();

        assert!(
            !logs.contains("super-secret-value"),
            "secret leaked:\n{logs}"
        );
        // Guard against a vacuous pass: the log line must have actually fired.
        assert!(
            logs.contains("fetching secret"),
            "expected log line missing:\n{logs}"
        );
    }
}
