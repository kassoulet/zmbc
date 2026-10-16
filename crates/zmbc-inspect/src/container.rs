//! `container` subcommand — fast accept/reject of an uploaded MKV that is
//! meant to be an AV1 + Opus rendition (the "AV1 fallback" upload path).
//!
//! Matroska is EBML, and EBML cannot be checked by scanning bytes: element IDs
//! and sizes are variable-length integers, and strings are length-prefixed with
//! no terminator (so the `DocType` string is not findable with a text search).
//! The elements have to be walked.
//!
//! The walk is deliberately bounded. Per the Matroska spec `Info` and `Tracks`
//! precede the first `Cluster`, so the verdict comes from the front of the
//! file: the reader loads at most [`SCAN_CAP`] bytes and refuses (rather than
//! reading gigabytes) when the required elements are not in that window.
//!
//! Checks, in cost order:
//!
//! 1. **EBML header** — magic, then `DocType` is `matroska` (or `webm`, which
//!    is the same format with a stricter codec set and a better web story).
//! 2. **Segment size** — a declared size larger than the file is a reject; an
//!    unknown size (live muxing) is allowed.
//! 3. **`Info`** — `Duration` (a video without a duration cannot be
//!    catalogued) resolved with `TimestampScale`.
//! 4. **`Tracks`** — every video track is `V_AV1`, at least one audio track is
//!    `A_OPUS`, and the first video track has a positive geometry.
//!
//! Extra tracks (a second audio, subtitles) are accepted and ignored: real
//! captures carry them and none of them affect the rendition's video.
//!
//! The verdict is `Ok(())` for valid, `Err(reason)` for invalid — the CLI
//! prints `VALID`/`INVALID` and the relay gates `put_object` on it, exactly
//! like the `.zmbc` [`crate::validate`] path.

use std::fs::File;
use std::io::{Cursor, Read};
use std::time::Instant;

/// How much of the file the walk may read. `Info`/`Tracks` precede the first
/// `Cluster`, so a larger window only ever means "not a front-loaded Matroska".
const SCAN_CAP: usize = 4 * 1024 * 1024;

// ── EBML element IDs (as written, marker bits included) ────────────────────
const EBML_HEADER: u32 = 0x1A45_DFA3;
const DOC_TYPE: u32 = 0x4282;
const SEGMENT: u32 = 0x1853_8067;
const INFO: u32 = 0x1549_A966;
const TRACKS: u32 = 0x1654_AE6B;
const CLUSTER: u32 = 0x1F43_B675;
const TIMESTAMP_SCALE: u32 = 0x2AD7B1;
const DURATION: u32 = 0x4489;
const TRACK_ENTRY: u32 = 0xAE;
const TRACK_TYPE: u32 = 0x83;
const CODEC_ID: u32 = 0x86;
const VIDEO: u32 = 0xE0;
const AUDIO: u32 = 0xE1;
const PIXEL_WIDTH: u32 = 0xB0;
const PIXEL_HEIGHT: u32 = 0xBA;
const SAMPLING_FREQUENCY: u32 = 0xB5;
const CHANNELS: u32 = 0x9F;

/// Matroska's default `TimestampScale` (1 ms in nanoseconds).
const DEFAULT_TIMESTAMP_SCALE: u64 = 1_000_000;

/// One `TrackEntry`, reduced to what the accept/reject decision needs.
#[derive(Debug, Clone, Default)]
pub(crate) struct Track {
    /// 1 = video, 2 = audio, 17 = subtitle, …
    pub(crate) track_type: u64,
    pub(crate) codec_id: String,
    pub(crate) width: Option<u64>,
    pub(crate) height: Option<u64>,
    pub(crate) channels: Option<u64>,
    pub(crate) sample_rate_hz: Option<f64>,
}

impl Track {
    fn is_video(&self) -> bool {
        self.track_type == 1
    }

    fn is_audio(&self) -> bool {
        self.track_type == 2
    }
}

/// What the walk extracted from a Matroska file.
#[derive(Debug, Clone, Default)]
pub(crate) struct Container {
    pub(crate) doc_type: String,
    /// Declared `Segment` size, `None` when the muxer wrote "unknown".
    pub(crate) segment_size: Option<u64>,
    pub(crate) timestamp_scale: u64,
    /// `Info > Duration` in timestamp ticks, when present.
    pub(crate) duration_ticks: Option<f64>,
    pub(crate) tracks: Vec<Track>,
}

impl Container {
    /// Duration in seconds, when `Info > Duration` is present.
    pub(crate) fn duration_secs(&self) -> Option<f64> {
        let ticks = self.duration_ticks?;
        let scale = if self.timestamp_scale == 0 {
            DEFAULT_TIMESTAMP_SCALE
        } else {
            self.timestamp_scale
        };
        Some(ticks * scale as f64 / 1e9)
    }

    /// The first video track (the rendition's video).
    pub(crate) fn video(&self) -> Option<&Track> {
        self.tracks.iter().find(|t| t.is_video())
    }
}

// ── EBML primitives ────────────────────────────────────────────────────────

fn byte(r: &mut Cursor<&[u8]>) -> Result<u8, String> {
    let mut b = [0u8; 1];
    r.read_exact(&mut b)
        .map_err(|_| "unexpected end of file inside an EBML element".to_string())?;
    Ok(b[0])
}

/// Read a variable-length integer, returning `(value, unknown)`.
///
/// The first byte's leading zero bits give the length (1–8 bytes); the marker
/// bit is dropped and the remaining bits are the value. All data bits set
/// means "unknown size", which master elements may use (live muxing).
fn vint(r: &mut Cursor<&[u8]>, max_len: usize) -> Result<(u64, bool), String> {
    let first = byte(r)?;
    if first == 0 {
        return Err("EBML variable-length integer starts with 0x00".to_string());
    }
    let len = first.leading_zeros() as usize + 1;
    if len > max_len {
        return Err(format!("EBML value has {len} bytes (max {max_len})"));
    }
    // len == 8 leaves no value bits in the first byte (its marker bit IS the
    // whole byte), so the mask is 0 — shifting 0xFF by 8 would overflow and a
    // real muxer writes an 8-byte unknown size (`01 FF FF FF FF FF FF FF`).
    let mask = if len >= 8 { 0u8 } else { 0xFFu8 >> len };
    let mut value = u64::from(first & mask);
    let mut all_bits_set = (first & mask) == mask;
    for _ in 1..len {
        let b = byte(r)?;
        value = (value << 8) | u64::from(b);
        all_bits_set &= b == 0xFF;
    }
    Ok((value, all_bits_set))
}

/// Read an element ID, keeping its marker bits (1–4 bytes).
fn read_id(r: &mut Cursor<&[u8]>) -> Result<u32, String> {
    let first = byte(r)?;
    let len = first.leading_zeros() as usize + 1;
    if len > 4 {
        return Err("EBML element id longer than 4 bytes".to_string());
    }
    let mut id = u32::from(first);
    for _ in 1..len {
        id = (id << 8) | u32::from(byte(r)?);
    }
    Ok(id)
}

/// Read an element size: `None` when the muxer declared it unknown.
fn read_size(r: &mut Cursor<&[u8]>) -> Result<Option<u64>, String> {
    let (value, unknown) = vint(r, 8)?;
    Ok(if unknown { None } else { Some(value) })
}

/// A cursor over the bytes of one element's payload.
fn slice_of<'a>(r: &mut Cursor<&'a [u8]>, size: Option<u64>) -> Result<Cursor<&'a [u8]>, String> {
    let pos = r.position() as usize;
    let rest = r.get_ref().len().saturating_sub(pos);
    let len = match size {
        Some(n) => {
            let n = usize::try_from(n)
                .map_err(|_| "element size does not fit in memory".to_string())?;
            if n > rest {
                return Err(format!(
                    "element declares {n} bytes but only {rest} remain in the file"
                ));
            }
            n
        }
        // Unknown size: a child's own termination is not expressible here, so
        // the payload runs to the end of the window.
        None => rest,
    };
    let bytes = &r.get_ref()[pos..pos + len];
    r.set_position((pos + len) as u64);
    Ok(Cursor::new(bytes))
}

/// Like [`slice_of`], but clamps a payload that runs past the read window.
///
/// Only for the `Segment`: its payload is the whole file, which is always
/// larger than the bytes we read, so a strict check would reject every file
/// bigger than the window. The walk then simply ends at the window, and the
/// `Info`/`Tracks` checks report what was (not) found in it. Value elements
/// keep the strict check — a size that does not fit means corrupt data, not a
/// window boundary.
fn slice_clamped<'a>(r: &mut Cursor<&'a [u8]>, size: Option<u64>) -> Cursor<&'a [u8]> {
    let pos = r.position() as usize;
    let rest = r.get_ref().len().saturating_sub(pos);
    let len = match size {
        Some(n) => usize::try_from(n).map_or(rest, |n| n.min(rest)),
        None => rest,
    };
    let bytes = &r.get_ref()[pos..pos + len];
    r.set_position((pos + len) as u64);
    Cursor::new(bytes)
}

fn unsigned(r: &mut Cursor<&[u8]>, size: Option<u64>) -> Result<u64, String> {
    let mut inner = slice_of(r, size)?;
    let mut value = 0u64;
    while let Ok(b) = byte(&mut inner) {
        value = (value << 8) | u64::from(b);
    }
    Ok(value)
}

fn string(r: &mut Cursor<&[u8]>, size: Option<u64>) -> Result<String, String> {
    let mut inner = slice_of(r, size)?;
    let mut buf = Vec::new();
    inner
        .read_to_end(&mut buf)
        .map_err(|e| format!("cannot read string element: {e}"))?;
    Ok(String::from_utf8_lossy(&buf)
        .trim_end_matches('\0')
        .to_string())
}

/// `Duration` is a float — 4 or 8 bytes.
fn float(r: &mut Cursor<&[u8]>, size: Option<u64>) -> Result<f64, String> {
    let mut inner = slice_of(r, size)?;
    let mut buf = Vec::new();
    inner
        .read_to_end(&mut buf)
        .map_err(|e| format!("cannot read float element: {e}"))?;
    Ok(match buf.len() {
        4 => f32::from_be_bytes(buf[..4].try_into().unwrap()) as f64,
        8 => f64::from_be_bytes(buf[..8].try_into().unwrap()),
        n => return Err(format!("float element has {n} bytes (expected 4 or 8)")),
    })
}

// ── The walk ───────────────────────────────────────────────────────────────

/// Parse the front of `bytes` (an EBML file) into a [`Container`].
///
/// Structural errors are `Err`; missing optional fields are simply `None` so
/// the policy checks in [`verify`] own the accept/reject wording.
pub(crate) fn parse(bytes: &[u8], file_size: u64) -> Result<Container, String> {
    let mut r = Cursor::new(bytes);
    let mut out = Container {
        timestamp_scale: DEFAULT_TIMESTAMP_SCALE,
        ..Default::default()
    };

    // ── EBML header ────────────────────────────────────────────────────
    let id = read_id(&mut r).map_err(|e| format!("not an EBML file: {e}"))?;
    if id != EBML_HEADER {
        return Err(format!(
            "not a Matroska file: first EBML element is 0x{id:08X}, expected the EBML header"
        ));
    }
    let header_size = read_size(&mut r)?;
    let mut header = slice_of(&mut r, header_size)?;
    while header.position() < header.get_ref().len() as u64 {
        let child = read_id(&mut header)?;
        let size = read_size(&mut header)?;
        if child == DOC_TYPE {
            out.doc_type = string(&mut header, size)?;
        } else {
            slice_of(&mut header, size)?;
        }
    }

    // ── Segment ────────────────────────────────────────────────────────
    let mut seen_tracks = false;
    let mut seen_info = false;
    let mut segment = loop {
        if r.position() >= bytes.len() as u64 {
            return Err("no Segment element found (file is header-only?)".to_string());
        }
        let id = read_id(&mut r)?;
        let size = read_size(&mut r)?;
        if id == SEGMENT {
            out.segment_size = size;
            // The size rule before the payload is trusted: a Segment claiming
            // more than the file holds is a truncation or a lie.
            if let Some(declared) = size {
                if declared > file_size {
                    return Err(format!(
                        "declared Segment size ({declared} bytes) exceeds the file size ({file_size} bytes)"
                    ));
                }
            }
            break slice_clamped(&mut r, size);
        }
        // DocTypeReadVersion/other trailing header elements: skip and look on.
        slice_clamped(&mut r, size);
    };

    while segment.position() < segment.get_ref().len() as u64 {
        let id = read_id(&mut segment)?;
        let size = read_size(&mut segment)?;
        match id {
            INFO => {
                let mut info = slice_of(&mut segment, size)?;
                seen_info = true;
                while info.position() < info.get_ref().len() as u64 {
                    let cid = read_id(&mut info)?;
                    let csize = read_size(&mut info)?;
                    match cid {
                        TIMESTAMP_SCALE => out.timestamp_scale = unsigned(&mut info, csize)?,
                        DURATION => out.duration_ticks = Some(float(&mut info, csize)?),
                        _ => {
                            slice_of(&mut info, csize)?;
                        }
                    }
                }
            }
            TRACKS => {
                let mut tracks = slice_of(&mut segment, size)?;
                seen_tracks = true;
                while tracks.position() < tracks.get_ref().len() as u64 {
                    let cid = read_id(&mut tracks)?;
                    let csize = read_size(&mut tracks)?;
                    if cid != TRACK_ENTRY {
                        slice_of(&mut tracks, csize)?;
                        continue;
                    }
                    let mut entry = slice_of(&mut tracks, csize)?;
                    let mut track = Track::default();
                    while entry.position() < entry.get_ref().len() as u64 {
                        let eid = read_id(&mut entry)?;
                        let esize = read_size(&mut entry)?;
                        match eid {
                            TRACK_TYPE => track.track_type = unsigned(&mut entry, esize)?,
                            CODEC_ID => track.codec_id = string(&mut entry, esize)?,
                            VIDEO => {
                                let mut video = slice_of(&mut entry, esize)?;
                                while video.position() < video.get_ref().len() as u64 {
                                    let vid = read_id(&mut video)?;
                                    let vsize = read_size(&mut video)?;
                                    match vid {
                                        PIXEL_WIDTH => {
                                            track.width = Some(unsigned(&mut video, vsize)?)
                                        }
                                        PIXEL_HEIGHT => {
                                            track.height = Some(unsigned(&mut video, vsize)?)
                                        }
                                        _ => {
                                            slice_of(&mut video, vsize)?;
                                        }
                                    }
                                }
                            }
                            AUDIO => {
                                let mut audio = slice_of(&mut entry, esize)?;
                                while audio.position() < audio.get_ref().len() as u64 {
                                    let aid = read_id(&mut audio)?;
                                    let asize = read_size(&mut audio)?;
                                    match aid {
                                        SAMPLING_FREQUENCY => {
                                            track.sample_rate_hz = Some(float(&mut audio, asize)?)
                                        }
                                        CHANNELS => {
                                            track.channels = Some(unsigned(&mut audio, asize)?)
                                        }
                                        _ => {
                                            slice_of(&mut audio, asize)?;
                                        }
                                    }
                                }
                            }
                            _ => {
                                slice_of(&mut entry, esize)?;
                            }
                        }
                    }
                    out.tracks.push(track);
                }
            }
            CLUSTER => {
                // Frame data starts here: everything the decision needs has to
                // have been read already.
                break;
            }
            _ => {
                slice_of(&mut segment, size)?;
            }
        }
    }

    if !seen_tracks {
        return Err(
            "no Tracks element before the first Cluster (or outside the scanned window)"
                .to_string(),
        );
    }
    if !seen_info {
        return Err("no Info element before the first Cluster".to_string());
    }
    Ok(out)
}

/// The accept/reject policy: Matroska (or WebM) carrying AV1 video + Opus audio.
pub(crate) fn verify(c: &Container) -> Result<(), String> {
    if c.doc_type != "matroska" && c.doc_type != "webm" {
        return Err(format!(
            "DocType is '{}', expected 'matroska' (or 'webm')",
            c.doc_type
        ));
    }

    let video_tracks: Vec<&Track> = c.tracks.iter().filter(|t| t.is_video()).collect();
    if video_tracks.is_empty() {
        return Err("no video track".to_string());
    }
    for track in &video_tracks {
        if track.codec_id != "V_AV1" {
            return Err(format!(
                "video track codec is '{}', expected 'V_AV1' (AV1)",
                track.codec_id
            ));
        }
    }
    let video = video_tracks[0];
    let (w, h) = (video.width.unwrap_or(0), video.height.unwrap_or(0));
    if w == 0 || h == 0 {
        return Err("video track has no PixelWidth/PixelHeight".to_string());
    }

    let audio_tracks: Vec<&Track> = c.tracks.iter().filter(|t| t.is_audio()).collect();
    if audio_tracks.is_empty() {
        return Err("no audio track (an Opus track is required)".to_string());
    }
    if !audio_tracks.iter().any(|t| t.codec_id == "A_OPUS") {
        return Err(format!(
            "audio track codec is '{}', expected 'A_OPUS' (Opus)",
            audio_tracks[0].codec_id
        ));
    }

    if c.duration_secs().is_none() {
        return Err("no Info > Duration — the video cannot be catalogued without one".to_string());
    }
    Ok(())
}

/// Run the container checks and print a verdict (CLI entry point).
///
/// `Ok(())` — the file is a Matroska/WebM container with AV1 video + Opus
/// audio. `Err(msg)` — `msg` names the first failed check; the CLI exits 1.
pub(crate) fn run_container(input: &str, verbose: bool) -> Result<(), String> {
    let start = Instant::now();
    let mut file = File::open(input).map_err(|e| format!("cannot open '{input}': {e}"))?;
    let file_size = file
        .metadata()
        .map(|m| m.len())
        .map_err(|e| format!("cannot stat '{input}': {e}"))?;

    let mut buf = vec![0u8; SCAN_CAP.min(file_size as usize)];
    let read = file
        .read(&mut buf)
        .map_err(|e| format!("cannot read '{input}': {e}"))?;
    buf.truncate(read);

    let container = parse(&buf, file_size)?;
    verify(&container)?;

    let secs = container.duration_secs().unwrap_or(0.0);
    let video = container.video().expect("verify() requires a video track");
    let opus = container
        .tracks
        .iter()
        .find(|t| t.is_audio() && t.codec_id == "A_OPUS")
        .expect("verify() requires an Opus track");

    if verbose {
        println!("VALID: {input}");
        println!(
            "  container: {} (Segment {})",
            container.doc_type,
            match container.segment_size {
                Some(n) => format!("{n} bytes"),
                None => "size unknown".to_string(),
            }
        );
        println!(
            "  video: V_AV1 {}x{}{}",
            video.width.unwrap_or(0),
            video.height.unwrap_or(0),
            if video_tracks_summary(&container) > 1 {
                format!(
                    " (+{} more video track(s))",
                    video_tracks_summary(&container) - 1
                )
            } else {
                String::new()
            }
        );
        println!(
            "  audio: A_OPUS{}{}",
            opus.channels
                .map(|c| format!(", {c} channel(s)"))
                .unwrap_or_default(),
            opus.sample_rate_hz
                .map(|r| format!(", {r:.0} Hz"))
                .unwrap_or_default()
        );
        println!(
            "  tracks: {} total, duration {:.3}s, checked in {:.3}s",
            container.tracks.len(),
            secs,
            start.elapsed().as_secs_f64()
        );
    } else {
        println!(
            "VALID: {input} — {} AV1 {}x{}, A_OPUS{}, {:.3}s",
            container.doc_type,
            video.width.unwrap_or(0),
            video.height.unwrap_or(0),
            opus.channels.map(|c| format!(" {c}ch")).unwrap_or_default(),
            secs
        );
    }
    Ok(())
}

fn video_tracks_summary(c: &Container) -> usize {
    c.tracks.iter().filter(|t| t.is_video()).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── A minimal EBML writer, so the accept/reject table needs no fixtures
    //    and no ffmpeg in CI. ─────────────────────────────────────────────

    /// EBML size prefix (1–8 bytes, marker bit included).
    fn vint_size(n: usize) -> Vec<u8> {
        for len in 1..=8usize {
            let bits = 7 * len;
            if n < (1usize << bits) {
                let value = (n as u64) | (1u64 << bits);
                let mut out = Vec::new();
                for i in (0..len).rev() {
                    out.push(((value >> (8 * i)) & 0xFF) as u8);
                }
                return out;
            }
        }
        panic!("size too large for a test element");
    }

    fn elem(id: &[u8], payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(id.len() + 8 + payload.len());
        out.extend_from_slice(id);
        out.extend_from_slice(&vint_size(payload.len()));
        out.extend_from_slice(payload);
        out
    }

    fn uint_elem(id: &[u8], value: u64) -> Vec<u8> {
        let bytes = value.to_be_bytes();
        let first = bytes
            .iter()
            .position(|&b| b != 0)
            .unwrap_or(bytes.len() - 1);
        elem(id, &bytes[first..])
    }

    fn float_elem(id: &[u8], value: f64) -> Vec<u8> {
        elem(id, &value.to_be_bytes())
    }

    fn str_elem(id: &[u8], value: &str) -> Vec<u8> {
        elem(id, value.as_bytes())
    }

    fn concat(parts: &[Vec<u8>]) -> Vec<u8> {
        parts.iter().flatten().copied().collect()
    }

    fn video_track(codec: &str, width: u64, height: u64) -> Vec<u8> {
        elem(
            &[0xAE],
            &concat(&[
                uint_elem(&[0x83], 1),
                str_elem(&[0x86], codec),
                elem(
                    &[0xE0],
                    &concat(&[uint_elem(&[0xB0], width), uint_elem(&[0xBA], height)]),
                ),
            ]),
        )
    }

    fn audio_track(codec: &str) -> Vec<u8> {
        elem(
            &[0xAE],
            &concat(&[
                uint_elem(&[0x83], 2),
                str_elem(&[0x86], codec),
                elem(
                    &[0xE1],
                    &concat(&[float_elem(&[0xB5], 48000.0), uint_elem(&[0x9F], 2)]),
                ),
            ]),
        )
    }

    fn subtitle_track() -> Vec<u8> {
        elem(
            &[0xAE],
            &concat(&[uint_elem(&[0x83], 17), str_elem(&[0x86], "S_TEXT/UTF8")]),
        )
    }

    /// A well-formed AV1 + Opus file; the knobs produce the reject cases.
    struct Fixture {
        doc_type: String,
        video_codec: String,
        audio_codec: String,
        duration: Option<f64>,
        width: u64,
        extra: Vec<Vec<u8>>,
        cluster_before_tracks: bool,
        segment_size_override: Option<u64>,
    }

    impl Default for Fixture {
        fn default() -> Self {
            Self {
                doc_type: "matroska".into(),
                video_codec: "V_AV1".into(),
                audio_codec: "A_OPUS".into(),
                duration: Some(1000.0),
                width: 320,
                extra: Vec::new(),
                cluster_before_tracks: false,
                segment_size_override: None,
            }
        }
    }

    impl Fixture {
        fn build(&self) -> Vec<u8> {
            let header = elem(
                &[0x1A, 0x45, 0xDF, 0xA3],
                &concat(&[
                    uint_elem(&[0x42, 0x86], 1), // EBMLVersion
                    str_elem(&[0x42, 0x82], &self.doc_type),
                ]),
            );

            let mut info_payload = uint_elem(&[0x2A, 0xD7, 0xB1], 1_000_000);
            if let Some(d) = self.duration {
                info_payload.extend_from_slice(&float_elem(&[0x44, 0x89], d));
            }
            let info = elem(&[0x15, 0x49, 0xA9, 0x66], &info_payload);

            let mut tracks_payload = video_track(&self.video_codec, self.width, 200);
            tracks_payload.extend_from_slice(&audio_track(&self.audio_codec));
            for extra in &self.extra {
                tracks_payload.extend_from_slice(extra);
            }
            let tracks = elem(&[0x16, 0x54, 0xAE, 0x6B], &tracks_payload);
            let cluster = elem(&[0x1F, 0x43, 0xB6, 0x75], &[0u8; 8]);

            let segment_payload = if self.cluster_before_tracks {
                concat(&[info.clone(), cluster.clone(), tracks.clone()])
            } else {
                concat(&[info.clone(), tracks.clone(), cluster.clone()])
            };

            let mut segment = Vec::new();
            segment.extend_from_slice(&[0x18, 0x53, 0x80, 0x67]);
            let declared = self
                .segment_size_override
                .unwrap_or(segment_payload.len() as u64);
            segment.extend_from_slice(&if self.segment_size_override.is_some() {
                vint_size(declared as usize)
            } else {
                vint_size(segment_payload.len())
            });
            segment.extend_from_slice(&segment_payload);

            concat(&[header, segment])
        }
    }

    fn verdict(bytes: &[u8]) -> Result<(), String> {
        let c = parse(bytes, bytes.len() as u64)?;
        verify(&c)
    }

    #[test]
    fn accepts_av1_opus_matroska() {
        let bytes = Fixture::default().build();
        assert!(
            verdict(&bytes).is_ok(),
            "well-formed AV1+Opus MKV must pass"
        );
        let c = parse(&bytes, bytes.len() as u64).unwrap();
        assert_eq!(c.doc_type, "matroska");
        assert_eq!(c.video().unwrap().width, Some(320));
        assert_eq!(c.duration_secs().unwrap(), 1.0, "1000ms of Duration ticks");
    }

    #[test]
    fn accepts_webm_doc_type_and_extra_tracks() {
        let f = Fixture {
            doc_type: "webm".into(),
            extra: vec![subtitle_track()],
            ..Default::default()
        };
        assert!(
            verdict(&f.build()).is_ok(),
            "webm + subtitle track must pass"
        );
    }

    #[test]
    fn rejects_wrong_doc_type() {
        let f = Fixture {
            doc_type: "notmatroska".into(),
            ..Default::default()
        };
        let err = verdict(&f.build()).unwrap_err();
        assert!(err.contains("DocType"), "error names DocType: {err}");
    }

    #[test]
    fn rejects_non_av1_video() {
        for codec in ["V_MPEG4/ISO/AVC", "V_VP9", "V_MPEG2"] {
            let f = Fixture {
                video_codec: codec.into(),
                ..Default::default()
            };
            let err = verdict(&f.build()).unwrap_err();
            assert!(
                err.contains("V_AV1"),
                "{codec} must be rejected naming AV1: {err}"
            );
            assert!(
                err.contains(codec),
                "{codec} must be named in the error: {err}"
            );
        }
    }

    #[test]
    fn rejects_non_opus_audio() {
        for codec in ["A_AAC", "A_AC3", "A_VORBIS"] {
            let f = Fixture {
                audio_codec: codec.into(),
                ..Default::default()
            };
            let err = verdict(&f.build()).unwrap_err();
            assert!(err.contains("A_OPUS"), "{codec} must name Opus: {err}");
        }
    }

    #[test]
    fn rejects_missing_duration() {
        let f = Fixture {
            duration: None,
            ..Default::default()
        };
        let err = verdict(&f.build()).unwrap_err();
        assert!(err.contains("Duration"), "error names Duration: {err}");
    }

    #[test]
    fn rejects_zero_geometry() {
        let f = Fixture {
            width: 0,
            ..Default::default()
        };
        let err = verdict(&f.build()).unwrap_err();
        assert!(
            err.contains("PixelWidth") || err.contains("PixelHeight"),
            "{err}"
        );
    }

    #[test]
    fn rejects_tracks_after_cluster() {
        let f = Fixture {
            cluster_before_tracks: true,
            ..Default::default()
        };
        let err = verdict(&f.build()).unwrap_err();
        assert!(err.contains("Tracks"), "error names Tracks: {err}");
    }

    #[test]
    fn rejects_segment_larger_than_file() {
        let f = Fixture {
            segment_size_override: Some(9_000_000),
            ..Default::default()
        };
        let err = verdict(&f.build()).unwrap_err();
        assert!(
            err.contains("Segment size"),
            "error names the size rule: {err}"
        );
    }

    #[test]
    fn rejects_non_ebml_file() {
        let err = verdict(b"ZMBC not an EBML file at all").unwrap_err();
        assert!(!err.is_empty(), "garbage must be rejected with a reason");
        let err = verdict(&[0u8; 64]).unwrap_err();
        assert!(err.contains("0x00") || err.contains("EBML"), "{err}");
    }

    #[test]
    fn accepts_unknown_size_segment_and_wide_sizes() {
        // Real muxers write an unknown-size Segment (8-byte VINT, all data bits
        // set: `01 FF FF FF FF FF FF FF FF`) and 8-byte sizes for large
        // elements — the walk must not overflow on either.
        let header = elem(
            &[0x1A, 0x45, 0xDF, 0xA3],
            &concat(&[
                uint_elem(&[0x42, 0x86], 1),
                str_elem(&[0x42, 0x82], "matroska"),
            ]),
        );
        let info = elem(&[0x15, 0x49, 0xA9, 0x66], &{
            let mut p = uint_elem(&[0x2A, 0xD7, 0xB1], 1_000_000);
            p.extend_from_slice(&float_elem(&[0x44, 0x89], 250.0));
            p
        });
        let mut tracks_payload = video_track("V_AV1", 640, 480);
        tracks_payload.extend_from_slice(&audio_track("A_OPUS"));
        let tracks = elem(&[0x16, 0x54, 0xAE, 0x6B], &tracks_payload);
        let cluster = elem(&[0x1F, 0x43, 0xB6, 0x75], &[0u8; 4]);

        let mut segment = Vec::new();
        segment.extend_from_slice(&[0x18, 0x53, 0x80, 0x67]);
        segment.extend_from_slice(&[0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
        segment.extend_from_slice(&concat(&[info, tracks, cluster]));

        let bytes = concat(&[header, segment]);
        assert_eq!(
            verdict(&bytes),
            Ok(()),
            "unknown-size Segment must be accepted"
        );
        let c = parse(&bytes, bytes.len() as u64).unwrap();
        assert_eq!(
            c.segment_size, None,
            "unknown size is reported, not guessed"
        );
        assert_eq!(c.duration_secs().unwrap(), 0.25);
        assert_eq!(c.video().unwrap().width, Some(640));
    }

    // ── The checked-in fixtures (`testdata/av1/`) ──────────────────────
    //
    // Real ffmpeg output, shared with the `worker-ts` suite (which reads the
    // same files), so the Rust and TypeScript checkers cannot drift apart
    // without a test failing on one side.

    fn fixture(name: &str) -> Vec<u8> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../testdata/av1")
            .join(name);
        std::fs::read(&path).unwrap_or_else(|e| panic!("{} is checked in: {e}", path.display()))
    }

    #[test]
    fn accepts_the_real_av1_opus_fixture() {
        let bytes = fixture("av1-opus.mkv");
        let c = parse(&bytes, bytes.len() as u64).expect("real MKV parses");
        assert_eq!(c.doc_type, "matroska");
        let video = c.video().expect("fixture has an AV1 video track");
        assert_eq!((video.width, video.height), (Some(320), Some(240)));
        assert_eq!(video.codec_id, "V_AV1");
        let secs = c.duration_secs().expect("fixture has a Duration");
        assert!((secs - 1.0).abs() < 0.2, "duration was {secs}s");
        assert_eq!(verify(&c), Ok(()));
    }

    #[test]
    fn accepts_a_head_window_of_a_file_larger_than_the_window() {
        // A real rendition is gigabytes, so its Segment always declares more
        // bytes than the window we read: the walk has to clamp the Segment to
        // the window and report what it found, not reject the file.
        let mut bytes = Fixture::default().build();
        let head_len = bytes.len();
        bytes.extend(std::iter::repeat_n(0x5a, SCAN_CAP));
        let file_size = bytes.len() as u64;
        let c = parse(&bytes[..head_len], file_size).expect("a head window parses");
        assert_eq!(verify(&c), Ok(()));
    }

    #[test]
    fn rejects_every_real_negative_fixture() {
        for (name, expected) in [
            ("h264-opus.mkv", "V_AV1"),
            ("vp9-opus.mkv", "V_AV1"),
            ("av1-noaudio.mkv", "no audio track"),
            ("av1-opus.mp4", "EBML"),
            ("truncated.mkv", "Segment size"),
        ] {
            let bytes = fixture(name);
            let err = match parse(&bytes, bytes.len() as u64) {
                Ok(c) => verify(&c).expect_err(&format!("{name} must be rejected")),
                Err(e) => e,
            };
            assert!(
                err.contains(expected),
                "{name}: expected '{expected}' in '{err}'"
            );
        }
    }

    #[test]
    fn rejects_truncated_file() {
        let bytes = Fixture::default().build();
        let err = verdict(&bytes[..bytes.len() / 2]).unwrap_err();
        assert!(!err.is_empty(), "a truncated file must be rejected: {err}");
    }
}
