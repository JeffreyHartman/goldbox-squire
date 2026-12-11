//! Tests for `ProcessReader` through the `Reader` interface, against a guest
//! planted in this test process's own heap, which the kernel always permits
//! reading.
//!
//! This file holds one guest test only. Test threads share the heap, and two
//! planted guests would leave the reader free to find either one.

use squire_core::Error;
use squire_core::mem::{OnceFlag, ProcessReader, REAL_MODE_LEN, Reader};

/// One mebibyte of guest memory with DOSBox Staging 0.83.1's reset vector and
/// BIOS date at the top, and `marker` at guest `0x500`.
fn planted_guest(marker: &[u8]) -> Vec<u8> {
    let mut guest = vec![0u8; REAL_MODE_LEN];
    guest[0xF_FFF0..0xF_FFFD].copy_from_slice(b"\xEA\x5B\xE0\x00\xF001/01/92");
    guest[0x500..0x500 + marker.len()].copy_from_slice(marker);
    guest
}

#[test]
fn finds_a_guest_in_the_heap_and_reads_it_by_guest_address() {
    let marker = b"squire guest marker 7f3a";
    let guest = planted_guest(marker);
    let reader = ProcessReader::new(std::process::id() as i32);

    let mut read = vec![0u8; marker.len()];
    reader.read(0x500, &mut read).unwrap();
    let mut past_the_end = [0u8; 2];
    let beyond = reader.read(REAL_MODE_LEN - 1, &mut past_the_end);

    assert_eq!(&read, marker);
    assert!(
        matches!(beyond, Err(Error::Unmapped { addr }) if addr == REAL_MODE_LEN - 1),
        "a read past the first mebibyte is unmapped, got {beyond:?}"
    );
    drop(guest);
}

#[test]
fn the_fallback_warning_latch_fires_once_then_stays_quiet() {
    // The warning about the slower file path must print once per run, not once
    // per read. This latch is the mechanism: the first call reports the first
    // time, and no call after does.
    let flag = OnceFlag::new();

    assert!(flag.first_time(), "the first call reports the first time");
    assert!(!flag.first_time(), "the second call does not");
    assert!(!flag.first_time(), "and no call after does either");
}
