//! Goldbox Squire starts the emulator itself. Yama's descendant rule then
//! permits the memory read with no privilege change, and without asking the
//! user to weaken their machine.

use std::time::{Duration, Instant};

use squire_core::launch::Emulator;
use squire_core::mem::Reader;
use squire_core::Error;

/// A stand-in for DOSBox: a process that stays alive until it is stopped.
fn sleeper() -> Emulator {
    Emulator::new("sleep").arg("30")
}

#[test]
fn starts_the_emulator_and_reports_its_pid() {
    let mut running = sleeper().start().unwrap();

    assert!(running.pid() > 0);
    assert!(running.is_running());

    running.stop().unwrap();
}

#[test]
fn the_started_process_is_a_child_of_this_one() {
    // This is what makes the read permitted under Yama scope 1.
    let mut running = sleeper().start().unwrap();

    let stat = std::fs::read_to_string(format!("/proc/{}/stat", running.pid())).unwrap();
    // The parent pid is the fourth field, and the second field can hold spaces,
    // so the fields are counted after the closing bracket of the command name.
    let after_comm = stat.rsplit_once(')').unwrap().1;
    let ppid: i32 = after_comm
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();

    assert_eq!(ppid, std::process::id() as i32, "the emulator is our child");

    running.stop().unwrap();
}

#[test]
fn the_memory_of_the_started_process_can_be_read() {
    // `sleep` holds no emulated machine, so the read finds no guest memory.
    // What matters is that the kernel let the reader look: the error is
    // `Unmapped`, not `PermissionDenied`.
    let mut running = sleeper().start().unwrap();

    let mut buf = [0u8; 16];
    let result = running.reader().read(0x400, &mut buf);

    assert!(
        matches!(result, Err(Error::Unmapped { .. })),
        "expected no guest memory, got {result:?}"
    );
    running.stop().unwrap();
}

#[test]
fn a_read_of_a_process_this_one_did_not_start_is_denied() {
    // Yama scope 1 lets this user read the stranger's memory map but refuses
    // the memory itself. The refusal must reach the user, not read as "no
    // guest yet". With any other scope there is nothing to check.
    let scope = std::fs::read_to_string("/proc/sys/kernel/yama/ptrace_scope").unwrap_or_default();
    if scope.trim() != "1" {
        return;
    }
    // `sh` starts `sleep` in the background and exits, so `sleep` is
    // re-parented away from this test and is no longer its descendant.
    let out = std::process::Command::new("sh")
        .args(["-c", "sleep 30 >/dev/null 2>&1 & echo $!"])
        .output()
        .unwrap();
    let pid: i32 = String::from_utf8(out.stdout)
        .unwrap()
        .trim()
        .parse()
        .unwrap();

    let mut buf = [0u8; 16];
    let result = squire_core::mem::ProcessReader::new(pid).read(0x400, &mut buf);
    unsafe { libc::kill(pid, libc::SIGKILL) };

    assert!(
        matches!(result, Err(Error::PermissionDenied { .. })),
        "got {result:?}"
    );
}

#[test]
fn a_read_of_an_emulator_that_exited_says_it_is_gone() {
    // An exited child stays a zombie until it is reaped, and a zombie's
    // memory map reads as empty. That is a process that has gone, not one
    // whose guest memory is not set up yet.
    let running = Emulator::new("true").start().unwrap();
    let stat = format!("/proc/{}/stat", running.pid());
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let text = std::fs::read_to_string(&stat).unwrap();
        if text
            .rsplit_once(')')
            .unwrap()
            .1
            .trim_start()
            .starts_with('Z')
        {
            break;
        }
        assert!(Instant::now() < deadline, "the child never exited");
        std::thread::sleep(Duration::from_millis(10));
    }

    let mut buf = [0u8; 16];
    let result = running.reader().read(0x400, &mut buf);

    assert!(
        matches!(result, Err(Error::NoSuchProcess { .. })),
        "got {result:?}"
    );
}

#[test]
fn stopping_ends_the_process() {
    let mut running = sleeper().start().unwrap();
    let pid = running.pid();

    running.stop().unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if !std::path::Path::new(&format!("/proc/{pid}")).exists() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("process {pid} was still running five seconds after stop");
}

#[test]
fn notices_when_the_process_ends_on_its_own() {
    // The user quits DOSBox. The tool must notice rather than read stale bytes.
    let mut running = Emulator::new("true").start().unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if !running.is_running() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("the tool did not notice that the process ended");
}

#[test]
fn a_command_that_does_not_exist_is_a_clear_error() {
    let result = Emulator::new("no-such-emulator-anywhere").start();

    let err = result.unwrap_err().to_string();

    assert!(
        err.contains("no-such-emulator-anywhere"),
        "the error names the command, got: {err}"
    );
}

#[test]
fn stopping_twice_is_not_an_error() {
    let mut running = sleeper().start().unwrap();

    running.stop().unwrap();
    running.stop().unwrap();
}

#[test]
fn dropping_the_handle_does_not_kill_the_emulator() {
    // A read-only tool must never take the game down with it. If `gbs` exits
    // or panics, the player keeps playing.
    let running = sleeper().start().unwrap();
    let pid = running.pid();

    drop(running);

    std::thread::sleep(Duration::from_millis(200));
    assert!(
        std::path::Path::new(&format!("/proc/{pid}")).exists(),
        "the emulator was killed by the handle going out of scope"
    );

    // Clean up, since nothing else will.
    unsafe { libc::kill(pid, libc::SIGKILL) };
}

#[test]
fn passes_the_configuration_file_through_as_an_argument() {
    let e = Emulator::new("dosbox").arg("-conf").arg("/tmp/por.conf");

    assert_eq!(e.args(), &["-conf", "/tmp/por.conf"]);
}

// --- launching an install, not a bare emulator (ticket 017) -----------------

fn temp_path(tag: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "gbs-launch-{tag}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ))
}

/// Waits for a file to hold some content, since the child writes it.
fn read_soon(path: &std::path::Path) -> String {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if let Ok(text) = std::fs::read_to_string(path) {
            if !text.is_empty() {
                return text;
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("{} never got content", path.display());
}

#[test]
fn each_conf_is_passed_in_order() {
    let e = Emulator::new("dosbox")
        .conf("base.conf")
        .conf("graphics.conf")
        .conf("game.conf");

    assert_eq!(
        e.args(),
        &[
            "-conf",
            "base.conf",
            "-conf",
            "graphics.conf",
            "-conf",
            "game.conf"
        ]
    );
}

#[test]
fn the_child_runs_in_the_given_working_directory() {
    // Both publishers' autoexecs use relative mounts, so the emulator must
    // start inside the install or the mount fails.
    let dir = temp_path("cwd");
    std::fs::create_dir_all(&dir).unwrap();
    let log = temp_path("cwd-log");
    let _ = std::fs::remove_file(&log);

    let mut running = Emulator::new("pwd")
        .current_dir(&dir)
        .log_to(&log)
        .start()
        .unwrap();

    let printed = read_soon(&log);
    // The temp dir can be a symlink (macOS style); canonical forms compare.
    let want = std::fs::canonicalize(&dir).unwrap();
    let got = std::fs::canonicalize(printed.trim()).unwrap();
    assert_eq!(got, want);
    running.stop().unwrap();
}

#[test]
fn child_output_lands_in_the_log_file() {
    let log = temp_path("output-log");
    let _ = std::fs::remove_file(&log);

    let mut running = Emulator::new("echo")
        .arg("dosbox says hello")
        .log_to(&log)
        .start()
        .unwrap();

    assert_eq!(read_soon(&log).trim(), "dosbox says hello");
    running.stop().unwrap();
}

#[test]
fn the_childs_stdin_is_null() {
    // `cat` with a real stdin blocks forever; with a null one it sees EOF and
    // exits at once. gbs owns the keyboard, the emulator gets its own window.
    let log = temp_path("stdin-log");
    let mut running = Emulator::new("cat").log_to(&log).start().unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if !running.is_running() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("cat is still waiting on stdin, so stdin was not null");
}

#[test]
fn each_dos_command_rides_a_dash_c_flag_in_order() {
    let e = Emulator::new("dosbox")
        .conf("/tmp/gbs/por.conf")
        .command("mount c \"/games/data\"")
        .command("c:");

    assert_eq!(
        e.args(),
        &[
            "-conf",
            "/tmp/gbs/por.conf",
            "-c",
            "mount c \"/games/data\"",
            "-c",
            "c:",
        ]
    );
}
