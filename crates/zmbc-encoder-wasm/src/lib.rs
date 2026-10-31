//! WebAssembly bindings for AVI → .zmbc encoding.
//!
//! Exposes a single `encode_avi(avi_bytes, compression_mode, zstd_level)`
//! function that takes raw AVI bytes (from a file picker or drag-drop) and
//! returns the .zmbc bytes ready for download.

mod av1;
mod encoder;
mod frame_source;
mod thumbgrid;

pub use frame_source::AviFrameSource;

use zmbc_avi::avi;
use zmbc_core::AudioCodec as CoreAudioCodec;

use wasm_bindgen::prelude::*;

/// Zlib level the web encoder always uses (there is no UI control for it).
/// Stamped into the META chunk as provenance — see [`encode_avi_impl`].
const ZLIB_LEVEL: i32 = 6;
/// Zstd level used when the caller passes `0` ("encoder default"), matching
/// `zmbc_core`'s mapping in `ZmbzEncoder::compress`.
const ZSTD_DEFAULT_LEVEL: i32 = 19;
/// Highest FLAC effort `flacenc` accepts; larger values are clamped.
const FLAC_MAX_LEVEL: u8 = 8;

/// Audio codec for the AVI → .zmbc transcode, exposed to JavaScript.
#[wasm_bindgen]
pub struct AudioCodecType;

#[wasm_bindgen]
impl AudioCodecType {
    /// FLAC — lossless, encoded in wasm (default).
    pub fn flac() -> u8 {
        0
    }
    /// Opus — raw packets pre-encoded by the browser's AudioEncoder.
    pub fn opus() -> u8 {
        1
    }
}

/// Compression mode constants exposed to JavaScript.
#[wasm_bindgen]
pub struct CompressionMode;

#[wasm_bindgen]
impl CompressionMode {
    /// Zlib compression (compatible, fast)
    pub fn zlib() -> u8 {
        0
    }
    /// Zstd compression (smaller files, slightly slower)
    pub fn zstd() -> u8 {
        1
    }
}

/// Encode an AVI file (containing a ZMBV video stream) to .zmbc format.
///
/// Parameters:
/// - `avi_bytes`: The raw bytes of the input AVI file.
/// - `compression_mode`: 0 = Zlib, 1 = Zstd.
/// - `zstd_level`: Zstd compression level (1–22). Ignored for Zlib. 0 = default (19).
/// - `gop_size`: Number of frames per GOP. 0 = default (255).
/// - `metadata_json`: Optional JSON string of metadata key-value pairs
///   to write into the .zmbc META chunk. Example:
///   `{"title":"My Demo","author":"Alice"}`. Pass `null` or omit for no metadata.
///
/// Returns the complete .zmbc file bytes.
#[wasm_bindgen]
pub fn encode_avi(
    avi_bytes: &[u8],
    compression_mode: u8,
    zstd_level: i32,
    gop_size: u32,
    metadata_json: Option<String>,
) -> Result<Vec<u8>, JsValue> {
    encode_avi_impl(
        &[avi_bytes],
        compression_mode,
        zstd_level,
        gop_size,
        None,
        metadata_json,
        0,
        None,
        5,
        false,
    )
    .map(|(zmbc, _)| zmbc)
}

/// Encode an AVI file with per-GOP progress reporting.
///
/// Same parameters as `encode_avi`, plus:
/// - `progress_callback`: A JS function called after each GOP with the
///   progress fraction (0.0–1.0) as the first argument and that GOP's
///   compressed bitrate in kbps as the second (0.0 on the initial
///   pre-work tick).
#[wasm_bindgen]
pub fn encode_avi_with_progress(
    avi_bytes: &[u8],
    compression_mode: u8,
    zstd_level: i32,
    gop_size: u32,
    progress_callback: js_sys::Function,
    metadata_json: Option<String>,
) -> Result<Vec<u8>, JsValue> {
    encode_avi_impl(
        &[avi_bytes],
        compression_mode,
        zstd_level,
        gop_size,
        Some(progress_callback),
        metadata_json,
        0,
        None,
        5,
        false,
    )
    .map(|(zmbc, _)| zmbc)
}

/// Audio codec (0 = FLAC, 1 = Opus) for `encode_avi_with_audio_codec`.
/// Kept in sync with [`AudioCodecType`].
fn audio_codec_from_mode(mode: u8) -> Result<CoreAudioCodec, JsValue> {
    match mode {
        0 => Ok(CoreAudioCodec::Flac),
        1 => Ok(CoreAudioCodec::Opus),
        other => Err(JsValue::from_str(&format!(
            "invalid audio_codec: {other}; expected 0 (FLAC) or 1 (Opus)"
        ))),
    }
}

/// Encode an AVI file with an explicit audio codec and pre-encoded Opus
/// packets. The FLAC compression level uses the default value (5); callers
/// that expose an audio-quality control should use
/// [`encode_avi_with_audio_codec_quality`].
///
/// Parameters:
/// - `audio_codec`: 0 = FLAC (encoded in wasm), 1 = Opus (`opus_audio`
///   supplies the packets).
/// - `opus_audio_json`: JSON object `{"header": {"preSkip": u16,
///   "sourceSampleRate": u32, "channels": u8}, "gops": [...]}` where each
///   GOP entry is `{"samples": u32, "packetsB64": string, "lens": [u16]}` —
///   the GOP's 48 kHz sample span, its concatenated raw Opus packets
///   (base64) and per-packet byte lengths. Required (non-null) when
///   `audio_codec` is 1; ignored otherwise.
///
/// The per-GOP sample spans must exactly tile the audio timeline and
/// the packet tables must be sized with
/// `ceil((samples + preSkip) / 960)` (see `docs/FORMAT.md`); violations reject the
/// encode with a descriptive error rather than writing a broken file.
#[allow(clippy::too_many_arguments)]
#[wasm_bindgen]
pub fn encode_avi_with_audio_codec(
    avi_bytes: &[u8],
    compression_mode: u8,
    zstd_level: i32,
    gop_size: u32,
    progress_callback: js_sys::Function,
    metadata_json: Option<String>,
    audio_codec: u8,
    opus_audio_json: Option<String>,
) -> Result<Vec<u8>, JsValue> {
    encode_avi_with_audio_codec_quality(
        avi_bytes,
        compression_mode,
        zstd_level,
        gop_size,
        progress_callback,
        metadata_json,
        audio_codec,
        opus_audio_json,
        5,
    )
}

/// Encode an AVI with an explicit audio codec and FLAC compression effort.
///
/// `flac_level` is the lossless FLAC effort from 0 (fastest) through 8
/// (smallest). It is ignored for Opus, whose bitrate is selected while the
/// browser pre-encodes the raw packets.
#[allow(clippy::too_many_arguments)]
#[wasm_bindgen]
pub fn encode_avi_with_audio_codec_quality(
    avi_bytes: &[u8],
    compression_mode: u8,
    zstd_level: i32,
    gop_size: u32,
    progress_callback: js_sys::Function,
    metadata_json: Option<String>,
    audio_codec: u8,
    opus_audio_json: Option<String>,
    flac_level: u8,
) -> Result<Vec<u8>, JsValue> {
    encode_avi_with_audio_codec_quality_inner(
        &[avi_bytes],
        compression_mode,
        zstd_level,
        gop_size,
        progress_callback,
        metadata_json,
        audio_codec,
        opus_audio_json,
        flac_level,
        false,
    )
    .map(|(zmbc, _)| zmbc)
}

/// Encode an AVI exactly like [`encode_avi_with_audio_codec_quality`], but
/// also render the AVIF thumbgrid + poster *during* the encode pass and
/// return them alongside the `.zmbc` bytes — no second pass over the file.
///
/// Returns a JS object `{ zmbcBytes, thumbgridBytes, posterBytes }`, where
/// `thumbgridBytes` / `posterBytes` are `Uint8Array` or `null`. Artifacts are
/// best-effort: a render failure yields `null` rather than failing the encode.
#[allow(clippy::too_many_arguments)]
#[wasm_bindgen]
pub fn encode_avi_with_audio_codec_quality_and_thumbgrid(
    avi_bytes: &[u8],
    compression_mode: u8,
    zstd_level: i32,
    gop_size: u32,
    progress_callback: js_sys::Function,
    metadata_json: Option<String>,
    audio_codec: u8,
    opus_audio_json: Option<String>,
    flac_level: u8,
) -> Result<JsValue, JsValue> {
    let (zmbc, grid) = encode_avi_with_audio_codec_quality_inner(
        &[avi_bytes],
        compression_mode,
        zstd_level,
        gop_size,
        progress_callback,
        metadata_json,
        audio_codec,
        opus_audio_json,
        flac_level,
        true,
    )?;
    grid_capture_to_js(zmbc, grid)
}

/// Like [`encode_avi_with_audio_codec_quality_and_thumbgrid`], but for several
/// AVIs joined into one `.zmbc` in array order. `avis` is a JS array of
/// `Uint8Array`. Each input keeps its own resolution (and pixel format /
/// framerate); see `encoder::encode_avis_with_opus_captured`. For Opus,
/// `opus_audio_json.gops` is every input's GOP tables concatenated in order.
#[allow(clippy::too_many_arguments)]
#[wasm_bindgen]
pub fn encode_avis_with_audio_codec_quality_and_thumbgrid(
    avis: js_sys::Array,
    compression_mode: u8,
    zstd_level: i32,
    gop_size: u32,
    progress_callback: js_sys::Function,
    metadata_json: Option<String>,
    audio_codec: u8,
    opus_audio_json: Option<String>,
    flac_level: u8,
) -> Result<JsValue, JsValue> {
    let owned: Vec<Vec<u8>> = avis
        .iter()
        .map(|v| js_sys::Uint8Array::new(&v).to_vec())
        .collect();
    let refs: Vec<&[u8]> = owned.iter().map(|v| v.as_slice()).collect();
    let (zmbc, grid) = encode_avi_with_audio_codec_quality_inner(
        &refs,
        compression_mode,
        zstd_level,
        gop_size,
        progress_callback,
        metadata_json,
        audio_codec,
        opus_audio_json,
        flac_level,
        true,
    )?;
    grid_capture_to_js(zmbc, grid)
}

/// Build the `{ zmbcBytes, thumbgridBytes, posterBytes }` object returned by
/// [`encode_avi_with_audio_codec_quality_and_thumbgrid`].
fn grid_capture_to_js(zmbc: Vec<u8>, grid: encoder::CapturedGrid) -> Result<JsValue, JsValue> {
    let obj = js_sys::Object::new();
    set_u8_prop(&obj, "zmbcBytes", &zmbc)?;
    set_opt_u8_prop(&obj, "thumbgridBytes", grid.thumbgrid.as_deref())?;
    set_opt_u8_prop(&obj, "posterBytes", grid.poster.as_deref())?;
    Ok(obj.into())
}

fn set_u8_prop(obj: &js_sys::Object, key: &str, bytes: &[u8]) -> Result<(), JsValue> {
    let arr = js_sys::Uint8Array::from(bytes);
    js_sys::Reflect::set(obj.as_ref(), &JsValue::from_str(key), &arr.into()).map(|_| ())
}

fn set_opt_u8_prop(obj: &js_sys::Object, key: &str, bytes: Option<&[u8]>) -> Result<(), JsValue> {
    match bytes {
        Some(bytes) => set_u8_prop(obj, key, bytes),
        None => {
            js_sys::Reflect::set(obj.as_ref(), &JsValue::from_str(key), &JsValue::NULL).map(|_| ())
        }
    }
}

/// Shared body for the audio-codec-quality entry points. `capture_grid` asks
/// the encoder to render the in-pass thumbgrid + poster.
#[allow(clippy::too_many_arguments)]
fn encode_avi_with_audio_codec_quality_inner(
    avis: &[&[u8]],
    compression_mode: u8,
    zstd_level: i32,
    gop_size: u32,
    progress_callback: js_sys::Function,
    metadata_json: Option<String>,
    audio_codec: u8,
    opus_audio_json: Option<String>,
    flac_level: u8,
    capture_grid: bool,
) -> Result<(Vec<u8>, encoder::CapturedGrid), JsValue> {
    let codec = audio_codec_from_mode(audio_codec)?;

    // ── Parse the per-GOP Opus packet tables (base64, no serde-b64 dep) ──
    let opus_input = if codec == CoreAudioCodec::Opus {
        let json = opus_audio_json
            .ok_or_else(|| JsValue::from_str("audio_codec = Opus requires opus_audio_json"))?;
        let parsed: serde_json::Value = serde_json::from_str(&json)
            .map_err(|e| JsValue::from_str(&format!("opus_audio_json: {e}")))?;

        let header = parsed
            .as_object()
            .and_then(|o| o.get("header").cloned())
            .unwrap_or(serde_json::Value::Null);
        let (pre_skip, source_rate, channels) = if parsed.as_object().is_none() {
            (0, 48000, 2)
        } else {
            parse_opus_header(&header).map_err(|e| JsValue::from_str(&e))?
        };
        let gops_json = parsed
            .as_object()
            .and_then(|o| o.get("gops").cloned())
            .ok_or_else(|| JsValue::from_str("opus_audio_json must carry a \"gops\" array"))?;
        let gops_json = gops_json
            .as_array()
            .ok_or_else(|| JsValue::from_str("opus_audio_json.gops must be an array"))?;

        let mut gops = Vec::with_capacity(gops_json.len());
        for (i, entry) in gops_json.iter().enumerate() {
            let obj = entry.as_object().ok_or_else(|| {
                JsValue::from_str(&format!("opus_audio_json.gops[{i}] must be an object"))
            })?;
            let samples = obj.get("samples").and_then(|v| v.as_u64()).ok_or_else(|| {
                JsValue::from_str(&format!("opus_audio_json.gops[{i}].samples must be a u32"))
            })?;
            if samples > u32::MAX as u64 {
                return Err(JsValue::from_str(&format!(
                    "opus_audio_json.gops[{i}].samples overflows u32"
                )));
            }
            let packets_b64 = obj
                .get("packetsB64")
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    JsValue::from_str(&format!(
                        "opus_audio_json.gops[{i}].packetsB64 must be a base64 string"
                    ))
                })?;
            let packets = b64_decode(packets_b64).map_err(|e| {
                JsValue::from_str(&format!("opus_audio_json.gops[{i}].packetsB64: {e}"))
            })?;
            if packets.is_empty() {
                return Err(JsValue::from_str(&format!(
                    "opus_audio_json.gops[{i}].packetsB64 decodes to zero bytes"
                )));
            }
            if packets.len() > u32::MAX as usize {
                return Err(JsValue::from_str(&format!(
                    "opus_audio_json.gops[{i}].packetsB64 payload exceeds u32::MAX bytes"
                )));
            }
            // Packet lengths MUST be supplied: Opus packet sizes are not
            // derivable from the byte stream (CELT-coded packets have no
            // fixed size — that is why every Opus container length-delimits
            // them). The worker records each `AudioEncoder` output chunk's
            // `byteLength`, which is exactly one raw packet.
            let lens_json = obj.get("lens").and_then(|v| v.as_array()).ok_or_else(|| {
                JsValue::from_str(&format!(
                    "opus_audio_json.gops[{i}].lens must be an array of packet byte-lengths"
                ))
            })?;
            let mut packet_lens = Vec::with_capacity(lens_json.len());
            for (p, v) in lens_json.iter().enumerate() {
                let n = v.as_u64().ok_or_else(|| {
                    JsValue::from_str(&format!(
                        "opus_audio_json.gops[{i}].lens[{p}] must be a u16"
                    ))
                })?;
                if n == 0 || n > u16::MAX as u64 {
                    return Err(JsValue::from_str(&format!(
                        "opus_audio_json.gops[{i}].lens[{p}] = {n} out of 1..=65535"
                    )));
                }
                packet_lens.push(n as u16);
            }
            gops.push(encoder::OpusGop {
                samples: samples as u32,
                packets,
                packet_lens,
            });
        }

        Some(encoder::OpusGopsInput {
            pre_skip,
            source_sample_rate: source_rate,
            channels,
            gops,
        })
    } else {
        None
    };

    encode_avi_impl(
        avis,
        compression_mode,
        zstd_level,
        gop_size,
        Some(progress_callback),
        metadata_json,
        audio_codec,
        opus_input.as_ref(),
        flac_level,
        capture_grid,
    )
}

/// Parse the `header` object of `opus_audio_json`: pre-skip, source rate
/// and channels from the browser `AudioEncoder`. Returns plain `String`
/// errors so the function stays host-testable (JsValue aborts off-wasm).
fn parse_opus_header(header: &serde_json::Value) -> Result<(u16, u32, u8), String> {
    let obj = header
        .as_object()
        .ok_or("opus_audio_json.header must be an object")?;
    let pre_skip = obj
        .get("preSkip")
        .and_then(|v| v.as_u64())
        .ok_or("opus_audio_json.header.preSkip must be a u16")?;
    if pre_skip > u16::MAX as u64 {
        return Err("opus_audio_json.header.preSkip overflows u16".into());
    }
    let source_rate = obj
        .get("sourceSampleRate")
        .and_then(|v| v.as_u64())
        .ok_or("opus_audio_json.header.sourceSampleRate must be a u32")?;
    if source_rate == 0 || source_rate > u32::MAX as u64 {
        return Err("opus_audio_json.header.sourceSampleRate must be in 1..=u32::MAX".into());
    }
    let channels = obj
        .get("channels")
        .and_then(|v| v.as_u64())
        .ok_or("opus_audio_json.header.channels must be 1 or 2")?;
    if channels != 1 && channels != 2 {
        return Err("opus_audio_json.header.channels must be 1 or 2".into());
    }
    Ok((pre_skip as u16, source_rate as u32, channels as u8))
}

#[cfg(test)]
mod opus_input_tests {
    use super::*;

    #[test]
    fn b64_decode_round_trips_and_rejects_garbage() {
        assert_eq!(b64_decode("").unwrap_err(), "empty base64 string");
        assert_eq!(b64_decode("Zm9v").unwrap(), b"foo");
        assert_eq!(b64_decode("Zm9vYmE=").unwrap(), b"fooba");
        assert_eq!(b64_decode("Zm9vYmFy").unwrap(), b"foobar");
        // All 256 byte values.
        let all: Vec<u8> = (0..=255u8).collect();
        let encoded: String = all
            .chunks(3)
            .map(|c| {
                const T: &[u8; 64] =
                    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
                let mut q = [0u8; 3];
                q[..c.len()].copy_from_slice(c);
                let n = c.len();
                let mut s = String::new();
                s.push(T[(q[0] >> 2) as usize] as char);
                s.push(T[(((q[0] & 3) << 4) | (q[1] >> 4)) as usize] as char);
                if n >= 2 {
                    s.push(T[(((q[1] & 15) << 2) | (q[2] >> 6)) as usize] as char);
                } else {
                    s.push('=');
                }
                if n >= 3 {
                    s.push(T[(q[2] & 63) as usize] as char);
                } else {
                    s.push('=');
                }
                s
            })
            .collect();
        assert_eq!(b64_decode(&encoded).unwrap(), all);

        assert!(b64_decode("A").is_err());
        assert!(b64_decode("Zm9vYmE").is_err()); // unpadded tail
        assert!(b64_decode("Zg==Zg==").is_err()); // data after padding
        assert!(b64_decode("Zm9!").is_err()); // invalid byte
    }

    #[test]
    fn parse_opus_header_validates() {
        let ok = serde_json::json!({
            "preSkip": 312, "sourceSampleRate": 44100, "channels": 2
        });
        assert_eq!(parse_opus_header(&ok).unwrap(), (312, 44100, 2));

        for bad in [
            serde_json::json!({"preSkip": 70000, "sourceSampleRate": 48000, "channels": 2}),
            serde_json::json!({"preSkip": 312, "sourceSampleRate": 0, "channels": 2}),
            serde_json::json!({"preSkip": 312, "sourceSampleRate": 48000, "channels": 5}),
            serde_json::json!({"preSkip": "x", "sourceSampleRate": 48000, "channels": 2}),
        ] {
            assert!(parse_opus_header(&bad).is_err(), "must reject {bad}");
        }
    }
}

/// Minimal standard base64 decode (RFC 4648, padding required).
fn b64_decode(s: &str) -> Result<Vec<u8>, String> {
    const REV: fn(u8) -> Option<u8> = |c: u8| match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    };
    let bytes = s.trim().as_bytes();
    if bytes.is_empty() {
        return Err("empty base64 string".into());
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    let mut quad = [0u8; 4];
    let mut qlen = 0usize;
    let mut padding = 0usize;
    for &c in bytes {
        if c == b'=' {
            padding += 1;
            continue;
        }
        if padding > 0 {
            return Err("base64 data after padding".into());
        }
        let v = REV(c).ok_or_else(|| format!("invalid base64 byte {c:#04x}"))?;
        quad[qlen] = v;
        qlen += 1;
        if qlen == 4 {
            out.push((quad[0] << 2) | (quad[1] >> 4));
            out.push((quad[1] << 4) | (quad[2] >> 2));
            out.push((quad[2] << 6) | quad[3]);
            qlen = 0;
        }
    }
    match qlen {
        0 => {}
        2 => {
            out.push((quad[0] << 2) | (quad[1] >> 4));
            if padding != 2 {
                return Err("unpadded base64 tail".into());
            }
        }
        3 => {
            out.push((quad[0] << 2) | (quad[1] >> 4));
            out.push((quad[1] << 4) | (quad[2] >> 2));
            if padding != 1 {
                return Err("unpadded base64 tail".into());
            }
        }
        _ => return Err("invalid base64 length".into()),
    }
    Ok(out)
}

/// Parse a JSON object of string→string into a Vec of (key, value) pairs.
/// Non-string values (numbers, booleans) are converted to their string
/// representation so they fit the META chunk's `key=value\0` format.
fn parse_metadata_from_json(json: &str) -> Result<Vec<(String, String)>, JsValue> {
    let parsed: serde_json::Value = serde_json::from_str(json)
        .map_err(|e| JsValue::from_str(&format!("metadata JSON: {e}")))?;
    let obj = parsed.as_object().ok_or_else(|| {
        JsValue::from_str("metadata JSON must be an object of string→string pairs")
    })?;
    let mut pairs = Vec::with_capacity(obj.len());
    for (k, v) in obj {
        let val_str = match v {
            serde_json::Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        pairs.push((k.clone(), val_str));
    }
    Ok(pairs)
}

#[allow(clippy::too_many_arguments)]
fn encode_avi_impl(
    avis: &[&[u8]],
    compression_mode: u8,
    zstd_level: i32,
    gop_size: u32,
    progress_callback: Option<js_sys::Function>,
    metadata_json: Option<String>,
    audio_codec: u8,
    opus_input: Option<&encoder::OpusGopsInput>,
    flac_level: u8,
    capture_grid: bool,
) -> Result<(Vec<u8>, encoder::CapturedGrid), JsValue> {
    let compression = match compression_mode {
        0 => zmbc_core::CompressionType::Zlib,
        1 => zmbc_core::CompressionType::Zstd,
        other => {
            return Err(JsValue::from_str(&format!(
                "invalid compression_mode: {other}; expected 0 (Zlib) or 1 (Zstd)"
            )));
        }
    };

    // Parse metadata JSON into key-value pairs.
    let mut metadata = match metadata_json {
        Some(ref json) if !json.is_empty() => parse_metadata_from_json(json)?,
        _ => Vec::new(),
    };

    // The ZIDX index stores frame_count as u8 —
    // a GOP size above 255 silently saturated the index, corrupting seek
    // targets and audio placement. Clamp to the representable range.
    let gop_size = if gop_size == 0 {
        255
    } else {
        gop_size.min(255)
    };
    let audio_codec = audio_codec_from_mode(audio_codec)?;

    // Stamp the compression settings this encode actually applies into the
    // META chunk, so the `.zmbc` carries its own encoding provenance. The
    // upload portal reads `compression_level` back for a directly uploaded
    // file (its report cannot otherwise know which level produced it); the
    // level is resolved here because this is where `zstd_level == 0` means
    // the project default and zlib is pinned to [`ZLIB_LEVEL`].
    let (compression_name, compression_level) = match compression {
        zmbc_core::CompressionType::Zstd => (
            "zstd",
            if zstd_level == 0 {
                ZSTD_DEFAULT_LEVEL
            } else {
                zstd_level
            },
        ),
        zmbc_core::CompressionType::Zlib => ("zlib", ZLIB_LEVEL),
    };
    metadata.retain(|(key, _)| key != "compression" && key != "compression_level");
    metadata.push(("compression".to_string(), compression_name.to_string()));
    metadata.push((
        "compression_level".to_string(),
        compression_level.to_string(),
    ));

    let options = encoder::EncodeOptions {
        compression,
        zstd_level,
        zlib_level: ZLIB_LEVEL,
        gop_size,
        audio_codec,
        flac_level: flac_level.min(FLAC_MAX_LEVEL),
        metadata,
    };

    // Wrap the optional JS callback into a Rust closure. The second
    // argument is the GOP's compressed bitrate in kbps (0.0 on the
    // initial pre-work tick) — see `encode_avi_with_progress`.
    let mut wrapped_cb = progress_callback.map(|cb| {
        move |progress: f64, gop_kbps: f64| {
            let _ = cb.call2(
                &JsValue::null(),
                &JsValue::from_f64(progress),
                &JsValue::from_f64(gop_kbps),
            );
        }
    });

    let cb_ref: Option<&mut dyn FnMut(f64, f64)> =
        wrapped_cb.as_mut().map(|f| f as &mut dyn FnMut(f64, f64));

    encoder::encode_avis_with_opus_captured(avis, &options, opus_input, cb_ref, capture_grid)
        .map_err(|e| JsValue::from_str(&e))
}

/// Render a per-GOP thumbgrid contact sheet from `.zmbc` bytes, encoded as
/// AVIF — the browser mirror of `zmbc-inspect thumbgrid`.
///
/// Geometry is the fixed server contract: **8 columns × N rows of 160×120
/// cells, at most 64 cells** — every GOP up to 64, else every Nth keyframe
/// (stride = ceil(gop_count/64), ending on the final GOP's keyframe) — so
/// the uploaded `<stem>-thumbgrid.avif` is sized identically by every
/// consumer (studio picker, watch scrubber, browse cards) with no
/// `layout.json` sidecar. Only the sampled keyframes are decoded (≤ 64
/// decodes, never one per GOP), so it is safe to run inside the encode
/// worker after a transcode or against a directly-uploaded `.zmbc`.
///
/// Returns the complete AVIF file bytes.
#[wasm_bindgen]
pub fn render_zmbc_thumbgrid(zmbc_bytes: &[u8]) -> Result<Vec<u8>, JsValue> {
    thumbgrid::render_zmbc_thumbgrid(zmbc_bytes).map_err(|e| JsValue::from_str(&e))
}

/// Render the browse-card poster `<stem>.thumb.avif`: GOP
/// `gop`'s keyframe (clamped to the last GOP) as a 320×240 4:3 AVIF
/// (15–55 KB measured vs ~0.3–0.8 MB sheets), so browse cards never
/// download the whole thumbgrid sheet.
#[wasm_bindgen]
pub fn render_zmbc_poster(zmbc_bytes: &[u8], gop: u32) -> Result<Vec<u8>, JsValue> {
    thumbgrid::render_zmbc_poster(zmbc_bytes, gop).map_err(|e| JsValue::from_str(&e))
}

/// Render the AVIF thumbgrid + poster for an **AV1** rendition from the
/// keyframes captured during its browser encode — the AV1 mirror of the
/// `.zmbc` in-pass capture, with no `.zmbc` and no second pass.
///
/// The AV1 encoder (`av1-encode.ts`, WebCodecs) already has each decoded
/// keyframe in hand, so it feeds them here as it encodes:
///
/// ```js
/// const b = new ThumbgridBuilder(gopCount, 0);
/// b.push_keyframe(gopIndex, rgba, width, height); // per encoded keyframe
/// const { thumbgridBytes, posterBytes } = b.finish();
/// ```
///
/// Only the ≤ 64 sampled keyframes (the fixed 8-column geometry — every
/// keyframe up to 64, else every Nth, always ending on the last) are
/// resampled and kept; the rest are ignored. `finish()` returns a JS object
/// `{ thumbgridBytes, posterBytes }`; `posterBytes` is `null` when the poster
/// keyframe was never fed, and an empty cell set is an error.
#[wasm_bindgen]
pub struct ThumbgridBuilder {
    inner: thumbgrid::KeyframeGridBuilder,
}

#[wasm_bindgen]
impl ThumbgridBuilder {
    #[wasm_bindgen(constructor)]
    pub fn new(gop_count: u32, poster_gop: u32) -> ThumbgridBuilder {
        ThumbgridBuilder {
            inner: thumbgrid::KeyframeGridBuilder::new(gop_count, poster_gop),
        }
    }

    /// Feed one encoded keyframe. `gop_index` is its 0-based ordinal and
    /// `rgba` is `width × height × 4` at the source resolution.
    pub fn push_keyframe(
        &mut self,
        gop_index: u32,
        rgba: &[u8],
        width: u32,
        height: u32,
    ) -> Result<(), JsValue> {
        self.inner
            .observe(gop_index, rgba, width, height)
            .map_err(|e| JsValue::from_str(&e))
    }

    /// `true` once every sampled keyframe has been captured.
    pub fn is_complete(&self) -> bool {
        self.inner.is_complete()
    }

    /// Cells the finished grid will hold.
    pub fn cell_count(&self) -> u32 {
        self.inner.cell_count() as u32
    }

    /// Compose the artifacts → `{ thumbgridBytes, posterBytes }`.
    pub fn finish(&self) -> Result<JsValue, JsValue> {
        let (grid, poster) = self.inner.finish().map_err(|e| JsValue::from_str(&e))?;
        let obj = js_sys::Object::new();
        set_u8_prop(&obj, "thumbgridBytes", &grid)?;
        set_opt_u8_prop(&obj, "posterBytes", poster.as_deref())?;
        Ok(obj.into())
    }
}

/// Quick check whether the supplied bytes appear to be a valid
/// ZMBV-encoded AVI file. Returns `true` if the AVI header is readable
/// and the video stream uses the ZMBV fourcc.
#[wasm_bindgen]
pub fn probe_avi(avi_bytes: &[u8]) -> Result<bool, JsValue> {
    use std::io::Cursor;
    use zmbc_avi::avi::AviReader;

    match AviReader::open(Cursor::new(avi_bytes)) {
        Ok((_, info, _)) => Ok(avi::is_zmbv_fourcc(&info.codec_fourcc)),
        Err(_) => Ok(false),
    }
}

/// Metadata about a loaded AVI file, returned by `probe_avi_details`.
#[wasm_bindgen(getter_with_clone)]
pub struct AviMetadata {
    pub width: u32,
    pub height: u32,
    pub fps_num: u32,
    pub fps_den: u32,
    pub is_zmbv: bool,
    pub frame_count: u32,
    pub has_audio: bool,
    pub audio_channels: u8,
    pub audio_sample_rate: u32,
    pub audio_bits_per_sample: u8,
    /// Average video-stream bitrate in bits per second (video chunk bytes over
    /// the capture's duration). The upload page uses it to pick the media type:
    /// lossless `.zmbc` below `AV1_MIN_VIDEO_BITRATE_BPS`, HQ AV1 above. 0.0
    /// when the duration is unknown (no frames or a zero framerate).
    pub video_bitrate_bps: f64,
}

/// Get detailed metadata from an AVI file without encoding it.
/// Returns null if the file can't be parsed as AVI.
#[wasm_bindgen]
pub fn probe_avi_details(avi_bytes: &[u8]) -> Result<Option<AviMetadata>, JsValue> {
    use std::io::Cursor;
    use zmbc_avi::avi::AviReader;

    // Parse header
    let (mut reader, info, audio) =
        AviReader::open(Cursor::new(avi_bytes)).map_err(|e| JsValue::from_str(&e))?;

    let is_zmbv = avi::is_zmbv_fourcc(&info.codec_fourcc);

    // Count frames and sum the video payload, both from the same walk.
    let mut frame_count: u32 = 0;
    let mut video_bytes: u64 = 0;
    while let Some((tag, payload)) = reader.next_chunk().map_err(|e| JsValue::from_str(&e))? {
        // Skip zero-length chunks (DOSBox "screen unchanged" markers) so
        // the reported count matches what encode_avi actually produces.
        if (&tag == b"00dc" || &tag == b"00db") && !payload.is_empty() {
            frame_count += 1;
            video_bytes += payload.len() as u64;
        }
    }

    // Average video bitrate over the capture duration. fps_num/fps_den is the
    // framerate, so duration = frames / fps = frames * fps_den / fps_num.
    let video_bitrate_bps = if frame_count > 0 && info.fps_num > 0 && info.fps_den > 0 {
        let duration_secs = frame_count as f64 * info.fps_den as f64 / info.fps_num as f64;
        if duration_secs > 0.0 {
            video_bytes as f64 * 8.0 / duration_secs
        } else {
            0.0
        }
    } else {
        0.0
    };

    Ok(Some(AviMetadata {
        width: info.width as u32,
        height: info.height as u32,
        fps_num: info.fps_num,
        fps_den: info.fps_den,
        is_zmbv,
        frame_count,
        has_audio: audio.is_some(),
        audio_channels: audio.as_ref().map(|a| a.channels).unwrap_or(0),
        audio_sample_rate: audio.as_ref().map(|a| a.sample_rate).unwrap_or(0),
        audio_bits_per_sample: audio.as_ref().map(|a| a.bits_per_sample).unwrap_or(0),
        video_bitrate_bps,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compress, Compression, FlushCompress};
    use std::io::Cursor;
    use zmbc_avi::avi::AviReader;

    /// Build a minimal valid ZMBV-in-AVI with one keyframe (pal8, 4x1).
    fn build_minimal_avi() -> Vec<u8> {
        // Build a single ZMBV keyframe chunk
        let mut enc = Compress::new(Compression::default(), true);
        let palette = [255u8, 0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0];
        let mut palette_full = [0u8; 768];
        palette_full[0..12].copy_from_slice(&palette);

        let pixels = vec![0u8, 1, 2, 3];

        enc.reset();
        let mut logical = Vec::new();
        logical.extend_from_slice(&palette_full);
        logical.extend_from_slice(&pixels);

        let mut compressed = Vec::new();
        let mut scratch = vec![0u8; 4096];
        let mut consumed = 0usize;
        loop {
            let in_before = enc.total_in();
            let out_before = enc.total_out();
            let status = enc
                .compress(&logical[consumed..], &mut scratch, FlushCompress::Sync)
                .unwrap();
            let in_used = (enc.total_in() - in_before) as usize;
            let out_used = (enc.total_out() - out_before) as usize;
            compressed.extend_from_slice(&scratch[..out_used]);
            consumed += in_used;
            if consumed >= logical.len() || (in_used == 0 && out_used == 0) {
                break;
            }
            let _ = status;
        }

        // ZMBV keyframe payload: flags=0x01, ver_h=0, ver_l=1, comp=1 (zlib), fmt=4 (8bpp), bw=4, bh=4
        let zmbv_payload = {
            let mut c = vec![0x01u8, 0, 1, 1, 4, 4, 4];
            c.extend_from_slice(&compressed);
            c
        };

        // AVI header
        let mut avih = vec![0u8; 56];
        avih[0..4].copy_from_slice(&25_000u32.to_le_bytes());

        let mut strh = vec![0u8; 56];
        strh[0..4].copy_from_slice(b"vids");
        strh[4..8].copy_from_slice(b"ZMBV");
        strh[20..24].copy_from_slice(&100u32.to_le_bytes());
        strh[24..28].copy_from_slice(&6000u32.to_le_bytes());

        let mut strf = vec![0u8; 40];
        strf[0..4].copy_from_slice(&40u32.to_le_bytes());
        strf[4..8].copy_from_slice(&4i32.to_le_bytes());
        strf[8..12].copy_from_slice(&1i32.to_le_bytes());
        strf[14..16].copy_from_slice(&8u16.to_le_bytes());
        strf[16..20].copy_from_slice(b"ZMBV");

        let strh_chunk = chunk(b"strh", &strh);
        let strf_chunk = chunk(b"strf", &strf);
        let strl = list(b"strl", &[strh_chunk, strf_chunk].concat());

        let avih_chunk = chunk(b"avih", &avih);
        let hdrl = list(b"hdrl", &[avih_chunk, strl].concat());

        let movi_chunk = chunk(b"00dc", &zmbv_payload);
        let movi = list(b"movi", &movi_chunk);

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

    /// Compress a byte slice with zlib sync-flush semantics (matching
    /// DOSBox/FFmpeg ZMBV). Shared helper for test AVI construction.
    fn compress_zlib(input: &[u8]) -> Vec<u8> {
        let mut enc = Compress::new(Compression::default(), true);
        let mut compressed = Vec::new();
        let mut scratch = vec![0u8; 4096];
        let mut consumed = 0usize;
        let len = input.len();
        loop {
            let in_before = enc.total_in();
            let out_before = enc.total_out();
            let status = enc
                .compress(&input[consumed..], &mut scratch, FlushCompress::Sync)
                .unwrap();
            let in_used = (enc.total_in() - in_before) as usize;
            let out_used = (enc.total_out() - out_before) as usize;
            compressed.extend_from_slice(&scratch[..out_used]);
            consumed += in_used;
            if consumed >= len || (in_used == 0 && out_used == 0) {
                break;
            }
            let _ = status;
        }
        compressed
    }

    /// Build a complete AVI file with a single ZMBV keyframe chunk and
    /// BITMAPINFOHEADER.biBitCount set to 32 — the misleading value that
    /// ffmpeg/DOSBox typically writes regardless of the actual stream
    /// pixel format. The caller provides the complete ZMBV keyframe
    /// payload bytes (flags + version + compression + fmt + bw + bh +
    /// compressed pixel data).
    fn build_avi_bitcount32(
        width: i32,
        height: i32,
        fps_rate: u32,
        fps_scale: u32,
        zmbv_chunk: &[u8],
    ) -> Vec<u8> {
        let mut avih = vec![0u8; 56];
        avih[0..4].copy_from_slice(&25_000u32.to_le_bytes());

        let mut strh = vec![0u8; 56];
        strh[0..4].copy_from_slice(b"vids");
        strh[4..8].copy_from_slice(b"ZMBV");
        strh[20..24].copy_from_slice(&fps_scale.to_le_bytes());
        strh[24..28].copy_from_slice(&fps_rate.to_le_bytes());

        let mut strf = vec![0u8; 40];
        strf[0..4].copy_from_slice(&40u32.to_le_bytes());
        strf[4..8].copy_from_slice(&width.to_le_bytes());
        strf[8..12].copy_from_slice(&height.to_le_bytes());
        strf[14..16].copy_from_slice(&32u16.to_le_bytes()); // biBitCount=32 ← WRONG for non-32bpp!
        strf[16..20].copy_from_slice(b"ZMBV");

        let strl = list(
            b"strl",
            &[chunk(b"strh", &strh), chunk(b"strf", &strf)].concat(),
        );
        let hdrl = list(b"hdrl", &[chunk(b"avih", &avih), strl].concat());
        let chunk_data = chunk(b"00dc", zmbv_chunk);
        let movi = list(b"movi", &chunk_data);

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

    /// Build a ZMBV-in-AVI with N pal8 keyframes at (w, h). Each frame is
    /// a full keyframe chunk: `[flags=0x01][ver_h=0][ver_l=1][comp=zlib]
    /// [fmt=4 (8bpp)][bw=4][bh=4] + zlib(palette + w×h index pixels)`.
    /// Used by the per-GOP zoom tests with 640×400 DOS-resolution
    /// fixtures (deterministic content, no external files).
    fn build_pal8_multi_keyframe_avi(
        width: u16,
        height: u16,
        palette: &[u8; 768],
        frames: &[Vec<u8>],
    ) -> Vec<u8> {
        build_pal8_avi_at_rate(width, height, palette, frames, 6000)
    }

    /// Same, at `rate`/100 frames per second (strh rate/scale).
    fn build_pal8_avi_at_rate(
        width: u16,
        height: u16,
        palette: &[u8; 768],
        frames: &[Vec<u8>],
        rate: u32,
    ) -> Vec<u8> {
        let mut movi_content = Vec::new();
        for pixels in frames {
            let mut logical = Vec::with_capacity(768 + pixels.len());
            logical.extend_from_slice(palette);
            logical.extend_from_slice(pixels);
            let compressed = compress_zlib(&logical);
            let mut zmbv = vec![0x01u8, 0, 1, 1, 4, 4, 4];
            zmbv.extend_from_slice(&compressed);
            movi_content.extend_from_slice(&chunk(b"00dc", &zmbv));
        }

        let mut avih = vec![0u8; 56];
        avih[0..4].copy_from_slice(&25_000u32.to_le_bytes());

        let mut strh = vec![0u8; 56];
        strh[0..4].copy_from_slice(b"vids");
        strh[4..8].copy_from_slice(b"ZMBV");
        strh[20..24].copy_from_slice(&100u32.to_le_bytes());
        strh[24..28].copy_from_slice(&rate.to_le_bytes());

        let mut strf = vec![0u8; 40];
        strf[0..4].copy_from_slice(&40u32.to_le_bytes());
        strf[4..8].copy_from_slice(&(width as i32).to_le_bytes());
        strf[8..12].copy_from_slice(&(height as i32).to_le_bytes());
        strf[14..16].copy_from_slice(&8u16.to_le_bytes()); // biBitCount=8 (pal8)
        strf[16..20].copy_from_slice(b"ZMBV");

        let strl = list(
            b"strl",
            &[chunk(b"strh", &strh), chunk(b"strf", &strf)].concat(),
        );
        let hdrl = list(b"hdrl", &[chunk(b"avih", &avih), strl].concat());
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

    /// Gray ramp palette (index i → RGB (i, i, i)).
    fn gray_palette() -> [u8; 768] {
        let mut p = [0u8; 768];
        for i in 0..256u16 {
            p[i as usize * 3] = i as u8;
            p[i as usize * 3 + 1] = i as u8;
            p[i as usize * 3 + 2] = i as u8;
        }
        p
    }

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

    #[test]
    fn test_probe_avi_returns_true_for_zmbv() {
        let avi = build_minimal_avi();
        let result = probe_avi(&avi).unwrap();
        assert!(result);
    }

    #[test]
    fn test_probe_avi_returns_false_for_garbage() {
        let result = probe_avi(b"not an avi").unwrap();
        assert!(!result);
    }

    #[test]
    fn test_probe_avi_details_returns_metadata() {
        let avi = build_minimal_avi();
        let meta = probe_avi_details(&avi).unwrap().unwrap();
        assert_eq!(meta.width, 4);
        assert_eq!(meta.height, 1);
        assert!(meta.is_zmbv);
        assert_eq!(meta.frame_count, 1);
        // One non-empty video chunk → a finite positive bitrate.
        assert!(meta.video_bitrate_bps > 0.0);
    }

    #[test]
    fn test_encode_avi_basic() {
        use crate::encoder::EncodeOptions;

        let avi = build_minimal_avi();
        let opts = EncodeOptions {
            compression: zmbc_core::CompressionType::Zlib,
            gop_size: 1,
            ..Default::default()
        };
        let zmbc = crate::encoder::encode_avi(&avi, &opts, None).unwrap();
        assert!(!zmbc.is_empty());

        // Verify it's a valid .zmbc: starts with ZMBC magic
        assert_eq!(&zmbc[0..4], b"ZMBC");

        // Verify header fields (use read_auto for chunked format)
        let header = zmbc_core::ZmbcHeader::read_auto(&zmbc).unwrap();
        assert_eq!(header.width, 4);
        assert_eq!(header.height, 1);
        assert_eq!(header.pixel_format, zmbc_core::PixelFormat::Pal8);
        assert_eq!(header.frame_count, 1);
        assert_eq!(header.gop_count, 1);
    }

    #[test]
    fn test_progress_callback_reports_initial_tick_and_per_gop_kbps() {
        use crate::encoder::EncodeOptions;

        // 4 frames @ gop_size 2 → 2 sealed GOPs, plus the initial
        // pre-work tick: the contract is (progress, gop_kbps) per tick.
        let frame = vec![0u8; 4]; // 4×1 pal8 pixels
        let avi = build_pal8_multi_keyframe_avi(
            4,
            1,
            &gray_palette(),
            &[frame.clone(), frame.clone(), frame.clone(), frame],
        );
        let opts = EncodeOptions {
            compression: zmbc_core::CompressionType::Zlib,
            gop_size: 2,
            ..Default::default()
        };

        let mut ticks: Vec<(f64, f64)> = Vec::new();
        let mut collect = |progress: f64, kbps: f64| ticks.push((progress, kbps));
        let zmbc = crate::encoder::encode_avi(&avi, &opts, Some(&mut collect)).unwrap();
        assert!(!zmbc.is_empty());

        assert_eq!(
            ticks.len(),
            3,
            "expected the initial tick + one tick per sealed GOP: {ticks:?}"
        );

        // Initial pre-work tick: 1% progress, nothing written yet → 0.0 kbps.
        assert_eq!(ticks[0], (0.01, 0.0));

        // Every real GOP tick reports a positive compressed bitrate
        // (this is the "kbps is always zero" regression fence).
        for &(progress, kbps) in &ticks[1..] {
            assert!(progress > 0.0 && progress <= 1.0, "bad progress {progress}");
            assert!(
                kbps > 0.0,
                "per-GOP kbps must be > 0, got {kbps} (ticks: {ticks:?})"
            );
            assert!(
                kbps < 100_000.0,
                "kbps implausible for a tiny fixture: {kbps} (ticks: {ticks:?})"
            );
        }

        // Progress ends at exactly 1.0 on the last GOP.
        assert_eq!(ticks.last().unwrap().0, 1.0);
    }

    #[test]
    fn test_encode_avi_rejects_non_zmbv() {
        // Build an AVI with XVID fourcc instead of ZMBV
        use crate::encoder::EncodeOptions;

        let mut avih = vec![0u8; 56];
        avih[0..4].copy_from_slice(&25_000u32.to_le_bytes());

        let mut strh = vec![0u8; 56];
        strh[0..4].copy_from_slice(b"vids");
        strh[4..8].copy_from_slice(b"XVID");
        strh[20..24].copy_from_slice(&100u32.to_le_bytes());
        strh[24..28].copy_from_slice(&6000u32.to_le_bytes());

        let mut strf = vec![0u8; 40];
        strf[0..4].copy_from_slice(&40u32.to_le_bytes());
        strf[4..8].copy_from_slice(&320i32.to_le_bytes());
        strf[8..12].copy_from_slice(&200i32.to_le_bytes());
        strf[14..16].copy_from_slice(&24u16.to_le_bytes());
        strf[16..20].copy_from_slice(b"XVID");

        let strl = list(
            b"strl",
            &[chunk(b"strh", &strh), chunk(b"strf", &strf)].concat(),
        );
        let hdrl = list(b"hdrl", &[chunk(b"avih", &avih), strl].concat());
        let movi = list(b"movi", &[]);

        let mut form = Vec::new();
        form.extend_from_slice(b"AVI ");
        form.extend_from_slice(&hdrl);
        form.extend_from_slice(&movi);

        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(form.len() as u32).to_le_bytes());
        out.extend_from_slice(&form);

        // Call the internal encoder directly instead of the #[wasm_bindgen] wrapper
        let opts = EncodeOptions {
            compression: zmbc_core::CompressionType::Zlib,
            ..Default::default()
        };
        let result = crate::encoder::encode_avi(&out, &opts, None);
        assert!(result.is_err());
        let err_str = result.unwrap_err();
        assert!(
            err_str.contains("ZMBV") || err_str.contains("fourcc"),
            "error should mention ZMBV fourcc, got: {err_str}"
        );
    }

    #[test]
    fn test_encode_avi_bitcount32_misleading_header_all_formats() {
        // Regression matrix: for every non-pal8 ZMBV pixel format, build an
        // AVI whose BITMAPINFOHEADER reports biBitCount=32 (the misleading
        // value ffmpeg/DOSBox writes), but whose ZMBV stream actually uses
        // that specific format. Verifies the encoder always uses the STREAM's
        // actual pixel format, never the header's wrong value.
        //
        // Before the fix in encoder.rs, biBitCount=32 with a 16/24 bpp stream
        // would cause "truncated frame: expected W*H*4 bytes, got W*H*{2,3}".
        use crate::encoder::EncodeOptions;
        use zmbc_core::PixelFormat;

        struct Case {
            /// ZMBV fmt byte from the keyframe header (4=8bpp, 5=rgb555,
            /// 6=rgb565, 7=rgb888, 8=xrgb8888).
            zmbv_fmt: u8,
            expected_pf: PixelFormat,
            raw_pixels: Vec<u8>,
        }

        let w: i32 = 4;
        let h: i32 = 2;

        let cases = vec![
            // ── RGB555 (fmt=5, 15 bpp, 2 bytes/px) ─────────────────────
            // Layout: xRRRRRGGGGGGBBBBB (bit 15 unused)
            Case {
                zmbv_fmt: 5,
                expected_pf: PixelFormat::Rgb555,
                raw_pixels: vec![
                    0x00, 0x7C, // red    (0x7C00)
                    0xE0, 0x03, // green  (0x03E0)
                    0x1F, 0x00, // blue   (0x001F)
                    0xFF, 0x7F, // white  (0x7FFF)
                    0x00, 0x00, // black  (0x0000)
                    0xE0, 0x7F, // yellow (0x7FE0)
                    0xFF, 0x03, // cyan   (0x03FF)
                    0x1F, 0x7C, // magenta(0x7C1F)
                ],
            },
            // ── RGB565 (fmt=6, 16 bpp, 2 bytes/px) ─────────────────────
            // Layout: RRRRRGGGGGGBBBBB
            Case {
                zmbv_fmt: 6,
                expected_pf: PixelFormat::Rgb565,
                raw_pixels: vec![
                    0x00, 0xF8, // red    (0xF800)
                    0xE0, 0x07, // green  (0x07E0)
                    0x1F, 0x00, // blue   (0x001F)
                    0xFF, 0xFF, // white  (0xFFFF)
                    0x00, 0x00, // black  (0x0000)
                    0xE0, 0xFF, // yellow (0xFFE0)
                    0xFF, 0x07, // cyan   (0x07FF)
                    0x1F, 0xF8, // magenta(0xF81F)
                ],
            },
            // ── RGB888 (fmt=7, 24 bpp, 3 bytes/px) ─────────────────────
            // Layout: B, G, R order in wire format.
            Case {
                zmbv_fmt: 7,
                expected_pf: PixelFormat::Rgb888,
                raw_pixels: vec![
                    //  B,  G,  R
                    0x00, 0x00, 0xFF, // red
                    0x00, 0xFF, 0x00, // green
                    0xFF, 0x00, 0x00, // blue
                    0xFF, 0xFF, 0xFF, // white
                    0x00, 0x00, 0x00, // black
                    0x00, 0xFF, 0xFF, // yellow
                    0xFF, 0xFF, 0x00, // cyan
                    0xFF, 0x00, 0xFF, // magenta
                ],
            },
            // ── XRGB8888 (fmt=8, 32 bpp, 4 bytes/px) ───────────────────
            // Layout: B, G, R, A order in wire format.
            Case {
                zmbv_fmt: 8,
                expected_pf: PixelFormat::Xrgb8888,
                raw_pixels: vec![
                    //  B,  G,  R,  A
                    0x00, 0x00, 0xFF, 0xFF, // red
                    0x00, 0xFF, 0x00, 0xFF, // green
                    0xFF, 0x00, 0x00, 0xFF, // blue
                    0xFF, 0xFF, 0xFF, 0xFF, // white
                    0x00, 0x00, 0x00, 0xFF, // black
                    0x00, 0xFF, 0xFF, 0xFF, // yellow
                    0xFF, 0xFF, 0x00, 0xFF, // cyan
                    0xFF, 0x00, 0xFF, 0xFF, // magenta
                ],
            },
        ];

        for case in &cases {
            let fmt_name = match case.zmbv_fmt {
                5 => "rgb555",
                6 => "rgb565",
                7 => "rgb888",
                8 => "xrgb8888",
                _ => unreachable!(),
            };

            // Build ZMBV keyframe: [flags(1)][ver_h(1)][ver_l(1)][comp=zlib(1)][fmt(1)][bw=1(1)][bh=1(1)][zlib_data]
            let compressed = compress_zlib(&case.raw_pixels);
            let mut zmbv_chunk = vec![0x01u8, 0, 1, 1, case.zmbv_fmt, 1, 1];
            zmbv_chunk.extend_from_slice(&compressed);

            let avi = build_avi_bitcount32(w, h, 6000, 100, &zmbv_chunk);

            // Verify AVI header detection
            let (_reader, info, _audio) = AviReader::open(Cursor::new(&avi)).unwrap();
            assert_eq!(
                info.pixel_format_fmt,
                Some(8),
                "[{fmt_name}] AVI header with biBitCount=32 should report Some(8)"
            );

            // Encode — must succeed regardless of header mismatch
            let opts = EncodeOptions {
                compression: zmbc_core::CompressionType::Zlib,
                gop_size: 1,
                ..Default::default()
            };
            let zmbc = crate::encoder::encode_avi(&avi, &opts, None)
                .unwrap_or_else(|e| panic!("[{fmt_name}] encode failed: {e}"));
            assert!(!zmbc.is_empty(), "[{fmt_name}] output should not be empty");

            // Verify output pixel format comes from STREAM, not header (read_auto for chunked)
            let header = zmbc_core::ZmbcHeader::read_auto(&zmbc).unwrap();
            assert_eq!(
                header.pixel_format,
                case.expected_pf,
                "[{fmt_name}] output .zmbc should have {expected:?} (from stream), not Xrgb8888 (from AVI header)",
                expected = case.expected_pf,
            );
            assert_eq!(header.width, w as u16, "[{fmt_name}] width mismatch");
            assert_eq!(header.height, h as u16, "[{fmt_name}] height mismatch");
            assert_eq!(header.frame_count, 1, "[{fmt_name}] frame_count mismatch");
        }
    }

    // ── Chunked-format fixture tests ────────────────────────────────────

    /// Verify the ZMBC chunk wrapper has correct fourcc, content length,
    /// and the MAGIC bytes at the start of the content.
    #[test]
    fn test_encode_avi_zmbc_chunk_structure() {
        use crate::encoder::EncodeOptions;

        let avi = build_minimal_avi();
        let opts = EncodeOptions {
            compression: zmbc_core::CompressionType::Zlib,
            gop_size: 1,
            ..Default::default()
        };
        let zmbc = crate::encoder::encode_avi(&avi, &opts, None).unwrap();

        // First 44 bytes are the ZMBC chunk wrapper
        let chunk_header_size = zmbc_core::chunk::CHUNK_HEADER_SIZE; // 12
        assert!(zmbc.len() >= chunk_header_size + 32);

        // Chunk fourcc
        assert_eq!(&zmbc[0..4], b"ZMBC", "chunk fourcc must be ZMBC");

        // Content length: must be 32 (HEADER_SIZE - MAGIC.len())
        let content_len = u32::from_le_bytes([zmbc[4], zmbc[5], zmbc[6], zmbc[7]]);
        assert_eq!(
            content_len, 32,
            "ZMBC chunk content length must be 32, got {content_len}"
        );

        // Content at bytes 12..44 is the 32-byte header body (VERSION first).
        // The chunk fourcc "ZMBC" itself serves as the MAGIC-equivalent —
        // content does NOT repeat MAGIC (unlike the flat format).
        let version = u16::from_le_bytes([zmbc[12], zmbc[13]]);
        assert_eq!(version, 1, "header content must start with VERSION=1");

        // The content (bytes 12..44) should be parseable as a flat header
        let header = zmbc_core::ZmbcHeader::read_auto(&zmbc).unwrap();
        assert_eq!(header.width, 4);
        assert_eq!(header.height, 1);
    }

    /// Verify each GOP block is wrapped in a "GOP\0" fourcc chunk (the
    /// ZIDX chunk sits right after the header, GOPs follow it).
    #[test]
    fn test_encode_avi_gop_chunk_fourcc() {
        use crate::encoder::EncodeOptions;

        let avi = build_minimal_avi();
        let opts = EncodeOptions {
            compression: zmbc_core::CompressionType::Zlib,
            gop_size: 1,
            ..Default::default()
        };
        let zmbc = crate::encoder::encode_avi(&avi, &opts, None).unwrap();

        // The first GOP chunk starts right after the at-start ZIDX chunk:
        // gop_base = FIRST_GOP_OFFSET + 12 (chunk header) + declared len.
        let zidx_pos = zmbc_core::FIRST_GOP_OFFSET as usize;
        assert_eq!(
            &zmbc[zidx_pos..zidx_pos + 4],
            b"ZIDX",
            "ZIDX chunk must follow the header chunk"
        );
        let zidx_len = u32::from_le_bytes([
            zmbc[zidx_pos + 4],
            zmbc[zidx_pos + 5],
            zmbc[zidx_pos + 6],
            zmbc[zidx_pos + 7],
        ]);
        let gop_start = zidx_pos + 12 + zidx_len as usize;
        assert!(
            zmbc.len() > gop_start + 16,
            "file must have room for a GOP chunk after the index"
        );
        assert_eq!(
            &zmbc[gop_start..gop_start + 4],
            b"GOP\0",
            "first GOP chunk must start with GOP\\0 fourcc"
        );

        // The chunk length at bytes gop_start+4..gop_start+8 must be > 0
        let gop_len = u32::from_le_bytes([
            zmbc[gop_start + 4],
            zmbc[gop_start + 5],
            zmbc[gop_start + 6],
            zmbc[gop_start + 7],
        ]);
        assert!(gop_len > 0, "GOP chunk payload must be non-empty");
        assert!(
            gop_len as usize <= zmbc.len() - gop_start - 12,
            "GOP chunk payload must fit within file"
        );
    }

    /// Verify the at-start ZIDX chunk: u32 count prefix + 5-byte per-GOP
    /// entries, no sentinel, and a valid CRC-32C in the chunk header.
    #[test]
    fn test_encode_avi_zidx_chunk_structure() {
        use crate::encoder::EncodeOptions;

        let avi = build_minimal_avi();
        let opts = EncodeOptions {
            compression: zmbc_core::CompressionType::Zlib,
            gop_size: 1,
            ..Default::default()
        };
        let zmbc = crate::encoder::encode_avi(&avi, &opts, None).unwrap();

        // The ZIDX chunk always sits right after the ZMBC header chunk.
        let zidx_pos = zmbc_core::FIRST_GOP_OFFSET as usize;
        assert_eq!(
            &zmbc[zidx_pos..zidx_pos + 4],
            b"ZIDX",
            "ZIDX fourcc must follow the header chunk"
        );

        // Read chunk header: fourcc(4) + length(4) + crc(4)
        let chunk_len = u32::from_le_bytes([
            zmbc[zidx_pos + 4],
            zmbc[zidx_pos + 5],
            zmbc[zidx_pos + 6],
            zmbc[zidx_pos + 7],
        ]);
        assert!(
            chunk_len >= 4,
            "ZIDX content must have at least the u32 entry-count prefix"
        );

        let content_start = zidx_pos + 12;
        let content_end = content_start + chunk_len as usize;
        assert!(
            content_end <= zmbc.len(),
            "ZIDX content must fit within file"
        );

        // Content = u32 LE count + M × 5-byte entries (u32 size | u8 count).
        let entry_count = u32::from_le_bytes([
            zmbc[content_start],
            zmbc[content_start + 1],
            zmbc[content_start + 2],
            zmbc[content_start + 3],
        ]);
        assert!(entry_count >= 1, "at least one GOP entry");
        // The reservation is EXACT (the encoder counts total_frames in
        // pass 1, GOPs seal only when full / on the last frame), so the chunk
        // length must be exactly the count prefix + 5 bytes × entry_count —
        // no zero padding, no per-frame worst-case slack.
        assert_eq!(
            chunk_len as usize,
            4 + entry_count as usize * 5,
            "ZIDX chunk must be exact size: 4 + 5×entry_count, no padding"
        );
        // And the first GOP must start IMMEDIATELY at the ZIDX chunk's end
        // (the GOP stream is written right after the reservation).
        let gop_start = content_end;
        assert_eq!(
            &zmbc[gop_start..gop_start + 4],
            b"GOP\0",
            "first GOP must start exactly at the ZIDX chunk end"
        );
        // No trailing ZMBC sentinel in the at-start layout.
        assert_ne!(
            &zmbc[content_end - 4..content_end],
            b"ZMBC",
            "at-start ZIDX content must NOT end with a ZMBC sentinel"
        );

        // Verify CRC-32C by re-reading the chunk through read_chunk,
        // which validates the CRC internally (same code path decoders use).
        let (name, _content) = zmbc_core::chunk::read_chunk(&mut Cursor::new(&zmbc[zidx_pos..]))
            .expect("ZIDX chunk must be readable with valid CRC");
        assert_eq!(&name, b"ZIDX", "read_chunk must identify fourcc as ZIDX");
    }

    /// Regression: DOSBox ZMBV AVIs contain zero-length `00dc` chunks
    /// ("screen unchanged" markers). ffmpeg's AVI demuxer drops them
    /// entirely, so encode_avi must skip them — otherwise the ZMBV
    /// decoder fails with `empty frame payload` (e.g. the-wild-bunch.avi
    /// has one such chunk at frame 1).
    #[test]
    fn test_encode_avi_skips_zero_length_video_chunks() {
        use crate::encoder::EncodeOptions;

        // Two pal8 keyframes with different pixels, separated by a
        // zero-length 00dc chunk (the DOSBox "unchanged screen" marker).
        let w: i32 = 4;
        let h: i32 = 1;

        let mut palette = [0u8; 768];
        palette[0..12].copy_from_slice(&[255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255]);

        let kf1_pixels = vec![0u8, 1, 2, 3];
        let kf1_comp = compress_zlib(&[&palette[..], &kf1_pixels].concat());
        let mut kf1 = vec![0x01u8, 0, 1, 1, 4, 4, 4]; // flags=keyframe, v0.1, zlib, pal8
        kf1.extend_from_slice(&kf1_comp);

        let kf2_comp = compress_zlib(&[&palette[..], &[0u8, 0, 0, 0]].concat());
        let mut kf2 = vec![0x01u8, 0, 1, 1, 4, 4, 4];
        kf2.extend_from_slice(&kf2_comp);

        // AVI header (4x1, pal8)
        let mut avih = vec![0u8; 56];
        avih[0..4].copy_from_slice(&25_000u32.to_le_bytes());

        let mut strh = vec![0u8; 56];
        strh[0..4].copy_from_slice(b"vids");
        strh[4..8].copy_from_slice(b"ZMBV");
        strh[20..24].copy_from_slice(&100u32.to_le_bytes());
        strh[24..28].copy_from_slice(&6000u32.to_le_bytes());

        let mut strf = vec![0u8; 40];
        strf[0..4].copy_from_slice(&40u32.to_le_bytes());
        strf[4..8].copy_from_slice(&w.to_le_bytes());
        strf[8..12].copy_from_slice(&h.to_le_bytes());
        strf[14..16].copy_from_slice(&8u16.to_le_bytes());
        strf[16..20].copy_from_slice(b"ZMBV");

        let strl = list(
            b"strl",
            &[chunk(b"strh", &strh), chunk(b"strf", &strf)].concat(),
        );
        let hdrl = list(b"hdrl", &[chunk(b"avih", &avih), strl].concat());

        let empty: Vec<u8> = Vec::new();
        let movi_content = [
            chunk(b"00dc", &kf1),
            chunk(b"00dc", &empty),
            chunk(b"00dc", &kf2),
        ]
        .concat();
        let movi = list(b"movi", &movi_content);

        let mut form = Vec::new();
        form.extend_from_slice(b"AVI ");
        form.extend_from_slice(&hdrl);
        form.extend_from_slice(&movi);

        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(form.len() as u32).to_le_bytes());
        out.extend_from_slice(&form);

        // probe_avi_details must also skip the empty chunk.
        let meta = probe_avi_details(&out).unwrap().unwrap();
        assert_eq!(meta.frame_count, 2, "probe must skip zero-length chunk");

        let opts = EncodeOptions {
            compression: zmbc_core::CompressionType::Zlib,
            gop_size: 1,
            ..Default::default()
        };
        let zmbc = crate::encoder::encode_avi(&out, &opts, None)
            .unwrap_or_else(|e| panic!("encode_avi must skip zero-length chunks, got: {e}"));

        let header = zmbc_core::ZmbcHeader::read_auto(&zmbc).unwrap();
        assert_eq!(
            header.frame_count, 2,
            "empty chunk must be skipped, not counted as a frame"
        );
        assert_eq!(header.width, 4);
        assert_eq!(header.height, 1);
        assert_eq!(header.pixel_format, zmbc_core::PixelFormat::Pal8);
    }

    // ── Per-GOP integer-zoom (WASM parity) ────────────────────────────
    // The web encoder must decide an ambiguous DOS resolution (640×400 —
    // native, or a 2× capture of 320×200?) PER GOP from ALL of that GOP's
    // frames at encode time — NOT from a probe-time sample of ~5/6 of the
    // stream (the old behaviour: a frozen progress bar on large files, and
    // a solid intro could starve the sample). The 640×400 pal8 fixtures
    // below mirror the desktop `e2e_per_gop_zoom.rs` shapes in-process.

    /// Scaled-content GOPs (every 2×2 block uniform → 2× vote) must be
    /// downscaled to the 320×200 DOS base, the header keeps the source
    /// dims, and FLAG_HAS_PER_GOP_VARIANTS is set.
    #[test]
    fn test_encode_avi_per_gop_zoom_downscales_scaled_content() {
        use crate::encoder::EncodeOptions;
        use std::io::Cursor;
        use zmbc_core::SeekableZmbcReader;

        const W: u16 = 640;
        const H: u16 = 400;

        let palette = gray_palette();
        // 2× nearest-neighbour upscale of a 320×200 gradient: every 2×2
        // block uniform (votes 2), 4×4 blocks non-uniform (gradient).
        let mut frame = Vec::with_capacity((W as usize) * (H as usize));
        for y in 0..H {
            for x in 0..W {
                let bx = x / 2;
                let by = y / 2;
                frame.push(((bx * 31 + by * 17) % 256) as u8);
            }
        }
        let avi = build_pal8_multi_keyframe_avi(
            W,
            H,
            &palette,
            &[frame.clone(), frame.clone(), frame.clone()],
        );

        let opts = EncodeOptions {
            compression: zmbc_core::CompressionType::Zlib,
            gop_size: 3,
            ..Default::default()
        };
        let zmbc = crate::encoder::encode_avi(&avi, &opts, None).unwrap();

        let mut reader = SeekableZmbcReader::new(Cursor::new(zmbc.clone())).unwrap();
        let (hw, hh, flags) = {
            let h = reader.header();
            (h.width, h.height, h.flags)
        };
        assert_eq!((hw, hh), (W, H), "header keeps the source (max) dims");
        assert!(
            flags.has_per_gop_variants(),
            "downscaled GOPs must set FLAG_HAS_PER_GOP_VARIANTS"
        );
        let stats = reader.gop_stats().unwrap();
        let dims: Vec<(u16, u16)> = stats.iter().map(|s| (s.gop_width, s.gop_height)).collect();
        assert_eq!(
            dims,
            vec![(320, 200)],
            "scaled-content GOP must be downscaled to the DOS base"
        );
    }

    /// Genuinely-native 640×400 content (per-pixel gradient, nothing
    /// uniform at any block size) must stay 640×400 with no variants flag.
    #[test]
    fn test_encode_avi_per_gop_zoom_keeps_native_content() {
        use crate::encoder::EncodeOptions;
        use std::io::Cursor;
        use zmbc_core::SeekableZmbcReader;

        const W: u16 = 640;
        const H: u16 = 400;

        let palette = gray_palette();
        let mut frame = Vec::with_capacity((W as usize) * (H as usize));
        for y in 0..H {
            for x in 0..W {
                frame.push(((x * 31 + y * 17) % 256) as u8);
            }
        }
        let avi = build_pal8_multi_keyframe_avi(W, H, &palette, &[frame.clone(), frame.clone()]);

        let opts = EncodeOptions {
            compression: zmbc_core::CompressionType::Zlib,
            gop_size: 2,
            ..Default::default()
        };
        let zmbc = crate::encoder::encode_avi(&avi, &opts, None).unwrap();

        let mut reader = SeekableZmbcReader::new(Cursor::new(zmbc.clone())).unwrap();
        let (hw, hh, flags) = {
            let h = reader.header();
            (h.width, h.height, h.flags)
        };
        assert_eq!((hw, hh), (W, H));
        assert!(
            !flags.has_per_gop_variants(),
            "native-content GOPs must NOT set FLAG_HAS_PER_GOP_VARIANTS"
        );
        let stats = reader.gop_stats().unwrap();
        let dims: Vec<(u16, u16)> = stats.iter().map(|s| (s.gop_width, s.gop_height)).collect();
        assert_eq!(dims, vec![(W, H)], "native content stays at source dims");
    }

    /// The xtal_004 profile in one GOP: solid black intro frames abstain
    /// and the 2×-scaled content frames still carry the 2× majority.
    #[test]
    fn test_encode_avi_per_gop_zoom_solid_intro_then_scaled() {
        use crate::encoder::EncodeOptions;
        use std::io::Cursor;
        use zmbc_core::SeekableZmbcReader;

        const W: u16 = 640;
        const H: u16 = 400;

        let palette = gray_palette();
        let mut scaled = Vec::with_capacity((W as usize) * (H as usize));
        for y in 0..H {
            for x in 0..W {
                let bx = x / 2;
                let by = y / 2;
                scaled.push(((bx * 31 + by * 17) % 256) as u8);
            }
        }
        let solid = vec![0u8; (W as usize) * (H as usize)];
        let avi = build_pal8_multi_keyframe_avi(
            W,
            H,
            &palette,
            &[solid.clone(), solid, scaled.clone(), scaled.clone(), scaled],
        );

        let opts = EncodeOptions {
            compression: zmbc_core::CompressionType::Zlib,
            gop_size: 5,
            ..Default::default()
        };
        let zmbc = crate::encoder::encode_avi(&avi, &opts, None).unwrap();

        let mut reader = SeekableZmbcReader::new(Cursor::new(zmbc.clone())).unwrap();
        let stats = reader.gop_stats().unwrap();
        let dims: Vec<(u16, u16)> = stats.iter().map(|s| (s.gop_width, s.gop_height)).collect();
        assert_eq!(
            dims,
            vec![(320, 200)],
            "solid intro abstains; scaled content carries the 2× majority"
        );
    }

    /// A `factor`× nearest-neighbour upscale of a gradient framebuffer: every
    /// `factor × factor` block is uniform, so the detector reads back `factor`.
    fn scaled_pal8_frame(width: u16, height: u16, factor: u16) -> Vec<u8> {
        let mut frame = Vec::with_capacity((width as usize) * (height as usize));
        for y in 0..height as usize {
            for x in 0..width as usize {
                let (bx, by) = (x as u16 / factor, y as u16 / factor);
                frame.push(((bx * 31 + by * 17) % 256) as u8);
            }
        }
        frame
    }

    /// The AV1 encoders' keyframe-only scan (the wasm `AviFrameSource::scanIntegerScale`):
    /// every keyframe is inspected, and the file is coded at the smallest
    /// factor any of them exposes. A 640×400 capture of a 320×200 game is 2×;
    /// flat keyframes that would read 4× on their own cannot shrink it below
    /// that, and a native capture has no factor at all.
    #[test]
    fn test_avi_frame_source_scan_keeps_the_smallest_keyframe_scale() {
        const W: u16 = 640;
        const H: u16 = 400;

        let palette = gray_palette();
        // A 4× upscale of 160×100 is also 2×-uniform, so on its own it reads
        // 4×; the detailed true-2× keyframe pulls the file back to 2×.
        let scaled_4x = scaled_pal8_frame(W, H, 4);
        let scaled_2x = scaled_pal8_frame(W, H, 2);

        let avi = build_pal8_multi_keyframe_avi(
            W,
            H,
            &palette,
            &[scaled_4x, scaled_2x, vec![9u8; (W as usize) * (H as usize)]],
        );
        let mut source = crate::AviFrameSource::new(avi).unwrap();
        assert_eq!(
            source.scan_integer_scale(None).unwrap(),
            2,
            "the smallest factor wins; the solid keyframe abstains"
        );

        // Native content: no keyframe is uniform at 2×, so the file stays put.
        let mut native = Vec::with_capacity((W as usize) * (H as usize));
        for y in 0..H as usize {
            for x in 0..W as usize {
                native.push((((x * 17 + y * 31) & 0xFF) as u8).wrapping_add((x % 3) as u8));
            }
        }
        let avi = build_pal8_multi_keyframe_avi(W, H, &palette, &[native]);
        let mut source = crate::AviFrameSource::new(avi).unwrap();
        assert_eq!(source.scan_integer_scale(None).unwrap(), 0);
    }

    /// Full round-trip: encode an AVI, then decode the resulting .zmbc
    /// through zmbc_core's reader and verify frame count + pixel output.
    #[test]
    fn test_encode_avi_round_trip_through_reader() {
        use crate::encoder::EncodeOptions;
        use std::io::Cursor;
        use zmbc_core::SeekableZmbcReader;

        let avi = build_minimal_avi();
        let opts = EncodeOptions {
            compression: zmbc_core::CompressionType::Zlib,
            gop_size: 1,
            ..Default::default()
        };
        let zmbc = crate::encoder::encode_avi(&avi, &opts, None).unwrap();

        // Open the encoded bytes as a SeekableZmbcReader.
        let mut reader =
            SeekableZmbcReader::new(Cursor::new(zmbc.clone())).expect("reader construction");

        assert_eq!(reader.header().frame_count, 1);
        assert_eq!(reader.header().width, 4);
        assert_eq!(reader.header().height, 1);

        // Iterate through frame blocks and verify frame count.
        let block = reader
            .next_frame()
            .expect("read error")
            .expect("first frame block");
        assert!(
            block.frame_count() >= 1,
            "must decode at least 1 frame, got {}",
            block.frame_count()
        );
    }

    /// Two inputs of different size / frame rate become one file: each input
    /// starts its own GOPs, every GOP carries its own dimensions and frame
    /// rate, and the header states the largest size and the first rate.
    #[test]
    fn test_encode_avis_multi_resolution_concat() {
        use crate::encoder::{encode_avis_with_opus_captured, EncodeOptions};
        use zmbc_core::SeekableZmbcReader;

        let pal = gray_palette();
        let frame = |w: u16, h: u16, v: u8| vec![v; w as usize * h as usize];
        // 3 frames of 8×8 @ 60 fps; 2 frames of 16×12 @ 30 fps. gop_size 2 →
        // GOPs: [2, 1] from the first input, [2] from the second.
        let a = build_pal8_avi_at_rate(
            8,
            8,
            &pal,
            &[frame(8, 8, 1), frame(8, 8, 2), frame(8, 8, 3)],
            6000,
        );
        let b = build_pal8_avi_at_rate(16, 12, &pal, &[frame(16, 12, 4), frame(16, 12, 5)], 3000);
        let opts = EncodeOptions {
            compression: zmbc_core::CompressionType::Zlib,
            gop_size: 2,
            ..Default::default()
        };
        let (zmbc, _) =
            encode_avis_with_opus_captured(&[&a, &b], &opts, None, None, false).unwrap();

        let mut reader = SeekableZmbcReader::new(Cursor::new(zmbc)).expect("open");
        let header = reader.header().clone();
        assert_eq!((header.width, header.height), (16, 12));
        assert_eq!(header.frame_count, 5);
        assert_eq!((header.framerate.num, header.framerate.den), (6000, 100));
        assert!(header.flags.has_per_gop_variants());
        assert!(header.flags.has_per_gop_time_audio_block());

        let stats = reader.gop_stats().unwrap();
        let got: Vec<_> = stats
            .iter()
            .map(|g| {
                (
                    g.frame_count,
                    g.gop_width,
                    g.gop_height,
                    g.gop_framerate_num,
                )
            })
            .collect();
        assert_eq!(
            got,
            vec![(2, 8, 8, 6000), (1, 8, 8, 6000), (2, 16, 12, 3000)]
        );
    }

    #[test]
    fn test_encode_avis_rejects_bad_input_with_its_number() {
        use crate::encoder::{encode_avis_with_opus_captured, EncodeOptions};
        let good = build_minimal_avi();
        let err = encode_avis_with_opus_captured(
            &[&good, b"not an avi"],
            &EncodeOptions::default(),
            None,
            None,
            false,
        )
        .err()
        .unwrap();
        assert!(err.starts_with("input 2: "), "got: {err}");
    }
}
