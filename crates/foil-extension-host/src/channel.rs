use std::io::{Read, Write};

use foil_extensions::protocol::{self, FromHost, LIMIT, START_LIMIT, Start, ToHost};
use uuid::Uuid;

use crate::HostError;

/// The pipes of one request, bound to the identity of its first frame.
pub(crate) struct Channel {
    input: Box<dyn Read>,
    output: Box<dyn Write>,
    id: Uuid,
}

impl Channel {
    pub(crate) fn open(
        mut input: Box<dyn Read>,
        output: Box<dyn Write>,
    ) -> Result<(Self, Start), HostError> {
        let (id, message) =
            protocol::read(&mut input, START_LIMIT).map_err(|_| HostError::Protocol)?;
        match message {
            ToHost::Start(start) if start.valid() => Ok((Self { input, output, id }, start)),
            _ => Err(HostError::Protocol),
        }
    }

    pub(crate) fn send(&mut self, message: &FromHost) -> Result<(), HostError> {
        let frame = protocol::encode(self.id, message, LIMIT).map_err(|_| HostError::Protocol)?;
        self.output.write_all(&frame)?;
        self.output.flush()?;
        Ok(())
    }

    pub(crate) fn receive(&mut self) -> Result<ToHost, HostError> {
        match protocol::read(&mut self.input, LIMIT) {
            Ok((id, message)) if id == self.id => Ok(message),
            _ => Err(HostError::Protocol),
        }
    }
}
