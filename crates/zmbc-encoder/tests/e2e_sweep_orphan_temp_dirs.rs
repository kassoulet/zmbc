#![allow(clippy::doc_lazy_continuation)]
//! E2E test that locks the dispatch behavior of `sweep_orphan_temp_dirs`
//! in `zmbc-encoder/src/main.rs`.
//!
//! # What it locks down
//!
//! The sweep walks `${TMPDIR:-/tmp}` and dispatches per-entry on
//! `entry.file_type()`:
//!
//! - directories → `remove_dir_all` (recursive)
//! - files & symlinks → `remove_file` (unlinks without following)
//! - stat-failure → forwarded unchanged
//!
//! If a future regression flips that dispatch (e.g. blanket
//! `remove_dir_all` everywhere), the pre-fix behavior would surface
//! `ENOTDIR` warnings on every `zmbc_*.zmbc` plain file in /tmp
//! written without a `TempDir` wrapper. This test exercises the
//! file-arm specifically, catching any drift in one command.
//!
//! # How it works
//!
//! 1. Pick a definitely-dead PID (`999_999_999`, above the Linux
//!    `pid_max` default of `4_194_304`) so the `/proc/<pid>` liveliness
//!    check (Linux-only) returns false and does NOT skip our fake.
//! 2. Write `zmbc_test_sweep_e2e_<pid>_<counter>` into `$TMPDIR`.
//! 3. Set the mtime to 120 s in the past (older than
//!    `SWEEP_MIN_AGE_SECS = 60`) so the age guard passes.
//! 4. Sanity: file exists before the run.
//! 5. Spawn `zmbc-encoder encode --help` (exits cleanly without touching
//!    ffmpeg/ffprobe; the sweep runs at the very start of `fn main`,
//!    before any subcommand dispatch).
//! 6. Assert: file is gone after the run.
//!
//! # Gating
//!
//! `#[ignore]` so the test doesn't run in `cargo test` by default —
//! it requires:
//! - a built `target/debug/zmbc-encoder` binary (cargo sets this up
//!   for integration tests via `CARGO_BIN_EXE_<name>`).
//! - a writable `$TMPDIR`.
//! - a host where PID `999_999_999` is not allocated (Linux PID max
//!   ⇒ ~4.2 M default; macOS/BSD have higher limits but the
//!   «almost certainly never used» upper guard is good enough).
//!
//! Run explicitly with:
//! `cargo test -p zmbc-encoder --test e2e_sweep_orphan_temp_dirs -- --ignored --nocapture`

use std::fs::OpenOptions;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, SystemTime};

/// PID that the embedded `/proc/<pid>` liveness check (Linux-only) will
/// return false for. Default Linux `pid_max` is `4_194_304`; this
/// value exceeds it on stock kernels (some distros raise the default
/// to `2^22 = 4_194_304` exactly — see `/proc/sys/kernel/pid_max` —
/// but `999_999_999` is comfortably above that, too).
const DEAD_PID: u32 = 999_999_999;

/// `SWEEP_MIN_AGE_SECS = 60` in main.rs; double-margin to 120 s so
/// flakes from clock skew (NFS mounts, slow CI disk I/O) can't push
/// the fake under threshold.
const STALE_AGE_SECS: u64 = 120;
/// A unique-per-run counter suffix so back-to-back test invocations
/// don't share filenames (the sweep would still delete the duplicate,
/// but the second-run fake would race with the first's deletion).
fn unique_counter() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    COUNTER.fetch_add(1, Ordering::Relaxed)
}

/// Set the mtime on either a file or a directory.
///
/// **Why `OpenOptions::new().read(true).open(...).set_modified(...)`:**
///
/// - `std::fs::set_modified` (free fn) was removed from stdlib and never
///   stabilized; `File::set_modified` (method) is the only stable API
///   (Rust 1.75+).
/// - `OpenOptions::new().read(true)` lets us open a *directory* as a
///   handle — needed on Windows (plain `File::open(dir)` returns
///   EACCES) and harmless on Unix (where directories are openable
///   read-only).
/// - `set_modified` on the resulting handle routes to `futimens` /
///   `utimesat` on Unix and `SetFileTime` on Windows — the same
///   syscall family that the encoder's `filetime` crate transitively
///   uses, so the test ages files identically to how a real
///   producer-written tempdir would age them.
fn touch_modified(path: &Path, time: SystemTime) -> std::io::Result<()> {
    let handle = OpenOptions::new().read(true).open(path)?;
    handle.set_modified(time)
}

#[test]
#[ignore = "e2e sweep dispatch: requires $TMPDIR writeable + PID 999_999_999 not live"]
fn sweep_deletes_stale_zmbc_file_in_tmp() {
    // Defensive: skip if the chosen PID happens to be live on this host.
    // Linux-only; on macOS/Windows the sweep's liveness check is
    // skipped (falls back to age-only deletion) so the test still
    // passes regardless — the PID probe is belt-and-suspenders.
    #[cfg(target_os = "linux")]
    {
        let proc_path = format!("/proc/{DEAD_PID}");
        if std::path::Path::new(&proc_path).exists() {
            eprintln!(
                "[sweep-e2e] SKIPPING: /proc/{DEAD_PID} unexpectedly exists; \
                 pick a higher DEAD_PID constant to run this test on this host."
            );
            return;
        }
    }

    let tmp = std::env::temp_dir();

    // Match both encoder TempDir templates: new (`zmbc_<prefix>_<pid>_<counter>`)
    // and old (`zmbv_<prefix>_<pid>_<counter>`), plus the test template
    // (`zmbc_test_<prefix>_<pid>_<counter>`) so the sweep's
    // `strip_prefix("zmbc_test_")` / `strip_prefix("zmbc_")` / `strip_prefix("zmbv_")`
    // filter accepts us. The "test" prefix signals "this isn't an
    // encoder-owned live dir" to anyone scanning /tmp.
    let fake_name = format!("zmbc_test_sweep_e2e_{DEAD_PID}_{:04}", unique_counter());
    let fake = tmp.join(&fake_name);

    // Seed the file with a few bytes (something real — no zero-byte
    // ambiguity) and age it.
    std::fs::write(&fake, b"orphan from previous run, must be swept\n")
        .expect("[sweep-e2e] seed fake file");
    let stale = SystemTime::now()
        .checked_sub(Duration::from_secs(STALE_AGE_SECS))
        .expect("[sweep-e2e] SystemTime::now is before the epoch?");
    touch_modified(&fake, stale).expect("[sweep-e2e] set stale mtime");

    // Sanity: file is observed before we run the sweep.
    assert!(
        fake.exists(),
        "[sweep-e2e] precondition failed: fake file not present at {} before sweep",
        fake.display()
    );

    // Run the binary. `encode --help` exits 0 without touching
    // ffmpeg/ffprobe or wait status checks; the sweep runs at the
    // very start of `fn main()`, BEFORE any subcommand dispatch, so
    // the bogus-or-clean invocation both trigger the sweep.
    //
    // `CARGO_BIN_EXE_<name>` is set by cargo at compile time for
    // integration tests; `zmbc-encoder` matches the Cargo.toml
    // [package].name.
    let bin = env!("CARGO_BIN_EXE_zmbc-encoder");
    eprintln!(
        "[sweep-e2e] seeded fake at {} ({}); spawning {bin} encode --help",
        fake.display(),
        stale_age_human(stale),
    );
    let run_status = Command::new(bin)
        .arg("encode")
        .arg("--help")
        .stdin(std::process::Stdio::null())
        .status()
        .expect("[sweep-e2e] spawn zmbc-encoder binary");

    // The exit code isn't informative — `encode --help` exits 0;
    // either way the sweep has run inside `fn main()`.
    eprintln!(
        "[sweep-e2e] binary exit status: {} ({})",
        run_status,
        run_status
            .code()
            .map(|c| c.to_string())
            .unwrap_or_else(|| "no code".into())
    );

    // Core assertion: the file_type dispatch exercised the
    // `Ok(_) => remove_file` branch on our fake plain file and
    // got rid of it.
    assert!(
        !fake.exists(),
        "[sweep-e2e] FAIL: expected sweep_orphan_temp_dirs to delete stale `zmbc_` file at {}.\n\
         The file is still present after the binary ran, which means:\n\
         - (a) the `entry.file_type()` dispatch regressed to blanket `remove_dir_all` \
         (pre-fix ENOTDIR warnings), OR\n\
         - (b) the SWEEP_MIN_AGE_SECS age guard skipped this file (mtime drifted), OR\n\
         - (c) the /proc/<pid> liveness check misidentified the embedded pid as live \
         (PID recycled — extremely unlikely with 999_999_999).\n\
         Re-run with ZMBC_KEEP_TMP=1 to keep your fake file for inspection.",
        fake.display(),
    );
    eprintln!(
        "[sweep-e2e] OK: sweep removed fake file {} via the file-type dispatch arm (Ok(_) => remove_file)",
        fake.display()
    );
}

/// Format a `SystemTime` as a "Δ -Ns" relative label for the diagnostic
/// printout. Pure-log helper — never affects the assertion path.
fn stale_age_human(t: SystemTime) -> String {
    match SystemTime::now().duration_since(t) {
        Ok(d) => format!("Δ -{}s ago", d.as_secs()),
        Err(_) => "Δ +?s in the future".into(),
    }
}

/// Belt-and-suspenders: also exercise the directory-arm so a future
/// regression that swapped the dispatch arms would surface here.
/// Skipped by default with `#[ignore]` so it doesn't slow CI;
/// run with `--ignored` to lock the full dispatch surface.
#[test]
#[ignore = "e2e sweep dispatch (directory arm) — locked behind --ignored"]
fn sweep_deletes_stale_zmbc_directory_in_tmp() {
    #[cfg(target_os = "linux")]
    {
        let proc_path = format!("/proc/{DEAD_PID}");
        if std::path::Path::new(&proc_path).exists() {
            eprintln!("[sweep-e2e] SKIPPING (dir arm): /proc/{DEAD_PID} unexpectedly exists");
            return;
        }
    }

    let tmp = std::env::temp_dir();
    let fake_dir_name = format!("zmbc_test_sweep_e2e_dir_{DEAD_PID}_{:04}", unique_counter());
    let fake_dir = tmp.join(&fake_dir_name);
    std::fs::create_dir_all(&fake_dir).expect("[sweep-e2e] seed fake dir");
    // Drop a sentinel file inside so empty-dir edge cases don't trivially pass.
    std::fs::write(fake_dir.join("sentinel.txt"), b"present\n").expect("[sweep-e2e] seed sentinel");

    let stale = SystemTime::now()
        .checked_sub(Duration::from_secs(STALE_AGE_SECS))
        .expect("[sweep-e2e] SystemTime::now is before the epoch?");
    touch_modified(&fake_dir, stale).expect("[sweep-e2e] set stale dir mtime");

    assert!(fake_dir.exists());

    let bin = env!("CARGO_BIN_EXE_zmbc-encoder");
    let _ = Command::new(bin)
        .arg("encode")
        .arg("--help")
        .stdin(std::process::Stdio::null())
        .status()
        .expect("[sweep-e2e] spawn zmbc-encoder binary");

    assert!(
        !fake_dir.exists(),
        "[sweep-e2e] FAIL: expected sweep to delete stale `zmbc_` directory at {}",
        fake_dir.display(),
    );
}
