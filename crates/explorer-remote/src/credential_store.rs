//! Per-user secret storage for remote profiles on Linux.
//!
//! Windows keeps SFTP/FTP passwords and Google Drive refresh tokens in Credential Manager
//! (`explorer-automation-win`). On Linux the same keys go to the freedesktop Secret Service
//! (GNOME Keyring, `KWallet`) through `oo7`. When no Secret Service is reachable — a headless
//! session, a minimal window manager without a keyring daemon — secrets fall back to an
//! AES-256-GCM encrypted file under the XDG data directory with `0600` permissions inside a
//! `0700` directory. The fallback key lives next to the store, so the file's real protection is
//! the owner-only permissions; encryption only keeps secrets out of plaintext greps, backups that
//! skip the key file, and accidental pastes. Each record binds its key as AEAD associated data,
//! so swapping ciphertexts between profiles fails authentication.
//!
//! `SUPEREXPLORER_CREDENTIAL_BACKEND=file` forces the file backend (`secret-service` forces the
//! keyring and disables the fallback).

use std::{
    collections::BTreeMap,
    fs,
    io::Write as _,
    os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _},
    path::{Path, PathBuf},
    sync::OnceLock,
    time::Duration,
};

use aes_gcm::{
    Aes256Gcm, KeyInit as _, Nonce,
    aead::{Aead as _, Payload},
};
use anyhow::{Context as _, Result, bail, ensure};
use base64::Engine as _;
use serde::{Deserialize, Serialize};

const BACKEND_ENV: &str = "SUPEREXPLORER_CREDENTIAL_BACKEND";
const APPLICATION_ATTRIBUTE: &str = "superexplorer";
const STORE_FILE: &str = "credentials.v1.json";
const KEY_FILE: &str = "credentials.v1.key";
const SECRET_SERVICE_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_KEY_BYTES: usize = 1024;
const MAX_SECRET_BYTES: usize = 64 * 1024;

/// Which store holds remembered remote secrets.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CredentialBackend {
    SecretService,
    EncryptedFile(PathBuf),
}

/// Reads a remembered secret. Returned values must stay short-lived and never be logged.
///
/// # Errors
/// Fails when the key is invalid or the backing store cannot be read or written.
pub fn load_credential(key: &str) -> Result<Option<String>> {
    match backend() {
        CredentialBackend::SecretService => secret_service::load(key),
        CredentialBackend::EncryptedFile(dir) => EncryptedFileStore::new(dir).load(key),
    }
}

/// Stores or replaces a remembered secret.
///
/// # Errors
/// Fails when the key is invalid or the backing store cannot be read or written.
pub fn store_credential(key: &str, secret: &str) -> Result<()> {
    match backend() {
        CredentialBackend::SecretService => secret_service::store(key, secret),
        CredentialBackend::EncryptedFile(dir) => EncryptedFileStore::new(dir).store(key, secret),
    }
}

/// Removes a remembered secret; removing a missing key succeeds.
///
/// # Errors
/// Fails when the key is invalid or the backing store cannot be read or written.
pub fn remove_credential(key: &str) -> Result<()> {
    match backend() {
        CredentialBackend::SecretService => secret_service::remove(key),
        CredentialBackend::EncryptedFile(dir) => EncryptedFileStore::new(dir).remove(key),
    }
}

/// The backend chosen for this process. The Secret Service probe runs once; a session keyring
/// that appears later is picked up on the next launch.
pub fn backend() -> &'static CredentialBackend {
    static BACKEND: OnceLock<CredentialBackend> = OnceLock::new();
    BACKEND.get_or_init(|| {
        let forced = std::env::var(BACKEND_ENV).ok();
        match forced.as_deref() {
            Some("file") => CredentialBackend::EncryptedFile(default_store_dir()),
            Some("secret-service") => CredentialBackend::SecretService,
            _ if secret_service::available() => CredentialBackend::SecretService,
            _ => CredentialBackend::EncryptedFile(default_store_dir()),
        }
    })
}

/// `$XDG_DATA_HOME/superexplorer`, defaulting to `~/.local/share/superexplorer`.
pub fn default_store_dir() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")))
        .unwrap_or_else(std::env::temp_dir)
        .join("superexplorer")
}

fn validate(key: &str, secret: Option<&str>) -> Result<()> {
    ensure!(
        !key.trim().is_empty() && key.len() <= MAX_KEY_BYTES && !key.contains('\0'),
        "the credential key is invalid"
    );
    if let Some(secret) = secret {
        ensure!(
            secret.len() <= MAX_SECRET_BYTES,
            "the credential is too large"
        );
    }
    Ok(())
}

mod secret_service {
    use std::collections::HashMap;

    use super::{APPLICATION_ATTRIBUTE, Result, SECRET_SERVICE_TIMEOUT, validate};
    use anyhow::{Context as _, anyhow};

    fn attributes(key: &str) -> HashMap<&str, &str> {
        HashMap::from([("application", APPLICATION_ATTRIBUTE), ("key", key)])
    }

    /// Runs one Secret Service conversation on its own thread and runtime so callers may sit on
    /// a GPUI thread or inside another Tokio runtime without nesting `block_on`.
    fn run<T, F, Fut>(operation: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<T>>,
    {
        std::thread::Builder::new()
            .name("secret-service".into())
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?;
                runtime.block_on(async move {
                    tokio::time::timeout(SECRET_SERVICE_TIMEOUT, operation())
                        .await
                        .map_err(|_| anyhow!("the Secret Service did not answer in time"))?
                })
            })?
            .join()
            .map_err(|_| anyhow!("the Secret Service thread panicked"))?
    }

    async fn unlocked_collection() -> Result<oo7::dbus::Collection> {
        let service = oo7::dbus::Service::new().await?;
        let collection = service.default_collection().await?;
        if collection.is_locked().await? {
            collection
                .unlock(None)
                .await
                .context("the default keyring is locked")?;
        }
        Ok(collection)
    }

    pub(super) fn available() -> bool {
        run(|| async {
            oo7::dbus::Service::new().await?;
            Ok(())
        })
        .is_ok()
    }

    pub(super) fn load(key: &str) -> Result<Option<String>> {
        validate(key, None)?;
        let key = key.to_owned();
        run(move || async move {
            let collection = unlocked_collection().await?;
            let Some(item) = collection
                .search_items(&attributes(&key))
                .await?
                .into_iter()
                .next()
            else {
                return Ok(None);
            };
            if item.is_locked().await? {
                item.unlock(None).await?;
            }
            let secret = item.secret().await?;
            Ok(Some(
                String::from_utf8(secret.as_bytes().to_vec())
                    .context("stored credential is not UTF-8")?,
            ))
        })
    }

    pub(super) fn store(key: &str, secret: &str) -> Result<()> {
        validate(key, Some(secret))?;
        let key = key.to_owned();
        let secret = secret.to_owned();
        run(move || async move {
            let collection = unlocked_collection().await?;
            collection
                .create_item(
                    &format!("SuperExplorer: {key}"),
                    &attributes(&key),
                    oo7::Secret::text(&secret),
                    true,
                    None,
                )
                .await?;
            Ok(())
        })
    }

    pub(super) fn remove(key: &str) -> Result<()> {
        validate(key, None)?;
        let key = key.to_owned();
        run(move || async move {
            let collection = unlocked_collection().await?;
            for item in collection.search_items(&attributes(&key)).await? {
                item.delete(None).await?;
            }
            Ok(())
        })
    }
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct StoreFileV1 {
    version: u32,
    /// key -> base64(nonce[12] || ciphertext || tag[16]).
    entries: BTreeMap<String, String>,
}

/// AES-256-GCM encrypted, owner-only credential file.
#[derive(Clone, Debug)]
pub struct EncryptedFileStore {
    dir: PathBuf,
}

/// Every fallible method fails on an invalid key, unreadable or shared-permission files, or a
/// record that does not authenticate.
#[allow(clippy::missing_errors_doc)]
impl EncryptedFileStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn load(&self, key: &str) -> Result<Option<String>> {
        validate(key, None)?;
        let store = self.read_store()?;
        let Some(encoded) = store.entries.get(key) else {
            return Ok(None);
        };
        let cipher = self
            .cipher(false)?
            .context("credential key file is missing")?;
        let sealed = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .context("stored credential is corrupt")?;
        ensure!(sealed.len() > 12, "stored credential is corrupt");
        let (nonce, ciphertext) = sealed.split_at(12);
        let plain = cipher
            .decrypt(
                Nonce::from_slice(nonce),
                Payload {
                    msg: ciphertext,
                    aad: key.as_bytes(),
                },
            )
            .map_err(|_| anyhow::anyhow!("stored credential failed authentication"))?;
        String::from_utf8(plain)
            .map(Some)
            .context("stored credential is not UTF-8")
    }

    pub fn store(&self, key: &str, secret: &str) -> Result<()> {
        validate(key, Some(secret))?;
        self.ensure_dir()?;
        let cipher = self
            .cipher(true)?
            .context("credential key file is missing")?;
        let mut nonce = [0_u8; 12];
        getrandom::fill(&mut nonce).map_err(|error| anyhow::anyhow!("{error}"))?;
        let ciphertext = cipher
            .encrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: secret.as_bytes(),
                    aad: key.as_bytes(),
                },
            )
            .map_err(|_| anyhow::anyhow!("credential encryption failed"))?;
        let mut sealed = nonce.to_vec();
        sealed.extend_from_slice(&ciphertext);
        let mut store = self.read_store()?;
        store.entries.insert(
            key.to_owned(),
            base64::engine::general_purpose::STANDARD.encode(sealed),
        );
        self.write_store(&store)
    }

    pub fn remove(&self, key: &str) -> Result<()> {
        validate(key, None)?;
        let mut store = self.read_store()?;
        if store.entries.remove(key).is_some() {
            self.write_store(&store)?;
        }
        Ok(())
    }

    fn ensure_dir(&self) -> Result<()> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.dir)
            .with_context(|| format!("could not create {}", self.dir.display()))?;
        fs::set_permissions(&self.dir, fs::Permissions::from_mode(0o700))?;
        Ok(())
    }

    fn read_store(&self) -> Result<StoreFileV1> {
        let path = self.dir.join(STORE_FILE);
        match fs::read(&path) {
            Ok(bytes) => {
                reject_shared_permissions(&path)?;
                let store: StoreFileV1 =
                    serde_json::from_slice(&bytes).context("credential store is corrupt")?;
                ensure!(
                    store.version == 1,
                    "credential store version is unsupported"
                );
                Ok(store)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(StoreFileV1 {
                version: 1,
                entries: BTreeMap::new(),
            }),
            Err(error) => Err(error.into()),
        }
    }

    fn write_store(&self, store: &StoreFileV1) -> Result<()> {
        self.ensure_dir()?;
        let bytes = serde_json::to_vec_pretty(store)?;
        let mut temporary = tempfile::Builder::new()
            .prefix(".credentials-")
            .permissions(fs::Permissions::from_mode(0o600))
            .tempfile_in(&self.dir)?;
        temporary.write_all(&bytes)?;
        temporary.as_file().sync_all()?;
        temporary
            .persist(self.dir.join(STORE_FILE))
            .map_err(|error| error.error)?;
        Ok(())
    }

    fn cipher(&self, create: bool) -> Result<Option<Aes256Gcm>> {
        let path = self.dir.join(KEY_FILE);
        match fs::read(&path) {
            Ok(bytes) => {
                reject_shared_permissions(&path)?;
                ensure!(bytes.len() == 32, "credential key file is corrupt");
                Ok(Some(Aes256Gcm::new_from_slice(&bytes)?))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && create => {
                let mut key = [0_u8; 32];
                getrandom::fill(&mut key).map_err(|error| anyhow::anyhow!("{error}"))?;
                let mut file = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(&path)?;
                file.write_all(&key)?;
                file.sync_all()?;
                Ok(Some(Aes256Gcm::new_from_slice(&key)?))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }
}

/// Refuses to use credential files other users can read or write.
fn reject_shared_permissions(path: &Path) -> Result<()> {
    let mode = fs::metadata(path)?.permissions().mode();
    if mode & 0o077 != 0 {
        bail!(
            "{} is accessible by other users (mode {:o}); refusing to use it",
            path.display(),
            mode & 0o777
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_store_round_trips_replaces_and_removes() {
        let dir = tempfile::tempdir().unwrap();
        let store = EncryptedFileStore::new(dir.path().join("se"));
        assert_eq!(store.load("sftp/alice@host").unwrap(), None);
        store.store("sftp/alice@host", "hunter2").unwrap();
        store.store("ftp/bob@host", "pässwörd").unwrap();
        assert_eq!(
            store.load("sftp/alice@host").unwrap().as_deref(),
            Some("hunter2")
        );
        store.store("sftp/alice@host", "rotated").unwrap();
        assert_eq!(
            store.load("sftp/alice@host").unwrap().as_deref(),
            Some("rotated")
        );
        store.remove("sftp/alice@host").unwrap();
        store.remove("sftp/alice@host").unwrap();
        assert_eq!(store.load("sftp/alice@host").unwrap(), None);
        assert_eq!(
            store.load("ftp/bob@host").unwrap().as_deref(),
            Some("pässwörd")
        );
    }

    #[test]
    fn file_store_is_owner_only_and_not_plaintext() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("se");
        let store = EncryptedFileStore::new(&root);
        store.store("gdrive/me", "refresh-token-secret").unwrap();
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&root), 0o700);
        assert_eq!(mode(&root.join(STORE_FILE)), 0o600);
        assert_eq!(mode(&root.join(KEY_FILE)), 0o600);
        let raw = fs::read_to_string(root.join(STORE_FILE)).unwrap();
        assert!(!raw.contains("refresh-token-secret"));
        assert!(raw.contains("gdrive/me"));
    }

    #[test]
    fn file_store_rejects_group_readable_files_and_swapped_records() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("se");
        let store = EncryptedFileStore::new(&root);
        store.store("a", "one").unwrap();
        store.store("b", "two").unwrap();

        let path = root.join(STORE_FILE);
        let mut parsed: StoreFileV1 = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let a = parsed.entries["a"].clone();
        parsed.entries.insert("b".into(), a);
        fs::write(&path, serde_json::to_vec(&parsed).unwrap()).unwrap();
        assert!(
            store.load("b").is_err(),
            "AAD must bind the record to its key"
        );
        assert_eq!(store.load("a").unwrap().as_deref(), Some("one"));

        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        assert!(store.load("a").is_err());
    }

    #[test]
    fn keys_are_validated() {
        let dir = tempfile::tempdir().unwrap();
        let store = EncryptedFileStore::new(dir.path());
        assert!(store.store("", "x").is_err());
        assert!(store.store("a\0b", "x").is_err());
        assert!(
            store
                .store("ok", &"x".repeat(MAX_SECRET_BYTES + 1))
                .is_err()
        );
    }

    /// Talks to the real session keyring; run with `--ignored` inside a desktop session.
    #[test]
    #[ignore = "needs a running Secret Service (GNOME Keyring / KWallet)"]
    fn secret_service_round_trip() {
        let key = format!("test/{}", std::process::id());
        secret_service::store(&key, "s3cret").unwrap();
        assert_eq!(
            secret_service::load(&key).unwrap().as_deref(),
            Some("s3cret")
        );
        secret_service::remove(&key).unwrap();
        assert_eq!(secret_service::load(&key).unwrap(), None);
    }
}
