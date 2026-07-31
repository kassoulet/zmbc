//! FFmpeg/FFprobe integration for video probing, palette extraction,
//! raw frame layout detection, and PCM audio extraction.
//!
//! All functions in this module shell out to `ffmpeg` or `ffprobe`
//! binaries on the host system. They are used by both the streaming
//! `--from-video` path and the `--input` path.

use std::path::Path;
use std::process::{Command, Stdio};

use zmbc_core::{Framerate, PixelFormat};

use crate::temp::TempDir;

// ── Path A: ffmpeg-based ingest ────────────────────────────────────────────

#[derive(Debug, Clone)]
pub(crate) struct VideoProbe {
    pub(crate) width: u16,
    pub(crate) height: u16,
    pub(crate) framerate: Framerate,
    pub(crate) pixel_format: PixelFormat,
    pub(crate) has_audio: bool,
    /// Probed audio sample rate (0 if no audio).
    pub(crate) audio_sample_rate: u32,
    /// Probed audio channel count (0 if no audio).
    pub(crate) audio_channels: u8,
    /// Format/container name from ffprobe's `format=format_name`
    /// (e.g. "matroska,webm", "avi"). `None` for raw streams.
    pub(crate) container: Option<String>,
    /// Raw ffprobe `pix_fmt` string preserved for the HTML report
    /// ("rgba", "bgr24", …) alongside the internal `PixelFormat`.
    pub(crate) pixel_format_str: Option<String>,
    /// Duration in seconds from ffprobe's `format=duration`. May
    /// be `0.0` for live / VFR sources without a stream-level tag.
    pub(crate) duration_secs: f64,
    /// Total bitrate in bps from ffprobe's `format=bit_rate`. `None`
    /// for sources that don't report one.
    pub(crate) total_bitrate: Option<u64>,
    /// Audio codec name from `stream=codec_name` (`"aac"`, `"mp3"`,
    /// `"flac"`, …). `None` when there is no audio track.
    pub(crate) audio_codec: Option<String>,
}

pub(crate) fn ffprobe_video(video_path: &str) -> Result<VideoProbe, String> {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width,height,avg_frame_rate,pix_fmt",
            "-show_entries",
            "format=duration,bit_rate,format_name",
            "-of",
            "default=nk=0:nw=1",
        ])
        .arg(video_path)
        .output()
        .map_err(|e| format!("failed to spawn ffprobe: {e}. Is 'ffprobe' on PATH?"))?;

    if !out.status.success() {
        return Err(format!(
            "ffprobe failed (exit {:?}):\n{}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        ));
    }

    let text = String::from_utf8_lossy(&out.stdout);
    let fields = parse_ffprobe_key_value(&text);

    let width: u32 = fields
        .get("width")
        .ok_or_else(|| format!("ffprobe: missing width in {text:?}"))?
        .parse()
        .map_err(|e| format!("ffprobe: bad width: {e}"))?;
    let height: u32 = fields
        .get("height")
        .ok_or_else(|| format!("ffprobe: missing height in {text:?}"))?
        .parse()
        .map_err(|e| format!("ffprobe: bad height: {e}"))?;
    let pix_fmt_str = fields
        .get("pix_fmt")
        .ok_or_else(|| format!("ffprobe: missing pix_fmt in {text:?}"))?
        .as_str();
    let pixel_format = PixelFormat::from_pix_fmt(pix_fmt_str).ok_or_else(|| {
        format!(
            "ffprobe: pix_fmt {pix_fmt_str:?} is not a supported ZMBC pixel format. \
             Re-encode through ffmpeg with a supported pix_fmt (pal8, rgb555, rgb565, bgra)"
        )
    })?;
    let rate = fields
        .get("avg_frame_rate")
        .ok_or_else(|| format!("ffprobe: missing avg_frame_rate in {text:?}"))?
        .as_str();
    // Format fields: duration / bit_rate / format_name.
    // Populated by the second `-show_entries format=...` clause in the
    // ffprobe invocation above. The originals (and pre-O.9b versions)
    // only parsed stream= and discarded the format= fields; the HTML
    // report's `InputStats` needs all three to fill the input section.
    let duration_str = fields.get("duration").map(String::as_str).unwrap_or("");
    let bitrate_str = fields.get("bit_rate").map(String::as_str).unwrap_or("");
    let container_str = fields.get("format_name").map(String::as_str).unwrap_or("");
    let (num, den) = parse_frame_rate_str(rate)?;
    let width_u16 =
        u16::try_from(width).map_err(|_| format!("video width {width} exceeds u16 max"))?;
    let height_u16 =
        u16::try_from(height).map_err(|_| format!("video height {height} exceeds u16 max"))?;
    let framerate = Framerate { num, den };
    if framerate.num == 0 || framerate.den == 0 {
        return Err("framerate ratio has zero component".into());
    }

    let (has_audio, audio_sample_rate, audio_channels) = ffprobe_audio_params(video_path)?;
    let audio_codec = if has_audio {
        ffprobe_audio_codec(video_path)
    } else {
        None
    };

    // Parse the format-CSV columns captured by the 3 `let ..._str` lines
    // above. All three are defensive: ffprobe's `-show_entries format=...`
    // returns blank for sources that don't report a value, so we fall
    // back to `None` / `0.0` rather than erroring the whole probe.
    let duration_secs: f64 = duration_str.parse().unwrap_or(0.0);
    let total_bitrate: Option<u64> = bitrate_str.parse().ok();
    let container: Option<String> = if container_str.is_empty() {
        None
    } else {
        Some(container_str.to_string())
    };

    Ok(VideoProbe {
        width: width_u16,
        height: height_u16,
        framerate,
        pixel_format,
        has_audio,
        audio_sample_rate,
        audio_channels,
        container,
        pixel_format_str: Some(pix_fmt_str.to_string()),
        duration_secs,
        total_bitrate,
        audio_codec,
    })
}

/// Parse `ffprobe -of default=nk=1:nw=1` output into a key/value map.
/// Empty lines and unknown keys are ignored. The value is everything
/// after the first `=` on a line, preserving characters such as commas
/// in container names (e.g. `format_name=matroska,webm`).
fn parse_ffprobe_key_value(output: &str) -> std::collections::HashMap<String, String> {
    let mut map = std::collections::HashMap::new();
    for line in output.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            map.insert(key.trim().to_string(), value.trim().to_string());
        }
    }
    map
}

/// Parse an `ffprobe`-style `avg_frame_rate` value (e.g. `30000/1001` or
/// `50`). The slash form preserves exact NTSC rationals; the bare-integer
/// form accepts only whole-number rates (e.g. `60` → `60/1`). Fractional
/// decimals such as `29.97` are rejected — use the exact rational form
/// (`30000/1001`) instead.
pub(crate) fn parse_frame_rate_str(s: &str) -> Result<(u32, u32), String> {
    if let Some((a, b)) = s.split_once('/') {
        let num: u32 = a
            .trim()
            .parse()
            .map_err(|e| format!("framerate numerator: {e}"))?;
        let den: u32 = b
            .trim()
            .parse()
            .map_err(|e| format!("framerate denominator: {e}"))?;
        if num == 0 || den == 0 {
            return Err("framerate ratio has zero component".into());
        }
        Ok((num, den))
    } else {
        let v: f64 = s.trim().parse().map_err(|e| format!("framerate: {e}"))?;
        if v <= 0.0 {
            return Err("framerate must be > 0".into());
        }
        let truncated = v as u32;
        // Reject non-integer decimals so we never silently round — the
        // caller must use the exact rational form for fractional rates.
        if (truncated as f64 - v).abs() > 1e-9 {
            return Err(format!(
                "framerate '{s}' is not an exact integer; pass as num/den \
                 (e.g. 30000/1001 for 29.97 Hz)"
            ));
        }
        Ok((truncated, 1))
    }
}

/// Probe the audio stream's codec name (`aac`, `opus`, `flac`, …) via a
/// single-stream `-show_entries stream=codec_name` query. `None` when
/// the stream is not present (no audio track) or ffprobe fails to
/// report a codec name (rare; defensive `Option`).
fn ffprobe_audio_codec(video_path: &str) -> Option<String> {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "a:0",
            "-show_entries",
            "stream=codec_name",
            "-of",
            "csv=p=0",
        ])
        .arg(video_path)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let codec = text.trim();
    if codec.is_empty() {
        None
    } else {
        Some(codec.to_string())
    }
}

/// Probe the first audio stream's sample rate and channel count.
/// Returns `(false, 0, 0)` if no audio stream exists, `(true, rate, ch)` otherwise.
fn ffprobe_audio_params(video_path: &str) -> Result<(bool, u32, u8), String> {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "a:0",
            "-show_entries",
            "stream=sample_rate,channels",
            "-of",
            "csv=p=0",
        ])
        .arg(video_path)
        .output()
        .map_err(|e| format!("ffprobe (audio probe): {e}"))?;
    if !out.status.success() || out.stdout.iter().all(|b| b.is_ascii_whitespace()) {
        return Ok((false, 0, 0));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut parts = text.trim().split(',');
    let sample_rate: u32 = parts
        .next()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0);
    let channels: u8 = parts
        .next()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0);
    if sample_rate == 0 || channels == 0 {
        return Ok((false, 0, 0));
    }
    Ok((true, sample_rate, channels))
}

// ── Video-only ZMBV encoding via ffmpeg ────────────────────────────────────

/// Map a [`PixelFormat`] to the ffmpeg `-pix_fmt` argument that will
/// produce matching ZMBV bitstreams on the encoder side.
pub(crate) fn pixel_format_to_ffmpeg_pix_arg(pf: PixelFormat) -> &'static str {
    match pf {
        PixelFormat::Pal8 => "pal8",
        PixelFormat::Rgb555 => "rgb555le",
        PixelFormat::Rgb565 => "rgb565le",
        PixelFormat::Rgb888 => "bgr24",
        PixelFormat::Xrgb8888 => "bgra",
    }
}
/// Extract an optimal 256-color palette for `video_path` by running
/// ffmpeg's `palettegen` filter. Writes a PNG to `png_path` (ffmpeg's
/// `paletteuse` filter expects a PNG with a PLTE chunk as its second
/// input, not raw RGB) and separately converts that PNG to a 768-byte
/// raw RGB24 file at `raw_path` which the caller feeds to the
/// ZmbzEncoder.
///
/// The filter is `palettegen=stats_mode=full` which inspects every
/// pixel in the entire video (via the stats mode) and produces a
/// perceptually-optimal 256-color palette.
///
/// **Lossless guarantee for true 8-bit sources:** the second pass
/// uses this exact palette with `paletteuse`, which is mathematically
/// lossless when the source already uses ≤256 colors. For high-color
/// sources the palette is a 256-color quantization, which is lossy —
/// callers must pass `--force-pal8` to opt into that.
pub(crate) fn extract_pal8_palette_raw(
    video_path: &str,
    png_path: &Path,
    raw_path: &Path,
) -> Result<[u8; 768], String> {
    eprintln!(
        "[zmbc-encoder] extracting pal8 palette: ffmpeg -i {} -vf palettegen=stats_mode=full -frames:v 1 -update 1 {}",
        video_path,
        png_path.display()
    );
    let gen = Command::new("ffmpeg")
        .arg("-y")
        .args(["-hide_banner", "-loglevel", "error", "-nostats"])
        .args(["-i", video_path])
        .args([
            "-vf",
            "palettegen=stats_mode=full",
            "-frames:v",
            "1",
            "-update",
            "1",
        ])
        .arg(png_path)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("failed to spawn ffmpeg (palettegen): {e}"))?;
    if !gen.status.success() {
        return Err(format!(
            "ffmpeg palettegen failed (exit {:?}):\n{}",
            gen.status.code(),
            String::from_utf8_lossy(&gen.stderr)
        ));
    }
    // Convert the PNG palette to raw RGB24 for the ZmbzEncoder.
    // This sidesteps a PNG parser dependency — ffmpeg does the
    // decoding for us.
    eprintln!(
        "[zmbc-encoder] converting palette PNG to raw RGB24: ffmpeg -i {} -f rawvideo -pix_fmt rgb24 {}",
        png_path.display(),
        raw_path.display()
    );
    let conv = Command::new("ffmpeg")
        .arg("-y")
        .args(["-hide_banner", "-loglevel", "error", "-nostats"])
        .args(["-i", &png_path.to_string_lossy()])
        .args(["-f", "rawvideo", "-pix_fmt", "rgb24"])
        .arg(raw_path)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("failed to spawn ffmpeg (palette raw): {e}"))?;
    if !conv.status.success() {
        return Err(format!(
            "ffmpeg palette raw conversion failed (exit {:?}):\n{}",
            conv.status.code(),
            String::from_utf8_lossy(&conv.stderr)
        ));
    }
    let bytes = std::fs::read(raw_path)
        .map_err(|e| format!("read palette '{}': {e}", raw_path.display()))?;
    if bytes.len() != 768 {
        return Err(format!(
            "pal8 palette has {} bytes, expected 768 (256×RGB); the ffmpeg palettegen \
             output must be exactly 256 pixels in RGB24",
            bytes.len()
        ));
    }
    let mut pal = [0u8; 768];
    pal.copy_from_slice(&bytes);
    Ok(pal)
}

/// Apply an old→new index remap to every byte of `frame` in place. Used
/// after luma-sorting a pal8 palette so the raw 8-bit pixels that were
/// emitted against the old palette now reference the new sorted one.
/// Lossless: each input index maps to exactly one output index.
#[cfg(test)]
#[allow(dead_code)]
pub(crate) fn remap_pal8_indices_in_place(frame: &mut [u8], old_to_new: &[u8; 256]) {
    for byte in frame.iter_mut() {
        *byte = old_to_new[*byte as usize];
    }
}

/// Split a flat rawvideo buffer into equal `frame_size`-byte frames.
///
/// Layout of each chunk is `[pixels(0..pixel_bytes)][suffix(pixel_bytes..frame_size)]`.
/// Pixels always live at the start of every chunk; any trailing bytes
/// are decoder-inserted suffix (e.g. a 1024-byte palette plane for pal8,
/// side data, or ffmpeg-internal padding). We drop the suffix here
/// because the encoder only wants pixel bytes — the suffix is
/// metadata that ffmpeg no longer needs once the frame is decoded.
///
/// Returning a buffer that's larger than `pixel_bytes` would shift the
/// encoder's interpretation of subsequent frames and corrupt every
/// pixel-exact round-trip. The previous implementation sliced the
/// interior of each chunk (`[prefix..prefix+pixel_bytes]`) which INVERTED
/// the layout: pixels past `prefix` were dropped from the start and
/// the trailing suffix bytes shifted to the END of the frame. On pal8
/// (1024-byte palette suffix) this manifested as exactly 1024 junk
/// pixels at the bottom-right of every decoded frame, with the leading
/// 1024 pixels missing — the user-visible fingerprint of the bug.
#[cfg(test)]
#[allow(dead_code)]
pub(crate) fn split_raw_frames(
    data: &[u8],
    frame_size: usize,
    pixel_bytes: usize,
) -> Result<Vec<Vec<u8>>, String> {
    if frame_size == 0 {
        return Err("frame size is zero (width × height × bytes_per_pixel)".into());
    }
    // Defensive guard: if a caller hands us `pixel_bytes > frame_size`,
    // `c[..pixel_bytes]` would read into the NEXT chunk on the very
    // first frame. Detect this up-front instead of producing
    // corrupt output. In practice callers always satisfy
    // `pixel_bytes <= frame_size` because `detect_raw_frame_layout`
    // returns `frame_size >= pixel_bytes` (= `pixel_bytes + suffix`).
    if pixel_bytes > frame_size {
        return Err(format!(
            "pixel_bytes ({pixel_bytes}) larger than frame_size ({frame_size}); \
             the suffix-dropping slice would underflow"
        ));
    }
    if !data.len().is_multiple_of(frame_size) {
        return Err(format!(
            "raw video length {} is not a multiple of frame size {frame_size} \
             (ffmpeg emitted padded or truncated frames?)",
            data.len()
        ));
    }
    Ok(data
        .chunks_exact(frame_size)
        .map(|c| c[..pixel_bytes].to_vec())
        .collect())
}

/// Detect the true per-frame output size from ffmpeg rawvideo by running a
/// 1-frame decode and measuring the result.
///
/// When `scale_target` is `Some((w, h))`, the expected pixel count is
/// computed against the scaled (base) dimensions rather than the source
/// dimensions, because ffmpeg's scale filter will have already resized
/// the output before it reaches the rawvideo muxer.
///
/// On a pal8 source with `paletteuse`, ffmpeg emits each rawvideo
/// frame as `[pixel-plane || 256×4-byte palette plane]` (1024-byte
/// suffix per frame). On non-pal8 sources the per-frame size is
/// exactly `width × height × bpp_bytes` and there's no suffix. The
/// returned `frame_size` is the on-disk per-frame size (with the
/// suffix included if any); [`split_raw_frames`] drops it.
///
/// A diagnostic line is printed to stderr when the suffix is non-zero
/// so an operator can correlate the encoded file with the source.
pub(crate) fn detect_raw_frame_layout(
    video_path: &str,
    target_pf: PixelFormat,
    staging: &TempDir,
    width: u16,
    height: u16,
    scale_target: Option<(u16, u16)>,
) -> Result<usize, String> {
    let (out_w, out_h) = scale_target.unwrap_or((width, height));
    let probe_path = staging.path().join("frame_probe.raw");
    let expected_pixel = out_w as usize * out_h as usize * target_pf.bpp_bytes();

    // Decode just one frame to measure the actual per-frame byte count
    // that ffmpeg's decoder emits for this file. Apply the same scale
    // filter as the main decode so we probe the actual per-frame size.
    let mut cmd = Command::new("ffmpeg");
    cmd.arg("-y")
        .args(["-hide_banner", "-loglevel", "error", "-nostats"])
        .args(["-i", video_path]);
    if let Some((sw, sh)) = scale_target {
        cmd.args(["-vf", &format!("scale={sw}:{sh}:flags=neighbor")]);
    }
    cmd.args(["-an", "-frames:v", "1"])
        .args([
            "-f",
            "rawvideo",
            "-pix_fmt",
            pixel_format_to_ffmpeg_pix_arg(target_pf),
        ])
        .arg(&probe_path)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("failed to spawn ffmpeg (frame probe): {e}"))?;

    let raw = std::fs::read(&probe_path)
        .map_err(|e| format!("read frame probe '{}': {e}", probe_path.display()))?;
    let actual_frame_size = raw.len();

    if actual_frame_size < expected_pixel {
        return Err(format!(
            "ffmpeg rawvideo frame is {actual_frame_size} bytes, but expected at least \
             {expected_pixel} (width×height×bpp); decoder appears to be truncating frames"
        ));
    }

    let suffix = actual_frame_size - expected_pixel;
    if suffix > 0 {
        eprintln!(
            "[zmbc-encoder] ffmpeg decoder emits {suffix} bytes suffix per rawvideo frame \
             (frame={actual_frame_size}, pixel={expected_pixel}); dropping suffix"
        );
    }

    Ok(actual_frame_size)
}

pub(crate) fn spawn_ffmpeg_to_pcm(
    video_path: &str,
    pcm_path: &Path,
    sample_rate: u32,
    channels: u8,
) -> Result<(), String> {
    eprintln!(
        "[zmbc-encoder] ffmpeg -i {} -vn -ac {} -ar {} -c:a pcm_s16le -f s16le {}",
        video_path,
        channels,
        sample_rate,
        pcm_path.display()
    );
    let mut cmd = Command::new("ffmpeg");
    cmd.arg("-y")
        .args(["-hide_banner", "-loglevel", "error", "-nostats"])
        .args(["-i", video_path])
        .args([
            "-vn",
            "-ac",
            &channels.to_string(),
            "-ar",
            &sample_rate.to_string(),
            "-c:a",
            "pcm_s16le",
        ])
        .args(["-f", "s16le"])
        .arg(pcm_path);

    let out = cmd
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("failed to spawn ffmpeg (pcm dump): {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "ffmpeg pcm dump failed (exit {:?}):\n{}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(())
}

/// Probe an external audio file for its sample rate, channel count, and
/// duration in seconds. Uses ffprobe to query the first audio stream.
pub(crate) fn probe_external_audio(audio_path: &str) -> Result<(u32, u8, f64), String> {
    // Probe sample rate + channels.
    let (has_audio, sample_rate, channels) = ffprobe_audio_params(audio_path)?;
    if !has_audio {
        return Err(format!(
            "external audio file '{audio_path}' has no detectable audio stream"
        ));
    }

    // Probe duration via format=duration.
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "csv=p=0",
        ])
        .arg(audio_path)
        .output()
        .map_err(|e| format!("failed to spawn ffprobe (external audio): {e}"))?;

    let duration: f64 = if out.status.success() {
        let text = String::from_utf8_lossy(&out.stdout);
        text.trim().parse().unwrap_or(0.0)
    } else {
        0.0
    };

    Ok((sample_rate, channels, duration))
}

/// Encode raw PCM s16le data to an Ogg Opus stream at the given bitrate.
/// Writes PCM to a temp WAV file, runs ffmpeg's libopus encoder with
/// the Ogg muxer (`-f ogg`), and returns the encoded Ogg Opus bytes.
///
/// WAV is used as the intermediate format because it's a well-supported
/// ffmpeg input with explicit sample rate, channels, and bit depth —
/// unlike raw s16le which requires the caller to pass `-ar`, `-ac`,
/// `-f s16le` and risks misalignment. The WAV overhead is ~44 bytes
/// per GOP and is negligible.
///
/// Ogg is used instead of raw Opus (`-f opus`) because Ogg provides
/// self-describing page/packet boundaries so the player can parse
/// individual Opus packets without guessing frame sizes.
pub(crate) fn encode_pcm_to_opus(
    pcm_s16le: &[u8],
    sample_rate: u32,
    channels: u8,
    bitrate_kbps: u32,
) -> Result<Vec<u8>, String> {
    if pcm_s16le.is_empty() {
        return Ok(Vec::new());
    }
    // Write PCM to a temp WAV file. We write the WAV header manually
    // to avoid a dependency on hound/rodio.
    let temp_dir = TempDir::new("zmbc-encoder-opus");
    let wav_path = temp_dir.path().join("gop.wav");
    write_wav_header(&wav_path, pcm_s16le, sample_rate, channels)?;

    let out_path = temp_dir.path().join("gop.ogg");
    eprintln!(
        "[zmbc-encoder] encoding Opus ({} kbps): ffmpeg -i {} -c:a libopus -b:a {}k -f ogg {}",
        bitrate_kbps,
        wav_path.display(),
        bitrate_kbps,
        out_path.display()
    );

    let out = Command::new("ffmpeg")
        .arg("-y")
        .args(["-hide_banner", "-loglevel", "error", "-nostats"])
        .args(["-i", &wav_path.to_string_lossy()])
        .args([
            "-c:a",
            "libopus",
            "-b:a",
            &format!("{}k", bitrate_kbps),
            "-f",
            "ogg",
        ])
        .arg(&out_path)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("failed to spawn ffmpeg (opus encode): {e}"))?;

    if !out.status.success() {
        return Err(format!(
            "ffmpeg opus encode failed (exit {:?}):\n{}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        ));
    }

    let opus_bytes =
        std::fs::read(&out_path).map_err(|e| format!("read opus '{}': {e}", out_path.display()))?;

    // strip the redundant OpusTags Ogg page.  Every GOP carries
    // an identical OpusTags page (vendor string + comment list) because
    // ffmpeg -f ogg produces a self-contained stream per invocation.
    // Stripping it saves ~50–200 bytes per GOP with no effect on
    // decoding — the OpusHead page (codec config) is preserved.
    let stripped = strip_opus_tags(&opus_bytes);
    if stripped.len() < opus_bytes.len() {
        eprintln!(
            "[zmbc-encoder] stripped OpusTags page: {} → {} bytes ({} saved)",
            opus_bytes.len(),
            stripped.len(),
            opus_bytes.len() - stripped.len()
        );
    }

    Ok(stripped)
}

/// Strip the OpusTags Ogg page from an Ogg Opus stream.
///
/// Walks Ogg pages sequentially from the start of `ogg_bytes`.  When a
/// page whose segment data begins with `"OpusTags"` is found, that
/// entire page (Ogg header + segment table + payload) is removed.
/// The OpusHead page (codec config) and all audio data pages are
/// preserved.  Empty input, single-page streams, and streams with no
/// OpusTags page are returned unchanged.
///
/// # Ogg page layout
///
/// | Offset | Size | Field |
/// |--------|------|-------|
/// | 0      | 4    | `"OggS"` capture pattern |
/// | 4      | 1    | version (0) |
/// | 5      | 1    | header type flags |
/// | 6      | 8    | granule position (i64 LE) |
/// | 14     | 4    | serial number (u32 LE) |
/// | 18     | 4    | page sequence number (u32 LE) |
/// | 22     | 4    | CRC32 (u32 LE) |
/// | 26     | 1    | `page_segments` (N) |
/// | 27     | N    | segment table (N × u8) |
/// | 27+N   | …    | segment data |
fn strip_opus_tags(ogg_bytes: &[u8]) -> Vec<u8> {
    if ogg_bytes.is_empty() {
        return ogg_bytes.to_vec();
    }

    let mut out = Vec::with_capacity(ogg_bytes.len());
    let mut pos: usize = 0;
    let mut found_tags = false;

    while pos + 27 <= ogg_bytes.len() {
        if &ogg_bytes[pos..pos + 4] != b"OggS" {
            break; // not an Ogg page — stop
        }
        let n_segments = ogg_bytes[pos + 26] as usize;
        let segment_table_end = pos + 27 + n_segments;
        if segment_table_end > ogg_bytes.len() {
            break;
        }
        // Sum segment sizes to get payload length.
        let payload_len: usize = ogg_bytes[pos + 27..segment_table_end]
            .iter()
            .map(|&s| s as usize)
            .sum();
        let page_end = segment_table_end + payload_len;
        if page_end > ogg_bytes.len() {
            break;
        }

        // Check if this page is the OpusTags page.
        let data_start = pos + 27 + n_segments;
        let is_tags =
            data_start + 8 <= page_end && &ogg_bytes[data_start..data_start + 8] == b"OpusTags";

        if is_tags {
            found_tags = true;
        } else {
            out.extend_from_slice(&ogg_bytes[pos..page_end]);
        }
        pos = page_end;
    }

    if !found_tags {
        return ogg_bytes.to_vec(); // unchanged
    }
    out
}

/// Write a RIFF WAV file from PCM s16le data. Simple header: 16-bit mono/stereo,
/// PCM format (1), no extensible chunk.
fn write_wav_header(
    path: &Path,
    pcm_data: &[u8],
    sample_rate: u32,
    channels: u8,
) -> Result<(), String> {
    use std::io::Write;

    let byte_rate = sample_rate * channels as u32 * 2; // 16-bit = 2 bytes
    let block_align = channels as u16 * 2;
    let data_size = pcm_data.len() as u32;
    let file_size = 36 + data_size; // 36 = header size minus 8-byte RIFF header

    let mut wav = Vec::with_capacity(44 + pcm_data.len());
    // RIFF header
    wav.write_all(b"RIFF").map_err(|e| format!("wav: {e}"))?;
    wav.write_all(&file_size.to_le_bytes())
        .map_err(|e| format!("wav: {e}"))?;
    wav.write_all(b"WAVE").map_err(|e| format!("wav: {e}"))?;
    // fmt chunk
    wav.write_all(b"fmt ").map_err(|e| format!("wav: {e}"))?;
    wav.write_all(&16u32.to_le_bytes()) // chunk size (16 for PCM)
        .map_err(|e| format!("wav: {e}"))?;
    wav.write_all(&1u16.to_le_bytes()) // audio format (1 = PCM)
        .map_err(|e| format!("wav: {e}"))?;
    wav.write_all(&(channels as u16).to_le_bytes())
        .map_err(|e| format!("wav: {e}"))?;
    wav.write_all(&sample_rate.to_le_bytes())
        .map_err(|e| format!("wav: {e}"))?;
    wav.write_all(&byte_rate.to_le_bytes())
        .map_err(|e| format!("wav: {e}"))?;
    wav.write_all(&block_align.to_le_bytes())
        .map_err(|e| format!("wav: {e}"))?;
    wav.write_all(&16u16.to_le_bytes()) // bits per sample
        .map_err(|e| format!("wav: {e}"))?;
    // data chunk
    wav.write_all(b"data").map_err(|e| format!("wav: {e}"))?;
    wav.write_all(&data_size.to_le_bytes())
        .map_err(|e| format!("wav: {e}"))?;
    wav.write_all(pcm_data).map_err(|e| format!("wav: {e}"))?;

    std::fs::write(path, &wav).map_err(|e| format!("write wav '{}': {e}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod strip_opus_tags_tests {
    use super::strip_opus_tags;

    /// Build a minimal Ogg page with the given sequence number and payload.
    ///
    /// The page header fields are all zero/default except for the capture
    /// pattern, serial number (fixed at 1), sequence number, and segment
    /// count. The CRC field is zero — `strip_opus_tags` doesn't validate
    /// checksums.
    fn make_ogg_page(seqno: u32, data: &[u8]) -> Vec<u8> {
        let mut segments = Vec::new();
        let mut remaining = data.len();
        if remaining == 0 {
            segments.push(0);
        } else {
            while remaining > 0 {
                let chunk = std::cmp::min(remaining, 255);
                segments.push(chunk as u8);
                remaining -= chunk;
            }
        }

        let mut page = Vec::new();
        page.extend_from_slice(b"OggS");
        page.push(0); // version
        page.push(0); // flags
        page.extend_from_slice(&0u64.to_le_bytes()); // granule
        page.extend_from_slice(&1u32.to_le_bytes()); // serial
        page.extend_from_slice(&seqno.to_le_bytes()); // seqno
        page.extend_from_slice(&0u32.to_le_bytes()); // CRC
        page.push(segments.len() as u8); // page_segments
        page.extend_from_slice(&segments); // segment table
        page.extend_from_slice(data); // payload
        page
    }

    /// Minimal valid OpusHead: 19 bytes (magic + version + channels + …).
    const OPUS_HEAD: &[u8] = b"OpusHead\x01\x02\x00\x00\x80\xbb\x00\x00\x00\x00\x00";
    /// Minimal OpusTags: 16 bytes (magic + empty vendor string + zero comments).
    const OPUS_TAGS: &[u8] = b"OpusTags\x00\x00\x00\x00\x00\x00\x00\x00";
    /// Arbitrary 8-byte audio data (does not start with "OpusTags").
    const OPUS_AUDIO: &[u8] = b"\x00\x01\x02\x03\x04\x05\x06\x07";

    // ── happy-path tests ──────────────────────────────────────────

    #[test]
    fn strips_opus_tags_page_from_three_page_stream() {
        let mut stream = Vec::new();
        stream.extend_from_slice(&make_ogg_page(0, OPUS_HEAD));
        stream.extend_from_slice(&make_ogg_page(1, OPUS_TAGS));
        stream.extend_from_slice(&make_ogg_page(2, OPUS_AUDIO));

        let out = strip_opus_tags(&stream);

        // Expected: page 0 (OpusHead) + page 2 (audio), page 1 removed.
        let mut expected = Vec::new();
        expected.extend_from_slice(&make_ogg_page(0, OPUS_HEAD));
        expected.extend_from_slice(&make_ogg_page(2, OPUS_AUDIO));
        assert_eq!(out, expected);

        // Spot-check: first page seqno = 0, data = OpusHead.
        let page0_overhead = 27 + (out[26] as usize); // header + segment table
        assert_eq!(&out[18..22], &0u32.to_le_bytes(), "page 0 seqno");
        assert_eq!(
            &out[page0_overhead..page0_overhead + OPUS_HEAD.len()],
            OPUS_HEAD,
            "page 0 data"
        );

        // Spot-check: second page seqno = 2 (gap from removed page 1).
        let p2_start = make_ogg_page(0, OPUS_HEAD).len();
        assert_eq!(
            &out[p2_start + 18..p2_start + 22],
            &2u32.to_le_bytes(),
            "page 2 seqno"
        );
        let p2_overhead = 27 + (out[p2_start + 26] as usize);
        let p2_payload_start = p2_start + p2_overhead;
        assert_eq!(
            &out[p2_payload_start..p2_payload_start + OPUS_AUDIO.len()],
            OPUS_AUDIO,
            "page 2 data"
        );
    }

    // ── edge-case tests ───────────────────────────────────────────

    #[test]
    fn empty_input_returns_empty() {
        let out = strip_opus_tags(&[]);
        assert!(out.is_empty());
    }

    #[test]
    fn single_page_without_opus_tags_is_unchanged() {
        let stream = make_ogg_page(0, OPUS_HEAD);
        let out = strip_opus_tags(&stream);
        assert_eq!(out, stream);
    }

    #[test]
    fn stream_without_opus_tags_is_unchanged() {
        let mut stream = Vec::new();
        stream.extend_from_slice(&make_ogg_page(0, OPUS_HEAD));
        stream.extend_from_slice(&make_ogg_page(1, OPUS_AUDIO));
        stream.extend_from_slice(&make_ogg_page(2, OPUS_AUDIO));

        let out = strip_opus_tags(&stream);
        assert_eq!(out, stream);
    }

    // ── robustness tests: truncated input ─────────────────────────

    #[test]
    fn truncated_segment_table_returns_stream_unchanged() {
        let mut stream = make_ogg_page(0, OPUS_HEAD);

        // Build a page whose header claims 5 segments but the segment
        // table itself is truncated (only 2 bytes provided).
        let mut bad_page = make_ogg_page(1, OPUS_TAGS);
        bad_page[26] = 5; // claim 5 segments
        bad_page.truncate(27 + 2); // only 2 bytes of segment table
        stream.extend_from_slice(&bad_page);

        let out = strip_opus_tags(&stream);
        // When no OpusTags page is found (the parser breaks on the
        // malformed page before reaching one), the original input is
        // returned unchanged.
        assert_eq!(out, stream);
    }

    #[test]
    fn truncated_payload_returns_stream_unchanged() {
        let mut stream = make_ogg_page(0, OPUS_HEAD);

        // Build a page whose segment table sum exceeds the remaining
        // bytes (payload itself is truncated).
        let mut bad_page = make_ogg_page(1, OPUS_TAGS);
        let trunc_len = bad_page.len() - 5; // chop off last 5 bytes
        bad_page.truncate(trunc_len);
        stream.extend_from_slice(&bad_page);

        let out = strip_opus_tags(&stream);
        // When no OpusTags page is found (the parser breaks on the
        // malformed page before reaching one), the original input is
        // returned unchanged.
        assert_eq!(out, stream);
    }

    // ── robustness test: non-Ogg prefix ───────────────────────────

    #[test]
    fn non_ogg_prefix_returns_input_unchanged() {
        // 30 bytes starting with something other than "OggS" — the
        // while loop enters (≥27 bytes) and hits the non-OggS break.
        let input = [0u8; 30];
        let out = strip_opus_tags(&input);
        assert_eq!(out, input.as_slice());
    }
}

#[cfg(test)]
mod ffprobe_key_value_tests {
    use super::parse_ffprobe_key_value;

    #[test]
    fn basic_width_height_pix_fmt() {
        let input = "width=640\nheight=400\npix_fmt=bgr0";
        let map = parse_ffprobe_key_value(input);
        assert_eq!(map.get("width"), Some(&"640".to_string()));
        assert_eq!(map.get("height"), Some(&"400".to_string()));
        assert_eq!(map.get("pix_fmt"), Some(&"bgr0".to_string()));
    }

    #[test]
    fn preserves_commas_in_container_name() {
        let input = "format_name=matroska,webm\nduration=0.502000\nbit_rate=14415426";
        let map = parse_ffprobe_key_value(input);
        assert_eq!(map.get("format_name"), Some(&"matroska,webm".to_string()));
        assert_eq!(map.get("duration"), Some(&"0.502000".to_string()));
        assert_eq!(map.get("bit_rate"), Some(&"14415426".to_string()));
    }

    #[test]
    fn ignores_blank_lines_and_missing_equals() {
        let input = "width=640\n\nheight=400\nfoobar\npix_fmt=bgr0";
        let map = parse_ffprobe_key_value(input);
        assert_eq!(map.get("width"), Some(&"640".to_string()));
        assert_eq!(map.get("height"), Some(&"400".to_string()));
        assert_eq!(map.get("pix_fmt"), Some(&"bgr0".to_string()));
        assert!(!map.contains_key("foobar"));
    }

    #[test]
    fn value_with_equals_sign_is_preserved_after_first_split() {
        let input = "some_key=a=b=c";
        let map = parse_ffprobe_key_value(input);
        assert_eq!(map.get("some_key"), Some(&"a=b=c".to_string()));
    }
}
