#![allow(clippy::doc_lazy_continuation)]
//! E2E test that runs `zmbc-encoder verify` on every `.zmbc` file in the
//! `avi-zmbc/` reference directory and panics if any file fails the
//! integrity + full-decode walk.
//!
//! # What it locks down
//!
//! The `verify` subcommand exercises:
//! 1. Whole-stream CRC-32C vs footer trailer.
//! 2. Per-GOP CRC-32C for every block.
//! 3. Video decode of every frame (keyframe + deltas) via
//!    `ZmbvDecoder::decode_gop_atomic`.
//! 4. Audio FLAC pipeline for every GOP (`fLaC` magic + STREAMINFO stub).
//!
//! This test bundles all reference fixtures into one assertion so a
//! regression that silently corrupts any fixture (e.g. a header-size
//! change, a codec-buffer overflow, a footer-index miscalculation)
//! surfaces here as a clear `FAIL: N/M files failed verify` panic.
//!
//! # Gating
//!
//! `#[ignore]` so the test doesn't run in `cargo test` by default — it
//! requires the `avi-zmbc/` reference directory to be present (generated
//! by `scripts/zmbv-pipeline.sh`). Without the fixtures the test skips
//! with a diagnostic `eprintln!`.
//!
//! Run explicitly with:
//! ```text
//! cargo test -p zmbc-encoder --test e2e_verify_all_fixtures -- --ignored --nocapture
//! ```

use std::path::PathBuf;
use std::process::Command;

// ── layout ───────────────────────────────────────────────────────────────

/// Workspace root: grandparent of `CARGO_MANIFEST_DIR` (`zmbc-encoder/`).
fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("zmbc-encoder manifest dir has a parent (= workspace root)")
        .to_path_buf()
}

/// Path to the `avi-zmbc/` reference directory at the workspace root.
fn fixtures_dir() -> PathBuf {
    workspace_root().join("avi-zmbc")
}

// ── The test ─────────────────────────────────────────────────────────────

#[test]
#[ignore = "e2e verify-all: requires avi-zmbc/ directory with .zmbc reference files"]
fn verify_all_reference_fixtures() {
    let dir = fixtures_dir();
    if !dir.exists() {
        eprintln!(
            "[verify-all-e2e] SKIPPING: avi-zmbc/ not found at {}. \\\n\
             Generate reference fixtures via `scripts/zmbv-pipeline.sh` and \\\n\
             then re-run with `--ignored --nocapture`.",
            dir.display()
        );
        return;
    }

    // Collect all .zmbc files.
    let mut entries: Vec<PathBuf> = match std::fs::read_dir(&dir) {
        Ok(rd) => rd
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|ext| ext == "zmbc"))
            .collect(),
        Err(e) => {
            eprintln!("[verify-all-e2e] SKIPPING: failed to read avi-zmbc/ directory: {e}");
            return;
        }
    };
    entries.sort(); // deterministic order

    if entries.is_empty() {
        eprintln!(
            "[verify-all-e2e] SKIPPING: no .zmbc files found in {}",
            dir.display()
        );
        return;
    }

    let bin = env!("CARGO_BIN_EXE_zmbc-encoder");
    let total = entries.len();
    let mut failed: Vec<(PathBuf, String)> = Vec::new();
    let mut passed: usize = 0;

    for file in &entries {
        eprintln!(
            "[verify-all-e2e] verifying {} ...",
            file.file_name().unwrap_or_default().to_string_lossy()
        );

        let output = Command::new(bin)
            .args(["verify", "-i"])
            .arg(file)
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap_or_else(|e| panic!("spawn zmbc-encoder verify for {}: {e}", file.display()));

        if output.status.success() {
            // Print the final summary line from verify output (the
            // "OK: N/M blocks clean; X frames walked; .zmbc file is bit-rot-free." line).
            if let Ok(stdout) = String::from_utf8(output.stdout) {
                if let Some(ok_line) = stdout.lines().last() {
                    eprintln!("[verify-all-e2e]   {ok_line}");
                }
            }
            passed += 1;
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr).to_string();
            let stdout = String::from_utf8_lossy(&output.stdout).to_string();
            let detail = if !stderr.is_empty() {
                format!("stderr: {stderr}")
            } else if !stdout.is_empty() {
                // The last non-empty line of stdout typically has the summary.
                stdout
                    .lines()
                    .rfind(|l| !l.is_empty())
                    .unwrap_or(&stdout)
                    .to_string()
            } else {
                "no output".to_string()
            };
            eprintln!(
                "[verify-all-e2e]   FAIL: {}",
                file.file_name().unwrap_or_default().to_string_lossy()
            );
            failed.push((file.clone(), detail));
        }
    }

    // Summary.
    eprintln!("\n[verify-all-e2e] === SUMMARY: {passed}/{total} files passed verify ===");
    if !failed.is_empty() {
        eprintln!("[verify-all-e2e] FAILURES:");
        for (file, detail) in &failed {
            eprintln!(
                "  - {}  ({detail})",
                file.file_name().unwrap_or_default().to_string_lossy()
            );
        }
    }

    assert!(
        failed.is_empty(),
        "{}/{} reference .zmbc files FAILED verify. See stderr above for per-file details.\n\
         Re-run with --nocapture for full verify output:\n  \
         cargo test -p zmbc-encoder --test e2e_verify_all_fixtures -- --ignored --nocapture",
        failed.len(),
        total,
    );

    eprintln!("[verify-all-e2e] OK: all {total} reference .zmbc files passed verify.");
}
