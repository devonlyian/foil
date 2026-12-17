use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    credentials::{ApiKey, CredentialError, CredentialStore},
    provider::ConnectionId,
};

use super::oauth::Tokens;

// Credential Manager limits one blob to 2560 bytes. ASCII at this size fits
// even in a UTF-16 backend. The vault holds every byte; there is no disk store
// or encryption key to migrate, and the same format works on all platforms.
const CHUNK: usize = 1200;
const MAX_CHUNKS: usize = 128;

#[derive(Deserialize, Serialize, Default)]
struct Manifest {
    active: Option<usize>,
    chunks: [usize; 2],
}

pub(super) fn get(
    store: &dyn CredentialStore,
    id: ConnectionId,
) -> Result<Tokens, CredentialError> {
    let mut record = manifest(store, id)?;
    let slot = record.active.ok_or(CredentialError::Missing)?;
    if record.chunks[1 - slot] != 0 {
        clear_slot(store, id, &mut record, 1 - slot)?;
        publish(store, id, &record)?;
    }
    let mut encoded = Zeroizing::new(String::with_capacity(record.chunks[slot] * CHUNK));
    for index in 0..record.chunks[slot] {
        let part = store
            .get(chunk_id(id, slot, index))
            .map_err(|_| CredentialError::Unavailable)?;
        if part.expose().len() > CHUNK {
            return Err(CredentialError::Unavailable);
        }
        encoded.push_str(part.expose());
    }
    let bytes = Zeroizing::new(
        URL_SAFE_NO_PAD
            .decode(encoded.as_bytes())
            .map_err(|_| CredentialError::Unavailable)?,
    );
    let mut tokens: Tokens =
        serde_json::from_slice(&bytes).map_err(|_| CredentialError::Unavailable)?;
    tokens
        .parse_account()
        .map_err(|_| CredentialError::Unavailable)?;
    Ok(tokens)
}

pub(super) fn set(
    store: &dyn CredentialStore,
    id: ConnectionId,
    tokens: &Tokens,
) -> Result<(), CredentialError> {
    let bytes =
        Zeroizing::new(serde_json::to_vec(tokens).map_err(|_| CredentialError::Unavailable)?);
    let encoded = Zeroizing::new(URL_SAFE_NO_PAD.encode(&*bytes));
    let count = encoded.len().div_ceil(CHUNK);
    if count > MAX_CHUNKS {
        return Err(CredentialError::Unavailable);
    }
    let mut record = manifest(store, id)?;
    let slot = record.active.map_or(0, |active| 1 - active);
    clear_slot(store, id, &mut record, slot)?;
    // Record the staged range before writing: an interrupted write never
    // points a reader at partial tokens and is discoverable for deletion.
    record.chunks[slot] = count;
    publish(store, id, &record)?;
    for (index, part) in encoded.as_bytes().chunks(CHUNK).enumerate() {
        let part = std::str::from_utf8(part).map_err(|_| CredentialError::Unavailable)?;
        store.set(chunk_id(id, slot, index), &ApiKey::new(part.to_owned()))?;
    }
    record.active = Some(slot);
    publish(store, id, &record)?;
    if record.chunks[1 - slot] != 0 {
        clear_slot(store, id, &mut record, 1 - slot)?;
        publish(store, id, &record)?;
    }
    Ok(())
}

pub(super) fn delete(store: &dyn CredentialStore, id: ConnectionId) -> Result<(), CredentialError> {
    let mut record = manifest(store, id)?;
    if record.active.take().is_some() {
        // A failed physical deletion is retryable, but these tokens can no longer be read.
        publish(store, id, &record)?;
    }
    for slot in 0..record.chunks.len() {
        clear_slot(store, id, &mut record, slot)?;
    }
    store.delete(id)
}

fn manifest(store: &dyn CredentialStore, id: ConnectionId) -> Result<Manifest, CredentialError> {
    let key = match store.get(id) {
        Ok(key) => key,
        Err(CredentialError::Missing) => return Ok(Manifest::default()),
        Err(error) => return Err(error),
    };
    let record: Manifest =
        serde_json::from_str(key.expose()).map_err(|_| CredentialError::Unavailable)?;
    if record.chunks.iter().any(|&count| count > MAX_CHUNKS)
        || record
            .active
            .is_some_and(|slot| record.chunks.get(slot).is_none_or(|&count| count == 0))
    {
        return Err(CredentialError::Unavailable);
    }
    Ok(record)
}

fn publish(
    store: &dyn CredentialStore,
    id: ConnectionId,
    record: &Manifest,
) -> Result<(), CredentialError> {
    let value = serde_json::to_string(record).map_err(|_| CredentialError::Unavailable)?;
    store.set(id, &ApiKey::new(value))
}

fn clear_slot(
    store: &dyn CredentialStore,
    id: ConnectionId,
    record: &mut Manifest,
    slot: usize,
) -> Result<(), CredentialError> {
    for index in 0..record.chunks[slot] {
        store.delete(chunk_id(id, slot, index))?;
    }
    record.chunks[slot] = 0;
    Ok(())
}

fn chunk_id(id: ConnectionId, slot: usize, index: usize) -> ConnectionId {
    let digest = Sha256::digest(format!("Foil/Codex/tokens/v1/{id}/{slot}/{index}"));
    let bytes = std::array::from_fn(|i| digest[i]);
    ConnectionId::vault_entry(Uuid::from_bytes(bytes))
}
