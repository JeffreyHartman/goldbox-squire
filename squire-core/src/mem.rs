//! Reads guest memory: the emulated PC's own memory, by the address the game
//! itself uses.
//!
//! [`ProcessReader`] reads it out of the DOSBox process with
//! `process_vm_readv(2)`. That is roughly three times faster than seeking
//! `/proc/<pid>/mem` for a large scan, it does not stop the target process,
//! and it reports an unmapped page honestly with `EFAULT` where
//! `/proc/<pid>/mem` quietly returns zeroes.

use std::fs;
use std::io::IoSliceMut;
use std::os::unix::fs::FileExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use nix::sys::uio::{process_vm_readv, RemoteIoVec};
use nix::unistd::Pid;

use crate::maps::{self, Region};
use crate::Error;

/// How much guest memory a real-mode program can address: one mebibyte.
pub const REAL_MODE_LEN: usize = 0x10_0000;

/// The end of conventional memory, where video memory starts. A DOS program
/// keeps its data below this.
pub const CONVENTIONAL_LEN: usize = 0xA_0000;

/// Reads guest memory. A trait so that a test can supply memory without a live
/// emulator.
pub trait Reader {
    /// Fills all of `buf` from guest physical address `addr`, which is
    /// `segment * 16 + offset` for a real-mode pointer.
    ///
    /// Fails with [`Error::Unmapped`] when any byte of the range cannot be
    /// read, which includes the moments before the emulator has set up its
    /// memory. Any other error means the source itself failed. A short read
    /// is never reported as a success.
    fn read(&self, addr: usize, buf: &mut [u8]) -> Result<(), Error>;
}

/// A one-shot latch. The first call to `first_time` returns `true`. Every call
/// after returns `false`.
///
/// This is how a warning prints once per run and not once per read. A shared
/// static holds the state, so all reads answer to the same latch.
#[derive(Debug, Default)]
pub struct OnceFlag {
    fired: AtomicBool,
}

impl OnceFlag {
    /// A fresh latch that has not fired.
    pub const fn new() -> Self {
        OnceFlag {
            fired: AtomicBool::new(false),
        }
    }

    /// Returns `true` the first time only, then `false` for ever after.
    ///
    /// `swap` sets the flag to `true` and hands back the value it held before.
    /// The first call gets back `false`, so it reports the first time. Every
    /// call after gets back `true`. `Relaxed` is enough, because the only fact
    /// that matters is which single call was first.
    pub fn first_time(&self) -> bool {
        !self.fired.swap(true, Ordering::Relaxed)
    }
}

/// Set the first time a read falls back to the file path, so the warning about
/// the slower path prints once per run.
static FALLBACK_WARNED: OnceFlag = OnceFlag::new();

/// Regions larger than this are reservations rather than real memory. DOSBox
/// allocates 16 to 32 MiB for the emulated machine, so nothing we want is
/// bigger, and scanning a multi-gigabyte reservation wastes the whole search.
const MAX_REGION_LEN: usize = 512 * 1024 * 1024;

/// How much is read in one call when sweeping a region.
const CHUNK_LEN: usize = 1024 * 1024;

/// Where every PC BIOS keeps its reset vector, as a guest address.
const RESET_VECTOR: usize = 0xF_FFF0;

/// `jmp far F000:xxxx`, a reset vector that jumps into the BIOS segment. The
/// offset differs between builds: Staging 0.83.1 jumps to E05B, as the IBM PC
/// does, and DOSBox 0.74-3 to 12C0.
fn is_reset_jump(b: &[u8]) -> bool {
    b.len() == 5 && b[0] == 0xEA && b[3..5] == [0x00, 0xF0]
}

/// Reads the guest memory of a live DOSBox process.
///
/// The emulated machine's RAM is one block inside DOSBox's heap. The reader
/// finds it by the BIOS reset vector and date at guest `0xFFFF0`, then reads
/// at that block's address plus the guest address. Reads stop at
/// [`REAL_MODE_LEN`], because the size of the block cannot be read from the
/// heap.
#[derive(Debug)]
pub struct ProcessReader {
    pid: i32,
    /// The host address of guest address zero, once found.
    guest: Mutex<Option<usize>>,
}

impl ProcessReader {
    pub fn new(pid: i32) -> Self {
        ProcessReader {
            pid,
            guest: Mutex::new(None),
        }
    }

    pub fn pid(&self) -> i32 {
        self.pid
    }

    /// The host address of guest address zero, or `None` while DOSBox has not
    /// set up the machine.
    ///
    /// A found address is checked again on every call, because DOSBox
    /// allocates the machine's memory afresh when the user restarts it.
    fn guest_base(&self) -> Result<Option<usize>, Error> {
        let mut cached = self.guest.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(base) = *cached {
            let mut top = [0u8; 16];
            match self.read_host(base + RESET_VECTOR, &mut top) {
                Ok(()) if find_guest(&top, 0).is_some() => return Ok(Some(base)),
                Ok(()) | Err(Error::Unmapped { .. }) => {}
                Err(e) => return Err(e),
            }
        }
        *cached = self.find_guest_in_heap()?;
        Ok(*cached)
    }

    fn find_guest_in_heap(&self) -> Result<Option<usize>, Error> {
        let regions = self.regions()?;
        // Only a process that has exited and not been reaped has no mappings.
        if regions.is_empty() {
            return Err(Error::NoSuchProcess { pid: self.pid });
        }
        // A process may have no region worth searching yet, and then nothing
        // below would be read. One byte of a readable mapping shows a refusal
        // before any search.
        if let Some(first) = regions.iter().find(|r| r.readable) {
            match self.read_host(first.start, &mut [0u8; 1]) {
                Ok(()) | Err(Error::Unmapped { .. }) => {}
                Err(e) => return Err(e),
            }
        }
        for region in searchable(&regions) {
            let block = self.read_block(&region)?;
            if let Some(offset) = find_guest(&block.bytes, RESET_VECTOR) {
                return Ok(Some(block.start + offset));
            }
        }
        Ok(None)
    }

    /// Reads the DOSBox process's own memory at a host address.
    fn read_host(&self, addr: usize, buf: &mut [u8]) -> Result<(), Error> {
        if buf.is_empty() {
            return Ok(());
        }
        let len = buf.len();
        let remote = [RemoteIoVec { base: addr, len }];
        let mut local = [IoSliceMut::new(buf)];

        match process_vm_readv(Pid::from_raw(self.pid), &mut local, &remote) {
            Ok(n) if n == len => Ok(()),
            // A read that crosses out of a mapped region comes back short.
            // Reporting that as a success leaves the rest of the buffer holding
            // whatever was in it before, which is how a wrong number reaches
            // the user quietly. This tool refuses instead.
            Ok(_) => Err(Error::Unmapped { addr }),
            Err(nix::errno::Errno::ENOSYS) => {
                self.warn_fallback_once();
                self.read_via_proc_mem(addr, buf)
            }
            Err(e) => Err(Error::from_errno(self.pid, addr, e)),
        }
    }

    /// The fallback path, used when `process_vm_readv` is unavailable.
    ///
    /// `read_at` rather than a seek and a read, so that the file offset is not
    /// shared state and two reads cannot race with each other.
    fn read_via_proc_mem(&self, addr: usize, buf: &mut [u8]) -> Result<(), Error> {
        let f = fs::File::open(format!("/proc/{}/mem", self.pid))
            .map_err(|e| Error::from_io_reading(self.pid, e))?;
        let mut done = 0;
        while done < buf.len() {
            match f.read_at(&mut buf[done..], (addr + done) as u64) {
                Ok(0) => return Err(Error::Unmapped { addr }),
                Ok(n) => done += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(Error::from_io_reading(self.pid, e)),
            }
        }
        Ok(())
    }

    /// Prints the fallback warning, but only the first time per run.
    ///
    /// The file path is slower, and it does not report every unreadable page as
    /// an error. A silent switch to it would hide those facts, so the reader
    /// says so once, the first time it happens.
    fn warn_fallback_once(&self) {
        if FALLBACK_WARNED.first_time() {
            eprintln!(
                "warning: process_vm_readv is unavailable on this kernel; \
                 falling back to /proc/{}/mem. That path is slower, and it \
                 does not report every unreadable page as an error.",
                self.pid
            );
        }
    }

    /// The regions of the DOSBox process's address space.
    fn regions(&self) -> Result<Vec<Region>, Error> {
        let text = fs::read_to_string(format!("/proc/{}/maps", self.pid))
            .map_err(|e| Error::from_io_reading(self.pid, e))?;
        Ok(maps::parse(&text))
    }

    /// Reads a whole region, in chunks, and reports what was readable.
    ///
    /// A region that looks readable can still begin on an inaccessible page,
    /// which is normal for a stack. One large read of such a region fails as a
    /// whole and loses every readable byte behind it. Reading in chunks keeps
    /// the rest.
    ///
    /// The sweep stops at the first failure after data was found, because a
    /// search needs one continuous block. A gap would move every later offset
    /// and turn a found address into a wrong one. A refused read or a process
    /// that has gone is an error, not a bad page.
    fn read_block(&self, region: &Region) -> Result<RegionBytes, Error> {
        let mut bytes: Vec<u8> = Vec::new();
        let mut start = region.start;
        let mut at = region.start;

        while at < region.end {
            let want = CHUNK_LEN.min(region.end - at);
            let mut chunk = vec![0u8; want];
            match self.read_host(at, &mut chunk) {
                Ok(()) => {
                    if bytes.is_empty() {
                        start = at;
                    }
                    bytes.extend_from_slice(&chunk);
                    at += want;
                }
                // Nothing readable yet, so step past the bad page and retry.
                Err(Error::Unmapped { .. }) if bytes.is_empty() => at += want,
                // Data already found, so this is the end of the block.
                Err(Error::Unmapped { .. }) => break,
                Err(e) => return Err(e),
            }
        }

        Ok(RegionBytes { start, bytes })
    }
}

impl Reader for ProcessReader {
    fn read(&self, addr: usize, buf: &mut [u8]) -> Result<(), Error> {
        let past_end = addr
            .checked_add(buf.len())
            .map_or(true, |end| end > REAL_MODE_LEN);
        if past_end {
            return Err(Error::Unmapped { addr });
        }
        let Some(base) = self.guest_base()? else {
            return Err(Error::Unmapped { addr });
        };
        match self.read_host(base + addr, buf) {
            Err(Error::Unmapped { .. }) => Err(Error::Unmapped { addr }),
            other => other,
        }
    }
}

/// The readable part of one host region, and where it starts.
#[derive(Debug, Clone, Default)]
struct RegionBytes {
    /// The host address the first byte came from.
    start: usize,
    bytes: Vec<u8>,
}

/// Keeps only the regions that can hold the emulated machine's memory.
///
/// The emulated machine is an anonymous private allocation on the heap. A
/// file-backed region holds the executable and its libraries. A shared region
/// belongs to something else. Neither holds the guest's RAM.
fn searchable(regions: &[Region]) -> Vec<Region> {
    regions
        .iter()
        .filter(|r| r.readable && r.writable)
        .filter(|r| !r.shared)
        .filter(|r| r.path.is_none())
        .filter(|r| !r.is_empty() && r.len() <= MAX_REGION_LEN)
        .cloned()
        .collect()
}

/// Finds where guest address zero sits in `bytes`, given that `bytes[at..]`
/// should hold the guest's reset vector, or returns `None`.
///
/// `at` is [`RESET_VECTOR`] when `bytes` is a whole host region, and zero
/// when `bytes` is the sixteen bytes read back from a known guest. The reset
/// jump must be followed by a BIOS date such as `01/01/92`, so that the five
/// bytes of the jump alone, which can occur anywhere, are not enough.
fn find_guest(bytes: &[u8], at: usize) -> Option<usize> {
    let mut from = at;
    while from + 16 <= bytes.len() {
        let hit = bytes[from..].iter().position(|&b| b == 0xEA)?;
        let p = from + hit;
        if p + 16 > bytes.len() {
            return None;
        }
        if is_reset_jump(&bytes[p..p + 5]) && is_bios_date(&bytes[p + 5..p + 13]) {
            return Some(p - at);
        }
        from = p + 1;
    }
    None
}

/// `mm/dd/yy`, as a BIOS stores its date.
fn is_bios_date(b: &[u8]) -> bool {
    b.len() == 8
        && b.iter().enumerate().all(|(i, &c)| match i {
            2 | 5 => c == b'/',
            _ => c.is_ascii_digit(),
        })
}

#[cfg(test)]
mod tests {
    //! Tests for the host side of `ProcessReader`: reads of this test
    //! process's own memory, which the kernel always permits.

    use super::*;

    fn myself() -> ProcessReader {
        ProcessReader::new(std::process::id() as i32)
    }

    /// A guest's top sixteen bytes as DOSBox Staging 0.83.1 writes them.
    const DOSBOX_TOP: [u8; 16] = [
        0xEA, 0x5B, 0xE0, 0x00, 0xF0, b'0', b'1', b'/', b'0', b'1', b'/', b'9', b'2', 0x00, 0xFC,
        0x55,
    ];

    #[test]
    fn find_guest_finds_the_reset_vector_at_its_guest_address() {
        let mut heap = vec![0u8; 0x20 + REAL_MODE_LEN];
        heap[0x20 + RESET_VECTOR..].copy_from_slice(&DOSBOX_TOP);

        assert_eq!(find_guest(&heap, RESET_VECTOR), Some(0x20));
    }

    #[test]
    fn find_guest_accepts_a_reset_jump_to_any_offset_in_the_bios_segment() {
        // DOSBox 0.74-3 jumps to F000:12C0 where Staging jumps to F000:E05B.
        let mut top = DOSBOX_TOP;
        top[1..3].copy_from_slice(&[0xC0, 0x12]);
        let mut heap = vec![0u8; REAL_MODE_LEN];
        heap[RESET_VECTOR..].copy_from_slice(&top);

        assert_eq!(find_guest(&heap, RESET_VECTOR), Some(0));
    }

    #[test]
    fn find_guest_needs_the_jump_to_land_in_the_bios_segment() {
        let mut top = DOSBOX_TOP;
        top[3..5].copy_from_slice(&[0x00, 0x10]);

        assert_eq!(find_guest(&top, 0), None);
    }

    #[test]
    fn find_guest_needs_the_date_and_not_just_the_jump() {
        let mut heap = vec![0u8; REAL_MODE_LEN];
        heap[RESET_VECTOR..RESET_VECTOR + 5].copy_from_slice(&DOSBOX_TOP[..5]);

        assert_eq!(find_guest(&heap, RESET_VECTOR), None);
    }

    #[test]
    fn find_guest_ignores_a_reset_vector_too_low_to_be_one() {
        // A jump and a date in the first mebibyte of a block would put guest
        // zero before the block, which cannot be.
        let mut heap = vec![0u8; REAL_MODE_LEN];
        heap[0x100..0x110].copy_from_slice(&DOSBOX_TOP);

        assert_eq!(find_guest(&heap, RESET_VECTOR), None);
    }

    #[test]
    fn find_guest_checks_a_known_guest_from_its_top_sixteen_bytes() {
        assert_eq!(find_guest(&DOSBOX_TOP, 0), Some(0));
        assert_eq!(find_guest(&[0u8; 16], 0), None);
    }

    #[test]
    fn a_process_this_one_may_not_read_is_denied_and_not_unmapped() {
        // Process 1 belongs to root and is not this test's child, so Yama and
        // the ownership check both refuse. The user must see why.
        let mut buf = [0u8; 2];

        let result = ProcessReader::new(1).read(0x400, &mut buf);

        assert!(
            matches!(result, Err(Error::PermissionDenied { pid: 1 })),
            "got {result:?}"
        );
    }

    #[test]
    fn a_process_that_does_not_exist_has_no_guest_and_says_so() {
        let mut buf = [0u8; 2];

        let result = ProcessReader::new(0x7FFF_FFFF).read(0x400, &mut buf);

        assert!(
            matches!(result, Err(Error::NoSuchProcess { .. })),
            "got {result:?}"
        );
    }

    #[test]
    fn reads_a_known_buffer_out_of_this_process() {
        let source: Vec<u8> = (0..1024).map(|i| (i % 256) as u8).collect();
        let mut dest = vec![0u8; 1024];

        myself()
            .read_host(source.as_ptr() as usize, &mut dest)
            .unwrap();

        assert_eq!(dest, source);
    }

    #[test]
    fn reading_an_unmapped_address_is_an_error_and_not_a_crash() {
        let mut dest = vec![0u8; 16];

        // An address the kernel never maps for a user process.
        let result = myself().read_host(0x10, &mut dest);

        assert!(result.is_err(), "expected an error, got {result:?}");
    }

    #[test]
    fn reading_from_a_process_that_does_not_exist_is_an_error() {
        // A pid far above the usual maximum, which no process holds.
        let reader = ProcessReader::new(0x7FFF_FFFF);
        let mut dest = vec![0u8; 16];

        assert!(reader.read_host(0x1000, &mut dest).is_err());
    }

    #[test]
    fn a_read_that_returns_less_than_asked_for_is_an_error_not_a_short_buffer() {
        // A read that crosses out of a mapped region comes back short.
        let regions = myself().regions().unwrap();
        let last = regions.iter().max_by_key(|r| r.end).unwrap();

        let mut dest = vec![0u8; 8192];
        let result = myself().read_host(last.end - 64, &mut dest);

        assert!(result.is_err(), "expected an error, got {result:?}");
    }

    #[test]
    fn a_buffer_on_the_heap_falls_inside_a_searchable_region() {
        let source = vec![0xABu8; 4096];
        let addr = source.as_ptr() as usize;

        let regions = searchable(&myself().regions().unwrap());

        assert!(
            regions.iter().any(|r| r.start <= addr && addr < r.end),
            "the heap buffer at {addr:#x} is inside no searchable region"
        );
    }

    #[test]
    fn searchable_regions_exclude_the_ones_a_search_must_skip() {
        let searchable = searchable(&myself().regions().unwrap());

        assert!(!searchable.is_empty());
        for r in &searchable {
            assert!(r.readable, "an unreadable region cannot be searched");
            assert!(
                !r.shared,
                "a shared mapping is not the emulator's own memory"
            );
            assert!(
                r.len() <= MAX_REGION_LEN,
                "a reservation is not worth reading"
            );
        }
    }

    #[test]
    fn reads_a_region_in_chunks_and_keeps_going_past_a_bad_page() {
        // Some regions look readable but hold an inaccessible first page, which
        // is normal for a stack. Chunked reading keeps what is readable.
        let reader = myself();
        let searchable = searchable(&reader.regions().unwrap());

        let total: usize = searchable
            .iter()
            .map(|r| reader.read_block(r).unwrap().bytes.len())
            .sum();

        assert!(total > 0, "some memory was read");
    }

    #[test]
    fn the_file_fallback_reads_the_same_bytes_as_the_fast_path() {
        // A strange kernel must still get the right numbers, only slower.
        let source: Vec<u8> = (0..1024).map(|i| (i % 256) as u8).collect();
        let mut dest = vec![0u8; 1024];

        myself()
            .read_via_proc_mem(source.as_ptr() as usize, &mut dest)
            .unwrap();

        assert_eq!(dest, source);
    }

    #[test]
    fn the_file_fallback_errors_on_an_unmapped_address() {
        // The fallback must refuse an unreadable address, not return zeroes.
        let mut dest = vec![0u8; 16];

        let result = myself().read_via_proc_mem(0x10, &mut dest);

        assert!(result.is_err(), "expected an error, got {result:?}");
    }
}
