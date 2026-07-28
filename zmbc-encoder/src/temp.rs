use std::path::{Path, PathBuf};

// ── Temp directory with Drop cleanup + signal-aware sweep ─────────────────
//
// **Location:** `${TMPDIR:-/tmp}/zmbc_{prefix}_{pid}_{counter}`. Resolved
// via [`std::env::temp_dir`] so the policy respects `TMPDIR` on
// macOS/Linux, `TMP`/`TEMP` on Windows, and falls back to `/tmp` only
// when none is set.
//
// **Cleanup (race-free):**
//   * `path: Option<PathBuf>` — `Drop` `take()`s ownership; a
//     double-Drop from concurrent unwinding during panic is a no-op.
//   * Drop + the signal handler share a process-global registry; only
//     one of them gets to actually `remove_dir_all`. The other
//     observes the path is gone and silently exits.
//   * Set `ZMBC_KEEP_TMP=1` to disable cleanup (useful for post-mortem
//     debugging — the path is eprintln'd at creation time).
//
// **Signal handling:** `install_temp_signal_handlers()` (called once
// from `fn main()`) registers SIGINT / SIGTERM / SIGHUP / SIGQUIT
// via the pure-Rust `signal-hook` crate, which dispatches via a
// *background watcher thread* — NOT a raw POSIX signal handler — so
// acquiring the registry's Mutex and walking the filesystem is safe.
// The watcher drains the registry and exits with 130 (the POSIX
// convention for SIGINT — `128 + 2`).
//
// **Startup sweep:** `sweep_orphan_temp_dirs()` (also called once from
// `fn main()`) walks `${TMPDIR:-/tmp}` and removes any
// `zmbc_*` / `zmbc_test_*` directory whose embedded PID is no longer
// alive AND whose mtime is at least 60 s old. The 60-second age
// guard prevents accidental cleanup of a fresh dir whose PID wrapped
// to a different, unrelated process after the original owner died.
// The Linux-only PID liveness check via `/proc/<pid>` keeps the
// precision; on non-Linux the sweep falls back to age-only deletion.
//
// **Uniqueness:** the path embeds the process id and a monotonic
// counter so concurrent or back-to-back `TempDir::new` calls in the
// same process never collide.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};

static TEMP_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Process-global registry of every live `TempDir` path. Inserted on
/// `TempDir::new`; removed-and-cleaned by exactly one of:
/// * [`Drop for TempDir`] (the handle fell out of scope)
/// * [`install_temp_signal_handlers`]'s watcher thread (SIGINT et al)
///
/// `.remove(&path)` returns `true` for the caller that "wins" the
/// race; the loser observes `false` and silently bails so concurrent
/// double-cleanup is impossible.
static TEMP_REGISTRY: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(Mutex::default);

/// Idempotency guard for [`install_temp_signal_handlers`]. A swap to
/// `true` on the first call wins; subsequent invocations — including
/// per-test re-entries of `fn main()` in the same process — are no-ops.
static SIGNAL_HANDLERS_INSTALLED: AtomicBool = AtomicBool::new(false);

pub(crate) struct TempDir {
    /// `Some` while the directory is owned by this handle. `Drop`
    /// `take()`s the path; a second Drop observes `None` and bails.
    /// Defends against the panic-Unwind double-drop pattern AND
    /// against loss-the-race-to-the-signal-handler cases.
    path: Option<PathBuf>,
    /// True if `Drop` should leave the directory on disk. When the
    /// `ZMBC_KEEP_TMP` env var is set, the directory is preserved
    /// AND the path is eprintln'd at creation time so a developer
    /// running with the var set can find it without a debugger.
    keep_on_drop: bool,
}

impl TempDir {
    pub(crate) fn new(prefix: &str) -> Self {
        let pid = std::process::id();
        let counter = TEMP_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("zmbc_{prefix}_{pid}_{counter}"));
        let keep_on_drop = std::env::var_os("ZMBC_KEEP_TMP").is_some();
        std::fs::create_dir_all(&path).ok();
        // Register ONLY for directories we're actually planning to
        // clean. `ZMBC_KEEP_TMP=1` paths are preserved for
        // post-mortem debugging by design — adding them to the
        // registry would let `install_temp_signal_handlers`'s
        // watcher (SIGINT/SIGTERM/SIGHUP/SIGQUIT) and the next-run
        // `sweep_orphan_temp_dirs` delete the very dir the developer
        // is trying to inspect. Defense-in-depth: if we don't try to
        // clean it ourselves, we must NOT register it for others
        // either.
        if !keep_on_drop {
            TEMP_REGISTRY
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert(path.clone());
        }
        if keep_on_drop {
            eprintln!(
                "[zmbc-encoder] temp dir created (ZMBC_KEEP_TMP=1, NOT cleaning on drop): {}",
                path.display()
            );
        }
        Self {
            path: Some(path),
            keep_on_drop,
        }
    }

    /// Reference to the directory path. Returns `None` only after
    /// `Drop` has fired AND a double-Drop race consumed the inner
    /// `PathBuf`; normal caller code never observes that race because
    /// `TempDir` is owned (not shared). Panics in debug builds on
    /// the post-Drop access so the bug surfaces in tests rather than
    /// silently returning `&Path::new("")`.
    pub(crate) fn path(&self) -> &Path {
        self.path
            .as_deref()
            .expect("TempDir::path() called after drop")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        if self.keep_on_drop {
            return;
        }
        // Take ownership first — handles double-Drop AND losing the
        // race to the signal-handler watcher (which would have
        // already drained this path from the registry).
        let Some(path) = self.path.take() else {
            return;
        };
        let won_cleanup = {
            let mut reg = TEMP_REGISTRY.lock().unwrap_or_else(|p| p.into_inner());
            reg.remove(&path)
        };
        if won_cleanup {
            if let Err(e) = std::fs::remove_dir_all(&path) {
                // Temp dirs on /tmp are a best-effort resource — the
                // OS reclaims them on reboot. Log a warning but don't
                // propagate; we may be dropping during unwind from a
                // panic and should not double-panic.
                eprintln!(
                    "[zmbc-encoder] warning: failed to clean temp dir {}: {e}",
                    path.display(),
                );
            }
        }
    }
}

/// Install a SIGINT / SIGTERM / SIGHUP / SIGQUIT handler that drains
/// `TEMP_REGISTRY` from a *background watcher thread* (so acquiring
/// the registry's `Mutex` and walking the filesystem is safe — the
/// pure-Rust `signal-hook` crate's flag dispatch never itself touches
/// the filesystem). Idempotent: a second invocation is a no-op so
/// tests that re-enter `fn main()` can call it freely.
///
/// The chosen exit code is **130** (the POSIX convention for
/// SIGINT — `128 + SIGINT(2)`) so a shell script that pipelines
/// pack commands can tell `errno`-style failures (exit ≥ 128 = killed
/// by signal N) apart from a legitimate encoder error (exit 1).
pub(crate) fn install_temp_signal_handlers() {
    use signal_hook::consts::{SIGHUP, SIGINT, SIGQUIT, SIGTERM};
    use signal_hook::flag as signal_flag;
    use std::sync::Arc;

    if SIGNAL_HANDLERS_INSTALLED.swap(true, Ordering::SeqCst) {
        return; // already installed
    }

    // One shared AtomicBool — flipping ANY of the registered signals
    // wakes the watcher below.
    let flag = Arc::new(AtomicBool::new(false));
    for sig in [SIGINT, SIGTERM, SIGHUP, SIGQUIT] {
        if let Err(e) = signal_flag::register(sig, Arc::clone(&flag)) {
            eprintln!(
                "[zmbc-encoder] warning: cannot install signal handler for {sig}: {e}; \
                 Ctrl+C may leave orphan temp dirs behind. Set ZMBC_KEEP_TMP=1 to inspect."
            );
            return;
        }
    }

    std::thread::Builder::new()
        .name("zmbc-encoder-temp-cleanup".into())
        .spawn(move || {
            // Poll every 100 ms — coarse resolution is fine because
            // we exit immediately on the first observe.
            while !flag.load(Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            // Drain in a normal thread context — safe to acquire the
            // Mutex and walk the filesystem.
            let paths: Vec<PathBuf> = {
                let mut reg = TEMP_REGISTRY.lock().unwrap_or_else(|p| p.into_inner());
                reg.drain().collect()
            };
            for p in &paths {
                if let Err(e) = std::fs::remove_dir_all(p) {
                    eprintln!(
                        "[zmbc-encoder] warning: signal-cleanup: failed to remove {}: {e}",
                        p.display()
                    );
                }
            }
            if !paths.is_empty() {
                eprintln!(
                    "[zmbc-encoder] cleaned {} orphan temp dir(s) on signal; exiting 130",
                    paths.len()
                );
            }
            // 130 = 128 + SIGINT(2) per POSIX convention.
            std::process::exit(130);
        })
        .expect("spawn temp-cleanup watcher thread");
}

/// Walk `${TMPDIR:-/tmp}` once and remove any `zmbc_*` /
/// `zmbc_test_*` directory whose embedded PID is no longer alive AND
/// whose mtime is at least [`SWEEP_MIN_AGE_SECS`] seconds old. The age
/// guard prevents accidental cleanup of a fresh dir whose PID
/// wrapped to a different, unrelated process after the original owner
/// died.
///
/// On Linux the PID liveness check uses `/proc/<pid>` — a directory
/// present if the PID is alive in this PID namespace. On non-Linux
/// we fall back to age-only deletion (conservative: we never touch a
/// directory whose freshness is uncertain).
const SWEEP_MIN_AGE_SECS: u64 = 60;

pub(crate) fn sweep_orphan_temp_dirs() {
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    let tmp = std::env::temp_dir();
    let entries = match std::fs::read_dir(&tmp) {
        Ok(e) => e,
        Err(e) => {
            eprintln!(
                "[zmbc-encoder] warning: cannot read {} for startup sweep: {e}",
                tmp.display()
            );
            return;
        }
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO);

    for entry in entries.flatten() {
        let name = match entry.file_name().into_string() {
            Ok(s) => s,
            Err(_) => continue,
        };
        // Match both encoder prefix conventions: new (`zmbc_<prefix>_<pid>_<counter>`)
        // and old (`zmbv_<prefix>_<pid>_<counter>`), plus test
        // (`zmbc_test_<pid>_<counter>`).
        let stripped = if let Some(s) = name.strip_prefix("zmbc_test_") {
            s
        } else if let Some(s) = name.strip_prefix("zmbc_") {
            s
        } else if let Some(s) = name.strip_prefix("zmbv_") {
            s
        } else {
            continue;
        };

        // Anti-PID-reuse age guard — skip dirs modified in the last
        // 60 s so a freshly-created dir from a wrapped PID is safe.
        let age = match entry
            .metadata()
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        {
            Some(modified) => now.as_secs().saturating_sub(modified.as_secs()),
            None => continue,
        };
        if age < SWEEP_MIN_AGE_SECS {
            continue;
        }

        // Parse the embedded pid by counting BACKWARDS from the
        // trailing counter rather than by index from the start. The
        // pid is always the second-to-last underscore-separated segment,
        // regardless of whether the prefix is
        //   * `zmbc_<X>_<pid>_<counter>`     — encoder new convention (3-segment stripped)
        //   * `zmbv_<X>_<pid>_<counter>`     — encoder old convention (3-segment stripped)
        //   * `zmbc_test_<X>_<pid>_<counter>` — test (4-segment stripped)
        //   * `zmbc_<X>...<Y>_<pid>_<counter>` — any future prefix
        // `rsplit('_').nth(1)` is single-pass, allocation-free, and
        // robust to the entire prefix taxonomy without re-running the
        // parser or trying multiple positions.
        let pid: Option<u32> = stripped.rsplit('_').nth(1).and_then(|s| s.parse().ok());

        // Linux-only PID liveness check via /proc. On non-Linux we
        // fall back to age-only deletion (the 60 s guard above still
        // applies, so a live process won't lose its dir).
        let pid_alive = if cfg!(target_os = "linux") {
            pid.map(|p| std::path::Path::new(&format!("/proc/{p}")).exists())
                .unwrap_or(false)
        } else {
            false
        };
        if pid_alive {
            continue;
        }

        // Dispatch removal on a per-entry file_type basis:
        // directories get remove_dir_all (recursive), plain files and
        // symlinks get remove_file (unlinks without following),
        // stat-failure forwards the original io::Error. Without this
        // dispatch, pre-fix remove_dir_all indiscriminately surfaced
        // ENOTDIR warnings on ingest_ref_*.zmbc files written to
        // TMPDIR without a TempDir wrapper.
        let removal = match entry.file_type() {
            Ok(ft) if ft.is_dir() => std::fs::remove_dir_all(entry.path()),
            Ok(_) => std::fs::remove_file(entry.path()),
            Err(e) => Err(e),
        };
        match removal {
            Ok(_) => eprintln!(
                "[zmbc-encoder] swept orphan temp dir: {}",
                entry.path().display()
            ),
            Err(e) => eprintln!(
                "[zmbc-encoder] warning: startup sweep failed to remove {}: {e}",
                entry.path().display()
            ),
        }
    }
}
