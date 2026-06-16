//! [`AgeFileSecretStore`] — a [`crate::store::SecretStore`] backed by an
//! `age`-encrypted file on disk, per blueprint §5. The daemon only ever
//! decrypts (via [`AgeFileSecretStore::load`]); writing the encrypted file
//! is an out-of-band operational step, not a runtime capability of this crate.

use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use secrecy::{ExposeSecret, SecretString};
use zeroize::Zeroize;

use crate::store::{SecretError, SecretKey, SecretStore, lookup};

/// A [`SecretStore`] backed by an `age`-encrypted file on disk.
///
/// `Debug` is derived safely: the only field is a map of [`SecretString`]
/// values, whose own `Debug` impl redacts the contents.
#[derive(Debug)]
pub struct AgeFileSecretStore {
    secrets: HashMap<SecretKey, SecretString>,
}

impl AgeFileSecretStore {
    /// Loads and decrypts the secrets file at `path` using `passphrase`.
    ///
    /// `path` and `passphrase` are separate arguments by design: the
    /// encrypted file and its decryption key must live in separate
    /// locations (blueprint §5). This signature makes co-locating them
    /// structurally impossible rather than merely advised against.
    ///
    /// The file is opened once and its permissions are checked on that same
    /// open handle before reading, so there is no time-of-check-to-time-of-use
    /// gap between verifying permissions and reading the bytes.
    ///
    /// # Arguments
    /// * `path` — path to the age-encrypted secrets file. Must not be
    ///   accessible by group or other, and must have no setuid/setgid/sticky
    ///   bit set (checked on Unix only).
    /// * `passphrase` — the decryption passphrase. This crate is agnostic
    ///   to where the caller sourced it (env var, OS keyring, etc.).
    ///
    /// # Returns
    /// An [`AgeFileSecretStore`] ready to serve [`SecretStore::get`] calls.
    ///
    /// # Errors
    /// * [`SecretError::InsecurePermissions`] — see [`SecretError::InsecurePermissions`]'s docs.
    /// * [`SecretError::Io`] — `path` could not be opened or read.
    /// * [`SecretError::Decryption`] — `passphrase` was wrong, or the file
    ///   was tampered with. These causes are deliberately not
    ///   distinguished — see [`SecretError::Decryption`]'s docs.
    /// * [`SecretError::Malformed`] — the decrypted contents are not valid
    ///   UTF-8, or don't parse as `KEY=value` lines with recognized keys.
    pub fn load(path: &Path, passphrase: &SecretString) -> Result<Self, SecretError> {
        let mut file = File::open(path).map_err(|e| SecretError::Io(e.to_string()))?;
        check_permissions(&file)?;
        let mut encrypted = Vec::new();
        file.read_to_end(&mut encrypted)
            .map_err(|e| SecretError::Io(e.to_string()))?;
        let plaintext = decrypt(&encrypted, passphrase)?;
        let secrets = parse(plaintext.expose_secret())?;
        Ok(AgeFileSecretStore { secrets })
    }
}

impl SecretStore for AgeFileSecretStore {
    fn get(&self, key: SecretKey) -> Result<SecretString, SecretError> {
        lookup(&self.secrets, key)
    }
}

#[cfg(unix)]
fn check_permissions(file: &File) -> Result<(), SecretError> {
    use std::os::unix::fs::PermissionsExt;
    let metadata = file
        .metadata()
        .map_err(|e| SecretError::Io(e.to_string()))?;
    let mode = metadata.permissions().mode();
    let group_or_other_access = mode & 0o077 != 0;
    let special_bits_set = mode & 0o7000 != 0;
    if group_or_other_access || special_bits_set {
        return Err(SecretError::InsecurePermissions);
    }
    Ok(())
}

#[cfg(not(unix))]
fn check_permissions(_file: &File) -> Result<(), SecretError> {
    Ok(())
}

/// Decrypts `encrypted` with `passphrase`, returning the full plaintext
/// wrapped in a [`SecretString`] with no un-wrapped intermediate copy.
///
/// `passphrase` is this crate's own `secrecy::SecretString` and is passed
/// directly to `age` with no conversion: `age` 0.10's `secrecy` dependency
/// resolves to the same 0.8.x version this crate uses, so the two
/// `SecretString` types are identical, not just same-named.
fn decrypt(encrypted: &[u8], passphrase: &SecretString) -> Result<SecretString, SecretError> {
    let decryptor = match age::Decryptor::new(encrypted).map_err(|_| SecretError::Decryption)? {
        age::Decryptor::Passphrase(d) => d,
        _ => return Err(SecretError::Decryption),
    };
    let mut reader = decryptor
        .decrypt(passphrase, None)
        .map_err(|_| SecretError::Decryption)?;

    let mut decrypted = Vec::new();
    if reader.read_to_end(&mut decrypted).is_err() {
        // `Read::read_to_end` may have written a partial plaintext before
        // failing; wipe it rather than leaving it for the allocator.
        decrypted.zeroize();
        return Err(SecretError::Decryption);
    }

    match String::from_utf8(decrypted) {
        // The Vec's heap buffer moves into the String, then into SecretString,
        // with no copy at either step — there is no un-wrapped intermediate
        // copy of the plaintext anywhere on this path.
        Ok(plaintext) => Ok(SecretString::new(plaintext)),
        Err(e) => {
            // from_utf8 hands the original bytes back inside the error;
            // wipe them before dropping rather than leaving them un-zeroized.
            let mut bytes = e.into_bytes();
            bytes.zeroize();
            Err(SecretError::Malformed(
                "decrypted content is not valid UTF-8".to_string(),
            ))
        }
    }
}

/// Parses `KEY=value` lines into a secrets map.
///
/// # Errors
/// [`SecretError::Malformed`] if a line has no `=`, or its key half doesn't
/// match a known [`SecretKey`]. Error messages report the line number only,
/// never the line's content, in case that content is itself a misplaced
/// secret value (e.g. a bare token pasted without its `KEY=` prefix).
fn parse(plaintext: &str) -> Result<HashMap<SecretKey, SecretString>, SecretError> {
    let mut secrets = HashMap::new();
    for (i, line) in plaintext.lines().enumerate() {
        let line_no = i + 1;
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let (name, value) = line
            .split_once('=')
            .ok_or_else(|| SecretError::Malformed(format!("missing '=' on line {line_no}")))?;
        let key = SecretKey::parse(name).ok_or_else(|| {
            SecretError::Malformed(format!("unknown secret key on line {line_no}"))
        })?;
        secrets.insert(key, SecretString::new(value.to_string()));
    }
    Ok(secrets)
}

#[cfg(unix)]
#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    use secrecy::{ExposeSecret, SecretString};
    use tempfile::NamedTempFile;

    use crate::age_store::AgeFileSecretStore;
    use crate::store::{SecretError, SecretKey, SecretStore};

    const PASSPHRASE: &str = "correct-horse-battery-staple";
    const PLAINTEXT: &str = "TELEGRAM_BOT_TOKEN=abc123\nSMTP_PASSWORD=hunter2\n";

    /// Age-encrypts `plaintext` with `passphrase` and writes it to `path`
    /// with the given permission `mode`. Test-only fixture builder.
    fn write_fixture(path: &Path, passphrase: &str, plaintext: &str, mode: u32) {
        use std::io::Write;
        let encryptor =
            age::Encryptor::with_user_passphrase(SecretString::new(passphrase.to_string()));
        let mut encrypted = vec![];
        let mut writer = encryptor.wrap_output(&mut encrypted).unwrap();
        writer.write_all(plaintext.as_bytes()).unwrap();
        writer.finish().unwrap();
        fs::write(path, &encrypted).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    fn fixture(mode: u32) -> NamedTempFile {
        fixture_with_plaintext(mode, PLAINTEXT)
    }

    fn fixture_with_plaintext(mode: u32, plaintext: &str) -> NamedTempFile {
        let file = NamedTempFile::new().unwrap();
        write_fixture(file.path(), PASSPHRASE, plaintext, mode);
        file
    }

    fn load(file: &NamedTempFile, passphrase: &str) -> Result<AgeFileSecretStore, SecretError> {
        AgeFileSecretStore::load(file.path(), &SecretString::new(passphrase.to_string()))
    }

    /// Test 1: round-trip — decrypting with the correct passphrase returns
    /// the original plaintext secret value.
    #[test]
    fn round_trip_returns_original_plaintext() {
        let file = fixture(0o600);
        let store = load(&file, PASSPHRASE).unwrap();
        let secret = store.get(SecretKey::TelegramBotToken).unwrap();
        assert_eq!(secret.expose_secret(), "abc123");
    }

    /// Test 1b: every declared key, not just one, round-trips correctly.
    #[test]
    fn round_trip_covers_all_three_keys() {
        let plaintext = "DATA_PROVIDER_API_KEY=provider-key\nTELEGRAM_BOT_TOKEN=abc123\nSMTP_PASSWORD=hunter2\n";
        let file = fixture_with_plaintext(0o600, plaintext);
        let store = load(&file, PASSPHRASE).unwrap();
        assert_eq!(
            store
                .get(SecretKey::DataProviderApiKey)
                .unwrap()
                .expose_secret(),
            "provider-key"
        );
        assert_eq!(
            store
                .get(SecretKey::TelegramBotToken)
                .unwrap()
                .expose_secret(),
            "abc123"
        );
        assert_eq!(
            store.get(SecretKey::SmtpPassword).unwrap().expose_secret(),
            "hunter2"
        );
    }

    /// Test 2: wrong passphrase errors cleanly (typed error, not a panic).
    #[test]
    fn wrong_passphrase_errors_cleanly() {
        let file = fixture(0o600);
        let err = load(&file, "wrong-passphrase").unwrap_err();
        assert_eq!(err, SecretError::Decryption);
    }

    /// Test 3: a tampered file fails decryption (age's AEAD authentication
    /// catches it). Same error variant as test 2 — by design.
    #[test]
    fn tampered_file_errors_cleanly() {
        let file = fixture(0o600);
        let mut bytes = fs::read(file.path()).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xFF;
        fs::write(file.path(), &bytes).unwrap();
        fs::set_permissions(file.path(), fs::Permissions::from_mode(0o600)).unwrap();

        let err = load(&file, PASSPHRASE).unwrap_err();
        assert_eq!(err, SecretError::Decryption);
    }

    /// Test 4: the raw encrypted bytes on disk never contain any plaintext
    /// secret value — the at-rest analogue of tests 8/9.
    #[test]
    fn encrypted_file_never_contains_plaintext_value() {
        let file = fixture(0o600);
        let raw = fs::read(file.path()).unwrap();
        let raw_str = String::from_utf8_lossy(&raw);
        assert!(!raw_str.contains("abc123"));
        assert!(!raw_str.contains("hunter2"));
    }

    /// Test 5a: a secrets file looser than 0600 is rejected at load time.
    #[test]
    fn rejects_file_with_insecure_permissions() {
        let file = fixture(0o644);
        let err = load(&file, PASSPHRASE).unwrap_err();
        assert_eq!(err, SecretError::InsecurePermissions);
    }

    /// Test 5b: a 0600 file loads successfully (the permission gate isn't
    /// rejecting everything).
    #[test]
    fn accepts_file_with_0600_permissions() {
        let file = fixture(0o600);
        assert!(load(&file, PASSPHRASE).is_ok());
    }

    /// Test 5c: a stricter-than-0600 file (owner read-only) is also
    /// accepted — the policy is "no group/other access, no special bits,"
    /// not "must be exactly 0600."
    #[test]
    fn accepts_file_stricter_than_0600() {
        let file = fixture(0o400);
        assert!(load(&file, PASSPHRASE).is_ok());
    }

    /// Test 5d: a setuid bit combined with otherwise-correct 0600
    /// permissions is still rejected.
    #[test]
    fn rejects_file_with_setuid_bit() {
        let file = fixture(0o4600);
        let err = load(&file, PASSPHRASE).unwrap_err();
        assert_eq!(err, SecretError::InsecurePermissions);
    }

    /// Test 6: an empty/missing decryption key errors cleanly, not a panic.
    #[test]
    fn empty_passphrase_errors_cleanly_not_panic() {
        let file = fixture(0o600);
        let err = load(&file, "").unwrap_err();
        assert_eq!(err, SecretError::Decryption);
    }

    /// A value containing `=` (e.g. base64 padding) round-trips correctly —
    /// the parser splits on the *first* `=` only.
    #[test]
    fn value_containing_equals_sign_round_trips() {
        let file = fixture_with_plaintext(0o600, "TELEGRAM_BOT_TOKEN=ab=cd==\n");
        let store = load(&file, PASSPHRASE).unwrap();
        assert_eq!(
            store
                .get(SecretKey::TelegramBotToken)
                .unwrap()
                .expose_secret(),
            "ab=cd=="
        );
    }

    /// A duplicate key line: last one wins, silently. Documents the
    /// existing behavior so a future change to it is a conscious decision.
    #[test]
    fn duplicate_key_lines_last_one_wins() {
        let file = fixture_with_plaintext(
            0o600,
            "TELEGRAM_BOT_TOKEN=first\nTELEGRAM_BOT_TOKEN=second\n",
        );
        let store = load(&file, PASSPHRASE).unwrap();
        assert_eq!(
            store
                .get(SecretKey::TelegramBotToken)
                .unwrap()
                .expose_secret(),
            "second"
        );
    }

    /// A line with no `=` at all is rejected as malformed, not panicking
    /// and not echoing the line's content into the error.
    #[test]
    fn line_without_equals_sign_errors_malformed() {
        let file = fixture_with_plaintext(0o600, "this-has-no-equals-sign\n");
        let err = load(&file, PASSPHRASE).unwrap_err();
        assert_eq!(
            err,
            SecretError::Malformed("missing '=' on line 1".to_string())
        );
    }

    /// An unrecognized key name is rejected as malformed.
    #[test]
    fn unknown_key_name_errors_malformed() {
        let file = fixture_with_plaintext(0o600, "NOT_A_REAL_KEY=value\n");
        let err = load(&file, PASSPHRASE).unwrap_err();
        assert_eq!(
            err,
            SecretError::Malformed("unknown secret key on line 1".to_string())
        );
    }

    /// A missing file errors cleanly via Io, not a panic.
    #[test]
    fn missing_file_errors_with_io() {
        let path = Path::new("/nonexistent/path/that/does/not/exist.age");
        let err =
            AgeFileSecretStore::load(path, &SecretString::new(PASSPHRASE.to_string())).unwrap_err();
        assert!(matches!(err, SecretError::Io(_)));
    }
}
