//! Tests for `HttpReader` through the `Reader` interface, against a fake
//! DOSBox Staging web server on a local socket.

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::mpsc;
use std::thread;

use squire_core::Error;
use squire_core::http::HttpReader;
use squire_core::mem::Reader;

/// Serves one canned response, then stops listening. Sends back the request
/// line and the headers it got, one per line.
fn serve_once(response: Vec<u8>) -> (SocketAddr, mpsc::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        drop(listener);
        let mut lines = BufReader::new(stream.try_clone().unwrap());
        let mut head = String::new();
        loop {
            let mut line = String::new();
            lines.read_line(&mut line).unwrap();
            if line == "\r\n" || line.is_empty() {
                break;
            }
            head.push_str(line.trim_end());
            head.push('\n');
        }
        // A test that does not check the request has dropped the receiver.
        let _ = tx.send(head);
        let mut stream = stream;
        // A client that gave up early has closed the socket.
        let _ = stream.write_all(&response);
    });
    (addr, rx)
}

/// A local address with nothing listening on it.
fn closed_port() -> SocketAddr {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
}

fn status_500(body: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 500 Internal Server Error\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

fn ok(body: &[u8]) -> Vec<u8> {
    let mut r = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/octet-stream\r\n\r\n",
        body.len()
    )
    .into_bytes();
    r.extend_from_slice(body);
    r
}

/// The answer DOSBox Staging 0.83.1 gives for a range past guest memory.
fn past_the_end(addr: usize, len: usize) -> Vec<u8> {
    let body = format!(
        "{{\n  \"error\": \"Address range 0x{addr} + {len} exceeds emulated memory size (16777216 bytes)\"\n}}"
    );
    format!(
        "HTTP/1.1 500 Internal Server Error\r\nConnection: close\r\nContent-Length: {}\r\nContent-Type: application/json\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

#[test]
fn reads_guest_memory_at_the_address_asked_for() {
    let (addr, request) = serve_once(ok(b"\x80\x02"));
    let reader = HttpReader::new(addr);

    let mut buf = [0u8; 2];
    reader.read(0x413, &mut buf).unwrap();

    assert_eq!(buf, [0x80, 0x02]);
    assert_eq!(
        request.recv().unwrap().lines().next().unwrap(),
        "GET /api/v1/memory/0x413/0x2 HTTP/1.1"
    );
}

#[test]
fn names_a_loopback_server_localhost_because_staging_refuses_other_hosts() {
    let (addr, request) = serve_once(ok(b"\x00"));
    let reader = HttpReader::new(addr);

    reader.read(0x400, &mut [0u8; 1]).unwrap();

    let head = request.recv().unwrap().to_ascii_lowercase();
    assert!(
        head.lines()
            .any(|l| l == format!("host: localhost:{}", addr.port())),
        "got {head}"
    );
}

#[test]
fn a_range_past_guest_memory_is_unmapped() {
    let (addr, _) = serve_once(past_the_end(0xFFFFF0, 32));
    let reader = HttpReader::new(addr);

    let mut buf = [0u8; 32];
    let result = reader.read(0xFF_FFF0, &mut buf);

    assert!(
        matches!(result, Err(Error::Unmapped { addr: 0xFF_FFF0 })),
        "got {result:?}"
    );
}

#[test]
fn a_body_shorter_than_asked_for_is_an_error_not_a_short_buffer() {
    let (addr, _) = serve_once(ok(b"\x01\x02"));
    let reader = HttpReader::new(addr);

    let mut buf = [0xAAu8; 4];
    let result = reader.read(0x400, &mut buf);

    assert!(
        matches!(&result, Err(Error::Http { problem, .. }) if problem.contains("2 bytes came back")),
        "got {result:?}"
    );
}

#[test]
fn a_connection_closed_before_the_whole_body_is_an_error() {
    // The header promises four bytes, and the server hangs up after two.
    let (addr, _) = serve_once(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\n\x01\x02".to_vec());
    let reader = HttpReader::new(addr);

    let mut buf = [0u8; 4];
    let result = reader.read(0x400, &mut buf);

    assert!(matches!(result, Err(Error::Http { .. })), "got {result:?}");
    assert_eq!(buf, [0u8; 4], "a failed read left bytes in the buffer");
}

#[test]
fn any_other_server_error_is_an_error_and_not_a_stale_anchor() {
    let (addr, _) = serve_once(
        b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 5\r\n\r\nboom!".to_vec(),
    );
    let reader = HttpReader::new(addr);

    let mut buf = [0u8; 4];
    let result = reader.read(0x400, &mut buf);

    assert!(
        matches!(&result, Err(Error::Http { problem, .. }) if problem == "status 500: boom!"),
        "got {result:?}"
    );
}

#[test]
fn a_server_that_has_not_started_yet_has_no_guest_memory_yet() {
    // DOSBox opens the port a moment after it starts.
    let reader = HttpReader::new(closed_port());

    let mut buf = [0u8; 4];
    let result = reader.read(0x400, &mut buf);

    assert!(
        matches!(result, Err(Error::Unmapped { addr: 0x400 })),
        "got {result:?}"
    );
}

#[test]
fn a_server_that_stops_answering_after_it_answered_means_the_emulator_is_gone() {
    let (addr, _) = serve_once(ok(b"\x00"));
    let reader = HttpReader::new(addr);
    reader.read(0x400, &mut [0u8; 1]).unwrap();

    let result = reader.read(0x400, &mut [0u8; 1]);

    assert!(
        matches!(result, Err(Error::EmulatorGone { .. })),
        "got {result:?}"
    );
}

#[test]
fn a_paused_emulator_cannot_be_read_for_now() {
    // Staging answers this after 250 ms when the emulation thread does not
    // take the request, as while the user pauses DOSBox.
    let (addr, _) = serve_once(status_500(
        "{\n  \"error\": \"Failed to execute command: timeout\"\n}",
    ));
    let reader = HttpReader::new(addr);

    let result = reader.read(0x400, &mut [0u8; 4]);

    assert!(
        matches!(result, Err(Error::Unmapped { addr: 0x400 })),
        "got {result:?}"
    );
}

#[test]
fn an_address_too_large_for_the_server_is_unmapped() {
    let (addr, _) = serve_once(status_500(
        "{\n  \"error\": \"Invalid argument for offset 0x100000000 (out of range)\"\n}",
    ));
    let reader = HttpReader::new(addr);

    let result = reader.read(0x1_0000_0000, &mut [0u8; 4]);

    assert!(
        matches!(result, Err(Error::Unmapped { .. })),
        "got {result:?}"
    );
}

#[test]
fn a_reply_longer_than_the_read_is_refused_before_anything_is_allocated() {
    let (addr, _) =
        serve_once(b"HTTP/1.1 200 OK\r\nContent-Length: 18446744073709551615\r\n\r\n\x01".to_vec());
    let reader = HttpReader::new(addr);

    let result = reader.read(0x400, &mut [0u8; 4]);

    assert!(
        matches!(&result, Err(Error::Http { problem, .. }) if problem.contains("18446744073709551615")),
        "got {result:?}"
    );
}

#[test]
fn a_huge_error_body_is_read_only_in_part() {
    let (addr, _) = serve_once(
        b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 18446744073709551615\r\n\r\nboom!"
            .to_vec(),
    );
    let reader = HttpReader::new(addr);

    let result = reader.read(0x400, &mut [0u8; 4]);

    assert!(matches!(result, Err(Error::Http { .. })), "got {result:?}");
}

#[test]
fn a_server_that_trickles_its_reply_fails_the_read_in_bounded_time() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        // A valid reply so far, so only the deadline can end the read.
        if stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nX-Slow: ")
            .is_err()
        {
            return;
        }
        for _ in 0..40 {
            if stream.write_all(b"a").is_err() {
                return;
            }
            thread::sleep(std::time::Duration::from_millis(200));
        }
    });
    let reader = HttpReader::new(addr);
    let started = std::time::Instant::now();

    let result = reader.read(0x400, &mut [0u8; 4]);

    assert!(matches!(result, Err(Error::Http { .. })), "got {result:?}");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(4),
        "took {:?}",
        started.elapsed()
    );
}

#[test]
fn a_redirect_is_an_error_and_is_not_followed() {
    let (target, followed) = serve_once(ok(b"\x01\x02\x03\x04"));
    let (addr, _) = serve_once(
        format!(
            "HTTP/1.1 302 Found\r\nLocation: http://{target}/elsewhere\r\nContent-Length: 0\r\n\r\n"
        )
        .into_bytes(),
    );
    let reader = HttpReader::new(addr);

    let mut buf = [0u8; 4];
    let result = reader.read(0x400, &mut buf);

    assert!(
        matches!(&result, Err(Error::Http { problem, .. }) if problem.starts_with("status 302")),
        "got {result:?}"
    );
    assert!(followed.try_recv().is_err(), "the redirect was followed");
}

#[test]
fn an_empty_read_asks_the_server_nothing() {
    let reader = HttpReader::new(closed_port());

    assert!(reader.read(0x400, &mut []).is_ok());
}
