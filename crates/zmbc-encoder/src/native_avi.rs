//! Native ZMBV+PCM AVI input: demux + decode entirely in-process, no ffmpeg.
//!
//! When a `--from-video` input is a ZMBV-encoded AVI (the DOSBox capture
//! format), the streaming encoder decodes it with `zmbc-avi` (RIFF/AVI
//! demux) + `zmbv-decoder` (ZMBV frame decode) instead of shelling out to
//! ffmpeg. The frame/audio contracts mirror the ffmpeg pipe exactly, so
//! `streaming.rs` can swap sources per input:
//!
//! - Frames are raw pixel buffers in the stream's native bpp layout
//!   (1/2/3/4 bytes per pixel), nearest-neighbour resized when a scale
//!   target is negotiated — identical to ffmpeg's
//!   `scale=WxH:flags=neighbor` rawvideo pipe.
//! - Audio arrives as per-frame FLAC slices (`flac_slices_from_pcm` over
//!   the concatenated `01wb`/`01bd` PCM chunks), identical to
//!   `extract_per_frame_flac`'s output.
//!
//! Non-ZMBV inputs keep the ffmpeg path untouched: [`probe_native`]
//! returns `Ok(None)` for anything it cannot decode natively.

use std::fs::File;
use std::sync::mpsc;

use zmbc_avi::avi::{self, AviReader};
use zmbv_decoder::Decoder;

use zmbc_core::{AudioCodec, Framerate, PixelFormat};

use crate::audio::slices_from_pcm;
use crate::ffmpeg::VideoProbe;

/// A probed native ZMBV input: a [`VideoProbe`] indistinguishable from
/// `ffprobe_video`'s output, plus the pal8 palette from the stream's first
/// keyframe (only meaningful for 8 bpp sources).
pub(crate) struct NativeInput {
    pub(crate) probe: VideoProbe,
    /// 768-byte RGB palette from the first ZMBV keyframe (pal8 sources).
    pub(crate) palette: Option<[u8; 768]>,
}

/// Try to open `path` as a ZMBV AVI.
///
/// Returns `Ok(None)` when the file is not an AVI, does not carry a ZMBV
/// stream, or has audio the native path cannot represent (non-16-bit PCM) —
/// the ffmpeg path then handles it. On success, the first keyframe is
/// decoded to learn the REAL stream pixel format (the AVI header's
/// BITMAPINFO is often wrong — DOSBox writes 32 bpp there regardless of the
/// actual stream format) and the pal8 palette, and the remaining chunks are
/// counted (header-only) for a duration estimate.
pub(crate) fn probe_native(path: &str) -> Result<Option<NativeInput>, String> {
    let file = File::open(path).map_err(|e| format!("open {path}: {e}"))?;
    let (mut reader, info, audio) = match AviReader::open(file) {
        Ok(t) => t,
        Err(_) => return Ok(None), // not an AVI → ffmpeg handles it
    };
    if !avi::is_zmbv_fourcc(&info.codec_fourcc) {
        return Ok(None);
    }
    // The per-GOP audio splice is hardcoded to 16-bit s16le (O.9b); a
    // non-16-bit track (e.g. 8-bit PCM) is routed back to ffmpeg, which
    // converts to s16le for us.
    if let Some(a) = &audio {
        if a.bits_per_sample != 16 {
            return Ok(None);
        }
    }

    let mut dec = Decoder::new(info.width, info.height);
    let mut pixel_format: Option<PixelFormat> =
        info.pixel_format_fmt.and_then(Decoder::fmt_to_pixel_format);
    let mut palette: Option<[u8; 768]> = None;

    // Pass 1a: decode the first non-empty video chunk for the real fmt byte
    // + palette. (ZMBV streams start with a keyframe, so this also
    // initialises the decoder state used by the frame reader below.)
    while let Some((tag, payload)) = reader.next_chunk()? {
        if (&tag == b"00dc" || &tag == b"00db") && !payload.is_empty() {
            dec.decode(&payload)
                .map_err(|e| format!("{path}: first ZMBV frame decode failed: {e}"))?;
            pixel_format = Some(
                Decoder::fmt_to_pixel_format(dec.pixel_format_fmt())
                    .unwrap_or(PixelFormat::Xrgb8888),
            );
            if dec.bpp() == 8 {
                palette = Some(*dec.palette_ref());
            }
            break;
        }
    }

    // Pass 1b: header-only count of the remaining chunks for the duration
    // estimate (video_count / fps). Empty video chunks (DOSBox "screen
    // unchanged" markers, size 0) are dropped by the ffmpeg demuxer and the
    // native reader alike, so they must not count as frames here.
    let mut video_count: u64 = 1; // the chunk consumed above
    while let Some((tag, size)) = reader.next_chunk_skip()? {
        if (&tag == b"00dc" || &tag == b"00db") && size > 0 {
            video_count += 1;
        }
    }

    let framerate = Framerate {
        num: info.fps_num,
        den: info.fps_den.max(1),
    };
    let pixel_format = pixel_format.unwrap_or(PixelFormat::Xrgb8888);
    let has_audio = audio.is_some();
    let duration_secs = if framerate.num > 0 {
        video_count as f64 * framerate.den as f64 / framerate.num as f64
    } else {
        0.0
    };
    let probe = VideoProbe {
        width: info.width,
        height: info.height,
        framerate,
        pixel_format,
        has_audio,
        audio_sample_rate: audio.as_ref().map(|a| a.sample_rate).unwrap_or(0),
        audio_channels: audio.as_ref().map(|a| a.channels).unwrap_or(0),
        container: Some("avi".to_string()),
        pixel_format_str: Some(match pixel_format {
            PixelFormat::Pal8 => "pal8".to_string(),
            PixelFormat::Rgb555 => "rgb555le".to_string(),
            PixelFormat::Rgb565 => "rgb565le".to_string(),
            PixelFormat::Rgb888 => "bgr24".to_string(),
            PixelFormat::Xrgb8888 => "bgra".to_string(),
        }),
        duration_secs,
        total_bitrate: None,
        audio_codec: if has_audio {
            Some("pcm".to_string())
        } else {
            None
        },
    };
    Ok(Some(NativeInput { probe, palette }))
}

/// Reader-thread body for a native ZMBV input — mirrors
/// `ffmpeg::stream_read_frames`'s contract: each decoded frame (raw bytes
/// in the stream's pixel layout, nearest-neighbour resized to
/// `out_w × out_h` when a scale target is set) is sent over `tx`; errors
/// are sent as `Err`; EOF drops `tx` (the main thread's `recv()` returns
/// `Err`).
pub(crate) fn read_frames_native(
    path: &str,
    src_w: u16,
    src_h: u16,
    out_w: u16,
    out_h: u16,
    frame_size: usize,
    tx: mpsc::SyncSender<Result<Vec<u8>, String>>,
) {
    let file = match File::open(path) {
        Ok(f) => f,
        Err(e) => {
            let _ = tx.send(Err(format!("open {path}: {e}")));
            return;
        }
    };
    let (mut reader, _info, _audio) = match AviReader::open(file) {
        Ok(t) => t,
        Err(e) => {
            let _ = tx.send(Err(format!("AVI reopen {path}: {e}")));
            return;
        }
    };
    let mut dec = Decoder::new(src_w, src_h);
    while let Ok(Some((tag, payload))) = reader.next_chunk() {
        if &tag != b"00dc" && &tag != b"00db" {
            continue;
        }
        if payload.is_empty() {
            continue; // DOSBox "screen unchanged" marker — ffmpeg drops these too
        }
        if let Err(e) = dec.decode(&payload) {
            let _ = tx.send(Err(format!("native decode {path}: {e}")));
            return;
        }
        let raw = match dec.raw_frame_ref() {
            Some(r) => r,
            None => {
                let _ = tx.send(Err(format!("native decode {path}: no frame after decode")));
                return;
            }
        };
        let bpp = dec.bpp();
        let bpp_bytes = match bpp {
            8 | 15 | 16 | 24 | 32 => (bpp as usize + 7) / 8, // 8→1, 15/16→2, 24→3, 32→4
            other => {
                let _ = tx.send(Err(format!(
                    "native decode {path}: unsupported ZMBV bpp {other}"
                )));
                return;
            }
        };
        let frame = if out_w != src_w || out_h != src_h {
            nearest_neighbor_resize_raw(raw, src_w, src_h, bpp_bytes, out_w, out_h)
        } else {
            raw.to_vec()
        };
        if frame.len() != frame_size {
            let _ = tx.send(Err(format!(
                "native decode {path}: frame {out_w}x{out_h}×{bpp_bytes}b = {} bytes, expected {frame_size}",
                frame.len()
            )));
            return;
        }
        if tx.send(Ok(frame)).is_err() {
            return; // receiver dropped — main thread is gone
        }
    }
}

/// Per-frame audio slices extracted natively from the AVI's PCM audio
/// chunks (`01wb`/`01bd`). The intermediate follows the target codec
/// (FLAC slices for a FLAC target, raw s16le PCM for an Opus target —
/// see `audio` module docs), mirroring `extract_per_frame_audio` so the
/// GOP audio splice is identical regardless of source. Empty when the
/// AVI has no audio chunks.
pub(crate) fn native_audio_slices(
    path: &str,
    fr: Framerate,
    sample_rate: u32,
    channels: u8,
    target_codec: AudioCodec,
) -> Result<Vec<Vec<u8>>, String> {
    let file = File::open(path).map_err(|e| format!("open {path}: {e}"))?;
    let (mut reader, _info, _audio) = AviReader::open(file)?;
    let mut pcm = Vec::new();
    while let Some((tag, payload)) = reader.next_chunk()? {
        if avi::is_audio_chunk(&tag) {
            pcm.extend_from_slice(&payload);
        }
    }
    if pcm.is_empty() {
        return Ok(Vec::new());
    }
    eprintln!(
        "[zmbc-encoder] native AVI audio: {} bytes PCM ({} Hz, {} ch)",
        pcm.len(),
        sample_rate,
        channels
    );
    slices_from_pcm(&pcm, fr, sample_rate, channels, target_codec)
}

/// Decode up to `n` frames from a native ZMBV input and return them as
/// RGBA8888, for content-based zoom detection.
///
/// Frames are sampled at positions spread evenly across the whole stream
/// (fractions `i/(n+1)` of the frame count, mirroring the ffmpeg zoom
/// probe's spread strategy) rather than from the start of the file. A
/// capture that opens with a long solid intro (black title card, boot
/// sequence) would otherwise feed the detector nothing but solid frames,
/// starving it of votes — e.g. `xtal_004.avi`'s first 8 frames are all
/// black. The very first and last frames are avoided (capture artifacts
/// are most likely there).
///
/// ZMBV deltas depend on their keyframe chain, so every frame is decoded
/// sequentially to advance decoder state; only the sampled indices are
/// converted to RGBA and kept. This is a single decode pass — cheaper
/// than the ffmpeg path, which decodes up to each of its seek points.
pub(crate) fn native_rgba_sample(
    path: &str,
    src_w: u16,
    src_h: u16,
    n: usize,
) -> Result<Vec<Vec<u8>>, String> {
    if n == 0 {
        return Ok(Vec::new());
    }
    let file = File::open(path).map_err(|e| format!("open {path}: {e}"))?;
    let (mut reader, _info, _audio) = AviReader::open(file)?;

    // Pass 1: header-only count of non-empty video chunks. Empty chunks
    // (DOSBox "screen unchanged" markers) are dropped by the decode pass
    // below, so they must not count as frames here either.
    let mut video_count: u64 = 0;
    while let Some((tag, size)) = reader.next_chunk_skip()? {
        if (&tag == b"00dc" || &tag == b"00db") && size > 0 {
            video_count += 1;
        }
    }
    if video_count == 0 {
        return Ok(Vec::new());
    }

    // Target indices spread across the stream: i/(n+1) fractions. When
    // n >= video_count the fractions collapse onto every frame index.
    let mut targets: Vec<u64> = (1..=n)
        .map(|i| (video_count * i as u64) / (n as u64 + 1))
        .collect();
    targets.sort_unstable();
    targets.dedup();

    // Pass 2: reopen and decode sequentially, keeping only targeted frames.
    let file = File::open(path).map_err(|e| format!("open {path}: {e}"))?;
    let (mut reader, _info, _audio) = AviReader::open(file)?;
    let mut dec = Decoder::new(src_w, src_h);
    let mut frames = Vec::with_capacity(targets.len());
    let mut idx: u64 = 0;
    let mut ti = 0usize;
    while let Some((tag, payload)) = reader.next_chunk()? {
        if (&tag != b"00dc" && &tag != b"00db") || payload.is_empty() {
            continue;
        }
        let targeted = ti < targets.len() && idx == targets[ti];
        dec.decode(&payload)
            .map_err(|e| format!("native zoom probe decode: {e}"))?;
        if targeted {
            let raw = dec
                .raw_frame_ref()
                .ok_or("native zoom probe: no frame after decode")?;
            frames.push(zmbc_core::raw_to_rgba(raw, dec.bpp(), dec.palette_ref()));
            ti += 1;
            if ti == targets.len() {
                break;
            }
        }
        idx += 1;
    }
    Ok(frames)
}

/// Nearest-neighbour resize of a raw pixel buffer (`bpp` bytes per pixel),
/// matching ffmpeg's `scale=WxH:flags=neighbor` used by the ffmpeg pipe
/// (both downscaling for zoom detection and the occasional block-align
/// clip). Identity when the dimensions already match.
pub(crate) fn nearest_neighbor_resize_raw(
    raw: &[u8],
    sw: u16,
    sh: u16,
    bpp: usize,
    dw: u16,
    dh: u16,
) -> Vec<u8> {
    if dw == sw && dh == sh {
        return raw.to_vec();
    }
    let (sw, sh, dw, dh) = (sw as usize, sh as usize, dw as usize, dh as usize);
    let mut out = Vec::with_capacity(dw * dh * bpp);
    for y in 0..dh {
        let sy = y * sh / dh;
        let src_row = sy * sw * bpp;
        for x in 0..dw {
            let sx = x * sw / dw;
            let src = src_row + sx * bpp;
            out.extend_from_slice(&raw[src..src + bpp]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// Minimal ZMBV AVI builder for tests: 8bpp (pal8) video stream with
    /// optional PCM audio stream.
    fn chunk(tag: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(tag);
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(payload);
        if payload.len() % 2 == 1 {
            out.push(0);
        }
        out
    }

    fn list(list_type: &[u8; 4], content: &[u8]) -> Vec<u8> {
        let mut payload = Vec::new();
        payload.extend_from_slice(list_type);
        payload.extend_from_slice(content);
        chunk(b"LIST", &payload)
    }

    /// zlib-compress `raw` (zlib format, not gzip) — the same codec the
    /// real DOSBox encoder uses for `comp=1` frames.
    fn zlib_compress(raw: &[u8]) -> Vec<u8> {
        use flate2::{Compress, Compression, FlushCompress};
        let mut comp = Compress::new(Compression::default(), true);
        let mut z = Vec::with_capacity(raw.len() + 64);
        comp.compress_vec(raw, &mut z, FlushCompress::Finish)
            .unwrap();
        z
    }

    /// Build a ZMBV keyframe payload in the real DOSBox layout:
    /// `[flags][pad][comp][fmt][bw][bh]` (block size is one byte each) then
    /// the zlib-compressed stream whose FIRST 768 inflated bytes are the
    /// palette (8bpp) followed by the raw 8-bit pixels.
    fn zmbv_keyframe(width: u16, height: u16) -> Vec<u8> {
        let mut out = Vec::new();
        out.push(0x01); // flags: keyframe
        out.push(0x00); // pad byte (not interpreted)
        out.push(1); // comp: zlib
        out.push(1); // format version byte (v0.1)
        out.push(4); // fmt: 8bpp
        out.push(8); // block width
        out.push(8); // block height
                     // Inflated payload: palette(768) + raw pixels (constant gray)
        let palette: Vec<u8> = (0..256)
            .flat_map(|i| [i as u8, (255 - i as u8), (i as u8) / 2])
            .collect();
        let n = width as usize * height as usize;
        let mut raw = palette;
        raw.extend(std::iter::repeat(128u8).take(n));
        out.extend_from_slice(&zlib_compress(&raw));
        out
    }

    /// Build a non-pal8 ZMBV keyframe (15/16/24/32 bpp): same DOSBox header
    /// but the zlib-compressed stream is raw pixels only (the decoder only
    /// consumes a palette prefix for 8 bpp). `fmt` is the ZMBV fmt byte:
    /// 5 = rgb555, 6 = rgb565 (see `Decoder::fmt_to_pixel_format`).
    fn zmbv_raw_keyframe(width: u16, height: u16, fmt: u8, pixels: &[u8]) -> Vec<u8> {
        assert_eq!(
            pixels.len(),
            width as usize * height as usize * 2,
            "raw keyframe must be width*height*2 bytes (LE pixel words)"
        );
        let mut out = Vec::new();
        out.push(0x01); // flags: keyframe
        out.push(0x00); // pad byte (not interpreted)
        out.push(1); // comp: zlib
        out.push(1); // format version byte (v0.1)
        out.push(fmt); // fmt: 5 = 15bpp rgb555, 6 = 16bpp rgb565
        out.push(8); // block width
        out.push(8); // block height
        out.extend_from_slice(&zlib_compress(pixels));
        out
    }

    fn build_avi(video_chunks: &[Vec<u8>], with_audio: bool) -> Vec<u8> {
        build_avi_with_bitcount(video_chunks, with_audio, 8)
    }

    /// Like [`build_avi`] but with a custom strf `biBitCount`. Set it to 32
    /// to mimic DOSBox, which writes 32 bpp into the BITMAPINFO regardless
    /// of the stream's real format — the native probe must learn the truth
    /// from the first keyframe's fmt byte.
    fn build_avi_with_bitcount(
        video_chunks: &[Vec<u8>],
        with_audio: bool,
        bit_count: u16,
    ) -> Vec<u8> {
        const W: i32 = 320;
        const H: i32 = 200;
        let mut avih = vec![0u8; 56];
        avih[0..4].copy_from_slice(&25_000u32.to_le_bytes()); // 40 fps

        let mut v_strh = vec![0u8; 56];
        v_strh[0..4].copy_from_slice(b"vids");
        v_strh[4..8].copy_from_slice(b"ZMBV");
        v_strh[20..24].copy_from_slice(&100u32.to_le_bytes());
        v_strh[24..28].copy_from_slice(&4000u32.to_le_bytes()); // 40 fps

        let mut v_strf = vec![0u8; 40];
        v_strf[0..4].copy_from_slice(&40u32.to_le_bytes());
        v_strf[4..8].copy_from_slice(&W.to_le_bytes());
        v_strf[8..12].copy_from_slice(&H.to_le_bytes());
        v_strf[14..16].copy_from_slice(&bit_count.to_le_bytes());
        v_strf[16..20].copy_from_slice(b"ZMBV");

        let v_strl = list(
            b"strl",
            &[chunk(b"strh", &v_strh), chunk(b"strf", &v_strf)].concat(),
        );

        let mut streams = vec![chunk(b"avih", &avih), v_strl];

        if with_audio {
            let mut a_strh = vec![0u8; 56];
            a_strh[0..4].copy_from_slice(b"auds");
            a_strh[4..8].copy_from_slice(b"\x01\x00\x00\x00");
            a_strh[20..24].copy_from_slice(&1u32.to_le_bytes());
            a_strh[24..28].copy_from_slice(&44100u32.to_le_bytes());

            let mut a_strf = vec![0u8; 18];
            a_strf[0..2].copy_from_slice(&1u16.to_le_bytes()); // PCM
            a_strf[2..4].copy_from_slice(&2u16.to_le_bytes()); // stereo
            a_strf[4..8].copy_from_slice(&44100u32.to_le_bytes());
            a_strf[8..12].copy_from_slice(&176400u32.to_le_bytes());
            a_strf[12..14].copy_from_slice(&4u16.to_le_bytes());
            a_strf[14..16].copy_from_slice(&16u16.to_le_bytes());

            streams.push(list(
                b"strl",
                &[chunk(b"strh", &a_strh), chunk(b"strf", &a_strf)].concat(),
            ));
        }

        let hdrl = list(b"hdrl", &streams.concat());

        let mut movi_content = Vec::new();
        for (i, vc) in video_chunks.iter().enumerate() {
            if with_audio {
                // one stereo 16-bit PCM frame per video frame: 1100 pairs
                // ≈ 1102.5 pairs at 40 fps (44100/40) → 3 chunks = 3 slices
                let pcm: Vec<u8> = vec![0u8; 1100 * 4];
                movi_content.extend_from_slice(&chunk(b"01wb", &pcm));
            }
            movi_content.extend_from_slice(&chunk(b"00dc", vc));
            if i == 0 {
                // DOSBox "screen unchanged" marker must be skipped
                movi_content.extend_from_slice(&chunk(b"00dc", &[]));
            }
        }
        let movi = list(b"movi", &movi_content);

        let mut form = Vec::new();
        form.extend_from_slice(b"AVI ");
        form.extend_from_slice(&hdrl);
        form.extend_from_slice(&movi);

        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(form.len() as u32).to_le_bytes());
        out.extend_from_slice(&form);
        out
    }

    fn write_tmp(avi: &[u8], name: &str) -> String {
        let dir = std::env::temp_dir().join("zmbc-native-avi-test");
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join(name);
        std::fs::write(&p, avi).unwrap();
        p.to_string_lossy().into_owned()
    }

    #[test]
    fn probe_detects_zmbv_avi() {
        let avi = build_avi(&[zmbv_keyframe(320, 200)], false);
        let path = write_tmp(&avi, "probe-basic.avi");
        let native = probe_native(&path).unwrap().expect("native ZMBV probe");
        assert_eq!(native.probe.width, 320);
        assert_eq!(native.probe.height, 200);
        assert_eq!(native.probe.pixel_format, PixelFormat::Pal8);
        assert_eq!(native.probe.framerate.num, 4000);
        assert_eq!(native.probe.framerate.den, 100);
        assert!(!native.probe.has_audio);
        assert!(native.palette.is_some());
        assert_eq!(native.palette.unwrap()[0..3], [0, 255, 0]);
        // duration: 1 frame (empty marker skipped) at 40 fps = 0.025 s
        assert!((native.probe.duration_secs - 0.025).abs() < 1e-9);
    }

    #[test]
    fn probe_with_audio_and_non_avi_fallbacks() {
        // ZMBV + PCM audio
        let avi = build_avi(&[zmbv_keyframe(320, 200)], true);
        let path = write_tmp(&avi, "probe-audio.avi");
        let native = probe_native(&path).unwrap().expect("native ZMBV probe");
        assert!(native.probe.has_audio);
        assert_eq!(native.probe.audio_sample_rate, 44100);
        assert_eq!(native.probe.audio_channels, 2);
        assert_eq!(native.probe.audio_codec.as_deref(), Some("pcm"));

        // Not an AVI at all → ffmpeg fallback
        let path = write_tmp(b"this is not a RIFF file at all", "probe-notavi.bin");
        assert!(probe_native(&path).unwrap().is_none());

        // AVI but not ZMBV → ffmpeg fallback
        let path = write_tmp(
            &build_avi(&[zmbv_keyframe(320, 200)], false),
            "probe-xvid.avi",
        );
        // (builder always writes ZMBV fourcc; construct a non-ZMBV variant)
        let raw = std::fs::read(&path).unwrap();
        let mut non_zmbv = raw.clone();
        // patch BOTH the strh handler and the strf compression fourcc to XVID
        let mut patched = 0;
        let mut search_from = 0;
        while patched < 2 {
            let pos = non_zmbv[search_from..]
                .windows(4)
                .position(|w| w == b"ZMBV")
                .expect("fourcc present")
                + search_from;
            for i in 0..4 {
                non_zmbv[pos + i] = b"XVID"[i];
            }
            search_from = pos + 4;
            patched += 1;
        }
        let path = write_tmp(&non_zmbv, "probe-xvid.avi");
        assert!(probe_native(&path).unwrap().is_none());
    }

    /// DoD gap 2 — the native probe must handle 15/16-bpp streams.
    /// Uses a DOSBox-realistic wrong BITMAPINFO (biBitCount=32) so the
    /// asserted format can only come from decoding the first keyframe.
    #[test]
    fn probe_detects_15_and_16_bpp_streams() {
        let pattern: Vec<u8> = (0..(320usize * 200))
            .flat_map(|i| (if i % 2 == 0 { 0x7FFFu16 } else { 0x0000 }).to_le_bytes())
            .collect();
        for (fmt, expected) in [(5u8, PixelFormat::Rgb555), (6, PixelFormat::Rgb565)] {
            let avi =
                build_avi_with_bitcount(&[zmbv_raw_keyframe(320, 200, fmt, &pattern)], false, 32);
            let path = write_tmp(&avi, &format!("probe-{expected:?}.avi"));
            let native = probe_native(&path).unwrap().expect("native ZMBV probe");
            assert_eq!(native.probe.width, 320);
            assert_eq!(native.probe.height, 200);
            assert_eq!(native.probe.pixel_format, expected);
            assert!(!native.probe.has_audio);
            assert!(
                native.palette.is_none(),
                "{expected:?} streams carry no palette"
            );
        }
    }

    /// DoD gap 2 — the native frame reader must emit 2-byte-per-pixel
    /// raw frames for 16-bpp streams (pal8 is 1 byte/pixel, so a bpp
    /// confusion would show up as a wrong frame size or shifted pixels).
    #[test]
    fn frame_reader_handles_16bpp_raw_frames() {
        let n = 320usize * 200;
        let mut pattern = Vec::with_capacity(n * 2);
        for i in 0..n {
            let w = if i % 2 == 0 { 0xF800u16 } else { 0x07E0 }; // red/green
            pattern.extend_from_slice(&w.to_le_bytes());
        }
        let avi = build_avi_with_bitcount(
            &[
                zmbv_raw_keyframe(320, 200, 6, &pattern),
                zmbv_raw_keyframe(320, 200, 6, &pattern),
            ],
            false,
            16,
        );
        let path = write_tmp(&avi, "frames-16bpp.avi");
        let (tx, rx) = mpsc::sync_channel::<Result<Vec<u8>, String>>(4);
        let handle = std::thread::spawn(move || {
            read_frames_native(&path, 320, 200, 320, 200, n * 2, tx);
        });
        let mut frames = Vec::new();
        while let Ok(frame) = rx.recv() {
            frames.push(frame.expect("frame decode ok"));
        }
        handle.join().unwrap();
        assert_eq!(
            frames.len(),
            2,
            "both keyframes decode, empty marker skipped"
        );
        assert_eq!(frames[0].len(), n * 2, "16bpp frames are 2 bytes/pixel");
        assert_eq!(&frames[0][0..2], &[0x00, 0xF8], "first pixel red (LE)");
        assert_eq!(&frames[0][2..4], &[0xE0, 0x07], "second pixel green (LE)");
        assert_eq!(frames[1], frames[0]);
    }

    /// DoD gap 2 — content-zoom sampling converts 15/16-bpp raw frames
    /// to RGBA with the right channel expansion (5-5-5 / 5-6-5 bit
    /// replication), so zoom detection sees correct colours for these
    /// streams instead of channel-swapped garbage.
    #[test]
    fn native_rgba_sample_converts_15_and_16_bpp() {
        let n = 320usize * 200;

        // rgb555 (fmt 5): alternating black / white — 0x7FFF expands each
        // 5-bit channel to 0xFF via bit replication.
        let mut rgb555 = Vec::with_capacity(n * 2);
        for i in 0..n {
            let w = if i % 2 == 0 { 0x0000u16 } else { 0x7FFF };
            rgb555.extend_from_slice(&w.to_le_bytes());
        }
        let avi = build_avi_with_bitcount(&[zmbv_raw_keyframe(320, 200, 5, &rgb555)], false, 32);
        let path = write_tmp(&avi, "sample-15bpp.avi");
        let rgba = native_rgba_sample(&path, 320, 200, 1).unwrap();
        assert_eq!(&rgba[0][0..4], &[0, 0, 0, 255], "pixel 0 black");
        assert_eq!(&rgba[0][4..8], &[255, 255, 255, 255], "pixel 1 white");

        // rgb565 (fmt 6): red (0xF800) / green (0x07E0) — 5-6-5 packing.
        let mut rgb565 = Vec::with_capacity(n * 2);
        for i in 0..n {
            let w = if i % 2 == 0 { 0xF800u16 } else { 0x07E0 };
            rgb565.extend_from_slice(&w.to_le_bytes());
        }
        let avi = build_avi_with_bitcount(&[zmbv_raw_keyframe(320, 200, 6, &rgb565)], false, 32);
        let path = write_tmp(&avi, "sample-16bpp.avi");
        let rgba = native_rgba_sample(&path, 320, 200, 1).unwrap();
        assert_eq!(&rgba[0][0..4], &[255, 0, 0, 255], "pixel 0 red");
        assert_eq!(&rgba[0][4..8], &[0, 255, 0, 255], "pixel 1 green");
    }

    /// spread-sampling regression-lock: a capture whose opening
    /// frames are solid (xtal_004's first 8 frames are black intro) must
    /// still yield content frames — the sampler spreads its targets across
    /// the whole stream (i/(n+1) fractions) instead of taking the first N
    /// frames, which would starve the zoom detector of votes.
    #[test]
    fn native_rgba_sample_spreads_across_solid_intro() {
        let n = 320usize * 200;
        let solid = |word: u16| -> Vec<u8> {
            let mut px = Vec::with_capacity(n * 2);
            for _ in 0..n {
                px.extend_from_slice(&word.to_le_bytes());
            }
            px
        };
        // 10 frames: 0..7 solid black (intro), 8 = solid red, 9 = solid
        // green. n=8 targets are 10*i/9 for i in 1..=8 → indices 1..8,
        // so the LAST returned frame is index 8 (red) — the old
        // first-8-frames sampler would have returned indices 0..7 (all
        // black) and missed it entirely.
        let mut chunks = Vec::new();
        for _ in 0..8 {
            chunks.push(zmbv_raw_keyframe(320, 200, 6, &solid(0x0000)));
        }
        chunks.push(zmbv_raw_keyframe(320, 200, 6, &solid(0xF800))); // red
        chunks.push(zmbv_raw_keyframe(320, 200, 6, &solid(0x07E0))); // green
        let avi = build_avi_with_bitcount(&chunks, false, 16);
        let path = write_tmp(&avi, "sample-spread-intro.avi");

        let rgba = native_rgba_sample(&path, 320, 200, 8).unwrap();
        assert_eq!(rgba.len(), 8, "8 spread targets over 10 frames");
        // Sampled indices are 1..8 → last frame is the red content frame.
        assert_eq!(&rgba[7][0..3], &[255, 0, 0], "last sample = frame 8 (red)");
        // At least one non-black frame made it past the solid intro.
        assert!(
            rgba.iter().any(|f| f[..3] != [0, 0, 0]),
            "sampler must reach content past the solid intro"
        );
    }

    /// n >= frame count: targets collapse onto every frame index, so a
    /// short stream returns all its frames (no index is skipped).
    #[test]
    fn native_rgba_sample_n_larger_than_frame_count_returns_all() {
        let n = 320usize * 200;
        let solid = |word: u16| -> Vec<u8> {
            let mut px = Vec::with_capacity(n * 2);
            for _ in 0..n {
                px.extend_from_slice(&word.to_le_bytes());
            }
            px
        };
        let chunks = vec![
            zmbv_raw_keyframe(320, 200, 6, &solid(0x0000)),
            zmbv_raw_keyframe(320, 200, 6, &solid(0xF800)),
        ];
        let avi = build_avi_with_bitcount(&chunks, false, 16);
        let path = write_tmp(&avi, "sample-all.avi");
        let rgba = native_rgba_sample(&path, 320, 200, 8).unwrap();
        assert_eq!(rgba.len(), 2, "both frames returned when n >= count");
        assert_eq!(&rgba[0][0..3], &[0, 0, 0]);
        assert_eq!(&rgba[1][0..3], &[255, 0, 0]);
    }

    #[test]
    fn resize_preserves_corner_pixels_and_size() {
        // 4x2 grayscale 1bpp raw
        let raw: Vec<u8> = vec![10, 20, 30, 40, 50, 60, 70, 80];
        let out = nearest_neighbor_resize_raw(&raw, 4, 2, 1, 2, 1);
        assert_eq!(out, vec![10, 30]);
        let out = nearest_neighbor_resize_raw(&raw, 4, 2, 1, 8, 4);
        assert_eq!(out.len(), 32);
        assert_eq!(out[0], 10); // top-left
                                // identity
        let out = nearest_neighbor_resize_raw(&raw, 4, 2, 1, 4, 2);
        assert_eq!(out, raw);

        // 16bpp (2 bytes/pixel, LE words): 4x2 → 2x1 keeps whole words 0
        // and 2 (nearest-neighbour maps x→sx = x*4/2, so sx=0 and sx=2).
        let words: [u16; 8] = [
            0xFFFF, 0x0000, 0x1234, 0xABCD, 0x5555, 0xAAAA, 0x1111, 0x2222,
        ];
        let mut raw16 = Vec::with_capacity(16);
        for w in words {
            raw16.extend_from_slice(&w.to_le_bytes());
        }
        let out = nearest_neighbor_resize_raw(&raw16, 4, 2, 2, 2, 1);
        assert_eq!(out.len(), 4);
        assert_eq!(&out[0..2], &[0xFF, 0xFF]);
        assert_eq!(&out[2..4], &[0x34, 0x12]);
    }

    #[test]
    fn audio_slices_match_frame_count() {
        // 3 video frames + PCM; per-frame slices must total 3 (one per frame)
        let avi = build_avi(
            &[
                zmbv_keyframe(320, 200),
                zmbv_keyframe(320, 200),
                zmbv_keyframe(320, 200),
            ],
            true,
        );
        let path = write_tmp(&avi, "audio-slices.avi");
        // FLAC target → per-frame FLAC streams.
        let slices = native_audio_slices(
            &path,
            Framerate {
                num: 4000,
                den: 100,
            },
            44100,
            2,
            AudioCodec::Flac,
        )
        .unwrap();
        // 3 chunks of 2204 bytes = 3 frames of ~1102 samples each
        assert_eq!(slices.len(), 3);
        for s in &slices {
            assert!(s.len() > 30, "per-frame FLAC should be a real FLAC stream");
            assert_eq!(&s[0..4], b"fLaC");
        }

        // Opus target → raw s16le PCM slices (no FLAC intermediate).
        let slices = native_audio_slices(
            &path,
            Framerate {
                num: 4000,
                den: 100,
            },
            44100,
            2,
            AudioCodec::Opus,
        )
        .unwrap();
        assert_eq!(slices.len(), 3);
        for s in &slices {
            assert!(!s.is_empty());
            assert_ne!(
                &s[0..4],
                b"fLaC",
                "Opus target must skip the FLAC intermediate"
            );
            assert_eq!(s.len() % 4, 0, "stereo 16-bit slices are 4-byte aligned");
        }
    }

    #[test]
    fn frame_reader_skips_empty_chunks_and_resizes() {
        let avi = build_avi(&[zmbv_keyframe(320, 200), zmbv_keyframe(320, 200)], false);
        let path = write_tmp(&avi, "frames.avi");
        let (tx, rx) = mpsc::sync_channel::<Result<Vec<u8>, String>>(4);
        let handle = std::thread::spawn(move || {
            read_frames_native(&path, 320, 200, 320, 200, 320 * 200, tx);
        });
        let mut frames = Vec::new();
        while let Ok(frame) = rx.recv() {
            frames.push(frame.expect("frame decode ok"));
        }
        handle.join().unwrap();
        assert_eq!(frames.len(), 2, "empty marker must be skipped");
        assert_eq!(frames[0].len(), 320 * 200);
        assert_eq!(frames[0][0], 128);
    }

    #[test]
    fn cursor_reader_is_reusable() {
        // AviReader is generic over Read+Seek — prove the same code paths
        // work over in-memory buffers (used by tests of zmbc-avi itself).
        let avi = build_avi(&[zmbv_keyframe(320, 200)], false);
        let (mut reader, info, _) = AviReader::open(Cursor::new(avi)).unwrap();
        assert_eq!(info.width, 320);
        assert!(reader.next_chunk_skip().unwrap().is_some());
    }
}
