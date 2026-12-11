//! Reads guest memory through DOSBox Staging's web server API.
//!
//! Staging 0.83 serves `GET /api/v1/memory/<addr>/<len>` when its conf has
//! `[webserver] webserver_enabled = on`. Unlike [`crate::mem::ProcessReader`]
//! this needs no ptrace permission, so it reads a DOSBox that Squire did not
//! start.

use std::io::{self, Read};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use ureq::Agent;

use crate::Error;
use crate::mem::Reader;

/// How long one whole request may take. The server is local, and a mebibyte
/// comes back in a few milliseconds.
const TIMEOUT: Duration = Duration::from_secs(2);

/// The most of an error body read.
const MAX_ERROR_BODY: u64 = 64 * 1024;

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
    agent: Agent,
    /// Whether the server answered once. A refused connection before that is
    /// a DOSBox still starting, and after it is a DOSBox that exited.
    answered: AtomicBool,
}

impl HttpReader {
    /// A reader for the server at `server`, such as `127.0.0.1:8086`, the
    /// Staging default.
    pub fn new(server: SocketAddr) -> Self {
        let agent = Agent::config_builder()
            .timeout_global(Some(TIMEOUT))
            .http_status_as_error(false)
            // A 3xx comes back as a status error, so no read leaves the
            // configured server.
            .max_redirects(0)
            // An `http_proxy` from the environment would get every read.
            .proxy(None)
            // Every read connects again, so a DOSBox that exited refuses the
            // connection instead of failing a pooled one.
            .max_idle_connections(0)
            .build()
            .into();
        HttpReader {
            server,
            agent,
            answered: AtomicBool::new(false),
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
}

impl Reader for HttpReader {
    fn read(&self, addr: usize, buf: &mut [u8]) -> Result<(), Error> {
        if buf.is_empty() {
            return Ok(());
        }
        let want = buf.len();
        let url = format!("http://{}/api/v1/memory/{addr:#x}/{want:#x}", self.server);
        let fail = |problem: String| Error::Http {
            url: url.clone(),
            problem,
        };

        let mut response = match self.agent.get(&url).header("Host", self.host()).call() {
            Ok(response) => response,
            Err(ureq::Error::Io(e)) if e.kind() == io::ErrorKind::ConnectionRefused => {
                return Err(if self.answered.load(Ordering::Relaxed) {
                    Error::EmulatorGone {
                        server: self.server.to_string(),
                    }
                } else {
                    Error::Unmapped { addr }
                });
            }
            Err(e) => return Err(fail(e.to_string())),
        };
        self.answered.store(true, Ordering::Relaxed);
        let status = response.status().as_u16();
        let body = response.body_mut();

        if status == 200 {
            if let Some(length) = body.content_length()
                && length > want as u64
            {
                return Err(fail(format!("{length} bytes came back for {want} asked")));
            }
            let bytes = body
                .with_config()
                .limit(want as u64)
                .read_to_vec()
                .map_err(|e| fail(e.to_string()))?;
            if bytes.len() != want {
                return Err(fail(format!(
                    "{} bytes came back for {want} asked",
                    bytes.len()
                )));
            }
            buf.copy_from_slice(&bytes);
            return Ok(());
        }

        let mut text = Vec::new();
        body.with_config()
            .reader()
            .take(MAX_ERROR_BODY)
            .read_to_end(&mut text)
            .map_err(|e| fail(format!("status {status}, and its body: {e}")))?;
        let text = String::from_utf8_lossy(&text);
        if status == 500 && UNREADABLE.iter().any(|words| text.contains(words)) {
            return Err(Error::Unmapped { addr });
        }
        Err(fail(format!("status {status}: {}", text.trim())))
    }
}
