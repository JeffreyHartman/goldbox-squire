//! Tests for `HttpReader` through the `Reader` interface, against a fake
//! DOSBox Staging web server on a local socket.

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::mpsc;
use std::thread;

use squire_core::http::HttpReader;
use squire_core::mem::Reader;
use squire_core::Error;

/// Serves one canned response, and sends back the request line it got.
fn serve_once(response: Vec<u8>) -> (SocketAddr, mpsc::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut lines = BufReader::new(stream.try_clone().unwrap());
        let mut request_line = String::new();
        lines.read_line(&mut request_line).unwrap();
        loop {
            let mut header = String::new();
            lines.read_line(&mut header).unwrap();
            if header == "\r\n" || header.is_empty() {
                break;
            }
        }
        // A test that does not check the request has dropped the receiver.
        let _ = tx.send(request_line.trim_end().to_string());
        let mut stream = stream;
        stream.write_all(&response).unwrap();
    });
    (addr, rx)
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
        request.recv().unwrap(),
        "GET /api/v1/memory/0x413/0x2 HTTP/1.1"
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

    assert!(
        matches!(&result, Err(Error::Http { problem, .. }) if problem.contains("fill whole buffer")),
        "got {result:?}"
    );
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
fn nothing_listening_is_an_error_and_not_a_stale_anchor() {
    // Bind and drop, so the port is very likely free.
    let addr = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let reader = HttpReader::new(addr);

    let mut buf = [0u8; 4];
    let result = reader.read(0x400, &mut buf);

    assert!(matches!(result, Err(Error::Http { .. })), "got {result:?}");
}

#[test]
fn an_empty_read_asks_the_server_nothing() {
    let addr = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let reader = HttpReader::new(addr);

    assert!(reader.read(0x400, &mut []).is_ok());
}
