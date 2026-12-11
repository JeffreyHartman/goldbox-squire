//! Tests for `ProcessReader` and `HttpReader` against a real DOSBox, started as
//! a child of this test so that Yama permits the process read.
//!
//! Ignored by default, because they need `dosbox` on `PATH`. Run them with
//! `SDL_VIDEODRIVER=dummy SDL_AUDIODRIVER=dummy cargo test -p squire-core
//! --test live_dosbox -- --ignored` to check a DOSBox build (ticket 001). The
//! web API test needs DOSBox Staging 0.83 or later.

use std::net::{SocketAddr, TcpListener};
use std::time::{Duration, Instant};

use squire_core::Error;
use squire_core::http::HttpReader;
use squire_core::launch::{Emulator, Launched};
use squire_core::mem::Reader;

/// Starts DOSBox at its own prompt, with no game and no window, and its web
/// server on `web` when given.
fn dosbox(web: Option<SocketAddr>) -> Launched {
    let mut text = String::from(
        "[sdl]\noutput = texture\ntexture_renderer = software\n\
         [dosbox]\nmemsize = 16\n[mixer]\nnosound = on\n",
    );
    if let Some(addr) = web {
        text.push_str(&format!(
            "[webserver]\nwebserver_enabled = on\nwebserver_bind_address = {}\nwebserver_port = {}\n",
            addr.ip(),
            addr.port()
        ));
    }
    let conf = std::env::temp_dir().join(format!(
        "squire-live-{}-{}.conf",
        std::process::id(),
        web.map_or(0, |a| a.port())
    ));
    std::fs::write(&conf, text).unwrap();
    Emulator::new("dosbox")
        .arg("--noprimaryconf")
        .conf(&conf)
        .log_to(conf.with_extension("log"))
        .start()
        .expect("dosbox is on PATH")
}

/// A local port nothing listens on, very likely still free a moment later.
fn free_port() -> SocketAddr {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
}

/// Reads `len` bytes at a guest address, waiting for DOSBox to set up the
/// machine and, for the web API, to start listening.
fn read_when_ready(reader: &dyn Reader, addr: usize, len: usize) -> Vec<u8> {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut buf = vec![0u8; len];
    loop {
        match reader.read(addr, &mut buf) {
            Ok(()) => return buf,
            Err(Error::Unmapped { .. }) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(100))
            }
            Err(e) => panic!("no guest memory: {e}"),
        }
    }
}

#[test]
#[ignore = "needs dosbox on PATH"]
fn reads_the_bios_of_a_running_dosbox_by_guest_address() {
    let mut running = dosbox(None);
    let reader = running.reader();

    let top = read_when_ready(&reader, 0xF_FFF0, 16);
    let base_memory_kib = read_when_ready(&reader, 0x413, 2);
    running.stop().unwrap();

    assert_eq!(
        (top[0], &top[3..5]),
        (0xEA, &[0x00, 0xF0][..]),
        "a far jump into the BIOS segment"
    );
    assert_eq!(
        u16::from_le_bytes([base_memory_kib[0], base_memory_kib[1]]),
        640,
        "the BIOS data area says 640 KiB of conventional memory"
    );
}

#[test]
#[ignore = "needs DOSBox Staging 0.83 or later on PATH"]
fn the_web_api_and_the_process_read_the_same_guest_memory() {
    let web = free_port();
    let mut running = dosbox(Some(web));
    let process = running.reader();
    let http = HttpReader::new(web);

    // The BIOS ROM does not change while DOSBox runs, so the two reads must
    // agree byte for byte, whenever each one happens.
    let rom_by_process = read_when_ready(&process, 0xF_0000, 0x1_0000);
    let rom_by_http = read_when_ready(&http, 0xF_0000, 0x1_0000);
    let mut past_the_end = [0u8; 16];
    let beyond = http.read(16 * 1024 * 1024 - 8, &mut past_the_end);
    running.stop().unwrap();

    let differ: Vec<usize> = (0..rom_by_process.len())
        .filter(|&i| rom_by_process[i] != rom_by_http[i])
        .collect();
    if let Some(&first) = differ.first() {
        let shown = first..(first + 16).min(rom_by_process.len());
        panic!(
            "the two adapters disagree about {} bytes of the BIOS ROM, first at {:#x}: \
             process {:02x?}, web API {:02x?}",
            differ.len(),
            0xF_0000 + first,
            &rom_by_process[shown.clone()],
            &rom_by_http[shown]
        );
    }
    assert!(
        matches!(beyond, Err(squire_core::Error::Unmapped { .. })),
        "a read past sixteen MiB of guest memory is unmapped, got {beyond:?}"
    );
}
