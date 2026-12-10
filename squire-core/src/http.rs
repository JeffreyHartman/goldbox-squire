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

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

use crate::mem::Reader;
use crate::Error;

/// How long a connect or a read may take before the read fails. The server is
/// local, and a mebibyte comes back in a few milliseconds.
const TIMEOUT: Duration = Duration::from_secs(2);

/// What Staging 0.83.1 says, with status 500, for a range past guest memory.
const PAST_THE_END: &str = "exceeds emulated memory size";

/// Reads guest memory from a DOSBox Staging web server.
#[derive(Debug, Clone)]
pub struct HttpReader {
    server: SocketAddr,
}

impl HttpReader {
    /// A reader for the server at `server`, such as `127.0.0.1:8080`, the
    /// Staging default.
    pub fn new(server: SocketAddr) -> Self {
        HttpReader { server }
    }

    fn fail(&self, path: &str, problem: impl Into<String>) -> Error {
        Error::Http {
            url: format!("http://{}{path}", self.server),
            problem: problem.into(),
        }
    }

    /// Sends one `GET` and returns the status code and the body.
    fn get(&self, path: &str) -> Result<(u16, Vec<u8>), Error> {
        let io = |e: std::io::Error| self.fail(path, e.to_string());

        let mut stream = TcpStream::connect_timeout(&self.server, TIMEOUT).map_err(io)?;
        stream.set_read_timeout(Some(TIMEOUT)).map_err(io)?;
        stream.set_write_timeout(Some(TIMEOUT)).map_err(io)?;
        write!(
            stream,
            "GET {path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
            self.server
        )
        .map_err(io)?;

        let mut reply = BufReader::new(stream);
        let mut status_line = String::new();
        reply.read_line(&mut status_line).map_err(io)?;
        let status: u16 = status_line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| self.fail(path, format!("no status in {status_line:?}")))?;

        let mut length = None;
        loop {
            let mut header = String::new();
            if reply.read_line(&mut header).map_err(io)? == 0 {
                return Err(self.fail(path, "the connection closed inside the headers"));
            }
            let header = header.trim_end();
            if header.is_empty() {
                break;
            }
            if let Some((name, value)) = header.split_once(':') {
                if name.eq_ignore_ascii_case("content-length") {
                    length = value.trim().parse::<usize>().ok();
                }
            }
        }
        let length = length.ok_or_else(|| self.fail(path, "the reply has no Content-Length"))?;

        let mut body = vec![0u8; length];
        reply.read_exact(&mut body).map_err(io)?;
        Ok((status, body))
    }
}

impl Reader for HttpReader {
    fn read(&self, addr: usize, buf: &mut [u8]) -> Result<(), Error> {
        if buf.is_empty() {
            return Ok(());
        }
        let path = format!("/api/v1/memory/{addr:#x}/{:#x}", buf.len());
        let (status, body) = self.get(&path)?;
        match status {
            200 if body.len() == buf.len() => {
                buf.copy_from_slice(&body);
                Ok(())
            }
            200 => Err(self.fail(
                &path,
                format!("{} bytes came back for {} asked", body.len(), buf.len()),
            )),
            500 if String::from_utf8_lossy(&body).contains(PAST_THE_END) => {
                Err(Error::Unmapped { addr })
            }
            _ => Err(self.fail(
                &path,
                format!("status {status}: {}", String::from_utf8_lossy(&body).trim()),
            )),
        }
    }
}
