//! Starts a host that connects back over 127.0.0.1. Windows has no socket pair to inherit, and
//! both systems use this path so that the one checked on macOS is the one Windows runs.

use std::{
    ffi::OsString,
    io::{self, ErrorKind, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};

use super::{Cancellation, Error, process::exit_error, protocol::TIMEOUT, stream::Stream};

const TOKEN_BYTES: usize = 32;
/// Token, then one byte naming the stream: 0 for PCM, 1 for the editor.
const GREETING_BYTES: usize = TOKEN_BYTES + 1;
const GREETING_TIMEOUT: Duration = Duration::from_secs(1);
/// How long after its exit a host's last bytes may still arrive. Loopback delivers them after the
/// host's own calls return, normally within a fraction of a millisecond.
const DELIVERY_TIMEOUT: Duration = Duration::from_millis(100);
const MAX_WAITING: usize = 16;

#[cfg(not(windows))]
const ENVIRONMENT: &[&str] = &["HOME", "USER", "LOGNAME", "TMPDIR", "PATH", "LANG"];
#[cfg(windows)]
const ENVIRONMENT: &[&str] = &[
    "SystemRoot",
    "SystemDrive",
    "windir",
    "TEMP",
    "TMP",
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
    "ProgramData",
    "ProgramFiles",
    "ProgramFiles(x86)",
    "ProgramW6432",
    "CommonProgramFiles",
    "CommonProgramFiles(x86)",
    "CommonProgramW6432",
    "PUBLIC",
    "USERNAME",
    "PATH",
    "PATHEXT",
    "ComSpec",
    "NUMBER_OF_PROCESSORS",
    "PROCESSOR_ARCHITECTURE",
    "OS",
    "HOMEDRIVE",
    "HOMEPATH",
];

fn environment() -> impl Iterator<Item = (&'static str, OsString)> {
    ENVIRONMENT
        .iter()
        .filter_map(|&name| Some((name, std::env::var_os(name)?)))
}

fn working_folder() -> PathBuf {
    if cfg!(windows) {
        std::env::temp_dir()
    } else {
        "/".into()
    }
}

pub(super) fn start(
    host: &Path,
    role: &str,
    cancel: Option<&Cancellation>,
) -> Result<(Child, [Stream; 2]), Error> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let port = listener.local_addr()?.port();
    let mut token = [0; TOKEN_BYTES];
    getrandom::fill(&mut token).map_err(io::Error::other)?;
    let mut command = Command::new(host);
    command
        .arg(role)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env_clear()
        .envs(environment())
        .current_dir(working_folder());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command.spawn()?;
    let connected = (|| {
        if let Some(mut stdin) = child.stdin.take() {
            let greeting = [&port.to_le_bytes()[..], &token].concat();
            match stdin.write_all(&greeting) {
                // The host is already gone; its exit status below says why.
                Err(error) if error.kind() == ErrorKind::BrokenPipe => {}
                result => result?,
            }
        }
        accept(&listener, &token, || child.try_wait(), cancel)
    })();
    match connected {
        Ok(streams) => Ok((child, streams.map(Stream::Tcp))),
        Err(error) => {
            if let Err(reap) = child.kill().and_then(|()| child.wait()) {
                eprintln!("Could not reap the plug-in host: {reap}");
            }
            Err(error)
        }
    }
}

/// Reads the greeting from standard input and connects the host's PCM and editor streams.
#[cfg(any(target_os = "macos", windows))]
pub(super) fn connect(greeting: &mut impl Read) -> io::Result<[TcpStream; 2]> {
    let mut port = [0; 2];
    let mut token = [0; TOKEN_BYTES];
    greeting.read_exact(&mut port)?;
    greeting.read_exact(&mut token)?;
    let open = |role: u8| {
        let mut socket = TcpStream::connect((Ipv4Addr::LOCALHOST, u16::from_le_bytes(port)))?;
        socket.set_nodelay(true)?;
        socket.write_all(&[&token[..], &[role]].concat())?;
        Ok::<_, io::Error>(socket)
    };
    Ok([open(0)?, open(1)?])
}

struct Waiting {
    socket: TcpStream,
    since: Instant,
    greeting: [u8; GREETING_BYTES],
    length: usize,
}

enum Greeting {
    Partial,
    Refused,
    Role(usize),
}

impl Waiting {
    fn read(&mut self, token: &[u8; TOKEN_BYTES]) -> Greeting {
        while self.length < GREETING_BYTES {
            match self.socket.read(&mut self.greeting[self.length..]) {
                Ok(0) => return Greeting::Refused,
                Ok(count) => self.length += count,
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error)
                    if error.kind() == ErrorKind::WouldBlock
                        && self.since.elapsed() < GREETING_TIMEOUT =>
                {
                    return Greeting::Partial;
                }
                Err(_) => return Greeting::Refused,
            }
        }
        let (sent, role) = self.greeting.split_at(TOKEN_BYTES);
        let difference = sent.iter().zip(token).fold(0, |all, (a, b)| all | (a ^ b));
        match role[0] {
            role @ 0..=1 if difference == 0 => Greeting::Role(role.into()),
            _ => Greeting::Refused,
        }
    }
}

/// Waits for both streams of the host that knows `token`. Any local program can reach the port,
/// so another connection is dropped and never delays or fails the real one.
pub(super) fn accept(
    listener: &TcpListener,
    token: &[u8; TOKEN_BYTES],
    mut exited: impl FnMut() -> io::Result<Option<ExitStatus>>,
    cancel: Option<&Cancellation>,
) -> Result<[TcpStream; 2], Error> {
    listener.set_nonblocking(true)?;
    let deadline = Instant::now() + TIMEOUT;
    let mut waiting = Vec::<Waiting>::new();
    let mut streams = [None, None];
    let mut ended = None;
    loop {
        if cancel.is_some_and(Cancellation::cancelled) {
            return Err(Error::Cancelled);
        }
        if let Some(status) = exited()? {
            ended.get_or_insert((status, Instant::now() + DELIVERY_TIMEOUT));
        }
        // Decided before reading, so that a last look always follows the wait.
        let gone = ended.filter(|&(_, until)| Instant::now() >= until);
        while waiting.len() < MAX_WAITING {
            match listener.accept() {
                Ok((socket, _)) => {
                    socket.set_nonblocking(true)?;
                    waiting.push(Waiting {
                        socket,
                        since: Instant::now(),
                        greeting: [0; GREETING_BYTES],
                        length: 0,
                    });
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error)
                    if matches!(
                        error.kind(),
                        ErrorKind::Interrupted
                            | ErrorKind::ConnectionAborted
                            | ErrorKind::ConnectionReset
                    ) => {}
                Err(error) => return Err(error.into()),
            }
        }
        let mut index = 0;
        while index < waiting.len() {
            match waiting[index].read(token) {
                Greeting::Partial => index += 1,
                Greeting::Refused => {
                    waiting.swap_remove(index);
                }
                Greeting::Role(role) => {
                    let socket = waiting.swap_remove(index).socket;
                    socket.set_nonblocking(false)?;
                    socket.set_nodelay(true)?;
                    streams[role].get_or_insert(socket);
                }
            }
        }
        streams = match streams {
            [Some(pcm), Some(editor)] => return Ok([pcm, editor]),
            partial => partial,
        };
        if let Some((status, _)) = gone {
            let detail = "the host exited before connecting";
            return Err(exit_error(status, true, detail.into()));
        }
        if ended.is_none() && Instant::now() >= deadline {
            return Err(Error::Timeout);
        }
        thread::sleep(Duration::from_millis(1));
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::os::unix::process::ExitStatusExt;
    #[cfg(windows)]
    use std::os::windows::process::ExitStatusExt;

    use super::*;

    const TOKEN: [u8; TOKEN_BYTES] = [7; TOKEN_BYTES];

    fn listen() -> (TcpListener, impl Fn(&[u8]) -> TcpStream) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = listener.local_addr().unwrap();
        (listener, move |greeting: &[u8]| {
            let mut socket = TcpStream::connect(address).unwrap();
            socket.write_all(greeting).unwrap();
            socket
        })
    }

    fn greeting(token: [u8; TOKEN_BYTES], role: u8) -> Vec<u8> {
        [&token[..], &[role]].concat()
    }

    fn exit(code: i32) -> ExitStatus {
        #[cfg(unix)]
        return ExitStatus::from_raw(code << 8);
        #[cfg(windows)]
        ExitStatus::from_raw(code as u32)
    }

    #[test]
    fn only_the_started_host_is_connected_whatever_else_reaches_the_port() {
        let (listener, connect) = listen();
        let mut stranger = connect(&greeting([8; TOKEN_BYTES], 0));
        let _unknown_role = connect(&greeting(TOKEN, 2));
        let _silent = connect(&TOKEN[..5]);
        // The host's two connections may arrive in either order.
        let mut editor = connect(&greeting(TOKEN, 1));
        let mut pcm = connect(&greeting(TOKEN, 0));
        let start = Instant::now();
        let [mut host_pcm, mut host_editor] = accept(&listener, &TOKEN, || Ok(None), None).unwrap();
        assert!(start.elapsed() < GREETING_TIMEOUT);

        let mut byte = [0];
        pcm.write_all(b"p").unwrap();
        editor.write_all(b"e").unwrap();
        host_pcm.read_exact(&mut byte).unwrap();
        assert_eq!(&byte, b"p");
        host_editor.read_exact(&mut byte).unwrap();
        assert_eq!(&byte, b"e");
        assert!(matches!(stranger.read(&mut byte), Ok(0) | Err(_)));
    }

    #[test]
    fn silent_strangers_cannot_fill_every_place() {
        let (listener, connect) = listen();
        let _silent: Vec<_> = (0..MAX_WAITING).map(|_| connect(&[])).collect();
        let _host = [connect(&greeting(TOKEN, 0)), connect(&greeting(TOKEN, 1))];
        accept(&listener, &TOKEN, || Ok(None), None).unwrap();
    }

    #[test]
    fn an_early_exit_or_cancellation_ends_the_wait_soon() {
        let (listener, connect) = listen();
        let _one_stream = connect(&greeting(TOKEN, 0));
        let start = Instant::now();
        let ended = |status| accept(&listener, &TOKEN, || Ok(status), None).unwrap_err();
        assert!(matches!(ended(Some(exit(1))), Error::Crash(_)));
        assert!(matches!(ended(Some(exit(0))), Error::Disconnected(_)));
        assert!(matches!(ended(Some(exit(2))), Error::Disconnected(_)));

        let cancel = Cancellation::default();
        let mut polls = 0;
        let cancelled = accept(
            &listener,
            &TOKEN,
            || {
                polls += 1;
                if polls == 3 {
                    cancel.cancel();
                }
                Ok(None)
            },
            Some(&cancel),
        );
        assert!(matches!(cancelled, Err(Error::Cancelled)));
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn streams_that_arrive_before_an_exit_are_kept() {
        let (listener, connect) = listen();
        let _host = [connect(&greeting(TOKEN, 0)), connect(&greeting(TOKEN, 1))];
        accept(&listener, &TOKEN, || Ok(Some(exit(1))), None).unwrap();
    }

    #[test]
    fn streams_still_on_their_way_at_an_exit_are_kept() {
        let (listener, connect) = listen();
        let mut host = Vec::new();
        let mut polls = 0;
        let exited = || {
            polls += 1;
            // The exit has been seen twice by now.
            if polls == 3 {
                host.extend([0, 1].map(|role| connect(&greeting(TOKEN, role))));
            }
            Ok(Some(exit(1)))
        };
        accept(&listener, &TOKEN, exited, None).unwrap();
    }
}
