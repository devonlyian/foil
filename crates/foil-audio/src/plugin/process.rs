use std::{
    io::{self, ErrorKind},
    ops::Range,
    path::PathBuf,
    process::{Child, ExitStatus},
    sync::{Arc, Mutex, Weak},
    thread,
    time::{Duration, Instant},
};

use foil_project::session::routing::PluginKey;
use serde::{Serialize, de::DeserializeOwned};

use super::{
    Block, Error, InstrumentEvent, ParameterEvent, loopback,
    protocol::{self, Incoming, Request, Wire},
    stream::Stream,
};

pub(super) const PROTOCOL_VERSION: u32 = 6;
const REAP_GRACE: Duration = Duration::from_millis(150);

#[derive(Default)]
struct CancelState {
    cancelled: bool,
    sockets: Vec<Weak<Stream>>,
}

/// One-shot cancellation for host operations. It also interrupts an in-flight socket read/write.
#[derive(Clone, Default)]
pub struct Cancellation(Arc<Mutex<CancelState>>);

impl Cancellation {
    fn attach(&self, socket: &Arc<Stream>) -> Result<(), Error> {
        let mut state = self.0.lock().unwrap_or_else(|error| error.into_inner());
        if state.cancelled {
            return Err(Error::Cancelled);
        }
        state.sockets.retain(|socket| socket.strong_count() != 0);
        state.sockets.push(Arc::downgrade(socket));
        Ok(())
    }

    pub(crate) fn cancelled(&self) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .cancelled
    }

    pub fn cancel(&self) {
        let mut state = self.0.lock().unwrap_or_else(|error| error.into_inner());
        state.cancelled = true;
        for socket in state
            .sockets
            .drain(..)
            .filter_map(|socket| socket.upgrade())
        {
            shutdown(&socket);
        }
    }
}

fn shutdown(socket: &Stream) {
    if let Err(error) = socket.shutdown()
        && error.kind() != ErrorKind::NotConnected
    {
        eprintln!("Could not shut down the plug-in host socket: {error}");
    }
}

#[cfg(feature = "test-support")]
static TEST_HOST: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

#[cfg(feature = "test-support")]
pub fn set_test_host_executable(path: &std::path::Path) -> Result<(), crate::AudioError> {
    let path = path.canonicalize()?;
    if !path.is_file() {
        return Err(crate::AudioError::Plan(
            "The test plug-in host must be an executable file",
        ));
    }
    let installed = TEST_HOST.get_or_init(|| path.clone());
    if *installed != path {
        return Err(crate::AudioError::Plan(
            "The test plug-in host is already configured",
        ));
    }
    Ok(())
}

fn host_path() -> io::Result<PathBuf> {
    #[cfg(feature = "test-support")]
    if let Some(path) = TEST_HOST.get() {
        return Ok(path.clone());
    }
    std::env::current_exe()
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    // Owns stdin in the host process. No caller-supplied memory or preconditions.
    safe fn foil_au_run() -> i32;

    #[cfg(feature = "test-support")]
    fn foil_au_test_transport(
        json: *const u8,
        length: usize,
        rate_hz: f64,
        first_frame: f64,
        position: *mut super::AudioUnitPosition,
    ) -> bool;
}

#[cfg(all(feature = "test-support", target_os = "macos"))]
pub(super) fn probe_transport(
    json: &[u8],
    rate_hz: f64,
    first_frame: u64,
) -> Option<super::AudioUnitPosition> {
    let mut position = super::AudioUnitPosition::default();
    // SAFETY: the probe retains neither the borrowed JSON bytes nor the writable output.
    unsafe {
        foil_au_test_transport(
            json.as_ptr(),
            json.len(),
            rate_hz,
            first_frame as f64,
            &mut position,
        )
    }
    .then_some(position)
}

/// Runs only in the re-executed `foil-app`, on its main thread, before desktop startup.
#[cfg(not(target_os = "macos"))]
pub fn run_host() -> Result<(), String> {
    Err(Error::Unavailable.to_string())
}

/// Runs only in the re-executed `foil-app`, on its main thread, before desktop startup.
#[cfg(target_os = "macos")]
pub fn run_host() -> Result<(), String> {
    match foil_au_run() {
        0 => Ok(()),
        1 => Err("The Audio Unit host requires a connected private control socket on stdin".into()),
        _ => Err("The Audio Unit host rejected its initial protocol handshake".into()),
    }
}

/// The program that loads a plug-in format, and so how to reach it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HostKind {
    AudioUnit,
    Clap,
    Vst3,
}

impl HostKind {
    pub(super) fn of(key: &PluginKey) -> Option<Self> {
        match key {
            PluginKey::BuiltIn(_) => None,
            PluginKey::AudioUnit { .. } => Some(Self::AudioUnit),
            PluginKey::Clap { .. } => Some(Self::Clap),
            PluginKey::Vst3 { .. } => Some(Self::Vst3),
        }
    }

    /// Starts the host and returns its PCM and editor streams.
    fn start(self, cancel: Option<&Cancellation>) -> Result<(Child, [Stream; 2]), Error> {
        match self {
            #[cfg(target_os = "macos")]
            Self::AudioUnit => {
                use std::{
                    os::{fd::OwnedFd, unix::net::UnixStream},
                    process::{Command, Stdio},
                };

                let (pcm, child_pcm) = UnixStream::pair()?;
                let (editor, child_editor) = UnixStream::pair()?;
                let child = Command::new(host_path()?)
                    .arg("--foil-au-host")
                    .stdin(Stdio::from(OwnedFd::from(child_pcm)))
                    .stdout(Stdio::from(OwnedFd::from(child_editor)))
                    .stderr(Stdio::null())
                    .env_clear()
                    .current_dir("/")
                    .spawn()?;
                Ok((child, [Stream::Unix(pcm), Stream::Unix(editor)]))
            }
            #[cfg(not(target_os = "macos"))]
            Self::AudioUnit => Err(Error::Unavailable),
            Self::Clap => loopback::start(&host_path()?, "--foil-clap-host", cancel),
            Self::Vst3 => loopback::start(&host_path()?, "--foil-vst3-host", cancel),
        }
    }
}

pub(super) struct Connection {
    socket: Arc<Stream>,
    editor: Option<EditorConnection>,
    cancellation: Option<Cancellation>,
    child: Child,
    request_id: u64,
    io_buffer: Vec<u8>,
    parameter_buffer: Vec<u8>,
    /// Every block it renders carries a sidechain.
    sidechain: bool,
    closed: bool,
}

impl Connection {
    pub(super) fn spawn(
        host: HostKind,
        max_frames: u32,
        cancel: Option<&Cancellation>,
        instrument: bool,
        sidechain: bool,
    ) -> Result<Self, Error> {
        if cancel.is_some_and(Cancellation::cancelled) {
            return Err(Error::Cancelled);
        }
        let (child, streams) = host.start(cancel)?;
        let [socket, editor] = streams.map(Arc::new);
        let pcm_capacity = protocol::input_len(max_frames, sidechain);
        let io_capacity = if instrument {
            pcm_capacity.max(protocol::MAX_MIDI_BYTES)
        } else {
            pcm_capacity
        };
        let mut connection = Self {
            socket,
            editor: Some(EditorConnection {
                socket: editor,
                request_id: 0,
                closed: false,
            }),
            cancellation: cancel.cloned(),
            child,
            request_id: 0,
            io_buffer: vec![0; io_capacity],
            parameter_buffer: Vec::new(),
            sidechain,
            closed: false,
        };
        if let Some(cancel) = cancel {
            cancel.attach(&connection.socket)?;
            if let Some(editor) = &connection.editor {
                cancel.attach(&editor.socket)?;
            }
        }
        let version: u32 = connection.request("hello", PROTOCOL_VERSION)?;
        if version != PROTOCOL_VERSION {
            return Err(Error::Protocol("incompatible host version"));
        }
        Ok(connection)
    }

    pub(super) fn request<T: DeserializeOwned, P: Serialize>(
        &mut self,
        op: &'static str,
        args: P,
    ) -> Result<T, Error> {
        self.ensure_open()?;
        let result = request(&self.socket, &mut self.request_id, op, args);
        self.finish(result)
    }

    pub(super) fn take_editor(&mut self) -> Option<EditorConnection> {
        self.editor.take()
    }

    pub(super) fn adopt(
        &mut self,
        editor: &EditorConnection,
        lifetime: &Cancellation,
    ) -> Result<(), Error> {
        if let Some(preparation) = &self.cancellation {
            let mut state = preparation
                .0
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if state.cancelled {
                return Err(Error::Cancelled);
            }
            let pcm = Arc::downgrade(&self.socket);
            let editor = Arc::downgrade(&editor.socket);
            state
                .sockets
                .retain(|socket| !socket.ptr_eq(&pcm) && !socket.ptr_eq(&editor));
        }
        lifetime.attach(&self.socket)?;
        lifetime.attach(&editor.socket)?;
        self.cancellation = Some(lifetime.clone());
        Ok(())
    }

    /// Sends the values that change inside the block that is rendered next.
    pub(super) fn parameters(
        &mut self,
        block: Block,
        units: Range<usize>,
        events: &[ParameterEvent],
    ) -> Result<(), Error> {
        self.ensure_open()?;
        if !protocol::write_parameters(&mut self.parameter_buffer, block, units, events) {
            return Ok(());
        }
        let sent = Wire::new(&self.socket).send_parameters(&self.parameter_buffer);
        self.finish(sent.map_err(Error::Io))
    }

    pub(super) const fn is_keyed(&self) -> bool {
        self.sidechain
    }

    /// `side` is ignored unless the connection was spawned keyed.
    pub(super) fn pcm(
        &mut self,
        block: Block,
        input: &[f32],
        side: Option<&[f32]>,
        output: &mut [f32],
    ) -> Result<(), Error> {
        let keyed = self.sidechain;
        self.render(block, output, |wire, buffer| {
            let main = protocol::pcm_len(block.frames);
            let bytes = &mut buffer[..protocol::input_len(block.frames, keyed)];
            protocol::write_pcm(&mut bytes[..main], block, input);
            if keyed {
                protocol::write_side(&mut bytes[main..], side);
            }
            wire.send_pcm(bytes)?;
            Ok(())
        })
    }

    pub(super) fn midi(
        &mut self,
        block: Block,
        events: &[InstrumentEvent],
        output: &mut [f32],
    ) -> Result<(), Error> {
        self.render(block, output, |wire, buffer| {
            wire.send_midi(protocol::write_midi(buffer, block, events))?;
            Ok(())
        })
    }

    fn render(
        &mut self,
        block: Block,
        output: &mut [f32],
        send: impl FnOnce(&Wire<'_>, &mut [u8]) -> Result<(), Error>,
    ) -> Result<(), Error> {
        self.ensure_open()?;
        let result = (|| {
            let wire = Wire::new(&self.socket);
            send(&wire, &mut self.io_buffer)?;
            match wire.incoming(protocol::pcm_len(block.frames))? {
                Incoming::Pcm(length) => {
                    let bytes = &mut self.io_buffer[..length];
                    wire.read(bytes)?;
                    protocol::read_pcm(bytes, block, output)
                }
                Incoming::Control(length) => {
                    let mut reply = vec![0; length];
                    wire.read(&mut reply)?;
                    protocol::control_response::<()>(&reply, "pcm", 0)?;
                    Err(Error::Protocol("PCM response contained no audio"))
                }
            }
        })();
        self.finish(result)
    }

    pub(super) fn close(&mut self) -> Result<(), Error> {
        self.request::<(), _>("close", ())?;
        self.closed = true;
        shutdown(&self.socket);
        self.reap()?;
        Ok(())
    }

    fn ensure_open(&self) -> Result<(), Error> {
        if self
            .cancellation
            .as_ref()
            .is_some_and(Cancellation::cancelled)
        {
            return Err(Error::Cancelled);
        }
        if self.closed {
            return Err(Error::Disconnected("the host connection is closed".into()));
        }
        Ok(())
    }

    fn finish<T>(&mut self, result: Result<T, Error>) -> Result<T, Error> {
        let error = match result {
            Err(Error::Io(error)) => {
                self.closed = true;
                if self
                    .cancellation
                    .as_ref()
                    .is_some_and(Cancellation::cancelled)
                {
                    Error::Cancelled
                } else if matches!(error.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) {
                    Error::Timeout
                } else {
                    match wait_for_exit(&mut self.child) {
                        Ok(Some(status)) => {
                            exit_error(status, self.request_id == 1, error.to_string())
                        }
                        Ok(None) => Error::Disconnected(error.to_string()),
                        Err(wait_error) => Error::Io(wait_error),
                    }
                }
            }
            Err(error @ Error::Protocol(_)) => {
                self.closed = true;
                error
            }
            other => return other,
        };
        shutdown(&self.socket);
        if let Err(reap_error) = self.reap() {
            eprintln!("Could not reap the plug-in host: {reap_error}");
        }
        Err(error)
    }

    fn reap(&mut self) -> io::Result<()> {
        if wait_for_exit(&mut self.child)?.is_none() {
            self.child.kill()?;
            self.child.wait()?;
        }
        Ok(())
    }

    #[cfg(feature = "test-support")]
    pub(super) fn kill_for_test(&mut self) -> Result<(), Error> {
        self.child.kill()?;
        self.child.wait()?;
        Ok(())
    }
}

// The editor has its own ordered request stream, but never owns or reaps the PCM child.
pub(super) struct EditorConnection {
    socket: Arc<Stream>,
    request_id: u64,
    closed: bool,
}

impl EditorConnection {
    pub(super) fn request<T: DeserializeOwned, P: Serialize>(
        &mut self,
        op: &'static str,
        args: P,
    ) -> Result<T, Error> {
        if self.closed {
            return Err(Error::Disconnected(
                "the editor connection is closed".into(),
            ));
        }
        match request(&self.socket, &mut self.request_id, op, args) {
            Err(Error::Io(error)) => {
                self.closed = true;
                shutdown(&self.socket);
                if matches!(error.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) {
                    Err(Error::Timeout)
                } else {
                    Err(Error::Disconnected(error.to_string()))
                }
            }
            Err(error @ Error::Protocol(_)) => {
                self.closed = true;
                shutdown(&self.socket);
                Err(error)
            }
            result => result,
        }
    }
}

fn request<T: DeserializeOwned, P: Serialize>(
    socket: &Stream,
    sequence: &mut u64,
    op: &'static str,
    args: P,
) -> Result<T, Error> {
    let request_id = sequence
        .checked_add(1)
        .ok_or(Error::Protocol("request ID exhausted"))?;
    let bytes = protocol::control_bytes(Request {
        op,
        request_id,
        args,
    })?;
    *sequence = request_id;
    let wire = Wire::new(socket);
    wire.send_control(&bytes)?;
    let Incoming::Control(length) = wire.incoming(0)? else {
        return Err(Error::Protocol("expected control response"));
    };
    let mut reply = vec![0; length];
    wire.read(&mut reply)?;
    protocol::control_response(&reply, op, request_id)
}

/// A host that refuses its first request exits with code 2, which is not a crash.
pub(super) fn exit_error(status: ExitStatus, greeting: bool, detail: String) -> Error {
    if status.success() || greeting && status.code() == Some(2) {
        Error::Disconnected(detail)
    } else {
        Error::Crash(status.to_string())
    }
}

fn wait_for_exit(child: &mut Child) -> io::Result<Option<ExitStatus>> {
    let deadline = Instant::now() + REAP_GRACE;
    loop {
        let status = child.try_wait()?;
        if status.is_some() || Instant::now() >= deadline {
            return Ok(status);
        }
        thread::sleep(Duration::from_millis(2));
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        shutdown(&self.socket);
        if let Err(error) = self.reap() {
            eprintln!("Could not reap the plug-in host: {error}");
        }
    }
}
