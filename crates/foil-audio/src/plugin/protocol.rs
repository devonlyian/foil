use std::{
    io::{self, IoSlice, Write},
    ops::Range,
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize, de::DeserializeOwned};

use super::{Block, Error, InstrumentEvent, MAX_CONTROL_BYTES, ParameterEvent, stream::Stream};
use crate::MidiMessage;

pub(super) const TIMEOUT: Duration = Duration::from_secs(10);
const CONTROL: u8 = 1;
const INPUT_PCM: u8 = 2;
const OUTPUT_PCM: u8 = 3;
const INPUT_MIDI: u8 = 4;
const INPUT_PARAMETERS: u8 = 5;
const PCM_HEADER: usize = 28;
const MIDI_HEADER: usize = PCM_HEADER + 4;
const MIDI_EVENT_BYTES: usize = 7;
const PARAMETER_HEADER: usize = PCM_HEADER + 4;
const PARAMETER_BYTES: usize = 24;
pub(super) const MAX_MIDI_EVENTS: usize = 4096;
pub(super) const MAX_MIDI_BYTES: usize = midi_len(MAX_MIDI_EVENTS);
/// How many values one plug-in can receive in a block.
pub(crate) const MAX_PARAMETER_EVENTS: usize = 8192;

#[derive(Serialize)]
pub(super) struct Request<P> {
    pub op: &'static str,
    pub request_id: u64,
    pub args: P,
}

#[derive(Deserialize)]
#[serde(bound(deserialize = "T: Deserialize<'de>"))]
struct Response<'a, T> {
    op: &'a str,
    request_id: u64,
    #[serde(default = "missing_result", deserialize_with = "present_result")]
    result: Option<T>,
    error: Option<RemoteError>,
}

fn missing_result<T>() -> Option<T> {
    None
}

fn present_result<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
struct RemoteError {
    code: String,
    unit: Option<usize>,
    detail: String,
}

impl From<RemoteError> for Error {
    fn from(error: RemoteError) -> Self {
        match error.code.as_str() {
            "missing" => Self::Missing(error.detail),
            "version" => Self::VersionMismatch(error.detail),
            "timeout" => Self::Timeout,
            "authorization" => Self::AwaitingAuthorization(error.detail),
            "unit" => Self::Unit {
                unit: error.unit,
                detail: error.detail,
            },
            "request" => Self::Unit {
                unit: None,
                detail: error.detail,
            },
            _ => Self::Protocol("unknown host error"),
        }
    }
}

struct LimitedJson(Vec<u8>);

impl Write for LimitedJson {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_CONTROL_BYTES - 1 - self.0.len() {
            return Err(io::Error::other("oversized control message"));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(super) fn control_bytes<P: Serialize>(request: Request<P>) -> Result<Vec<u8>, Error> {
    let mut bytes = LimitedJson(Vec::new());
    serde_json::to_writer(&mut bytes, &request)
        .map_err(|_| Error::Invalid("Plug-in control message exceeds 64 MiB"))?;
    Ok(bytes.0)
}

pub(super) fn control_response<T: DeserializeOwned>(
    bytes: &[u8],
    expected_op: &str,
    expected_id: u64,
) -> Result<T, Error> {
    let reply: Response<'_, T> =
        serde_json::from_slice(bytes).map_err(|_| Error::Protocol("malformed control response"))?;
    if reply.request_id != expected_id {
        return Err(Error::Protocol("reply has the wrong request ID"));
    }
    match (reply.op, reply.error, reply.result) {
        ("error", Some(error), None) => Err(error.into()),
        (op, None, Some(result)) if op == expected_op => Ok(result),
        _ => Err(Error::Protocol("unexpected host response")),
    }
}

pub(super) const fn pcm_len(frames: u32) -> usize {
    PCM_HEADER + frames as usize * 8
}

/// A keyed block carries the stereo sidechain after the main audio.
pub(super) const fn input_len(frames: u32, sidechain: bool) -> usize {
    PCM_HEADER + frames as usize * if sidechain { 16 } else { 8 }
}

const fn midi_len(events: usize) -> usize {
    MIDI_HEADER + events * MIDI_EVENT_BYTES
}

fn write_block(bytes: &mut [u8], block: Block) {
    bytes[0..8].copy_from_slice(&block.generation.to_le_bytes());
    bytes[8..16].copy_from_slice(&block.sequence.to_le_bytes());
    bytes[16..24].copy_from_slice(&block.first_frame.to_le_bytes());
    bytes[24..28].copy_from_slice(&block.frames.to_le_bytes());
}

pub(super) fn write_pcm(bytes: &mut [u8], block: Block, input: &[f32]) {
    write_block(bytes, block);
    for (chunk, sample) in bytes[PCM_HEADER..]
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(input)
    {
        *chunk = sample.to_le_bytes();
    }
}

/// Writes what follows the main audio of a keyed block. Without a `side` it is silent.
pub(super) fn write_side(bytes: &mut [u8], side: Option<&[f32]>) {
    let Some(side) = side else {
        // The buffer still holds the last block.
        bytes.fill(0);
        return;
    };
    for (chunk, sample) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(side) {
        *chunk = sample.to_le_bytes();
    }
}

pub(super) fn validate_midi(block: Block, events: &[InstrumentEvent]) -> Result<(), Error> {
    if events.len() > MAX_MIDI_EVENTS {
        return Err(Error::Invalid(
            "a plug-in block allows at most 4096 MIDI events",
        ));
    }
    let mut previous = 0;
    for event in events {
        if event.offset >= block.frames || event.offset < previous {
            return Err(Error::Invalid("invalid plug-in MIDI event offset"));
        }
        if MidiMessage::from_bytes(&event.message.bytes()).is_none() {
            return Err(Error::Invalid("invalid plug-in MIDI event message"));
        }
        previous = event.offset;
    }
    Ok(())
}

pub(super) fn write_midi<'a>(
    buffer: &'a mut [u8],
    block: Block,
    events: &[InstrumentEvent],
) -> &'a [u8] {
    let bytes = &mut buffer[..midi_len(events.len())];
    for (record, event) in bytes[MIDI_HEADER..]
        .as_chunks_mut::<MIDI_EVENT_BYTES>()
        .0
        .iter_mut()
        .zip(events)
    {
        record[..4].copy_from_slice(&event.offset.to_le_bytes());
        record[4..].copy_from_slice(&event.message.bytes());
    }
    write_block(bytes, block);
    bytes[PCM_HEADER..MIDI_HEADER].copy_from_slice(&(events.len() as u32).to_le_bytes());
    bytes
}

/// Replaces `bytes` with the values for `units`, which the host counts from zero. Returns whether
/// there are any: a block without values sends no frame.
pub(super) fn write_parameters(
    bytes: &mut Vec<u8>,
    block: Block,
    units: Range<usize>,
    events: &[ParameterEvent],
) -> bool {
    bytes.clear();
    bytes.resize(PARAMETER_HEADER, 0);
    let mut count = 0_u32;
    for event in events.iter().filter(|event| units.contains(&event.unit)) {
        bytes.extend_from_slice(&((event.unit - units.start) as u32).to_le_bytes());
        bytes.extend_from_slice(&event.offset.to_le_bytes());
        bytes.extend_from_slice(&event.address.to_le_bytes());
        bytes.extend_from_slice(&event.value.to_le_bytes());
        count += 1;
    }
    write_block(bytes, block);
    bytes[PCM_HEADER..PARAMETER_HEADER].copy_from_slice(&count.to_le_bytes());
    count != 0
}

pub(super) fn read_pcm(bytes: &[u8], block: Block, output: &mut [f32]) -> Result<(), Error> {
    if bytes.len() != pcm_len(block.frames)
        || output.len() != block.frames as usize * 2
        || bytes[0..8] != block.generation.to_le_bytes()
        || bytes[8..16] != block.sequence.to_le_bytes()
        || bytes[16..24] != block.first_frame.to_le_bytes()
        || bytes[24..28] != block.frames.to_le_bytes()
    {
        return Err(Error::Protocol(
            "PCM block does not match the render request",
        ));
    }
    let samples = bytes[PCM_HEADER..].as_chunks::<4>().0;
    if samples
        .iter()
        .any(|&chunk| !f32::from_le_bytes(chunk).is_finite())
    {
        return Err(Error::Protocol("host returned non-finite PCM"));
    }
    for (sample, &chunk) in output.iter_mut().zip(samples) {
        *sample = f32::from_le_bytes(chunk);
    }
    Ok(())
}

pub(super) struct Wire<'a> {
    socket: &'a Stream,
    deadline: Instant,
}

pub(super) enum Incoming {
    Control(usize),
    Pcm(usize),
}

impl<'a> Wire<'a> {
    pub fn new(socket: &'a Stream) -> Self {
        Self {
            socket,
            deadline: Instant::now() + TIMEOUT,
        }
    }

    fn remaining(&self) -> io::Result<Duration> {
        self.deadline
            .checked_duration_since(Instant::now())
            .filter(|time| !time.is_zero())
            .ok_or_else(|| io::Error::from(io::ErrorKind::TimedOut))
    }

    pub fn read(&self, mut bytes: &mut [u8]) -> io::Result<()> {
        while !bytes.is_empty() {
            match self.socket.set_read_timeout(Some(self.remaining()?)) {
                // macOS refuses a timeout once the peer has closed. A read can no longer block
                // then, and it still returns what the peer sent before closing.
                Err(error) if error.kind() == io::ErrorKind::InvalidInput => {}
                result => result?,
            }
            match self.socket.read(bytes) {
                Ok(0) => return Err(io::Error::from(io::ErrorKind::UnexpectedEof)),
                Ok(n) => bytes = &mut bytes[n..],
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    fn write(&self, mut parts: &mut [IoSlice<'_>]) -> io::Result<()> {
        while !parts.is_empty() {
            self.socket.set_write_timeout(Some(self.remaining()?))?;
            match self.socket.write_vectored(parts) {
                Ok(0) => return Err(io::Error::from(io::ErrorKind::WriteZero)),
                Ok(n) => IoSlice::advance_slices(&mut parts, n),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    fn send(&self, kind: u8, bytes: &[u8]) -> io::Result<()> {
        let mut header = [0; 5];
        header[..4].copy_from_slice(&((bytes.len() + 1) as u32).to_le_bytes());
        header[4] = kind;
        self.write(&mut [IoSlice::new(&header), IoSlice::new(bytes)])
    }

    pub fn send_control(&self, bytes: &[u8]) -> io::Result<()> {
        self.send(CONTROL, bytes)
    }

    pub fn send_pcm(&self, bytes: &[u8]) -> io::Result<()> {
        self.send(INPUT_PCM, bytes)
    }

    pub fn send_midi(&self, bytes: &[u8]) -> io::Result<()> {
        self.send(INPUT_MIDI, bytes)
    }

    pub fn send_parameters(&self, bytes: &[u8]) -> io::Result<()> {
        self.send(INPUT_PARAMETERS, bytes)
    }

    pub fn incoming(&self, pcm_capacity: usize) -> Result<Incoming, Error> {
        let mut length = [0; 4];
        self.read(&mut length)?;
        let length = u32::from_le_bytes(length) as usize;
        if !(2..=MAX_CONTROL_BYTES).contains(&length) {
            return Err(Error::Protocol("invalid frame length"));
        }
        let mut kind = [0];
        self.read(&mut kind)?;
        let length = length - 1;
        match kind[0] {
            CONTROL => Ok(Incoming::Control(length)),
            OUTPUT_PCM if (PCM_HEADER..=pcm_capacity).contains(&length) => {
                Ok(Incoming::Pcm(length))
            }
            _ => Err(Error::Protocol("invalid message type or PCM size")),
        }
    }
}

/// The host's end of the protocol, for the host written in Rust.
#[cfg(any(target_os = "macos", windows))]
pub(super) mod server {
    use serde_json::Value;

    use super::*;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Kind {
        Control,
        Parameters,
        Pcm,
        Midi,
        Output,
    }

    #[derive(Deserialize)]
    pub struct Request {
        pub op: String,
        pub request_id: u64,
        #[serde(default)]
        pub args: Value,
    }

    fn invalid() -> io::Error {
        io::ErrorKind::InvalidData.into()
    }

    /// Waits for the next message. Without one, `on_idle` runs every `idle`.
    pub fn header(
        stream: &Stream,
        idle: Option<Duration>,
        mut on_idle: impl FnMut(),
    ) -> io::Result<(Kind, usize)> {
        let mut header = [0; 5];
        let received = loop {
            match stream.set_read_timeout(idle) {
                // As in `Wire::read`: the peer has closed, and the read below says so.
                Err(error) if error.kind() == io::ErrorKind::InvalidInput => {}
                result => result?,
            }
            match stream.read(&mut header) {
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(count) => break count,
                Err(error) => match error.kind() {
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => on_idle(),
                    io::ErrorKind::Interrupted => {}
                    _ => return Err(error),
                },
            }
        };
        read(stream, &mut header[received..])?;
        let [a, b, c, d, kind] = header;
        let length = u32::from_le_bytes([a, b, c, d]) as usize;
        let kind = match kind {
            CONTROL => Kind::Control,
            INPUT_PARAMETERS => Kind::Parameters,
            INPUT_PCM => Kind::Pcm,
            INPUT_MIDI => Kind::Midi,
            _ => return Err(invalid()),
        };
        if !(2..=MAX_CONTROL_BYTES).contains(&length) {
            return Err(invalid());
        }
        Ok((kind, length - 1))
    }

    pub fn read(stream: &Stream, bytes: &mut [u8]) -> io::Result<()> {
        Wire::new(stream).read(bytes)
    }

    pub fn request(stream: &Stream, length: usize) -> io::Result<Request> {
        let mut bytes = vec![0; length];
        read(stream, &mut bytes)?;
        serde_json::from_slice(&bytes).map_err(|_| invalid())
    }

    pub fn send(stream: &Stream, kind: Kind, bytes: &[u8]) -> io::Result<()> {
        let kind = match kind {
            Kind::Control => CONTROL,
            Kind::Parameters => INPUT_PARAMETERS,
            Kind::Pcm => INPUT_PCM,
            Kind::Midi => INPUT_MIDI,
            Kind::Output => OUTPUT_PCM,
        };
        Wire::new(stream).send(kind, bytes)
    }

    pub fn reply<T: Serialize>(
        stream: &Stream,
        op: &str,
        request_id: u64,
        result: Result<T, impl Serialize>,
    ) -> io::Result<()> {
        #[derive(Serialize)]
        #[serde(rename_all = "snake_case")]
        enum Outcome<T, E> {
            Result(T),
            Error(E),
        }
        #[derive(Serialize)]
        struct Reply<'a, T, E> {
            op: &'a str,
            request_id: u64,
            #[serde(flatten)]
            outcome: Outcome<T, E>,
        }
        let mut bytes = LimitedJson(Vec::new());
        let (op, outcome) = match result {
            Ok(result) => (op, Outcome::Result(result)),
            Err(error) => ("error", Outcome::Error(error)),
        };
        serde_json::to_writer(
            &mut bytes,
            &Reply {
                op,
                request_id,
                outcome,
            },
        )?;
        send(stream, Kind::Control, &bytes.0)
    }

    pub fn block_capacity(max_frames: u32, notes: bool, sidechain: bool) -> usize {
        input_len(max_frames, sidechain).max(if notes { MAX_MIDI_BYTES } else { 0 })
    }

    pub fn block(bytes: &[u8]) -> Option<Block> {
        let field = |at: usize| Some(u64::from_le_bytes(*bytes.get(at..)?.first_chunk()?));
        Some(Block {
            generation: field(0)?,
            sequence: field(8)?,
            first_frame: field(16)?,
            frames: u32::from_le_bytes(*bytes.get(24..)?.first_chunk()?),
        })
    }

    /// Splits the main audio, and the sidechain of a keyed block, into their channels.
    pub fn samples(
        bytes: &[u8],
        block: Block,
        channels: &mut [Vec<f32>; 2],
        side: Option<&mut [Vec<f32>; 2]>,
    ) -> bool {
        if bytes.len() != input_len(block.frames, side.is_some())
            || channels[0].len() < block.frames as usize
        {
            return false;
        }
        let (main, keyed) = bytes[PCM_HEADER..].split_at(block.frames as usize * 8);
        split(main, channels) && side.is_none_or(|side| split(keyed, side))
    }

    /// Splits interleaved stereo into its channels.
    fn split(bytes: &[u8], [left, right]: &mut [Vec<f32>; 2]) -> bool {
        let frames = bytes.as_chunks::<8>().0;
        for ((&[a, b, c, d, e, f, g, h], left), right) in frames.iter().zip(left).zip(right) {
            *left = f32::from_le_bytes([a, b, c, d]);
            *right = f32::from_le_bytes([e, f, g, h]);
            if !left.is_finite() || !right.is_finite() {
                return false;
            }
        }
        true
    }

    pub fn write_samples(bytes: &mut [u8], block: Block, channels: &[Vec<f32>; 2]) -> usize {
        let length = pcm_len(block.frames);
        write_block(bytes, block);
        let frames = bytes[PCM_HEADER..length].as_chunks_mut::<8>().0;
        for ((frame, left), right) in frames.iter_mut().zip(&channels[0]).zip(&channels[1]) {
            frame[..4].copy_from_slice(&left.to_le_bytes());
            frame[4..].copy_from_slice(&right.to_le_bytes());
        }
        length
    }

    pub const fn parameter_capacity(units: usize) -> usize {
        PARAMETER_HEADER + units * MAX_PARAMETER_EVENTS * PARAMETER_BYTES
    }

    /// Reads the values for the block that follows, in time order.
    pub fn parameters(
        bytes: &[u8],
        block: Block,
        units: usize,
        events: &mut Vec<ParameterEvent>,
    ) -> bool {
        events.clear();
        let records = bytes.get(PARAMETER_HEADER..).unwrap_or_default();
        let (records, []) = records.as_chunks::<PARAMETER_BYTES>() else {
            return false;
        };
        let count = bytes.get(PCM_HEADER..).and_then(<[u8]>::first_chunk);
        if records.is_empty()
            || count.map(|count| u32::from_le_bytes(*count) as usize) != Some(records.len())
        {
            return false;
        }
        let mut previous = 0;
        for record in records {
            let field =
                |at: usize| u64::from_le_bytes(*record[at..].first_chunk().expect("24 bytes"));
            let (unit, offset) = (field(0) as u32 as usize, (field(0) >> 32) as u32);
            let value = f64::from_bits(field(16));
            if unit >= units || offset < previous || offset >= block.frames || !value.is_finite() {
                return false;
            }
            events.push(ParameterEvent::new(unit, offset, field(8), value));
            previous = offset;
        }
        true
    }

    pub fn notes(bytes: &[u8], block: Block, notes: &mut Vec<InstrumentEvent>) -> bool {
        notes.clear();
        let Some(count) = bytes.get(PCM_HEADER..).and_then(<[u8]>::first_chunk) else {
            return false;
        };
        let count = u32::from_le_bytes(*count) as usize;
        if count > MAX_MIDI_EVENTS || bytes.len() != midi_len(count) {
            return false;
        }
        let mut previous = 0;
        for &[a, b, c, d, status, data1, data2] in
            bytes[MIDI_HEADER..].as_chunks::<MIDI_EVENT_BYTES>().0
        {
            let offset = u32::from_le_bytes([a, b, c, d]);
            let Some(message) = MidiMessage::from_bytes(&[status, data1, data2]) else {
                return false;
            };
            if offset < previous || offset >= block.frames {
                return false;
            }
            notes.push(InstrumentEvent::new(offset, message));
            previous = offset;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, TcpListener, TcpStream};

    use super::*;

    fn pair() -> (Stream, Stream) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let app = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        (Stream::Tcp(listener.accept().unwrap().0), Stream::Tcp(app))
    }

    fn midi_event(offset: u32, [status, data1, data2]: [u8; 3]) -> InstrumentEvent {
        InstrumentEvent::new(
            offset,
            MidiMessage {
                status,
                data1,
                data2,
            },
        )
    }

    #[test]
    fn a_reply_survives_the_host_closing_right_after_it() {
        let (host, app) = pair();
        Wire::new(&host).send_control(b"{}").unwrap();
        drop(host);

        let wire = Wire::new(&app);
        let Incoming::Control(length) = wire.incoming(0).unwrap() else {
            panic!("expected a control reply");
        };
        let mut reply = vec![0; length];
        wire.read(&mut reply).unwrap();
        assert_eq!(reply, b"{}");
        let end = wire.read(&mut [0]).unwrap_err();
        assert_eq!(end.kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn au_instrument_midi_wire_preserves_header_lengths_and_event_order() {
        let block = Block {
            generation: 9,
            sequence: 3,
            first_frame: 12_345,
            frames: 256,
        };
        let mut bytes = vec![0; MAX_MIDI_BYTES];
        let empty = write_midi(&mut bytes, block, &[]);
        assert_eq!(empty.len(), 32);
        assert_eq!(&empty[28..], &[0; 4]);

        let events = [
            midi_event(0, [0xb3, 64, 127]),
            midi_event(255, [0x83, 60, 0]),
            midi_event(255, [0x93, 60, 100]),
        ];
        let (sender, receiver) = pair();
        Wire::new(&sender)
            .send_midi(write_midi(&mut bytes, block, &events))
            .unwrap();

        let mut frame = [0; 5 + 32 + 3 * 7];
        Wire::new(&receiver).read(&mut frame).unwrap();
        assert_eq!(&frame[..5], &[54, 0, 0, 0, 4]);
        assert_eq!(&frame[5..13], &9_u64.to_le_bytes());
        assert_eq!(&frame[13..21], &3_u64.to_le_bytes());
        assert_eq!(&frame[21..29], &12_345_u64.to_le_bytes());
        assert_eq!(&frame[29..33], &256_u32.to_le_bytes());
        assert_eq!(&frame[33..37], &3_u32.to_le_bytes());
        assert_eq!(
            &frame[37..],
            &[
                0, 0, 0, 0, 0xb3, 64, 127, 255, 0, 0, 0, 0x83, 60, 0, 255, 0, 0, 0, 0x93, 60, 100,
            ]
        );
    }

    #[cfg(any(target_os = "macos", windows))]
    #[test]
    fn a_keyed_block_carries_the_side_after_the_main_audio() {
        let block = Block {
            generation: 9,
            sequence: 3,
            first_frame: 128,
            frames: 2,
        };
        let mut bytes = [0xff; input_len(2, true)];
        assert_eq!(bytes.len(), 60);
        write_pcm(&mut bytes[..pcm_len(2)], block, &[1., 2., 3., 4.]);
        write_side(&mut bytes[pcm_len(2)..], Some(&[5., 6., 7., 8.]));
        let mut main = std::array::from_fn(|_| vec![0.; 2]);
        let mut side = std::array::from_fn(|_| vec![0.; 2]);
        assert!(server::samples(&bytes, block, &mut main, Some(&mut side)));
        assert_eq!(main, [vec![1., 3.], vec![2., 4.]]);
        assert_eq!(side, [vec![5., 7.], vec![6., 8.]]);

        write_side(&mut bytes[pcm_len(2)..], None);
        assert!(server::samples(&bytes, block, &mut main, Some(&mut side)));
        assert_eq!(side, [[0.; 2].to_vec(), [0.; 2].to_vec()]);

        let plain = &bytes[..pcm_len(2)];
        assert_eq!(plain.len(), 44);
        assert!(!server::samples(plain, block, &mut main, Some(&mut side)));
        assert!(!server::samples(&bytes, block, &mut main, None));
    }

    #[cfg(any(target_os = "macos", windows))]
    #[test]
    fn parameter_frames_name_the_units_of_one_host_and_reject_damage() {
        let block = Block {
            generation: 9,
            sequence: 3,
            first_frame: 128,
            frames: 256,
        };
        let events = [
            ParameterEvent::new(0, 0, 1, 0.5),
            ParameterEvent::new(2, 7, u64::MAX, -1.5),
            ParameterEvent::new(1, 7, 2, 3.),
            ParameterEvent::new(2, 255, 4, 0.),
        ];
        let mut bytes = Vec::new();
        assert!(!write_parameters(&mut bytes, block, 3..4, &events));
        assert!(write_parameters(&mut bytes, block, 1..3, &events));
        assert_eq!(bytes.len(), 32 + 3 * 24);
        let mut read = Vec::new();
        assert!(server::parameters(&bytes, block, 2, &mut read));
        let local = events[1..].iter().map(|event| ParameterEvent {
            unit: event.unit - 1,
            ..*event
        });
        assert_eq!(read, local.collect::<Vec<_>>());
        assert_eq!(server::block(&bytes), Some(block));

        let damage = |at: usize, value: &[u8]| {
            let mut bytes = bytes.clone();
            bytes[at..at + value.len()].copy_from_slice(value);
            bytes
        };
        for damaged in [
            bytes[..bytes.len() - 1].to_vec(),
            bytes[..32].to_vec(),
            damage(28, &2_u32.to_le_bytes()),
            damage(32, &2_u32.to_le_bytes()),
            damage(36, &8_u32.to_le_bytes()),
            damage(32 + 2 * 24 + 4, &256_u32.to_le_bytes()),
            damage(48, &f64::NAN.to_le_bytes()),
        ] {
            assert!(!server::parameters(&damaged, block, 2, &mut read));
        }
    }

    #[test]
    fn au_instrument_midi_rejects_over_limit_and_malformed_events() {
        let block = Block {
            generation: 9,
            sequence: 3,
            first_frame: 128,
            frames: 2,
        };
        let mut bytes = vec![0; MAX_MIDI_BYTES];
        let first = midi_event(0, [0x90, 60, 100]);
        let last = midi_event(1, [0x8f, 60, 0]);
        let mut events = vec![last; 4097];
        validate_midi(block, &events[..4096]).unwrap();
        let written = write_midi(&mut bytes, block, &events[..4096]);
        assert_eq!(written.len(), 32 + 7 * 4096);
        assert_eq!(&written[28..32], &4096_u32.to_le_bytes());
        assert_eq!(&written[written.len() - 7..], &[1, 0, 0, 0, 0x8f, 60, 0]);
        assert!(matches!(
            validate_midi(block, &events),
            Err(Error::Invalid(_))
        ));

        events.truncate(2);
        for (one, two) in [
            (last, first),
            (first, midi_event(2, [0x80, 60, 0])),
            (first, midi_event(1, [0xc0, 60, 0])),
            (first, midi_event(1, [0x90, 128, 100])),
            (first, midi_event(1, [0xb0, 64, 128])),
        ] {
            events[0] = one;
            events[1] = two;
            assert!(matches!(
                validate_midi(block, &events),
                Err(Error::Invalid(_))
            ));
        }
    }

    #[test]
    fn au_instrument_truncated_stale_and_nonfinite_pcm_never_replace_output() {
        let block = Block {
            generation: 9,
            sequence: 3,
            first_frame: 128,
            frames: 2,
        };
        let mut bytes = [0; pcm_len(2)];
        let mut out = [0.25; 4];
        assert!(matches!(
            read_pcm(&bytes[..PCM_HEADER - 1], block, &mut out),
            Err(Error::Protocol(_))
        ));
        assert_eq!(out, [0.25; 4]);
        for (sent, data) in [
            (
                Block {
                    generation: 8,
                    ..block
                },
                [0., 1., 0., 1.],
            ),
            (
                Block {
                    sequence: 2,
                    ..block
                },
                [0., 1., 0., 1.],
            ),
            (block, [0., 1., f32::INFINITY, 1.]),
        ] {
            write_pcm(&mut bytes, sent, &data);
            assert!(matches!(
                read_pcm(&bytes, block, &mut out),
                Err(Error::Protocol(_))
            ));
            assert_eq!(out, [0.25; 4]);
        }
    }

    #[test]
    fn control_reply_must_match_the_pending_operation_and_id() {
        let response = br#"{"op":"reset","request_id":7,"result":null}"#;
        assert!(matches!(
            control_response::<()>(response, "reset", 8),
            Err(Error::Protocol(_))
        ));
        assert!(matches!(
            control_response::<()>(response, "close", 7),
            Err(Error::Protocol(_))
        ));
        let response = br#"{"op":"error","request_id":7,"error":{"code":"authorization","detail":"Authorization required"}}"#;
        assert!(matches!(
            control_response::<()>(response, "reset", 7),
            Err(Error::AwaitingAuthorization(_))
        ));
    }
}
