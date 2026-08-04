//! End-to-end integration test for `encode --thumbgrid` — the
//! encode step must generate ALL mandatory data alongside the `.zmbc`:
//!
//! 1. `<out>-thumbgrid.avif` — per-GOP keyframe AVIF contact sheet
//! 2. `<out>-thumbgrid.avif.layout.json` — grid layout + per-cell GOP
//!    provenance + the source framerate (the slider contract)
//! 3. `<out>.thumb.avif` — card thumbnail (first keyframe, fixed
//!    4:3 poster — asserted to decode at exactly 320×240)
//! 4. `thumbnail_frame=0` stamped into the `.zmbc` META chunk
//!
//! Skips cleanly when `ffmpeg` / `ffprobe` are not on PATH.
//!
//! Run:
//! ```text
//! cargo test -p zmbc-encoder --test e2e_thumbgrid -- --nocapture
//! ```

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

fn ffmpeg_available() -> bool {
    Command::new("ffmpeg")
        .arg("-version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn ffprobe_available() -> bool {
    Command::new("ffprobe")
        .arg("-version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

static TEMP_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TestTempDir {
    path: Option<PathBuf>,
    keep: bool,
}

impl TestTempDir {
    fn new(prefix: &str) -> Self {
        let pid = std::process::id();
        let counter = TEMP_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("zmbc_test_{prefix}_{pid}_{counter}"));
        let keep = std::env::var_os("ZMBC_KEEP_TMP").is_some();
        std::fs::create_dir_all(&path).expect("create test temp dir");
        if keep {
            eprintln!(
                "[e2e-thumbgrid] ZMBC_KEEP_TMP=1, keeping temp dir: {}",
                path.display()
            );
        }
        Self {
            path: Some(path),
            keep,
        }
    }

    fn path(&self) -> &Path {
        self.path.as_deref().expect("TestTempDir dropped")
    }
}

impl Drop for TestTempDir {
    fn drop(&mut self) {
        if self.keep {
            return;
        }
        let Some(path) = self.path.take() else { return };
        if let Err(e) = std::fs::remove_dir_all(&path) {
            eprintln!(
                "[e2e-thumbgrid] warning: failed to clean {}: {e}",
                path.display()
            );
        }
    }
}

/// Generate a rawvideo testsrc clip at fixed params (`-an`: no audio —
/// the encoder is called with `--no-audio`).
fn generate_test_clip(
    out: &Path,
    width: u32,
    height: u32,
    framerate_num: u32,
    framerate_den: u32,
    duration_secs: f64,
) {
    let status = Command::new("ffmpeg")
        .args(["-y", "-hide_banner", "-loglevel", "error", "-nostats"])
        .args([
            "-f",
            "lavfi",
            "-i",
            &format!("testsrc=size={width}x{height}:rate={framerate_num}/{framerate_den}"),
            "-t",
            &duration_secs.to_string(),
            "-pix_fmt",
            "rgb24",
            "-c:v",
            "rawvideo",
            "-an",
            "-allow_raw_vfw",
            "1",
        ])
        .arg(out)
        .stdin(std::process::Stdio::null())
        .status()
        .expect("ffmpeg testsrc generation spawn");
    assert!(
        status.success(),
        "ffmpeg testsrc generation failed (out={}, fr={framerate_num}/{framerate_den})",
        out.display()
    );
}

/// Assert the file exists and looks like AVIF (contains the `avif`
/// brand in an `ftyp` box).
fn assert_avif(path: &Path) {
    let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    assert!(
        bytes.windows(4).any(|w| w == b"avif"),
        "{} should be an AVIF file (got {} bytes)",
        path.display(),
        bytes.len()
    );
}

/// Probe the decoded dimensions of an image file (AVIF/PNG/…) via
/// `ffprobe -show_entries stream=width,height`. Returns `None` when
/// ffprobe cannot decode it (bad file / unsupported codec).
fn probe_image_dims(path: &Path) -> Option<(u32, u32)> {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width,height",
            "-of",
            "csv=p=0",
        ])
        .arg(path)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut parts = text.trim().split(',');
    let w: u32 = parts.next()?.trim().parse().ok()?;
    let h: u32 = parts.next()?.trim().parse().ok()?;
    if w == 0 || h == 0 {
        return None;
    }
    Some((w, h))
}

/// the card poster is a fixed 4:3 320×240 stretch (not the old
/// aspect-preserving max-edge downscale), so it always fills the
/// browse-card box. Assert the `<stem>.thumb.avif` decodes at exactly
/// 320×240.
fn assert_card_poster_is_320x240(path: &Path) {
    assert_avif(path);
    let Some((w, h)) = probe_image_dims(path) else {
        panic!("ffprobe could not decode card poster: {}", path.display());
    };
    assert_eq!(
        (w, h),
        (320, 240),
        "card poster {} must be exactly 320×240; got {w}x{h}",
        path.display()
    );
}

/// Encode a clip with `--thumbgrid` through the real binary and assert
/// every mandatory artifact lands next to the `.zmbc`.
#[test]
fn e2e_thumbgrid_generates_all_artifacts() {
    if !ffmpeg_available() || !ffprobe_available() {
        eprintln!("[e2e-thumbgrid] skipping: ffmpeg/ffprobe not on PATH");
        return;
    }
    let tmp = TestTempDir::new("thumbgrid");
    let clip = tmp.path().join("thumb_clip.avi");
    // 60 frames @ 25 fps; keyframe interval 20 → 3 GOPs.
    generate_test_clip(&clip, 64, 48, 25, 1, 2.4);

    let out = tmp.path().join("thumb.zmbc");
    let grid = tmp.path().join("thumb-thumbgrid.avif");
    let layout = tmp.path().join("thumb-thumbgrid.avif.layout.json");
    let card = tmp.path().join("thumb.thumb.avif");

    let bin = env!("CARGO_BIN_EXE_zmbc-encoder");
    let run = Command::new(bin)
        .args([
            "encode",
            "--from-video",
            clip.to_str().unwrap(),
            "-o",
            out.to_str().unwrap(),
            "--mode",
            "zlib",
            "--no-audio",
            "--keyframe-interval",
            "20",
            "--thumbgrid",
        ])
        .stdin(std::process::Stdio::null())
        .output()
        .expect("spawn zmbc-encoder encode --thumbgrid");
    assert!(
        run.status.success(),
        "encode --thumbgrid failed (status={}):\nStderr:\n{}",
        run.status,
        String::from_utf8_lossy(&run.stderr),
    );

    // 1. The .zmbc itself + its integrity.
    assert!(out.is_file(), "missing .zmbc output: {}", out.display());
    let verify = Command::new(bin)
        .args(["verify", "-i", out.to_str().unwrap()])
        .stdin(std::process::Stdio::null())
        .output()
        .expect("spawn zmbc-encoder verify");
    assert!(
        verify.status.success(),
        "verify failed on thumbgrid output:\n{}",
        String::from_utf8_lossy(&verify.stderr)
    );

    // 2. Per-GOP AVIF grid + layout.json.
    assert_avif(&grid);
    let layout_json =
        std::fs::read_to_string(&layout).unwrap_or_else(|e| panic!("read layout.json: {e}"));
    let layout: serde_json::Value =
        serde_json::from_str(&layout_json).unwrap_or_else(|e| panic!("parse layout.json: {e}"));
    assert_eq!(layout["source"], "thumb.zmbc");
    // layout must carry the exact rational framerate.
    assert_eq!(layout["framerate_num"], 25);
    assert_eq!(layout["framerate_den"], 1);
    // 60 frames / kf-20 → 3 GOPs → 3 cells (capped grids report total_gops).
    let cells = layout["cells"].as_array().expect("cells array");
    assert_eq!(cells.len(), 3, "one cell per GOP (60 frames @ kf 20)");
    assert_eq!(layout["total_gops"], 3);
    assert_eq!(cells[0]["frame_count"], 20);
    assert_eq!(cells[0]["col"], 0);
    assert_eq!(cells[0]["row"], 0);
    // Grid dims: 8 cols default → 3 cells = 1 row of 160×120 cells.
    assert_eq!(layout["cols"], 8);
    assert_eq!(layout["rows"], 1);
    assert_eq!(layout["cell_width"], 160);
    assert_eq!(layout["cell_height"], 120);

    // 3. Card thumbnail — fixed 4:3 poster, exactly 320×240.
    assert_card_poster_is_320x240(&card);

    // 4. thumbnail_frame=0 stamped into the META chunk.
    let tags = Command::new(bin)
        .args(["tags", "show", "-i", out.to_str().unwrap()])
        .stdin(std::process::Stdio::null())
        .output()
        .expect("spawn zmbc-encoder tags show");
    assert!(tags.status.success(), "tags show failed");
    let tags_out = String::from_utf8_lossy(&tags.stdout);
    assert!(
        tags_out.contains("thumbnail_frame: 0"),
        "META chunk should carry thumbnail_frame: 0; got:\n{tags_out}"
    );

    eprintln!(
        "[e2e-thumbgrid] PASS: grid {} ({} cells), layout {}, card {}, thumbnail_frame=0",
        grid.display(),
        cells.len(),
        layout["framerate_num"],
        card.display(),
    );
}

/// Bare `--thumbgrid` in a folder output derives
/// `<dir>/<input-stem>-thumbgrid.avif` per input — one grid per encoded
/// input, mirroring bare `--report`.
#[test]
fn e2e_thumbgrid_folder_output_derives_per_input_grid() {
    if !ffmpeg_available() || !ffprobe_available() {
        eprintln!("[e2e-thumbgrid] skipping: ffmpeg/ffprobe not on PATH");
        return;
    }
    let tmp = TestTempDir::new("thumbgrid_folder");
    let clip = tmp.path().join("folder_clip.avi");
    generate_test_clip(&clip, 64, 48, 25, 1, 1.2); // 30 frames

    let out_dir = tmp.path().join("out");
    std::fs::create_dir_all(&out_dir).unwrap();

    let bin = env!("CARGO_BIN_EXE_zmbc-encoder");
    let run = Command::new(bin)
        .args([
            "encode",
            "--from-video",
            clip.to_str().unwrap(),
            "-o",
            out_dir.to_str().unwrap(),
            "--mode",
            "zlib",
            "--no-audio",
            "--thumbgrid",
        ])
        .stdin(std::process::Stdio::null())
        .output()
        .expect("spawn zmbc-encoder encode --thumbgrid (folder output)");
    assert!(
        run.status.success(),
        "folder-output encode failed (status={}):\nStderr:\n{}",
        run.status,
        String::from_utf8_lossy(&run.stderr),
    );

    assert!(out_dir.join("folder_clip.zmbc").is_file());
    assert_avif(&out_dir.join("folder_clip-thumbgrid.avif"));
    assert!(out_dir
        .join("folder_clip-thumbgrid.avif.layout.json")
        .is_file());
    // the card poster is a fixed 4:3 320×240 stretch in folder
    // mode too.
    assert_card_poster_is_320x240(&out_dir.join("folder_clip.thumb.avif"));

    eprintln!(
        "[e2e-thumbgrid] PASS: folder output derived per-input grid + layout + card in {}",
        out_dir.display()
    );
}
