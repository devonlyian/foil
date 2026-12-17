use std::{
    sync::{Arc, Barrier, Mutex, mpsc},
    time::Duration,
};
use tokio::sync::oneshot;

use super::*;

const SECRET: &str = "vault-fixture-material-do-not-log";

#[derive(Clone, Default)]
pub(crate) struct TestKeys(Arc<Mutex<KeyState>>);

#[derive(Default)]
struct KeyState {
    key: Option<MasterKey>,
    creations: usize,
    reads: usize,
    next_read: Option<ReadGate>,
    offline: bool,
    legacy_deletions: Vec<ConnectionId>,
}

struct ReadGate {
    started: oneshot::Sender<()>,
    release: mpsc::Receiver<()>,
}

impl TestKeys {
    pub(crate) fn creations(&self) -> usize {
        self.0.lock().unwrap().creations
    }

    pub(crate) fn reads(&self) -> usize {
        self.0.lock().unwrap().reads
    }

    pub(crate) fn block_next_read(&self) -> (oneshot::Receiver<()>, mpsc::Sender<()>) {
        let (started, entered) = oneshot::channel();
        let (resume, release) = mpsc::channel();
        self.0.lock().unwrap().next_read = Some(ReadGate { started, release });
        (entered, resume)
    }
}

impl VaultKeyStore for TestKeys {
    fn load(&self) -> Result<MasterKey, CredentialError> {
        let gate = {
            let mut state = self.0.lock().unwrap();
            state.reads += 1;
            state.next_read.take()
        };
        if let Some(gate) = gate {
            gate.started.send(()).map_err(unavailable)?;
            gate.release
                .recv_timeout(Duration::from_secs(3))
                .map_err(unavailable)?;
        }
        let state = self.0.lock().unwrap();
        if state.offline {
            return Err(CredentialError::Unavailable);
        }
        state.key.clone().ok_or(CredentialError::Missing)
    }

    fn save(&self, key: &MasterKey) -> Result<(), CredentialError> {
        let mut state = self.0.lock().unwrap();
        state.key = Some(key.clone());
        state.creations += 1;
        Ok(())
    }

    fn delete_legacy(&self, id: ConnectionId) -> Result<(), CredentialError> {
        self.0.lock().unwrap().legacy_deletions.push(id);
        Ok(())
    }
}

#[test]
fn credentials_shared_vault_persists_encrypted_values_with_fresh_nonces() {
    let root = tempfile::tempdir().unwrap();
    let keys = TestKeys::default();
    let id = ConnectionId::new();
    let other = ConnectionId::new();
    let key = ApiKey::new(SECRET.into());
    let store = Vault::at(root.path().to_owned(), keys.clone());
    store.set(id, &key).unwrap();
    store
        .set(other, &ApiKey::new("other profile".into()))
        .unwrap();
    let path = credential_path(root.path(), id);
    let first = fs::read(&path).unwrap();
    assert!(
        !first
            .windows(SECRET.len())
            .any(|bytes| bytes == SECRET.as_bytes())
    );
    assert!(!format!("{key:?}").contains(SECRET));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    let reopened = Vault::at(root.path().to_owned(), keys.clone());
    assert_eq!(reopened.get(id).unwrap().expose(), SECRET);
    reopened.replace(id, &key).unwrap();
    let second = fs::read(&path).unwrap();
    let nonce = FORMAT.len()..FORMAT.len() + NONCE_BYTES;
    assert_ne!(first[nonce.clone()], second[nonce]);
    reopened.delete(id).unwrap();
    assert_eq!(reopened.get(other).unwrap().expose(), "other profile");
    assert!(matches!(reopened.get(id), Err(CredentialError::Missing)));
    assert_eq!(keys.creations(), 1);
    // Fresh encrypted connections don't have individual OS items to remove.
    assert!(keys.0.lock().unwrap().legacy_deletions.is_empty());
}

#[test]
fn credentials_reconnect_on_corruption_plaintext_or_wrong_associated_connection() {
    let root = tempfile::tempdir().unwrap();
    let store = Vault::at(root.path().to_owned(), TestKeys::default());
    let id = ConnectionId::new();
    let other = ConnectionId::new();
    let path = credential_path(root.path(), id);
    store.set(id, &ApiKey::new(SECRET.into())).unwrap();
    fs::copy(&path, credential_path(root.path(), other)).unwrap();
    assert!(matches!(store.get(other), Err(CredentialError::Missing)));
    let mut ciphertext = fs::read(&path).unwrap();
    ciphertext[FORMAT.len() + NONCE_BYTES] ^= 1;
    fs::write(&path, &ciphertext).unwrap();
    let error = store.get(id).unwrap_err();
    assert_eq!(error, CredentialError::Missing);
    assert!(!format!("{error:?}").contains(SECRET));
    fs::write(&path, SECRET).unwrap();
    assert!(matches!(store.get(id), Err(CredentialError::Missing)));
}

#[test]
fn credentials_missing_master_key_demands_explicit_reconnect() {
    let root = tempfile::tempdir().unwrap();
    let keys = TestKeys::default();
    let store = Vault::at(root.path().to_owned(), keys.clone());
    let old = ConnectionId::new();
    let replacement = ConnectionId::new();
    let key = ApiKey::new(SECRET.into());
    store.set(old, &key).unwrap();
    let path = credential_path(root.path(), old);
    let ciphertext = fs::read(&path).unwrap();
    // A new registry starts with an empty cache and notices an external reset.
    drop(store);
    keys.0.lock().unwrap().key = None;
    let store = Vault::at(root.path().to_owned(), keys.clone());
    assert!(matches!(store.get(old), Err(CredentialError::Missing)));
    assert_eq!(store.replace(old, &key), Err(CredentialError::Missing));
    assert_eq!(keys.creations(), 1);
    assert_eq!(fs::read(&path).unwrap(), ciphertext);
    store.set(replacement, &key).unwrap();
    assert!(matches!(store.get(old), Err(CredentialError::Missing)));
    assert_eq!(store.get(replacement).unwrap().expose(), SECRET);
    assert_eq!(keys.creations(), 2);
}

#[test]
fn credentials_failed_replacement_preserves_the_published_record_and_delete_is_idempotent() {
    let root = tempfile::tempdir().unwrap();
    let keys = TestKeys::default();
    let store = Vault::at(root.path().into(), keys.clone());
    let id = ConnectionId::new();
    let old = ApiKey::new(SECRET.into());
    let new = ApiKey::new("replacement".into());
    let path = credential_path(root.path(), id);
    store.set(id, &old).unwrap();
    let bytes = fs::read(&path).unwrap();
    let store = Vault::at(root.path().into(), keys.clone());
    keys.0.lock().unwrap().offline = true;
    assert_eq!(store.replace(id, &new), Err(CredentialError::Unavailable));
    keys.0.lock().unwrap().offline = false;
    let too_big = ApiKey::new("z".repeat(MAX_BODY_BYTES));
    assert_eq!(
        store.replace(id, &too_big),
        Err(CredentialError::Unavailable)
    );
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert_eq!(store.get(id).unwrap().expose(), SECRET);
    store.replace(id, &new).unwrap();
    assert_eq!(store.get(id).unwrap().expose(), "replacement");
    store.delete(id).unwrap();
    store.delete(id).unwrap();
    assert!(matches!(store.get(id), Err(CredentialError::Missing)));
    assert_eq!(store.replace(id, &new), Err(CredentialError::Missing));
    assert_eq!(keys.0.lock().unwrap().legacy_deletions, [id]);
}

#[test]
fn credentials_parallel_first_use_creates_one_master_key() {
    let root = tempfile::tempdir().unwrap();
    let keys = TestKeys::default();
    let start = Barrier::new(2);
    let ids = [ConnectionId::new(), ConnectionId::new()];
    std::thread::scope(|scope| {
        for id in ids {
            let (root, keys, start) = (&root, &keys, &start);
            scope.spawn(move || {
                let store = Vault::at(root.path().into(), keys.clone());
                start.wait();
                store.set(id, &ApiKey::new(id.to_string())).unwrap();
            });
        }
    });
    let store = Vault::at(root.path().into(), keys.clone());
    for id in ids {
        assert_eq!(store.get(id).unwrap().expose(), id.to_string());
    }
    assert_eq!(keys.creations(), 1);
}

#[test]
fn credentials_legacy_cleanup_reads_only_a_bounded_manifest() {
    assert_eq!(
        legacy_chunk_counts(r#"{"active":0,"chunks":[8,2]}"#),
        Some([8, 2])
    );
    assert_eq!(
        legacy_chunk_counts(r#"{"active":0,"chunks":[129,2]}"#),
        None
    );
    assert_eq!(legacy_chunk_counts("legacy API key"), None);
}
