//! Translate Codex's rotating OAuth credential into one encrypted vault record.

use crate::{
    credentials::{ApiKey, CredentialError, CredentialStore},
    provider::ConnectionId,
};

use super::oauth::Tokens;

#[cfg(test)]
pub(super) fn get(
    store: &dyn CredentialStore,
    id: ConnectionId,
) -> Result<Tokens, CredentialError> {
    decode(store.get(id)?)
}

pub(super) fn decode(value: ApiKey) -> Result<Tokens, CredentialError> {
    let mut tokens: Tokens =
        serde_json::from_str(value.expose()).map_err(|_| CredentialError::Missing)?;
    tokens
        .parse_account()
        .map_err(|_| CredentialError::Missing)?;
    Ok(tokens)
}

pub(super) fn set(
    store: &dyn CredentialStore,
    id: ConnectionId,
    tokens: &Tokens,
) -> Result<(), CredentialError> {
    store.set(id, &encode(tokens)?)
}

pub(super) fn replace(
    store: &dyn CredentialStore,
    id: ConnectionId,
    tokens: &Tokens,
) -> Result<(), CredentialError> {
    store.replace(id, &encode(tokens)?)
}

fn encode(tokens: &Tokens) -> Result<ApiKey, CredentialError> {
    serde_json::to_string(tokens)
        .map(ApiKey::new)
        .map_err(|_| CredentialError::Unavailable)
}
