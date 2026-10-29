//! A decoded AVI frame source for the browser's AV1 encode path.
//!
//! The `.zmbc` encoder consumes this same AVI inside one wasm call
//! ([`crate::encoder`]), which WebCodecs cannot participate in: AV1 encoding
//! happens on the main thread's encoder, frame by frame. This module exposes
//! the frames instead of encoding them — one `next_frame()` per video frame,
//! with that frame's RGBA pixels and the PCM span that belongs to it.
//!
//! The output deliberately matches the native pipeline's timeline, not an
//! approximation of it:
//!
//! * **Frame timestamps** come from the AVI's own rational framerate
//!   (`index × den / num`), the same `Framerate` the `.zmbc` header carries.
//! * **PCM spans** are cut with [`zmbc_core::cumulative_samples`], the exact
//!   integer maths the `.zmbc` encoder uses, so the Opus track the browser
//!   muxes covers the same samples a native encode would. Anything past the
//!   last video frame is dropped, exactly like the encoder's per-frame slices.
//! * **Palette** is resolved here (`zmbv_decoder::Decoder` → `rgba`), so the
//!   caller never has to know whether the capture was paletted or 32-bit.
//!
//! Audio is converted to signed 16-bit interleaved PCM whatever the AVI's own
//! bit depth: Opus takes 16-bit input, and doing the conversion next to the
//! demuxer keeps the JS side free of format branches. Resampling to 48 kHz is
//! *not* done here — the caller already has the native-matching resampler
//! (`opus-encode.ts`).

use std::collections::VecDeque;
use std::io::Cursor;

use wasm_bindgen::prelude::*;
use zmbc_avi::avi::{self, AudioInfo, AviReader};
use zmbc_avi::zoom;
use zmbc_core::Framerate;
use zmbv_decoder::Decoder;

/// What one `next_frame()` returns, as a plain JS object:
///
/// ```text
/// { rgba: Uint8Array,     // width × height × 4, RGBA8888
///   pcm: Uint8Array,      // signed 16-bit LE, interleaved, source rate
///   ptsUs: number,        // presentation time in microseconds
///   index: number,        // 0-based video frame index
///   keyframe: boolean,    // the ZMBV frame was a keyframe
///   width: number,        // encoded frame size (see `setIntegerScale`)
///   height: number }
/// ```
///
/// `pcm` covers `[cumulative_samples(index), cumulative_samples(index + 1))`
/// and is empty when the AVI has no audio chunk for that span yet.
///
/// `width`/`height` are the frame's **encoded** size: the source's own size
/// unless [`AviFrameSource::set_integer_scale`] put the whole file on an
/// integer downscale.
#[wasm_bindgen]
pub struct AviFrameSource {
    reader: AviReader<Cursor<Vec<u8>>>,
    decoder: Decoder,
    width: u16,
    height: u16,
    /// Integer factor every emitted frame is downscaled by; `< 2` is native.
    integer_scale: u8,
    framerate: Framerate,
    audio: Option<AudioInfo>,
    /// Video chunks read while waiting for audio to catch up with a frame.
    pending_video: VecDeque<Vec<u8>>,
    /// Unconsumed PCM at the source bit depth.
    audio_buffer: Vec<u8>,
    /// Absolute sample index of `audio_buffer`'s first sample.
    audio_start_sample: usize,
    /// Frames returned so far.
    index: u32,
    /// Bytes per interleaved PCM sample frame (channels × bytes).
    audio_frame_bytes: usize,
    exhausted: bool,
}

#[wasm_bindgen]
impl AviFrameSource {
    /// Open an AVI in memory. Fails on anything the `.zmbc` path would refuse
    /// (not RIFF/AVI, no ZMBV video stream, unsupported audio).
    #[wasm_bindgen(constructor)]
    pub fn new(avi_bytes: Vec<u8>) -> Result<AviFrameSource, JsValue> {
        let (reader, info, audio) = AviReader::open(Cursor::new(avi_bytes))
            .map_err(|e| JsValue::from_str(&format!("open AVI: {e}")))?;
        if !avi::is_zmbv_fourcc(&info.codec_fourcc) {
            return Err(JsValue::from_str(
                "the AVI's video stream is not ZMBV; only ZMBV captures can become an AV1 rendition",
            ));
        }
        if info.width == 0 || info.height == 0 {
            return Err(JsValue::from_str("the AVI declares a zero frame size"));
        }
        if let Some(audio) = &audio {
            if audio.channels == 0 || audio.channels > 2 {
                return Err(JsValue::from_str(&format!(
                    "unsupported AVI audio: {} channels (Opus takes mono or stereo)",
                    audio.channels
                )));
            }
            if !matches!(audio.bits_per_sample, 8 | 16 | 24 | 32) {
                return Err(JsValue::from_str(&format!(
                    "unsupported AVI audio bit depth: {}",
                    audio.bits_per_sample
                )));
            }
            if audio.sample_rate == 0 {
                return Err(JsValue::from_str(
                    "the AVI declares a zero audio sample rate",
                ));
            }
        }
        let audio_frame_bytes = audio
            .as_ref()
            .map(|a| a.channels as usize * (a.bits_per_sample as usize).div_ceil(8))
            .unwrap_or(0);
        Ok(AviFrameSource {
            reader,
            decoder: Decoder::new(info.width, info.height),
            width: info.width,
            height: info.height,
            integer_scale: 1,
            framerate: Framerate {
                num: info.fps_num.max(1),
                den: info.fps_den.max(1),
            },
            audio,
            pending_video: VecDeque::new(),
            audio_buffer: Vec::new(),
            audio_start_sample: 0,
            index: 0,
            audio_frame_bytes,
            exhausted: false,
        })
    }

    #[wasm_bindgen(getter)]
    pub fn width(&self) -> u16 {
        self.width
    }

    #[wasm_bindgen(getter)]
    pub fn height(&self) -> u16 {
        self.height
    }

    #[wasm_bindgen(getter, js_name = fpsNum)]
    pub fn fps_num(&self) -> u32 {
        self.framerate.num
    }

    #[wasm_bindgen(getter, js_name = fpsDen)]
    pub fn fps_den(&self) -> u32 {
        self.framerate.den
    }

    #[wasm_bindgen(getter, js_name = hasAudio)]
    pub fn has_audio(&self) -> bool {
        self.audio.is_some()
    }

    #[wasm_bindgen(getter, js_name = audioSampleRate)]
    pub fn audio_sample_rate(&self) -> u32 {
        self.audio.as_ref().map(|a| a.sample_rate).unwrap_or(0)
    }

    #[wasm_bindgen(getter, js_name = audioChannels)]
    pub fn audio_channels(&self) -> u8 {
        self.audio.as_ref().map(|a| a.channels).unwrap_or(0)
    }

    /// Scan every keyframe of this AVI and return the **smallest** integer
    /// scale factor any of them exposes (`0` = encode at native size).
    ///
    /// Only keyframes are inspected: they are the frames an AV1 encoder can
    /// still re-size before encoding, and a capture's scale is a property of
    /// the mode, not of one frame. Solid keyframes abstain (they are trivially
    /// uniform at 4×), so a black intro cannot shrink the file, and the
    /// detector applies at any resolution — no DOS table. When keyframes
    /// disagree the smallest factor wins, matching the detector's own
    /// tie-break: the flat regions of a 2× capture also look uniform at 4×.
    ///
    /// A factor is only taken when the base it implies is a size a framebuffer
    /// could plausibly be, so a blocky 320×240 screen is not shrunk to 80×60.
    /// See [`zmbc_avi::zoom::keyframe_integer_scale`].
    ///
    /// ZMBV frames are deltas, so the whole stream has to be decoded: this
    /// consumes the source. Open a second one to encode.
    ///
    /// `onProgress` (optional) is called with the number of frames scanned so
    /// far, every few hundred frames and once at the end.
    #[wasm_bindgen(js_name = scanIntegerScale)]
    pub fn scan_integer_scale(
        &mut self,
        on_progress: Option<js_sys::Function>,
    ) -> Result<u8, JsValue> {
        let mut smallest = 0u8;
        let mut scanned = 0usize;
        while let Some(payload) = self.next_video_payload()? {
            let decoded = self
                .decoder
                .decode(&payload)
                .map_err(|e| JsValue::from_str(&format!("frame {}: {e}", self.index)))?;
            self.index += 1;
            scanned += 1;
            if let Some(cb) = &on_progress {
                if scanned.is_multiple_of(256) {
                    cb.call1(&JsValue::NULL, &JsValue::from_f64(scanned as f64))?;
                }
            }
            if !decoded.is_keyframe {
                continue;
            }
            let Some(factor) = zoom::keyframe_integer_scale(
                &decoded.rgba,
                self.width as usize,
                self.height as usize,
            ) else {
                continue;
            };
            let factor = factor as u8;
            if smallest == 0 || factor < smallest {
                smallest = factor;
            }
        }
        if let Some(cb) = &on_progress {
            cb.call1(&JsValue::NULL, &JsValue::from_f64(scanned as f64))?;
        }
        Ok(smallest)
    }

    /// Downscale every emitted frame by `scale`, a factor
    /// [`AviFrameSource::scan_integer_scale`] returned. A factor below 2, or
    /// one that does not divide the file's size, is ignored (native frames).
    #[wasm_bindgen(js_name = setIntegerScale)]
    pub fn set_integer_scale(&mut self, scale: u8) {
        let factor = scale as u16;
        self.integer_scale = if scale >= 2
            && self.width.is_multiple_of(factor)
            && self.height.is_multiple_of(factor)
        {
            scale
        } else {
            1
        };
    }

    /// Decode the next video frame, or return `null` at the end of the file.
    ///
    /// Every chunk of the file is consumed in order (ZMBV delta frames
    /// reference the previous frame), so this is the only way to advance —
    /// there is no random access.
    #[wasm_bindgen(js_name = nextFrame)]
    pub fn next_frame(&mut self) -> Result<JsValue, JsValue> {
        let Some(payload) = self.next_video_payload()? else {
            self.exhausted = true;
            return Ok(JsValue::NULL);
        };
        let decoded = self
            .decoder
            .decode(&payload)
            .map_err(|e| JsValue::from_str(&format!("frame {}: {e}", self.index)))?;
        let is_keyframe = decoded.is_keyframe;

        let index = self.index as usize;
        let (start, end) = self.audio_span(index);
        let pcm = self.pcm_for_span(start, end)?;

        // A file the keyframe scan put on an integer scale is coded at that
        // base size: nearest-neighbour, so no pixel is blended across a block
        // boundary and a `2×` capture decodes back to exactly its base frame.
        let scale = self.integer_scale;
        let (frame_w, frame_h, rgba) = if scale >= 2 {
            (
                self.width / scale as u16,
                self.height / scale as u16,
                zoom::integer_downscale_rgba(
                    &decoded.rgba,
                    self.width as usize,
                    self.height as usize,
                    scale as usize,
                ),
            )
        } else {
            (self.width, self.height, decoded.rgba)
        };

        let pts_us = if self.framerate.num == 0 {
            0.0
        } else {
            (index as f64) * 1e6 * (self.framerate.den as f64) / (self.framerate.num as f64)
        };

        let out = js_sys::Object::new();
        set(&out, "rgba", &js_sys::Uint8Array::from(&rgba[..]))?;
        set(&out, "pcm", &js_sys::Uint8Array::from(&pcm[..]))?;
        set(&out, "ptsUs", &JsValue::from_f64(pts_us))?;
        set(&out, "index", &JsValue::from_f64(index as f64))?;
        set(&out, "keyframe", &JsValue::from_bool(is_keyframe))?;
        set(&out, "width", &JsValue::from_f64(frame_w as f64))?;
        set(&out, "height", &JsValue::from_f64(frame_h as f64))?;
        self.index += 1;
        Ok(out.into())
    }
}

impl AviFrameSource {
    /// The next non-empty video chunk, draining the queue filled while audio
    /// was being read ahead.
    fn next_video_payload(&mut self) -> Result<Option<Vec<u8>>, JsValue> {
        loop {
            if let Some(payload) = self.pending_video.pop_front() {
                return Ok(Some(payload));
            }
            match self.read_chunk()? {
                Some((tag, payload)) if is_video_chunk(&tag) => {
                    if payload.is_empty() {
                        // DOSBox's "screen unchanged" marker: the same skip the
                        // .zmbc encoder makes, so frame indices match.
                        continue;
                    }
                    return Ok(Some(payload));
                }
                Some((tag, payload)) if avi::is_audio_chunk(&tag) => {
                    self.audio_buffer.extend_from_slice(&payload);
                }
                Some(_) => {}
                None => return Ok(None),
            }
        }
    }

    /// Read chunks until the audio buffer covers `until` samples, queueing any
    /// video chunks met on the way (they belong to later frames).
    fn fill_audio_until(&mut self, until: usize) -> Result<(), JsValue> {
        if self.audio.is_none() {
            return Ok(());
        }
        let frame_bytes = self.audio_frame_bytes;
        if frame_bytes == 0 {
            return Ok(());
        }
        while self.audio_start_sample + self.audio_buffer.len() / frame_bytes < until {
            match self.read_chunk()? {
                Some((tag, payload)) if avi::is_audio_chunk(&tag) => {
                    self.audio_buffer.extend_from_slice(&payload);
                }
                Some((tag, payload)) if is_video_chunk(&tag) => {
                    if !payload.is_empty() {
                        self.pending_video.push_back(payload);
                        // A big audio gap would otherwise drag every remaining
                        // frame into the queue; the span for this frame cannot
                        // be completed without reading past them, so stop here
                        // and let the next call pick the frame up.
                        if self.pending_video.len() > 64 {
                            break;
                        }
                    }
                }
                Some(_) => {}
                None => break,
            }
        }
        Ok(())
    }

    fn audio_span(&self, index: usize) -> (usize, usize) {
        let Some(audio) = &self.audio else {
            return (0, 0);
        };
        let start = zmbc_core::cumulative_samples(index, self.framerate, audio.sample_rate);
        let end = zmbc_core::cumulative_samples(index + 1, self.framerate, audio.sample_rate);
        (start, end)
    }

    /// The frame's PCM span as signed 16-bit LE bytes, consuming what it uses.
    fn pcm_for_span(&mut self, start: usize, end: usize) -> Result<Vec<u8>, JsValue> {
        let Some(bits_per_sample) = self.audio.as_ref().map(|a| a.bits_per_sample) else {
            return Ok(Vec::new());
        };
        if end <= start || self.audio_frame_bytes == 0 {
            return Ok(Vec::new());
        }
        self.fill_audio_until(end)?;

        let available = self.audio_buffer.len() / self.audio_frame_bytes;
        let buffer_end = self.audio_start_sample + available;
        if start >= buffer_end {
            // The audio stream is behind or shorter than the video: no samples
            // for this frame (the muxed file simply has a gap, never a shift).
            return Ok(Vec::new());
        }
        let take_end = end.min(buffer_end);
        let from = (start - self.audio_start_sample) * self.audio_frame_bytes;
        let to = (take_end - self.audio_start_sample) * self.audio_frame_bytes;
        let raw = &self.audio_buffer[from..to];
        let pcm = pcm_to_s16(raw, bits_per_sample);
        // Drop everything up to the end of this span (and anything that ran
        // before it, i.e. audio from a span that had already passed).
        self.audio_buffer.drain(..to);
        self.audio_start_sample = take_end;
        Ok(pcm)
    }

    #[allow(clippy::type_complexity)]
    fn read_chunk(&mut self) -> Result<Option<([u8; 4], Vec<u8>)>, JsValue> {
        if self.exhausted {
            return Ok(None);
        }
        self.reader
            .next_chunk()
            .map_err(|e| JsValue::from_str(&format!("read AVI: {e}")))
    }
}

fn is_video_chunk(tag: &[u8; 4]) -> bool {
    tag == b"00dc" || tag == b"00db"
}

/// Convert interleaved PCM of any supported depth to signed 16-bit LE.
///
/// 8-bit AVI audio is unsigned (as in WAV), everything wider is signed; 24-
/// and 32-bit keep their top 16 bits, the same truncation the `.zmbc` path's
/// 16-bit PCM conversion applies.
fn pcm_to_s16(raw: &[u8], bits_per_sample: u8) -> Vec<u8> {
    let width = (bits_per_sample as usize).div_ceil(8);
    if width == 0 {
        return Vec::new();
    }
    let samples = raw.len() / width;
    let mut out = Vec::with_capacity(samples * 2);
    for i in 0..samples {
        let at = i * width;
        let value: i16 = match width {
            1 => ((raw[at] as i16) - 128) << 8,
            2 => i16::from_le_bytes([raw[at], raw[at + 1]]),
            // Little-endian: the most significant bytes are the last two.
            3 => i16::from_le_bytes([raw[at + 1], raw[at + 2]]),
            _ => i16::from_le_bytes([raw[at + 2], raw[at + 3]]),
        };
        out.extend_from_slice(&value.to_le_bytes());
    }
    out
}

fn set(object: &js_sys::Object, key: &str, value: &JsValue) -> Result<(), JsValue> {
    js_sys::Reflect::set(object, &JsValue::from_str(key), value).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::pcm_to_s16;

    #[test]
    fn eight_bit_audio_is_unsigned_centred_at_zero() {
        let out = pcm_to_s16(&[0, 128, 255], 8);
        assert_eq!(out, vec![0x00, 0x80, 0x00, 0x00, 0x00, 0x7f]);
    }

    #[test]
    fn sixteen_bit_audio_passes_through() {
        let out = pcm_to_s16(&[0x34, 0x12, 0xff, 0xff], 16);
        assert_eq!(out, vec![0x34, 0x12, 0xff, 0xff]);
    }

    #[test]
    fn twenty_four_bit_keeps_the_top_sixteen_bits() {
        // +0x123456 → 0x1234, −1 (0xffffff) → 0xffff
        let out = pcm_to_s16(&[0x56, 0x34, 0x12, 0xff, 0xff, 0xff], 24);
        assert_eq!(out, vec![0x34, 0x12, 0xff, 0xff]);
    }

    #[test]
    fn thirty_two_bit_keeps_the_top_sixteen_bits() {
        let out = pcm_to_s16(&[0x00, 0x00, 0x34, 0x12], 32);
        assert_eq!(out, vec![0x34, 0x12]);
    }
}
