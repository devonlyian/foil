#[cfg(feature = "test-support")]
use std::path::Path;

use serde::{Serialize, de::DeserializeOwned};

use super::{Block, Error, InstrumentEvent};

#[derive(Clone, Default)]
pub struct Cancellation {}

impl Cancellation {
    pub fn cancel(&self) {}

    pub(crate) fn cancelled(&self) -> bool {
        false
    }
}

pub(super) enum Connection {}
pub(super) enum EditorConnection {}

impl EditorConnection {
    pub(super) fn request<T: DeserializeOwned, P: Serialize>(
        &mut self,
        _: &'static str,
        _: P,
    ) -> Result<T, Error> {
        match *self {}
    }
}

impl Connection {
    pub(super) fn spawn(_: u32, _: Option<&Cancellation>, _: bool) -> Result<Self, Error> {
        Err(Error::Unavailable)
    }

    pub(super) fn request<T: DeserializeOwned, P: Serialize>(
        &mut self,
        _: &'static str,
        _: P,
    ) -> Result<T, Error> {
        match *self {}
    }

    pub(super) fn pcm(&mut self, _: Block, _: &[f32], _: &mut [f32]) -> Result<(), Error> {
        match *self {}
    }

    pub(super) fn midi(
        &mut self,
        _: Block,
        _: &[InstrumentEvent],
        _: &mut [f32],
    ) -> Result<(), Error> {
        match *self {}
    }

    pub(super) fn take_editor(&mut self) -> Option<EditorConnection> {
        match *self {}
    }

    pub(super) fn adopt(&mut self, _: &EditorConnection, _: &Cancellation) -> Result<(), Error> {
        match *self {}
    }

    pub(super) fn close(&mut self) -> Result<(), Error> {
        match *self {}
    }
}

pub fn run_host() -> Result<(), String> {
    Err(Error::Unavailable.to_string())
}

#[cfg(feature = "test-support")]
pub fn set_test_host_executable(_: &Path) -> Result<(), crate::AudioError> {
    Err(crate::AudioError::Plan(
        "Audio Units are unavailable on this platform",
    ))
}
