//! Tests for `ProcessReader` against a real DOSBox, started as a child of this
//! test so that Yama permits the read.
//!
//! Ignored by default, because they need `dosbox` on `PATH`. Run them with
//! `SDL_VIDEODRIVER=dummy SDL_AUDIODRIVER=dummy cargo test -p squire-core
//! --test live_dosbox -- --ignored` to check a DOSBox build (ticket 001).

use std::time::{Duration, Instant};

use squire_core::launch::{Emulator, Launched};
use squire_core::mem::{ProcessReader, Reader};

/// Starts DOSBox at its own prompt, with no game and no window.
fn dosbox() -> Launched {
    let conf = std::env::temp_dir().join(format!("squire-live-{}.conf", std::process::id()));
    std::fs::write(
        &conf,
        "[sdl]\noutput = texture\ntexture_renderer = software\n\
         [dosbox]\nmemsize = 16\n[mixer]\nnosound = on\n",
    )
    .unwrap();
    Emulator::new("dosbox")
        .arg("--noprimaryconf")
        .conf(&conf)
        .start()
        .expect("dosbox is on PATH")
}

/// Reads `len` bytes at a guest address, waiting for DOSBox to set up the
/// machine.
fn read_when_ready(reader: &ProcessReader, addr: usize, len: usize) -> Vec<u8> {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut buf = vec![0u8; len];
    loop {
        match reader.read(addr, &mut buf) {
            Ok(()) => return buf,
            Err(e) if Instant::now() > deadline => panic!("no guest after ten seconds: {e}"),
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
}

#[test]
#[ignore = "needs dosbox on PATH"]
fn reads_the_bios_of_a_running_dosbox_by_guest_address() {
    let mut running = dosbox();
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
