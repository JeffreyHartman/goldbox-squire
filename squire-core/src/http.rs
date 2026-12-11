//! Reads guest memory through DOSBox Staging's web server API.
//!
//! Staging 0.83 serves `GET /api/v1/memory/<addr>/<len>` when its conf has
//! `[webserver] webserver_enabled = on`. Unlike [`crate::mem::ProcessReader`]
//! this needs no ptrace permission, so it reads a DOSBox that Squire did not
//! start.
//!
//! The client is plain HTTP/1.1 over a `TcpStream`, one connection per read,
//! for a body that states its `Content-Length`. That is all the Staging server
//! sends for this route.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::Error;
use crate::mem::Reader;

/// How long one whole request may take. The server is local, and a mebibyte
/// comes back in a few milliseconds.
const TIMEOUT: Duration = Duration::from_secs(2);

/// The longest status or header line, and the most of an error body, read.
const MAX_LINE: u64 = 8 * 1024;
const MAX_ERROR_BODY: usize = 64 * 1024;

/// Staging 0.83.1's words, with status 500, for a read it cannot serve now or
/// at that address. Each means the bytes cannot be read, not that the API
/// failed.
const UNREADABLE: [&str; 3] = [
    // A range past guest memory.
    "exceeds emulated memory size",
    // An address past what the API parses.
    "(out of range)",
    // The emulation thread did not take the request within 250 ms, as while
    // DOSBox is paused.
    "Failed to execute command: timeout",
];

/// Reads guest memory from a DOSBox Staging web server.
#[derive(Debug)]
pub struct HttpReader {
    server: SocketAddr,
    /// Whether the server answered once. A refused connection before that is
    /// a DOSBox still starting, and after it is a DOSBox that exited.
    answered: AtomicBool,
}

impl HttpReader {
    /// A reader for the server at `server`, such as `127.0.0.1:8086`, the
    /// Staging default.
    pub fn new(server: SocketAddr) -> Self {
        HttpReader {
            server,
            answered: AtomicBool::new(false),
        }
    }

    fn fail(&self, path: &str, problem: impl Into<String>) -> Error {
        Error::Http {
            url: format!("http://{}{path}", self.server),
            problem: problem.into(),
        }
    }

    /// Staging answers 403 to a `Host` that is neither its bind address nor
    /// `localhost`, and a server bound to `0.0.0.0` is reached at a loopback
    /// address.
    fn host(&self) -> String {
        if self.server.ip().is_loopback() {
            format!("localhost:{}", self.server.port())
        } else {
            self.server.to_string()
        }
    }

    /// Sends one `GET` and returns the status code and the body. A `200`
    /// body longer than `want` is refused before it is read.
    fn get(&self, addr: usize, path: &str, want: usize) -> Result<(u16, Vec<u8>), Error> {
        let io = |e: io::Error| self.fail(path, e.to_string());
        let deadline = Instant::now() + TIMEOUT;

        let mut stream = match TcpStream::connect_timeout(&self.server, TIMEOUT) {
            Ok(stream) => stream,
            Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => {
                return Err(if self.answered.load(Ordering::Relaxed) {
                    Error::EmulatorGone {
                        server: self.server.to_string(),
                    }
                } else {
                    Error::Unmapped { addr }
                });
            }
            Err(e) => return Err(io(e)),
        };
        stream.set_write_timeout(Some(TIMEOUT)).map_err(io)?;
        write!(
            stream,
            "GET {path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
            self.host()
        )
        .map_err(io)?;

        let mut reply = BufReader::new(Deadline { stream, deadline });
        let status_line = read_line(&mut reply).map_err(io)?;
        let status: u16 = status_line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| self.fail(path, format!("no status in {status_line:?}")))?;
        self.answered.store(true, Ordering::Relaxed);

        let mut length = None;
        loop {
            let header = read_line(&mut reply).map_err(io)?;
            if header.is_empty() {
                break;
            }
            if let Some((name, value)) = header.split_once(':')
                && name.eq_ignore_ascii_case("content-length")
            {
                length =
                    Some(value.trim().parse::<u64>().map_err(|_| {
                        self.fail(path, format!("Content-Length {:?}", value.trim()))
                    })?);
            }
        }
        let length = length.ok_or_else(|| self.fail(path, "the reply has no Content-Length"))?;

        let keep = if status == 200 {
            if length > want as u64 {
                return Err(self.fail(path, format!("{length} bytes came back for {want} asked")));
            }
            length as usize
        } else {
            length.min(MAX_ERROR_BODY as u64) as usize
        };
        let mut body = vec![0u8; keep];
        reply.read_exact(&mut body).map_err(io)?;
        Ok((status, body))
    }
}

/// Reads one line without its line ending, and fails on a line longer than
/// `MAX_LINE` or on a connection closed before the line ended.
fn read_line(reply: &mut impl BufRead) -> io::Result<String> {
    let mut line = Vec::new();
    reply.take(MAX_LINE).read_until(b'\n', &mut line)?;
    if line.last() != Some(&b'\n') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "a header line was cut off or too long",
        ));
    }
    Ok(String::from_utf8_lossy(&line).trim_end().to_string())
}

/// A stream whose reads fail once one deadline passes, however the server
/// spaces its bytes.
struct Deadline {
    stream: TcpStream,
    deadline: Instant,
}

impl Read for Deadline {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("no whole reply within {TIMEOUT:?}"),
            ));
        }
        self.stream.set_read_timeout(Some(left))?;
        self.stream.read(buf)
    }
}

impl Reader for HttpReader {
    fn read(&self, addr: usize, buf: &mut [u8]) -> Result<(), Error> {
        if buf.is_empty() {
            return Ok(());
        }
        let path = format!("/api/v1/memory/{addr:#x}/{:#x}", buf.len());
        let (status, body) = self.get(addr, &path, buf.len())?;
        match status {
            200 if body.len() == buf.len() => {
                buf.copy_from_slice(&body);
                Ok(())
            }
            200 => Err(self.fail(
                &path,
                format!("{} bytes came back for {} asked", body.len(), buf.len()),
            )),
            500 if UNREADABLE
                .iter()
                .any(|words| String::from_utf8_lossy(&body).contains(words)) =>
            {
                Err(Error::Unmapped { addr })
            }
            _ => Err(self.fail(
                &path,
                format!("status {status}: {}", String::from_utf8_lossy(&body).trim()),
            )),
        }
    }
}
