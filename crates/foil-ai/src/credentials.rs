//! OS-backed credentials. Profiles and connection diagnostics never contain a key.

use std::fmt;

use zeroize::Zeroizing;

use crate::provider::ConnectionId;

pub struct ApiKey(Zeroizing<String>);

impl ApiKey {
    pub fn new(value: String) -> Self {
        Self(Zeroizing::new(value))
    }

    /// Only for a credential-store implementation; never log or persist the value elsewhere.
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
    Missing,
    Unavailable,
}

/// All calls are made on a blocking worker. Implementations must not log key material.
pub trait CredentialStore: Send + Sync + 'static {
    fn get(&self, id: ConnectionId) -> Result<ApiKey, CredentialError>;
    fn set(&self, id: ConnectionId, key: &ApiKey) -> Result<(), CredentialError>;
    /// Deleting a missing credential succeeds.
    fn delete(&self, id: ConnectionId) -> Result<(), CredentialError>;
}

pub(crate) struct OsCredentials;

impl CredentialStore for OsCredentials {
    fn get(&self, id: ConnectionId) -> Result<ApiKey, CredentialError> {
        entry(id)?.get_password().map(ApiKey::new).map_err(os_error)
    }

    fn set(&self, id: ConnectionId, key: &ApiKey) -> Result<(), CredentialError> {
        entry(id)?.set_password(key.expose()).map_err(os_error)
    }

    fn delete(&self, id: ConnectionId) -> Result<(), CredentialError> {
        match entry(id)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(_) => Err(CredentialError::Unavailable),
        }
    }
}

fn entry(id: ConnectionId) -> Result<keyring::Entry, CredentialError> {
    keyring::Entry::new("Foil", &id.to_string()).map_err(os_error)
}

fn os_error(error: keyring::Error) -> CredentialError {
    match error {
        keyring::Error::NoEntry => CredentialError::Missing,
        _ => CredentialError::Unavailable,
    }
}
