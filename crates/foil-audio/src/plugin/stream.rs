//! The byte stream to a host process: a socket pair for Audio Units, loopback TCP for CLAP.

#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::{
    io::{self, IoSlice, Read, Write},
    net::{Shutdown, TcpStream},
    time::Duration,
};

#[derive(Debug)]
pub(super) enum Stream {
    #[cfg(unix)]
    Unix(UnixStream),
    Tcp(TcpStream),
}

macro_rules! each {
    ($stream:expr, $socket:ident => $call:expr) => {
        match $stream {
            #[cfg(unix)]
            Stream::Unix($socket) => $call,
            Stream::Tcp($socket) => $call,
        }
    };
}

impl Stream {
    pub fn read(&self, bytes: &mut [u8]) -> io::Result<usize> {
        each!(self, socket => (&mut &*socket).read(bytes))
    }

    pub fn write_vectored(&self, parts: &[IoSlice<'_>]) -> io::Result<usize> {
        each!(self, socket => (&mut &*socket).write_vectored(parts))
    }

    pub fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        each!(self, socket => socket.set_read_timeout(timeout))
    }

    pub fn set_write_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        each!(self, socket => socket.set_write_timeout(timeout))
    }

    pub fn shutdown(&self) -> io::Result<()> {
        each!(self, socket => socket.shutdown(Shutdown::Both))
    }
}
