//! Encrypted credentials. The OS credential store holds only the vault key.

use std::{
    fmt,
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use aes_gcm::{AeadInOut, Aes256Gcm, KeyInit, Nonce, Tag};
use serde::Deserialize;
use sha2::{Digest as _, Sha256};
use tokio::{
    sync::{Semaphore, watch},
    task::JoinSet,
};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::provider::ConnectionId;

const SERVICE: &str = "Foil";
const ACCOUNT: &str = "credential-vault-key-v1";
const FORMAT: &[u8; 8] = b"FOILVLT\x01";
const NONCE_BYTES: usize = 12;
const TAG_BYTES: usize = 16;
const MAX_FILE_BYTES: usize = 1024 * 1024;
const MAX_BODY_BYTES: usize = MAX_FILE_BYTES - FORMAT.len() - NONCE_BYTES;

pub struct ApiKey(Zeroizing<String>);

impl ApiKey {
    pub fn new(value: String) -> Self {
        Self(Zeroizing::new(value))
    }

    /// Use only for credentials and provider requests; never log the value.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ApiKey([redacted])")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialError {
    /// Missing or unreadable authenticated contents. Reconnecting requires explicit consent.
    Missing,
    /// The file or OS credential store cannot be accessed at the moment.
    Unavailable,
}

/// All calls run on a blocking worker. Values are opaque secrets; don't log them.
pub trait CredentialStore: Send + Sync + 'static {
    fn get(&self, id: ConnectionId) -> Result<ApiKey, CredentialError>;
    fn set(&self, id: ConnectionId, key: &ApiKey) -> Result<(), CredentialError>;
    /// Update rotating credentials without creating a missing master key.
    fn replace(&self, id: ConnectionId, key: &ApiKey) -> Result<(), CredentialError> {
        self.set(id, key)
    }
    /// Deleting a missing credential succeeds.
    fn delete(&self, id: ConnectionId) -> Result<(), CredentialError>;

    /// Observe native Keychain accesses, when this store uses a platform vault.
    fn keychain_wait(&self) -> Option<KeychainWait> {
        None
    }
}

/// A latest-value observer; doesn't grant access to credentials or prompt for them.
#[derive(Clone)]
pub struct KeychainWait(watch::Receiver<usize>);

impl KeychainWait {
    pub fn is_waiting(&self) -> bool {
        *self.0.borrow() != 0
    }

    pub async fn changed(&mut self) -> Option<bool> {
        self.0.changed().await.ok()?;
        Some(*self.0.borrow_and_update() != 0)
    }
}

#[derive(Clone)]
pub(crate) struct CredentialReader {
    store: Arc<dyn CredentialStore>,
    read_slot: Arc<Semaphore>,
}

impl CredentialReader {
    pub(crate) fn new(store: Arc<dyn CredentialStore>) -> Self {
        Self {
            store,
            read_slot: Arc::new(Semaphore::new(1)),
        }
    }

    pub(crate) fn store(&self) -> &dyn CredentialStore {
        self.store.as_ref()
    }

    pub(crate) fn shared_store(&self) -> Arc<dyn CredentialStore> {
        self.store.clone()
    }

    pub(crate) async fn read(&self, id: ConnectionId) -> Result<ApiKey, CredentialError> {
        let permit = self
            .read_slot
            .clone()
            .acquire_owned()
            .await
            .map_err(unavailable)?;
        let store = self.store.clone();
        let mut worker = JoinSet::new();
        worker.spawn_blocking(move || {
            // Native Keychain dialogs cannot be interrupted once OS code owns
            // the thread. Hold the slot until it returns, but on cancellation
            // drop the joined task and abort any blocking work not yet started.
            let _permit = permit;
            store.get(id)
        });
        worker
            .join_next()
            .await
            .ok_or(CredentialError::Unavailable)?
            .map_err(unavailable)?
    }
}

pub(crate) type OsCredentials = Vault<OsKeyStore>;

type MasterKey = Zeroizing<[u8; 32]>;

pub(crate) trait VaultKeyStore: Send + Sync + 'static {
    fn load(&self) -> Result<MasterKey, CredentialError>;
    fn save(&self, key: &MasterKey) -> Result<(), CredentialError>;
    fn delete_legacy(&self, _id: ConnectionId) -> Result<(), CredentialError> {
        Ok(())
    }
}

pub(crate) struct Vault<K> {
    root: Option<PathBuf>,
    keys: K,
    master: Mutex<Option<Arc<MasterKey>>>,
    waiting: watch::Sender<usize>,
}

struct NativeAccess<'a>(&'a watch::Sender<usize>);

impl Drop for NativeAccess<'_> {
    fn drop(&mut self) {
        self.0.send_if_modified(|count| {
            *count -= 1;
            *count == 0
        });
    }
}

impl Default for OsCredentials {
    fn default() -> Self {
        Self::new(
            dirs::data_local_dir().map(|base| base.join("Foil").join("credentials")),
            OsKeyStore,
        )
    }
}

impl<K: VaultKeyStore> Vault<K> {
    #[cfg(test)]
    pub(crate) fn at(root: PathBuf, keys: K) -> Self {
        Self::new(Some(root), keys)
    }

    fn new(root: Option<PathBuf>, keys: K) -> Self {
        Self {
            root,
            keys,
            master: Mutex::new(None),
            waiting: watch::Sender::new(0),
        }
    }

    fn native_access(&self) -> NativeAccess<'_> {
        self.waiting.send_if_modified(|count| {
            *count += 1;
            *count == 1
        });
        NativeAccess(&self.waiting)
    }

    fn master_key(&self, create: bool) -> Result<Arc<MasterKey>, CredentialError> {
        let mut cached = self.master.lock().map_err(unavailable)?;
        if let Some(key) = &*cached {
            return Ok(key.clone());
        }
        let _access = self.native_access();
        let key = match self.keys.load() {
            Err(CredentialError::Missing) if create => {
                let mut key = Zeroizing::new([0; 32]);
                getrandom::fill(key.as_mut()).map_err(unavailable)?;
                self.keys.save(&key)?;
                key
            }
            result => result?,
        };
        let key = Arc::new(key);
        *cached = Some(key.clone());
        Ok(key)
    }

    fn root(&self) -> Result<&Path, CredentialError> {
        self.root.as_deref().ok_or(CredentialError::Unavailable)
    }

    fn write(
        &self,
        id: ConnectionId,
        secret: &ApiKey,
        replace: bool,
    ) -> Result<(), CredentialError> {
        let raw = secret.expose().as_bytes();
        if raw.is_empty() || raw.len() > MAX_BODY_BYTES - TAG_BYTES {
            return Err(CredentialError::Unavailable);
        }
        let root = self.root()?;
        if !replace {
            ensure_directory(root).map_err(unavailable)?;
        }
        // Serialize first use between processes; creating two different vault
        // keys under the same account could strand freshly written credentials.
        let _lock = lock(root).map_err(file_error)?;
        let target = credential_path(root, id);
        if replace && !target.try_exists().map_err(unavailable)? {
            return Err(CredentialError::Missing);
        }
        let key = self.master_key(!replace)?;
        let cipher = Aes256Gcm::new_from_slice(key.as_slice()).map_err(unavailable)?;
        let mut nonce = [0; NONCE_BYTES];
        getrandom::fill(&mut nonce).map_err(unavailable)?;
        let mut ciphertext = Zeroizing::new(raw.to_vec());
        let tag = cipher
            .encrypt_inout_detached(
                &Nonce::from(nonce),
                &associated_data(id),
                ciphertext.as_mut_slice().into(),
            )
            .map_err(unavailable)?;
        // Keep the temporary file private until its ciphertext and tag are durable.
        let mut temp = tempfile::NamedTempFile::new_in(root).map_err(unavailable)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            temp.as_file()
                .set_permissions(fs::Permissions::from_mode(0o600))
                .map_err(unavailable)?;
        }
        temp.write_all(FORMAT)
            .and_then(|()| temp.write_all(&nonce))
            .and_then(|()| temp.write_all(&ciphertext))
            .and_then(|()| temp.write_all(tag.as_slice()))
            .and_then(|()| temp.as_file().sync_all())
            .map_err(unavailable)?;
        temp.persist(&target).map_err(unavailable)?;
        sync_directory(root).map_err(unavailable)
    }
}

impl<K: VaultKeyStore> CredentialStore for Vault<K> {
    fn get(&self, id: ConnectionId) -> Result<ApiKey, CredentialError> {
        let root = self.root()?;
        let mut file = File::open(credential_path(root, id)).map_err(file_error)?;
        let mut format = [0; FORMAT.len()];
        let mut nonce = [0; NONCE_BYTES];
        file.read_exact(&mut format)
            .and_then(|()| file.read_exact(&mut nonce))
            .map_err(file_error)?;
        if &format != FORMAT {
            return Err(CredentialError::Missing);
        }
        let mut bytes = Zeroizing::new(Vec::new());
        file.take((MAX_BODY_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(file_error)?;
        if bytes.len() > MAX_BODY_BYTES {
            return Err(CredentialError::Missing);
        }
        let (body, tag) = bytes
            .split_last_chunk_mut::<TAG_BYTES>()
            .ok_or(CredentialError::Missing)?;
        let key = self.master_key(false)?;
        let cipher = Aes256Gcm::new_from_slice(key.as_slice()).map_err(unavailable)?;
        cipher
            .decrypt_inout_detached(
                &Nonce::from(nonce),
                &associated_data(id),
                body.into(),
                &Tag::from(*tag),
            )
            .map_err(|_| CredentialError::Missing)?;
        let len = bytes.len() - TAG_BYTES;
        bytes.truncate(len);
        match String::from_utf8(std::mem::take(&mut *bytes)) {
            Ok(value) if !value.is_empty() => Ok(ApiKey::new(value)),
            Ok(_) => Err(CredentialError::Missing),
            Err(error) => {
                drop(Zeroizing::new(error.into_bytes()));
                Err(CredentialError::Missing)
            }
        }
    }

    fn set(&self, id: ConnectionId, key: &ApiKey) -> Result<(), CredentialError> {
        self.write(id, key, false)
    }

    fn replace(&self, id: ConnectionId, key: &ApiKey) -> Result<(), CredentialError> {
        self.write(id, key, true)
    }

    fn delete(&self, id: ConnectionId) -> Result<(), CredentialError> {
        let root = self.root()?;
        let _lock = match lock(root) {
            Ok(lock) => lock,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let _access = self.native_access();
                return self.keys.delete_legacy(id);
            }
            Err(_) => return Err(CredentialError::Unavailable),
        };
        match fs::remove_file(credential_path(root, id)) {
            Ok(()) => sync_directory(root).map_err(unavailable),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let _access = self.native_access();
                self.keys.delete_legacy(id)
            }
            Err(_) => Err(CredentialError::Unavailable),
        }
    }

    fn keychain_wait(&self) -> Option<KeychainWait> {
        Some(KeychainWait(self.waiting.subscribe()))
    }
}

fn associated_data(id: ConnectionId) -> [u8; FORMAT.len() + 16] {
    let mut aad = [0; FORMAT.len() + 16];
    aad[..FORMAT.len()].copy_from_slice(FORMAT);
    aad[FORMAT.len()..].copy_from_slice(&id.uuid_bytes());
    aad
}

fn credential_path(root: &Path, id: ConnectionId) -> PathBuf {
    root.join(format!("{id}.bin"))
}

fn ensure_directory(root: &Path) -> io::Result<()> {
    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(root)
}

fn lock(root: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let file = options.open(root.join(".vault.lock"))?;
    file.lock()?;
    Ok(file)
}

#[cfg(unix)]
fn sync_directory(root: &Path) -> io::Result<()> {
    File::open(root)?.sync_all()
}

#[cfg(not(unix))]
fn sync_directory(_root: &Path) -> io::Result<()> {
    Ok(())
}

pub(crate) struct OsKeyStore;

impl VaultKeyStore for OsKeyStore {
    fn load(&self) -> Result<MasterKey, CredentialError> {
        let bytes = Zeroizing::new(entry(ACCOUNT)?.get_secret().map_err(os_error)?);
        let mut key = Zeroizing::new([0; 32]);
        if bytes.len() != key.len() {
            return Err(CredentialError::Missing);
        }
        key.copy_from_slice(&bytes);
        Ok(key)
    }

    fn save(&self, key: &MasterKey) -> Result<(), CredentialError> {
        entry(ACCOUNT)?.set_secret(key.as_slice()).map_err(os_error)
    }

    fn delete_legacy(&self, id: ConnectionId) -> Result<(), CredentialError> {
        let root = entry(&id.to_string())?;
        let manifest = match root.get_password() {
            Ok(value) => Zeroizing::new(value),
            Err(keyring::Error::NoEntry) => return Ok(()),
            Err(_) => return Err(CredentialError::Unavailable),
        };
        // The dev-only Codex store recorded chunk counts in its root item.
        // Delete the recorded chunks by name, without reading any token bytes.
        if let Some(chunks) = legacy_chunk_counts(&manifest) {
            for (slot, count) in chunks.into_iter().enumerate() {
                for index in 0..count {
                    let digest =
                        Sha256::digest(format!("Foil/Codex/tokens/v1/{id}/{slot}/{index}"));
                    let bytes = std::array::from_fn(|i| digest[i]);
                    delete_os_entry(&entry(&Uuid::from_bytes(bytes).to_string())?)?;
                }
            }
        }
        delete_os_entry(&root)
    }
}

fn legacy_chunk_counts(raw: &str) -> Option<[usize; 2]> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct LegacyManifest {
        active: Option<usize>,
        chunks: [usize; 2],
    }
    let manifest: LegacyManifest = serde_json::from_str(raw).ok()?;
    (manifest.active.is_none_or(|slot| slot < 2)
        && manifest.chunks.iter().all(|&count| count <= 128))
    .then_some(manifest.chunks)
}

fn entry(account: &str) -> Result<keyring::Entry, CredentialError> {
    keyring::Entry::new(SERVICE, account).map_err(os_error)
}

fn delete_os_entry(entry: &keyring::Entry) -> Result<(), CredentialError> {
    match entry.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(_) => Err(CredentialError::Unavailable),
    }
}

fn os_error(error: keyring::Error) -> CredentialError {
    match error {
        keyring::Error::NoEntry => CredentialError::Missing,
        _ => CredentialError::Unavailable,
    }
}

fn file_error(error: io::Error) -> CredentialError {
    match error.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::UnexpectedEof => CredentialError::Missing,
        _ => CredentialError::Unavailable,
    }
}

fn unavailable(_: impl Sized) -> CredentialError {
    CredentialError::Unavailable
}

#[cfg(test)]
pub(crate) mod tests;
