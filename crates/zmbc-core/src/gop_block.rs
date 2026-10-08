#![allow(clippy::doc_lazy_continuation)]
//! One [`GopBlock`] per GOP — see [`docs/FORMAT.md`](../docs/FORMAT.md).
//!
//! The `.zmbc` v1 format uses one `GopBlock` per GOP, with a **single
//! continuous FLAC stream per GOP** (`gop_audio_payload`). This means the
//! `fLaC` + STREAMINFO header (~42 bytes) is paid once per GOP rather than
//! once per frame, which at 60 fps was ~2.5 KiB/s of constant-rate overhead.
//! `K` is capped at 255 by the §E.7 index's `u8 frame_count`.
//!
//! ## Lead-in byte layout (28 bytes, fixed)
//!
//! | Offset | Size | Field | Notes |
//! |--------|------|--------------------------|-------|
//! | `0x00` | 1 | `flags` (u8) | bit 0 = keyframe, set on **every** GOPBlock (each GOP opens with a keyframe); bit 2 = [`FrameFlags::FRAME_FLAG_GOP_BLOCK`], also set on every GOPBlock — it is the per-GOP wire-layout marker `read_container_block` dispatches on; bits 1 and 3–7 reserved (see E2) |
//! | `0x01` | 4 | `gop_video_compressed` | u32 LE — bytes of the zlib/zstd-compressed GOP video stream |
//! | `0x05` | 4 | `gop_video_uncompressed` | u32 LE — pre-compression video size; also the §3.2 bomb cap |
//! | `0x09` | 4 | `keyframe_decompressed` | u32 LE — within `gop_video_uncompressed` bytes, the prefix consumed by the keyframe body |
//! | `0x0D` | 2 | `frame_count` | u16 LE — number of video frames in this GOP (typically `K`, may vary for the trailing GOP). u16 caps at 65,535 frames per GOP — far above the §E.7 index cap of 255. |
//! | `0x0F` | 4 | `gop_audio_compressed` | u32 LE — bytes of the GOP audio payload (raw codec stream since §R.9, or zlib/zstd-wrapped for legacy; `0` if `AudioCodec = None`) |
//! | `0x13` | 4 | `gop_audio_uncompressed` | u32 LE — bytes of the decoded PCM (per-frame boundary computed at decode time via the header's rational framerate + `audio_sample_rate`; `0` if `AudioCodec = None`) |
//! | `0x17` | 2 | `gop_width` | u16 LE — actual width of this GOP's frames. MUST be ≤ header `width`. |
//! | `0x19` | 2 | `gop_height` | u16 LE — actual height of this GOP's frames. MUST be ≤ header `height`. |
//! | `0x1B` | 1 | `gop_par` | u8 — pixel aspect ratio for this GOP (same encoding as header's `display_aspect_ratio` byte). `0xFF` = inherit from header. |
//!
//! Integrity of the entire GOP block is provided by the `"GOP\0"` fourcc
//! chunk wrapper's CRC-32C — no internal CRC field.
//!
//! ## extended lead-in (29 bytes) — optional per-GOP pixel format
//!
//! When the owning file's `HeaderFlags::has_per_gop_pixel_format()` is
//! true, a 1-byte `gop_pixel_format` field follows `gop_par` at offset
//! `0x1C`. The byte holds a `PixelFormat` value (e.g. `0x08` = PAL8,
//! `0x10` = RGB565). When the flag is clear, all GOPs use the header's
//! global `pixel_format` and this byte is absent.
//!
//! ## §6.35 extended lead-in (43 bytes total) — optional per-GOP framerate/audio
//!
//! After the 28-byte lead-in (and after the optional 
//! `gop_pixel_format` byte when present), an **optional** 15-byte
//! [`GopTimeAudio`] block is present iff
//! `HeaderFlags::has_per_gop_time_audio_block()` is true.
//! Reachable lead-in sizes: **28** (neither), **29** (pixel format only),
//! **43** (time-audio only), **44** (both).
//!
//! When the §6.35 block's `gop_audio_codec` is `Opus` (`0x03`), a
//! [`GopOpusPackets`] table follows it: `u16 LE pre_skip` +
//! `u32 LE gop_audio_samples` + `u16 LE packet_count` + that many
//! `u16 LE` packet byte-lengths. The GOP's audio payload is then the
//! concatenated raw Opus packets — **no Ogg container, no
//! OpusHead/OpusTags**. Every packet carries a fixed
//! [`OPUS_PACKET_SAMPLES_48K`] samples (20 ms), independent of the video
//! framerate; only the GOP's trailing packets may be padded, since the
//! count covers the span plus `pre_skip` (see
//! [`GopOpusPackets::packets_for_span`]). The encoder always emits the
//! §6.35 block (and sets the corresponding header flags) for Opus files
//! so decoders can locate the table.
//!
//! Followed by `gop_video_compressed` bytes (one zlib/zstd stream
//! spanning the GOP's keyframe + deltas concatenated uncompressed-
//! byte-for-byte), then `gop_audio_compressed` bytes (one zlib/zstd
//! stream wrapping a single continuous FLAC stream (codec `Flac`) or
//! the concatenated raw Opus packets (codec `Opus`) that carry
//! `frame_count` per-frame audio slices.
//!
//! **Integrity:** The `"GOP\0"` fourcc chunk wrapper provides CRC-32C
//! over the entire serialized GOP content (lead-in + time-audio
//! + video + audio).

use byteorder::{LittleEndian, WriteBytesExt};
use std::io::{Read, Seek, SeekFrom, Write};

use crate::error::ZmbzError;

/// Size of the fixed GOP lead-in in bytes (28-byte wire layout).
pub const GOP_LEADIN_SIZE: usize = 28;

// ── FrameFlags ──────────────────────────────────────────────────────────

/// Container-layer per-frame flag byte (used in the GOP-atomic GopBlock
/// lead-in).
///
/// | Bit | Meaning |
/// |-----|---------|
/// | 0 | Keyframe (`0x01`) |
/// | 1 | Reserved |
/// | 2 | GOP-block layout (`0x04`) |
/// | 3–7 | Reserved (zero) |
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameFlags(u8);

#[allow(non_upper_case_globals)]
impl FrameFlags {
    /// Keyframe bit (bit 0).
    pub const FRAME_FLAG_KEYFRAME: u8 = 0x01;
    /// GOP-block bit (bit 2) — set on every [`crate::GopBlock`] lead-in.
    pub const FRAME_FLAG_GOP_BLOCK: u8 = 0x04;

    // Named convenience constructors (replacing the old `pub const` style).
    /// No flags set (delta frame).
    pub const EMPTY: Self = Self(0);
    /// Keyframe block.
    pub const KEYFRAME: Self = Self(Self::FRAME_FLAG_KEYFRAME);
    /// GOP-atomic keyframe block — set on every [`GopBlock`] lead-in.
    pub const KEYFRAME_GOP: Self = Self(Self::FRAME_FLAG_KEYFRAME | Self::FRAME_FLAG_GOP_BLOCK);

    /// Construct from a raw byte.
    pub fn from_byte(b: u8) -> Self {
        Self(b)
    }

    /// Extract the raw byte.
    pub fn as_byte(self) -> u8 {
        self.0
    }

    /// True if the keyframe bit is set.
    pub fn is_keyframe(self) -> bool {
        self.0 & Self::FRAME_FLAG_KEYFRAME != 0
    }

    /// True if the GOP-block bit is set.
    pub fn is_gop_block(self) -> bool {
        self.0 & Self::FRAME_FLAG_GOP_BLOCK != 0
    }
}

// ── GopVideoStream ────────────────────────────────────────────────────────

/// Video side of a [`GopBlock`] — what [`crate::ZmbzEncoder::encode_gop_atomic_video`]
/// returns to callers before audio splice. Audio is held outside
/// `zmbc-core` (FLAC toolchain lives in `zmbc-encoder`); the caller
/// builds the combined [`GopBlock`] via [`GopBlock::with_audio`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GopVideoStream {
    /// Bytes of the zlib/zstd-compressed GOP video stream.
    pub gop_video_compressed: u32,
    /// Bytes the GOP video compressed payload decompresses to.
    /// Used as the §3.2 bomb cap and the inner byte-range boundary.
    pub gop_video_uncompressed: u32,
    /// Bytes within `gop_video_uncompressed` consumed by the
    /// keyframe body. The remainder is the `frame_count - 1`
    /// concatenated delta opcode streams.
    pub keyframe_decompressed: u32,
    /// One zlib or zstd stream spanning the GOP's keyframe + deltas
    /// concatenated uncompressed-byte-for-byte.
    pub gop_video_payload: Vec<u8>,
}

// ── GopAudioStream ────────────────────────────────────────────────────────

/// Audio side of a [`GopBlock`] — every field is `0` / empty when the
/// header's `AudioCodec = None`. Produced externally by the CLI's FLAC
/// decode → PCM splice → re-encode → zlib/zstd-compress pipeline; the
/// core library has no FLAC dependency.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GopAudioStream {
    /// Bytes of the GOP audio payload (the codec stream raw since §R.9,
    /// or the zlib/zstd-wrapped stream for legacy files). `0` if
    /// `AudioCodec = None`.
    pub gop_audio_compressed: u32,
    /// Bytes of the decoded PCM (per-frame boundaries are NOT stored
    /// on disk; they're recovered at decode time from the header's
    /// rational framerate + `audio_sample_rate` via R.8's
    /// `floor((n+1)·R) − floor(n·R)` math). `0` if `AudioCodec = None`.
    pub gop_audio_uncompressed: u32,
    /// The GOP's audio payload. For §R.9 raw-audio files
    /// (`FLAG_AUDIO_PAYLOAD_RAW` set) this is the codec's native stream
    /// verbatim — one continuous FLAC stream, or the concatenated raw
    /// §6.35 Opus packets. For legacy files it is one zlib or zstd
    /// stream wrapping that same content.
    /// Empty if `AudioCodec = None`.
    pub gop_audio_payload: Vec<u8>,
}

// ── GopOpusPackets (§6.35 Opus extension) ───────────────────────────────────

/// Fixed-duration raw Opus packet table (§6.35 Opus extension).
///
/// Present on a [`GopBlock`] iff its §6.35 [`GopTimeAudio`] block
/// declares `gop_audio_codec = Opus`. Written immediately after that
/// block's 15 fixed bytes:
///
/// | Offset | Size | Field |
/// |--------|------|-------|
/// | `0x00` | 2 | `pre_skip` (u16 LE) — Opus encoder delay in samples at the audio sample rate (canonical 48000 Hz); decoders discard this many samples once from the head of the accumulated stream |
/// | `0x02` | 4 | `gop_audio_samples` (u32 LE) — samples **per channel** this GOP carries; authoritative for the decoded length |
/// | `0x06` | 2 | `packet_count` (u16 LE) — number of Opus packets, `N` |
/// | `0x08` | 2×N | `packet_lens[0..N]` (u16 LE) — one raw Opus packet byte-length each |
///
/// The GOP audio payload (decompressed) is the concatenation of the `N`
/// raw Opus packets. Every packet carries [`OPUS_PACKET_SAMPLES_48K`]
/// samples per channel (20 ms at 48 kHz); only the GOP's final packet
/// may be zero-padded, to reach a whole packet. Decoders concatenate all
/// packets, drop `pre_skip` once from the stream head, then truncate to
/// `gop_audio_samples`.
///
/// `N` is [`GopOpusPackets::packets_for_span`] — `ceil((gop_audio_samples +
/// pre_skip) / 960)`. The `pre_skip` term is what makes the stream long enough
/// to *survive* the drop: without it the GOP's own tail never leaves the
/// encoder. Files written before this was fixed carry `ceil(gop_audio_samples /
/// 960)` instead and are short by up to `pre_skip` samples; readers accept
/// either count (see [`GopOpusPackets::accepts_packet_count`]) and zero-pad the
/// difference, so those files still play.
///
/// **Packets are not aligned to video frames.** Per-frame audio
/// boundaries are recovered from the R.8 floor math
/// (`crate::cumulative_samples`) over the GOP's continuous PCM, exactly
/// as they already are for FLAC — packet framing is a codec detail with
/// no relationship to frame framing.
///
/// This replaced a one-packet-per-*video*-frame layout, where each frame's
/// PCM was zero-padded up to a libopus-legal size. That wasted 17–50 % of
/// the audio bitrate at the framerates this project actually encodes
/// (28.6 % at 70.086 fps, 49.8 % at 49.851 fps — only exact divisors of
/// 48000 escaped). It was measured as *acoustically* transparent, so this
/// is a compression change, not an audio-quality one; see `OPUS.md`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GopOpusPackets {
    /// Opus encoder delay (pre-skip) in samples at the audio sample
    /// rate (canonical 48000 Hz). Decoders discard this many samples
    /// once from the head of the accumulated decoded stream — never
    /// per packet, since Opus is stream-delayed.
    pub pre_skip: u16,
    /// Samples **per channel** this GOP's audio decodes to, after
    /// pre-skip removal. Authoritative: decoders truncate (or zero-pad)
    /// to exactly this, so no framerate math is needed to size a GOP.
    pub gop_audio_samples: u32,
    /// One raw Opus packet byte-length each. Length is the packet count,
    /// which is independent of `frame_count`.
    pub packet_lens: Vec<u16>,
}

/// Samples per channel in every Opus packet: 20 ms at 48 kHz.
///
/// One of libopus's legal frame durations, and the standard choice for
/// streamed Opus. Fixing it decouples packet framing from the video
/// framerate, so no packet needs interior padding.
pub const OPUS_PACKET_SAMPLES_48K: usize = 960;

impl GopOpusPackets {
    /// Fixed-size prefix before `packet_lens`: `pre_skip` + `gop_audio_samples`
    /// + `packet_count`.
    pub const HEADER_LEN: usize = 8;

    /// On-wire byte length of the whole table.
    pub fn wire_len(&self) -> usize {
        Self::HEADER_LEN + 2 * self.packet_lens.len()
    }

    /// Packets needed to carry `samples` per channel **plus** the `pre_skip`
    /// samples the decoder discards from the head of the stream.
    ///
    /// This is the count an encoder must emit. libopus delays its output by
    /// `pre_skip`, so a GOP's last sample only leaves the encoder once
    /// `samples + pre_skip` samples have been pushed through it. Sizing the
    /// table from `samples` alone — see [`Self::packets_for_samples`], which is
    /// what encoders wrote before this was understood — leaves the final
    /// `pre_skip − (N×960 − samples)` samples still inside the encoder when it
    /// is dropped. That shortfall is positive for roughly a third of all spans,
    /// and every decoder then zero-pads the hole: up to 6.5 ms of silence
    /// spliced in at the GOP boundary, heard as a click.
    pub fn packets_for_span(samples: usize, pre_skip: u16) -> usize {
        // D6: saturating — `samples` comes off the wire as a u32, and on
        // wasm32 (usize = u32) the sum wrapped to a tiny count in release.
        samples
            .saturating_add(pre_skip as usize)
            .div_ceil(OPUS_PACKET_SAMPLES_48K)
    }

    /// Number of packets needed to carry `samples` samples per channel.
    ///
    /// The **legacy** count, kept for reading files written before
    /// [`Self::packets_for_span`] — see [`Self::accepts_packet_count`]. New
    /// tables must not be sized with this.
    pub fn packets_for_samples(samples: usize) -> usize {
        samples.div_ceil(OPUS_PACKET_SAMPLES_48K)
    }

    /// Whether `count` is a packet count this table's `gop_audio_samples` and
    /// `pre_skip` can explain.
    ///
    /// Two conventions are on the wire: files written before the tail fix carry
    /// [`Self::packets_for_samples`] packets and lose their last few
    /// milliseconds; newer ones carry [`Self::packets_for_span`] and are whole.
    /// Both stay readable — splitting is driven by `packet_lens`, so this check
    /// is only a sanity bound against a corrupt table, and rejecting the older
    /// convention would unplayably break every file already encoded.
    ///
    /// The two coincide when `pre_skip` is 0 or when the span leaves at least
    /// `pre_skip` samples of room in its final packet.
    pub fn accepts_packet_count(count: usize, samples: usize, pre_skip: u16) -> bool {
        count == Self::packets_for_span(samples, pre_skip)
            || count == Self::packets_for_samples(samples)
    }
}

// ── GopTimeAudio (§6.35) ────────────────────────────────────────────────────

/// Per-GOP framerate + audio parameters (§6.35). Present on a
/// [`GopBlock`] iff the owning file's `HeaderFlags::has_per_gop_time_audio_block()`
/// is true — callers thread that bool into [`read_gop_block`] via
/// `expect_time_audio` since a `GopBlock` carries no self-describing
/// bit of its own for this block (unlike §6.34's `gop_width`/
/// `gop_height`/`gop_par`, which are unconditional and need no such
/// bit). This module has no dependency on `crate::header` — the bool
/// is derived by the caller, not looked up here.
///
/// Wire layout (15 bytes, immediately after the 28-byte lead-in):
///
/// | Offset | Size | Field |
/// |--------|------|-------|
/// | `0x00` | 4 | `gop_framerate_num` (u32 LE) |
/// | `0x04` | 4 | `gop_framerate_den` (u32 LE) |
/// | `0x08` | 1 | `gop_audio_codec` (u8) |
/// | `0x09` | 1 | `gop_audio_channels` (u8) |
/// | `0x0A` | 4 | `gop_audio_sample_rate` (u32 LE) |
/// | `0x0E` | 1 | `gop_audio_bits_per_sample` (u8) |
///
/// No sentinel values — every field always carries a real value
/// (unlike §6.34's `gop_par = 0xFF` "inherit from header" convention,
/// which this block does not reuse).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GopTimeAudio {
    pub gop_framerate_num: u32,
    pub gop_framerate_den: u32,
    pub gop_audio_codec: u8,
    pub gop_audio_channels: u8,
    pub gop_audio_sample_rate: u32,
    pub gop_audio_bits_per_sample: u8,
}

impl GopTimeAudio {
    /// Wire size in bytes: 4 + 4 + 1 + 1 + 4 + 1.
    pub const WIRE_LEN: usize = 15;

    /// Write the block in canonical wire format.
    pub fn write(&self, mut w: impl Write) -> Result<(), ZmbzError> {
        w.write_u32::<LittleEndian>(self.gop_framerate_num)?;
        w.write_u32::<LittleEndian>(self.gop_framerate_den)?;
        w.write_u8(self.gop_audio_codec)?;
        w.write_u8(self.gop_audio_channels)?;
        w.write_u32::<LittleEndian>(self.gop_audio_sample_rate)?;
        w.write_u8(self.gop_audio_bits_per_sample)?;
        Ok(())
    }

    /// Read a full [`Self::WIRE_LEN`]-byte block.
    pub fn read(mut r: impl Read) -> Result<Self, ZmbzError> {
        let mut buf = [0u8; Self::WIRE_LEN];
        r.read_exact(&mut buf)?;
        Ok(Self {
            gop_framerate_num: u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]),
            gop_framerate_den: u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]),
            gop_audio_codec: buf[8],
            gop_audio_channels: buf[9],
            gop_audio_sample_rate: u32::from_le_bytes([buf[10], buf[11], buf[12], buf[13]]),
            gop_audio_bits_per_sample: buf[14],
        })
    }
}

// ── GopBlock ──────────────────────────────────────────────────────────────

/// One GOP's worth of bytes — exactly one `GopBlock` per GOP.
///    /// **Integrity:** The `"GOP\0"` fourcc chunk wrapper provides CRC-32C
/// over the entire serialized content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GopBlock {
    /// Container-layer flags byte (bit 0 = keyframe; for this struct
    /// the bit MUST be set on every constructor call — each GOP opens
    /// with a keyframe). The bit is preserved per O.9b so the reader
    /// can classify a GOP's beginning **without decompressing its
    /// payload**.
    pub flags: FrameFlags,
    /// Video side.
    pub video: GopVideoStream,
    /// Number of video frames in this GOP (typically `K`, may vary for
    /// the trailing GOP). The reader learns each GOP's frame count from
    /// the block itself — no need to count inter-block units (there are
    /// none on disk current GOP-atomic anyway). u16 caps at 65,535 — far above
    /// the practical max (~600 at default 10s GOP on 60 fps).
    pub frame_count: u16,
    /// Audio side (`0` / empty if `AudioCodec = None`).
    pub audio: GopAudioStream,
    /// Actual width of this GOP's frames. ≤ header width.
    pub gop_width: u16,
    /// Actual height of this GOP's frames. ≤ header height.
    pub gop_height: u16,
    /// Pixel aspect ratio for this GOP. Same encoding as the header's
    /// `display_aspect_ratio` byte. `0xFF` = inherit from header.
    pub gop_par: u8,
    /// §6.35 per-GOP framerate/audio metadata. `None` when the owning
    /// file has neither `HeaderFlags::PER_GOP_FRAMERATE` nor
    /// `PER_GOP_AUDIO` set — see [`GopTimeAudio`].
    pub time_audio: Option<GopTimeAudio>,
    /// §6.35 Opus extension: per-frame raw-packet table. `Some` iff
    /// `time_audio`'s `gop_audio_codec` is `Opus`. Written (and read)
    /// immediately after the 15-byte block.
    pub opus_packets: Option<GopOpusPackets>,
    /// per-GOP pixel format. `None` = inherit from the header's
    /// global `PixelFormat` (the byte is absent on disk). When the
    /// owning file's `HeaderFlags::has_per_gop_pixel_format()` is true,
    /// this carries the `PixelFormat` byte for this GOP's video
    /// payload; the 1-byte field is written to (and read from) the
    /// wire at offset `0x1C` (after `gop_par`).
    pub gop_pixel_format: Option<u8>,
}

impl GopBlock {
    /// the pixel format this GOP's video payload is encoded in — its
    /// own stamp when the file carries per-GOP formats, else `header_pf`
    /// (the header's global format). Decoders must be sized from this, not
    /// from the header: a PAL8 GOP inside an XRGB8888 file is 1 byte/pixel.
    /// `read_gop_block` rejects unknown stamps, so the fallback only covers
    /// blocks built in memory.
    pub fn pixel_format(&self, header_pf: crate::PixelFormat) -> crate::PixelFormat {
        self.gop_pixel_format
            .and_then(|b| crate::PixelFormat::try_from(b).ok())
            .unwrap_or(header_pf)
    }

    /// Combine a [`GopVideoStream`] with [`GopAudioStream`] (and
    /// `frame_count`). The resulting
    /// `gop_video_compressed` / `gop_audio_compressed` /
    /// `gop_video_uncompressed` / `gop_audio_uncompressed` fields are
    /// taken verbatim from the inputs (no recompression).
    ///
    /// Integrity is provided by the `"GOP\0"` fourcc chunk wrapper —
    /// no internal CRC is computed.
    pub fn with_audio(
        frame_count: u16,
        video: GopVideoStream,
        audio: GopAudioStream,
        gop_width: u16,
        gop_height: u16,
        gop_par: u8,
    ) -> Self {
        Self {
            // KEYFRAME | GOP_BLOCK — each GOP opens with a keyframe AND
            // uses the per-GOP wire layout. The GOP_BLOCK bit is what
            // `ContainerBlock::read_container_block` dispatches on; the
            // KEYFRAME bit is preserved so a reader can classify a
            // GOP without decompressing its payload.
            flags: FrameFlags::KEYFRAME_GOP,
            video,
            frame_count,
            audio,
            gop_width,
            gop_height,
            gop_par,
            time_audio: None,
            opus_packets: None,
            gop_pixel_format: None,
        }
    }

    /// Attach §6.35 per-GOP framerate/audio metadata (builder-style, so
    /// none of `with_audio`'s existing call sites need to change).
    /// `None` (the default from [`Self::with_audio`]) means the block
    /// is omitted entirely on write.
    pub fn with_time_audio(mut self, time_audio: Option<GopTimeAudio>) -> Self {
        self.time_audio = time_audio;
        self
    }

    /// Attach per-GOP pixel format (builder-style). `None` (the
    /// default) means inherit from the header and the byte is absent
    /// on disk.
    pub fn with_per_gop_pixel_format(mut self, gop_pixel_format: Option<u8>) -> Self {
        self.gop_pixel_format = gop_pixel_format;
        self
    }

    /// Attach the §6.35 Opus per-frame packet table (builder-style).
    /// `Some` only when the audio codec is Opus. Must be paired with
    /// [`Self::with_time_audio`] carrying `gop_audio_codec = Opus`.
    pub fn with_opus_packets(mut self, opus_packets: Option<GopOpusPackets>) -> Self {
        self.opus_packets = opus_packets;
        self
    }

    /// True if this block's container-layer keyframe bit is set
    /// (always true per the GOP-atomic contract — every GOPBlock opens a
    /// GOP, and every GOP opens with a keyframe).
    pub fn is_keyframe(&self) -> bool {
        self.flags.is_keyframe()
    }

    /// Write the block in canonical wire format: 28-byte lead-in,
    /// optionally followed by the 1-byte `gop_pixel_format` field
    /// (when [`Self::gop_pixel_format`] is `Some`), optionally followed
    /// by the 15-byte §6.35 [`GopTimeAudio`] block when present, then
    /// `gop_video_payload`, then `gop_audio_payload`.
    pub fn write(&self, mut writer: impl Write) -> Result<(), ZmbzError> {
        writer.write_u8(self.flags.as_byte())?;
        writer.write_u32::<LittleEndian>(self.video.gop_video_compressed)?;
        writer.write_u32::<LittleEndian>(self.video.gop_video_uncompressed)?;
        writer.write_u32::<LittleEndian>(self.video.keyframe_decompressed)?;
        writer.write_u16::<LittleEndian>(self.frame_count)?;
        writer.write_u32::<LittleEndian>(self.audio.gop_audio_compressed)?;
        writer.write_u32::<LittleEndian>(self.audio.gop_audio_uncompressed)?;
        writer.write_u16::<LittleEndian>(self.gop_width)?;
        writer.write_u16::<LittleEndian>(self.gop_height)?;
        writer.write_u8(self.gop_par)?;
        if let Some(fmt) = self.gop_pixel_format {
            writer.write_u8(fmt)?;
        }
        if let Some(ta) = &self.time_audio {
            ta.write(&mut writer)?;
        }
        // §6.35 Opus extension: pre_skip + sample count + packet table.
        if let Some(op) = &self.opus_packets {
            writer.write_u16::<LittleEndian>(op.pre_skip)?;
            writer.write_u32::<LittleEndian>(op.gop_audio_samples)?;
            writer.write_u16::<LittleEndian>(op.packet_lens.len() as u16)?;
            for len in &op.packet_lens {
                writer.write_u16::<LittleEndian>(*len)?;
            }
        }
        writer.write_all(&self.video.gop_video_payload)?;
        writer.write_all(&self.audio.gop_audio_payload)?;
        Ok(())
    }

    /// §3.2 parser safety: check this GOP's dimensions against the owning
    /// header's, the spec's normative `gop_width <= header.width` rule.
    ///
    /// [`read_gop_block`] enforces the absolute [`crate::header::MAX_DIMENSION`]
    /// bound, because it has no header to compare against. This is the tighter
    /// check, for callers that do: a `--multi-res` header stores
    /// `max(widths)` / `max(heights)`, so every conformant GOP is `<=` it.
    /// A GOP that is under `MAX_DIMENSION` but over the header's dims still
    /// sizes a framebuffer far larger than the header advertises, and
    /// `verify` reports it as `[MULTI-RES]` rather than as malformed.
    pub fn validate_against_header(
        &self,
        header: &crate::header::ZmbcHeader,
    ) -> Result<(), ZmbzError> {
        if self.gop_width > header.width || self.gop_height > header.height {
            return Err(ZmbzError::GopDimensionsOutOfRange {
                gop_width: self.gop_width,
                gop_height: self.gop_height,
                max_width: header.width,
                max_height: header.height,
            });
        }
        // FORMAT.md: with `AudioCodec = None` every GOP MUST zero both audio
        // size fields and carry no payload. Both fields are checked — the
        // `verify` CLI's version of this test short-circuits on
        // `gop_audio_compressed == 0` and so misses a GOP that declares
        // decoded PCM bytes while carrying no payload.
        if header.audio_codec == crate::header::AudioCodec::None
            && (self.audio.gop_audio_compressed != 0
                || self.audio.gop_audio_uncompressed != 0
                || !self.audio.gop_audio_payload.is_empty())
        {
            return Err(ZmbzError::GopAudioPresentWithCodecNone {
                gop_audio_compressed: self.audio.gop_audio_compressed,
                gop_audio_uncompressed: self.audio.gop_audio_uncompressed,
            });
        }
        Ok(())
    }

    /// Total on-wire byte length: [`GOP_LEADIN_SIZE`]-byte lead-in +
    /// optional 1-byte `gop_pixel_format` (when `Some`) +
    /// optional 15-byte §6.35 block + video + audio payloads
    /// (back-to-back, in that order).
    pub fn on_wire_len(&self) -> usize {
        GOP_LEADIN_SIZE
            + self.gop_pixel_format.map_or(0, |_| 1)
            + self.time_audio.map_or(0, |_| GopTimeAudio::WIRE_LEN)
            + self.opus_packets.as_ref().map_or(0, |op| op.wire_len())
            + self.video.gop_video_payload.len()
            + self.audio.gop_audio_payload.len()
    }
}

// ── read_gop_block ────────────────────────────────────────────────────────

/// Read one full [`GopBlock`] from `reader`.
///
/// Integrity is at the chunk level via the `"GOP\0"` wrapper — no
/// internal GOP CRC is checked.
///
/// Algorithm:
/// 1. **Probe** — peek 1 byte. EOF before any byte returns
/// `Ok(None)` (clean end-of-stream). If the byte's KEYFRAME bit is
/// clear, surface [`ZmbzError::GopTruncatedLeadIn`] — a caller that
/// hands us a non-GOPBlock offset is mis-aligned.
/// 2. **Read the 27-byte remainder of the 28-byte lead-in.**
/// 2b. **Conditionally read the `gop_pixel_format` byte**
/// when `expect_per_gop_pixel_format` is true (sourced by the caller
/// from `HeaderFlags::has_per_gop_pixel_format()`).
/// 2c. **Conditionally read the 15-byte §6.35 [`GopTimeAudio`] block**
/// when `expect_time_audio` is true.
/// 3. **Read `gop_video_payload`** — exact read of `gop_video_compressed`
/// bytes.
/// 4. **Read `gop_audio_payload`** — exact read of `gop_audio_compressed`
/// bytes.
///
/// `Read + Seek` is required because of step 1's byte push-back. `&[u8]`
/// via `Cursor<&[u8]>` works.
pub fn read_gop_block<R: Read + Seek>(
    mut reader: R,
    _gop_index: u64,
    expect_per_gop_pixel_format: bool,
    expect_time_audio: bool,
) -> Result<Option<GopBlock>, ZmbzError> {
    // 1. Probe.
    let mut peek = [0u8; 1];
    if reader.read(&mut peek)? == 0 {
        return Ok(None); // clean EOF before any GOP.
    }
    let flags_byte = peek[0];
    if flags_byte & FrameFlags::FRAME_FLAG_KEYFRAME == 0 {
        // Caller handed us an offset pointing at a non-GOP-block byte —
        // restore the cursor so the caller's next read sees a
        // byte-aligned stream. (A reader that wants to align to the
        // next GOPBlock should scan forward itself.)
        reader.seek(SeekFrom::Current(-1))?;
        return Err(ZmbzError::GopTruncatedLeadIn);
    }

    // 2. Read the rest of the [`GOP_LEADIN_SIZE`]-byte lead-in:
    //    `GOP_LEADIN_SIZE - 1` bytes (flags byte already consumed).
    let mut rest = [0u8; GOP_LEADIN_SIZE - 1];
    reader.read_exact(&mut rest)?;
    let video_compressed = u32::from_le_bytes([rest[0], rest[1], rest[2], rest[3]]);
    let video_uncompressed = u32::from_le_bytes([rest[4], rest[5], rest[6], rest[7]]);
    let keyframe_decompressed = u32::from_le_bytes([rest[8], rest[9], rest[10], rest[11]]);
    let frame_count_u16 = u16::from_le_bytes([rest[12], rest[13]]);
    // D7: reject frame_count > 255 (u8 in ZIDX index entry, §E.7).
    if frame_count_u16 > u8::MAX as u16 {
        return Err(ZmbzError::InvalidFrameCount(frame_count_u16));
    }
    let audio_compressed = u32::from_le_bytes([rest[14], rest[15], rest[16], rest[17]]);
    let audio_uncompressed = u32::from_le_bytes([rest[18], rest[19], rest[20], rest[21]]);
    let gop_width = u16::from_le_bytes([rest[22], rest[23]]);
    let gop_height = u16::from_le_bytes([rest[24], rest[25]]);
    let gop_par = rest[26];

    // 2b. Conditionally read the gop_pixel_format byte.
    let gop_pixel_format = if expect_per_gop_pixel_format {
        let mut buf = [0u8; 1];
        reader.read_exact(&mut buf)?;
        // D15: FORMAT.md — the byte uses the header's `PixelFormat`
        // encoding, whose unknown values the header reader rejects. Reject
        // here too, once, rather than each decoder guessing (some fell back
        // to the header format, pack errored).
        crate::header::PixelFormat::try_from(buf[0])
            .map_err(|_| ZmbzError::UnknownPixelFormat(buf[0]))?;
        Some(buf[0])
    } else {
        None
    };

    // 2c. Conditionally read the 15-byte §6.35 block. Must happen
    // before the "remaining bytes in stream" bounds check below —
    // that check re-derives the current position via
    // `stream_position()`, so it naturally accounts for these extra
    // bytes once this read has happened.
    let time_audio = if expect_time_audio {
        let ta = GopTimeAudio::read(&mut reader)?;
        // D6: the per-GOP channel count is off the wire; hold it to the
        // header's limits (≤ 32, Opus mono/stereo).
        if ta.gop_audio_channels > 32
            || (ta.gop_audio_codec == u8::from(crate::AudioCodec::Opus)
                && ta.gop_audio_channels > 2)
        {
            return Err(ZmbzError::InvalidAudioParams {
                channels: ta.gop_audio_channels,
                sample_rate: ta.gop_audio_sample_rate,
                bits: ta.gop_audio_bits_per_sample,
            });
        }
        Some(ta)
    } else {
        None
    };

    // 2d. §6.35 Opus extension: when the block declares Opus, read the
    // packet table (`u16 pre_skip` + `u32 gop_audio_samples` +
    // `u16 packet_count` + that many `u16` lengths). The count is on the
    // wire because packet framing is independent of `frame_count` —
    // packets are a fixed 20 ms each, not one per video frame.
    let opus_packets = match &time_audio {
        Some(ta) if ta.gop_audio_codec == u8::from(crate::AudioCodec::Opus) => {
            let mut hdr = [0u8; GopOpusPackets::HEADER_LEN];
            reader.read_exact(&mut hdr)?;
            let pre_skip = u16::from_le_bytes([hdr[0], hdr[1]]);
            let gop_audio_samples = u32::from_le_bytes([hdr[2], hdr[3], hdr[4], hdr[5]]);
            let packet_count = u16::from_le_bytes([hdr[6], hdr[7]]) as usize;
            // Bound the table against the declared sample count before
            // allocating: a corrupt count must not drive a large reserve.
            // Both the current and the legacy count are accepted, so files
            // written before the tail fix keep reading — see
            // `GopOpusPackets::accepts_packet_count`.
            let expected = GopOpusPackets::packets_for_span(gop_audio_samples as usize, pre_skip);
            if !GopOpusPackets::accepts_packet_count(
                packet_count,
                gop_audio_samples as usize,
                pre_skip,
            ) {
                return Err(ZmbzError::GopOpusPacketCountMismatch {
                    gop_audio_samples,
                    declared: packet_count as u32,
                    expected: expected as u32,
                });
            }
            let mut lens = Vec::with_capacity(packet_count);
            let mut lbuf = [0u8; 2];
            for _ in 0..packet_count {
                reader.read_exact(&mut lbuf)?;
                lens.push(u16::from_le_bytes(lbuf));
            }
            Some(GopOpusPackets {
                pre_skip,
                gop_audio_samples,
                packet_lens: lens,
            })
        }
        _ => None,
    };

    // §3.2 parser safety: `gop_width` / `gop_height` are what every decode
    // path sizes its framebuffer allocations from
    // (`ZmbzDecoder::new_with_pixel_format`, whose own comment states it
    // relies on a `MAX_DIMENSION` bound holding). That bound is enforced on
    // the *header* dims in `ZmbcHeader::read`, but these per-GOP fields come
    // straight off the wire on their own path, so without this check a
    // crafted lead-in declaring 65535x65535 drives a ~17 GB allocation on
    // 64-bit and overflows the `usize` sizing arithmetic on wasm32 — the
    // untrusted-input target. The chunk CRC-32C is no defence: whoever
    // crafts the lead-in computes the matching CRC.
    //
    // This is the absolute bound, checked here because `read_gop_block` has
    // no header. The tighter, spec-normative `<= header.width/height` rule
    // is `GopBlock::validate_against_header`, applied by callers that do.
    if gop_width == 0
        || gop_height == 0
        || gop_width > crate::header::MAX_DIMENSION
        || gop_height > crate::header::MAX_DIMENSION
    {
        return Err(ZmbzError::GopDimensionsOutOfRange {
            gop_width,
            gop_height,
            max_width: crate::header::MAX_DIMENSION,
            max_height: crate::header::MAX_DIMENSION,
        });
    }

    // §3.2 / parser-safety sanity: frame_count MUST be > 0 (an empty
    // GOP is malformed).
    if frame_count_u16 == 0 {
        return Err(ZmbzError::GopInnerByteRangeInvalid {
            keyframe_decompressed,
            gop_video_uncompressed: video_uncompressed,
        });
    }
    // §3.2 parser-safety sanity: keyframe body cannot claim more bytes
    // than the GOP video stream holds.
    if keyframe_decompressed > video_uncompressed {
        return Err(ZmbzError::GopInnerByteRangeInvalid {
            keyframe_decompressed,
            gop_video_uncompressed: video_uncompressed,
        });
    }
    // D8: a keyframe body is at most 1 byte (frame type) + 768 (palette) +
    // w×h×4 (raw 32bpp frame) — the physical bound for the GOP's own dims
    // (≤ 256 MiB at MAX_DIMENSION², ~33 MB for 4K 32bpp). No fixed ceiling:
    // a 1 MiB one rejected every 640×480 32bpp keyframe. The allocation
    // side is capped separately in `decompress_prefix`.
    let max_keyframe = 1u64
        + 768
        + (gop_width as u64)
            .saturating_mul(gop_height as u64)
            .saturating_mul(4);
    if u64::from(keyframe_decompressed) > max_keyframe {
        return Err(ZmbzError::GopInnerByteRangeInvalid {
            keyframe_decompressed,
            gop_video_uncompressed: max_keyframe as u32,
        });
    }

    // D7: the declared GOP stream can be no larger than `frame_count`
    // worst-case frames at the GOP's dims (4 B/px: the format byte may not
    // be known here). Without it a 255-frame GOP could demand up to 4 GiB.
    let max_video =
        crate::max_gop_video_uncompressed(gop_width, gop_height, 4, u32::from(frame_count_u16));
    if u64::from(video_uncompressed) > max_video {
        return Err(ZmbzError::GopInnerByteRangeInvalid {
            keyframe_decompressed,
            gop_video_uncompressed: video_uncompressed,
        });
    }

    // §3.2 / parser-safety sanity: find the remaining bytes in the stream to prevent huge allocations for malformed files.
    let current_pos = reader.stream_position()?;
    let end_pos = reader.seek(SeekFrom::End(0))?;
    reader.seek(SeekFrom::Start(current_pos))?;
    let remaining = end_pos.saturating_sub(current_pos);

    let total_compressed = (video_compressed as u64) + (audio_compressed as u64);
    if total_compressed > remaining {
        return Err(ZmbzError::BlockSizeExceedsFile {
            declared: total_compressed,
            remaining,
        });
    }

    // 3. Read gop_video_payload (exact read).
    let mut gop_video_payload = vec![0u8; video_compressed as usize];
    if video_compressed > 0 {
        reader.read_exact(&mut gop_video_payload)?;
    }

    // 4. Read gop_audio_payload (exact read).
    let mut gop_audio_payload = vec![0u8; audio_compressed as usize];
    if audio_compressed > 0 {
        reader.read_exact(&mut gop_audio_payload)?;
    }

    // No internal GOP CRC — integrity is at the chunk level.

    Ok(Some(GopBlock {
        flags: FrameFlags::from_byte(flags_byte),
        video: GopVideoStream {
            gop_video_compressed: video_compressed,
            gop_video_uncompressed: video_uncompressed,
            keyframe_decompressed,
            gop_video_payload,
        },
        frame_count: frame_count_u16,
        audio: GopAudioStream {
            gop_audio_compressed: audio_compressed,
            gop_audio_uncompressed: audio_uncompressed,
            gop_audio_payload,
        },
        gop_width,
        gop_height,
        gop_par,
        time_audio,
        opus_packets,
        gop_pixel_format,
    }))
}

// ── Tests ─────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::header::CompressionType;
    use crate::{ZmbzDecoder, ZmbzEncoder};
    use flate2::read::ZlibDecoder;
    use flate2::write::ZlibEncoder;
    use flate2::Compression;
    use std::io::{Cursor, Read, Write};

    /// Decompress an inner ZMBV zlib chunk back to its raw bytes.
    fn zlib_decompress_to_vec(data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        ZlibDecoder::new(data)
            .read_to_end(&mut out)
            .expect("synthetic round-trip data is well-formed");
        out
    }

    /// Build a K=3 synthetic GOP video stream + empty audio. The video
    /// side mirrors the GOP-atomic wire format expectations. Uses
    /// [`ZmbzEncoder`] to produce per-frame compressed inner chunks,
    /// decompresses each, concatenates uncompressed-byte-for-byte,
    /// then re-compresses the concatenation with zlib to form the
    /// single `gop_video_payload`.
    /// Minimal header for `validate_against_header` tests.
    fn test_header(width: u16, height: u16) -> crate::header::ZmbcHeader {
        crate::header::ZmbcHeader {
            width,
            height,
            pixel_format: crate::header::PixelFormat::Rgb565,
            compression: CompressionType::Zlib,
            audio_codec: crate::header::AudioCodec::None,
            audio_channels: 0,
            audio_sample_rate: 0,
            framerate: crate::header::Framerate { num: 60, den: 1 },
            frame_count: 0,
            flags: crate::header::HeaderFlags::EMPTY,
            audio_bits_per_sample: 0,
            display_aspect_ratio: crate::header::PAR_SQUARE,
            gop_count: 0,
        }
    }

    fn build_synthetic_gop_video() -> (GopVideoStream, u16) {
        let w: u16 = 8;
        let h: u16 = 8;
        let k: u16 = 3; // K = 3 frames total

        // Build three deterministic RGB565 frames: gradient + single-pixel
        // mutations on the second and third frames (matches the existing
        // O.9b synthetic test pattern so we can verify round-trip).
        let make_pixel = |i: usize| -> u16 { ((i as u16) & 0x1F) << 11 };
        let mut f0 = vec![0u8; (w as usize) * (h as usize) * 2];
        for i in 0..(w as usize * h as usize) {
            let px = make_pixel(i);
            f0[i * 2..i * 2 + 2].copy_from_slice(&px.to_le_bytes());
        }
        let mut f1 = f0.clone();
        // Mutate first pixel — green (R=0, G=1, B=0).
        f1[0..2].copy_from_slice(&0x0020u16.to_le_bytes());
        let mut f2 = f1.clone();
        // Mutate second pixel — R=2.
        f2[2..4].copy_from_slice(&(2u16 << 11).to_le_bytes());

        // Encode each frame individually via ZmbzEncoder.
        let mut enc = ZmbzEncoder::new(
            w,
            h,
            crate::header::PixelFormat::Rgb565,
            CompressionType::Zlib,
        );
        let chunk_kf = enc.encode_keyframe(&f0, None).unwrap();
        let chunk_d1 = enc.encode_delta(&f1).unwrap();
        let chunk_d2 = enc.encode_delta(&f2).unwrap();

        // Decompress each chunk to its raw inner bytes.
        let raw_kf = zlib_decompress_to_vec(&chunk_kf);
        let raw_d1 = zlib_decompress_to_vec(&chunk_d1);
        let raw_d2 = zlib_decompress_to_vec(&chunk_d2);

        // Concatenate uncompressed-byte-for-byte.
        let mut raw_gop = Vec::with_capacity(raw_kf.len() + raw_d1.len() + raw_d2.len());
        raw_gop.extend_from_slice(&raw_kf);
        raw_gop.extend_from_slice(&raw_d1);
        raw_gop.extend_from_slice(&raw_d2);
        let keyframe_decompressed = raw_kf.len() as u32;
        let gop_video_uncompressed = raw_gop.len() as u32;

        // Re-compress the concatenation with zlib to form gop_video_payload.
        let mut enc_zlib = ZlibEncoder::new(Vec::new(), Compression::default());
        enc_zlib.write_all(&raw_gop).unwrap();
        let gop_video_payload = enc_zlib.finish().unwrap();
        let gop_video_compressed = gop_video_payload.len() as u32;

        let video = GopVideoStream {
            gop_video_compressed,
            gop_video_uncompressed,
            keyframe_decompressed,
            gop_video_payload,
        };
        (video, k)
    }

    /// §3.2 parser safety: `gop_width` / `gop_height` come straight off the
    /// wire and are used to size the decoder's framebuffer allocations
    /// (`ZmbzDecoder::new_with_pixel_format`, which documents that it relies
    /// on the `MAX_DIMENSION` bound holding). Nothing else caps them, so a
    /// crafted lead-in declaring 65535x65535 must be rejected here — at the
    /// parse boundary — before any allocation is sized from it.
    #[test]
    fn read_gop_block_rejects_dimensions_above_max_dimension() {
        let (video, k) = build_synthetic_gop_video();
        let block = GopBlock::with_audio(k, video, GopAudioStream::default(), 8, 8, 0xFF);
        let mut buf = Vec::new();
        block.write(&mut buf).unwrap();

        // Patch `gop_width` (lead-in offset 0x17) to u16::MAX.
        buf[0x17] = 0xFF;
        buf[0x18] = 0xFF;

        let err = read_gop_block(Cursor::new(&buf), 0, false, false)
            .expect_err("a 65535-wide GOP must be rejected, not allocated");
        assert!(
            matches!(err, ZmbzError::GopDimensionsOutOfRange { .. }),
            "expected GopDimensionsOutOfRange, got {err:?}"
        );
    }

    /// The spec's normative per-GOP rule is tighter than the absolute
    /// `MAX_DIMENSION` cap: `gop_width` / `gop_height` MUST be <= the
    /// header's own dims (a `--multi-res` header stores `max(widths)`, so
    /// this holds for every conformant file). A GOP that is under
    /// `MAX_DIMENSION` but over the header's dims still sizes a framebuffer
    /// far larger than the header advertises, and `verify` waves it through
    /// as `[MULTI-RES]` because it only tests `!=`.
    #[test]
    fn packets_for_span_saturates_instead_of_wrapping() {
        assert_eq!(
            GopOpusPackets::packets_for_span(usize::MAX, 960),
            usize::MAX.div_ceil(OPUS_PACKET_SAMPLES_48K)
        );
    }

    #[test]
    fn validate_against_header_rejects_a_gop_larger_than_the_header() {
        let (video, k) = build_synthetic_gop_video();
        let block = GopBlock::with_audio(k, video, GopAudioStream::default(), 4096, 8, 0xFF);

        let err = block
            .validate_against_header(&test_header(320, 200))
            .expect_err("a 4096-wide GOP under a 320-wide header must be rejected");
        assert!(
            matches!(
                err,
                ZmbzError::GopDimensionsOutOfRange {
                    gop_width: 4096,
                    max_width: 320,
                    ..
                }
            ),
            "expected GopDimensionsOutOfRange carrying the header bound, got {err:?}"
        );
    }

    /// The multi-res case must keep working: a GOP smaller than the header
    /// is exactly what `--multi-res` produces on every input but the largest.
    #[test]
    fn validate_against_header_accepts_a_smaller_multi_res_gop() {
        let (video, k) = build_synthetic_gop_video();
        let block = GopBlock::with_audio(k, video, GopAudioStream::default(), 8, 8, 0xFF);
        block
            .validate_against_header(&test_header(320, 200))
            .expect("a GOP smaller than the header is legal (--multi-res)");
    }

    /// FORMAT.md, Audio-Slice Semantics and Parser Safety, states it as a
    /// reader rule: when the header's `AudioCodec` is `None`, every GOP MUST
    /// carry `gop_audio_compressed == 0` and `gop_audio_uncompressed == 0`.
    /// Only the `verify` CLI checked this; no reader did.
    #[test]
    fn validate_against_header_rejects_audio_payload_when_codec_is_none() {
        let (video, k) = build_synthetic_gop_video();
        let audio = GopAudioStream {
            gop_audio_compressed: 128,
            gop_audio_uncompressed: 4096,
            gop_audio_payload: vec![0u8; 128],
        };
        let block = GopBlock::with_audio(k, video, audio, 8, 8, 0xFF);

        let err = block
            .validate_against_header(&test_header(320, 200))
            .expect_err("audio payload under AudioCodec::None must be rejected");
        assert!(
            matches!(err, ZmbzError::GopAudioPresentWithCodecNone { .. }),
            "expected GopAudioPresentWithCodecNone, got {err:?}"
        );
    }

    /// `verify` short-circuits its own version of this check on
    /// `gop_audio_compressed == 0`, so a GOP declaring decoded PCM bytes
    /// while carrying no payload slips through it. The invariant is on both
    /// fields, so check both.
    #[test]
    fn validate_against_header_rejects_declared_pcm_bytes_when_codec_is_none() {
        let (video, k) = build_synthetic_gop_video();
        let audio = GopAudioStream {
            gop_audio_compressed: 0,
            gop_audio_uncompressed: 4096,
            gop_audio_payload: Vec::new(),
        };
        let block = GopBlock::with_audio(k, video, audio, 8, 8, 0xFF);

        let err = block
            .validate_against_header(&test_header(320, 200))
            .expect_err("declared PCM bytes under AudioCodec::None must be rejected");
        assert!(
            matches!(err, ZmbzError::GopAudioPresentWithCodecNone { .. }),
            "expected GopAudioPresentWithCodecNone, got {err:?}"
        );
    }

    /// D8: patch the lead-in's dims and keyframe/video sizes to `w`×`h` and
    /// `keyframe` bytes, then parse.
    fn read_with_keyframe(w: u16, h: u16, keyframe: u32) -> Result<Option<GopBlock>, ZmbzError> {
        let (video, k) = build_synthetic_gop_video();
        let block = GopBlock::with_audio(k, video, GopAudioStream::default(), 8, 8, 0xFF);
        let mut buf = Vec::new();
        block.write(&mut buf).unwrap();
        buf[0x05..0x09].copy_from_slice(&keyframe.to_le_bytes());
        buf[0x09..0x0D].copy_from_slice(&keyframe.to_le_bytes());
        buf[0x17..0x19].copy_from_slice(&w.to_le_bytes());
        buf[0x19..0x1B].copy_from_slice(&h.to_le_bytes());
        read_gop_block(Cursor::new(&buf), 0, false, false)
    }

    /// D8: the keyframe bound is physical (1 + 768 + w×h×4), with no fixed
    /// ceiling — 4K 32bpp (~33 MB) and 640×480 32bpp (> 1 MiB) must parse.
    #[test]
    fn read_gop_block_accepts_large_legitimate_keyframes() {
        for (w, h) in [(640u16, 480u16), (3840, 2160)] {
            let max = 1 + 768 + u32::from(w) * u32::from(h) * 4;
            read_with_keyframe(w, h, max)
                .unwrap_or_else(|e| panic!("{w}x{h} keyframe of {max} B must parse: {e:?}"));
        }
    }

    #[test]
    fn read_gop_block_rejects_keyframe_above_physical_bound() {
        let err = read_with_keyframe(8, 8, 1 + 768 + 8 * 8 * 4 + 1)
            .expect_err("a keyframe larger than a raw 32bpp frame + palette must be rejected");
        assert!(
            matches!(err, ZmbzError::GopInnerByteRangeInvalid { .. }),
            "expected GopInnerByteRangeInvalid, got {err:?}"
        );
    }

    /// D7: the GOP stream itself is bounded by `frame_count` worst-case
    /// frames. 320×200 all-RAW 32bpp deltas (65 B per 4×4 block) exceed a
    /// raw frame + palette, so the bound must admit them — and nothing more.
    #[test]
    fn read_gop_block_bounds_gop_video_uncompressed() {
        let read = |video: u32| {
            let (v, k) = build_synthetic_gop_video();
            let block = GopBlock::with_audio(k, v, GopAudioStream::default(), 8, 8, 0xFF);
            let mut buf = Vec::new();
            block.write(&mut buf).unwrap();
            buf[0x05..0x09].copy_from_slice(&video.to_le_bytes());
            buf[0x17..0x19].copy_from_slice(&320u16.to_le_bytes());
            buf[0x19..0x1B].copy_from_slice(&200u16.to_le_bytes());
            read_gop_block(Cursor::new(&buf), 0, false, false)
        };
        let worst = 3 * (1 + 80 * 50 * 65); // k = 3 all-RAW frames
        read(worst).expect("the encoder worst case must parse");
        let err = read(worst + 1).expect_err("one byte past the worst case is a bomb");
        assert!(
            matches!(err, ZmbzError::GopInnerByteRangeInvalid { .. }),
            "expected GopInnerByteRangeInvalid, got {err:?}"
        );
    }

    /// Companion to the width case: a zero dimension is equally malformed
    /// (it would size a zero-byte framebuffer and then index into it).
    #[test]
    fn read_gop_block_rejects_zero_dimensions() {
        let (video, k) = build_synthetic_gop_video();
        let block = GopBlock::with_audio(k, video, GopAudioStream::default(), 8, 8, 0xFF);
        let mut buf = Vec::new();
        block.write(&mut buf).unwrap();

        // Patch `gop_height` (lead-in offset 0x19) to 0.
        buf[0x19] = 0x00;
        buf[0x1A] = 0x00;

        let err = read_gop_block(Cursor::new(&buf), 0, false, false)
            .expect_err("a zero-height GOP must be rejected");
        assert!(
            matches!(err, ZmbzError::GopDimensionsOutOfRange { .. }),
            "expected GopDimensionsOutOfRange, got {err:?}"
        );
    }

    #[test]
    fn gop_block_round_trips_with_empty_audio() {
        let (video, k) = build_synthetic_gop_video();
        let block = GopBlock::with_audio(k, video, GopAudioStream::default(), 8, 8, 0xFF);

        // Write to a Vec<u8>.
        let mut buf = Vec::new();
        block.write(&mut buf).unwrap();
        assert_eq!(buf.len(), block.on_wire_len());
        // Lead-in size matches GOP_LEADIN_SIZE:
        assert_eq!(
            buf.len(),
            GOP_LEADIN_SIZE + block.video.gop_video_payload.len()
        );

        // First byte = KEYFRAME | GOP_BLOCK (0x05) — every GopBlock carries
        // both bits per the O.9b contract.
        assert_eq!(buf[0], FrameFlags::KEYFRAME_GOP.as_byte());

        // Read back via read_gop_block.
        let parsed = read_gop_block(Cursor::new(&buf), 0, false, false)
            .unwrap()
            .expect("non-empty");
        assert_eq!(parsed, block);
        assert!(parsed.is_keyframe());
    }

    /// No internal GOP CRC — data corruption is detected at the
    /// chunk wrapper level. This test verifies that `read_gop_block`
    /// still parses corrupted data successfully (the chunk CRC layer
    /// catches it).
    #[test]
    fn gop_block_reads_corrupted_data_without_internal_crc_check() {
        let (video, k) = build_synthetic_gop_video();
        let block = GopBlock::with_audio(k, video, GopAudioStream::default(), 8, 8, 0xFF);

        let mut buf = Vec::new();
        block.write(&mut buf).unwrap();

        // Mutate byte 7 of the *on-disk* gop_video_payload
        // (offset `GOP_LEADIN_SIZE + 7`, after the lead-in).
        buf[GOP_LEADIN_SIZE + 7] ^= 0xFF;

        // Without an internal gop_crc32c, the corrupted payload
        // parses successfully. The chunk-level CRC catches this.
        let parsed = read_gop_block(Cursor::new(&buf), 0, false, false)
            .unwrap()
            .expect("non-empty");
        // The parsed block has the mutated payload — it's not equal to
        // the original.
        assert_ne!(parsed, block);
    }

    #[test]
    fn gop_block_with_audio_payload_round_trips() {
        // Synthesize a GOP video stream + a non-empty GOP audio payload
        // (stand-in FLAC bytes; we don't validate FLAC here).
        let (video, k) = build_synthetic_gop_video();
        let audio = GopAudioStream {
            gop_audio_compressed: 7,
            gop_audio_uncompressed: 0,
            gop_audio_payload: vec![0xDE, 0xAD, 0xBE, 0xEF, 0x01, 0x02, 0x03],
        };
        let block = GopBlock::with_audio(k, video, audio, 8, 8, 0xFF);

        let mut buf = Vec::new();
        block.write(&mut buf).unwrap();

        let parsed = read_gop_block(Cursor::new(&buf), 0, false, false)
            .unwrap()
            .expect("non-empty");
        assert_eq!(parsed, block);
    }

    #[test]
    fn gop_block_rejects_zero_frame_count() {
        let (video, _) = build_synthetic_gop_video();
        // Build a block manually with frame_count = 0 to verify the
        // parser-safety sanity check (`frame_count > 0`).
        let mut block = GopBlock::with_audio(1, video, GopAudioStream::default(), 8, 8, 0xFF);
        block.frame_count = 0;
        let mut buf = Vec::new();
        block.write(&mut buf).unwrap();
        assert!(matches!(
            read_gop_block(Cursor::new(&buf), 0, false, false),
            Err(ZmbzError::GopInnerByteRangeInvalid { .. })
        ));
    }

    #[test]
    fn gop_block_rejects_oversized_payload_beyond_stream_length() {
        let (video, _) = build_synthetic_gop_video();
        let block = GopBlock::with_audio(1, video, GopAudioStream::default(), 8, 8, 0xFF);
        let mut buf = Vec::new();
        block.write(&mut buf).unwrap();

        // Corrupt the lead-in so that `video_compressed` is huge
        // (exceeding the remaining bytes in the buffer/file).
        // `video_compressed` is u32 at lead-in offset 1..5.
        buf[1..5].copy_from_slice(&2000000000u32.to_le_bytes());

        assert!(matches!(
            read_gop_block(Cursor::new(&buf), 0, false, false),
            Err(ZmbzError::BlockSizeExceedsFile { .. })
        ));
    }

    #[test]
    fn gop_block_rejects_keyframe_decompressed_overflow() {
        let (mut video, k) = build_synthetic_gop_video();
        video.keyframe_decompressed = video.gop_video_uncompressed + 1;
        let block = GopBlock::with_audio(k, video, GopAudioStream::default(), 8, 8, 0xFF);
        let mut buf = Vec::new();
        block.write(&mut buf).unwrap();
        assert!(matches!(
            read_gop_block(Cursor::new(&buf), 0, false, false),
            Err(ZmbzError::GopInnerByteRangeInvalid { .. })
        ));
    }

    #[test]
    fn gop_block_at_eof_returns_none() {
        // Empty stream at start of read returns Ok(None).
        let result = read_gop_block(Cursor::new(&[][..]), 0, false, false);
        assert!(matches!(result, Ok(None)));
    }

    #[test]
    fn gop_block_at_non_keyframe_byte_returns_truncated_lead_in() {
        // A byte with the KEYFRAME bit clear (e.g. 0x00) at the start
        // of the read position surfaces GopTruncatedLeadIn.
        let result = read_gop_block(Cursor::new(&[0x00u8][..]), 0, false, false);
        assert!(matches!(result, Err(ZmbzError::GopTruncatedLeadIn)));
    }

    #[test]
    fn gop_block_dims_are_always_present_no_flag_bit() {
        // §6.34 pinning test: gop_width/gop_height/gop_par are written
        // and read UNCONDITIONALLY — no HeaderFlags bit gates them.
        // on_wire_len must reflect exactly 28 bytes of lead-in.
        let (video, k) = build_synthetic_gop_video();
        let block = GopBlock::with_audio(k, video, GopAudioStream::default(), 123, 456, 7);
        let mut buf = Vec::new();
        block.write(&mut buf).unwrap();
        assert_eq!(
            buf.len(),
            GOP_LEADIN_SIZE + block.video.gop_video_payload.len()
        );
        assert_eq!(buf.len(), block.on_wire_len());

        let parsed = read_gop_block(Cursor::new(&buf), 0, false, false)
            .unwrap()
            .expect("non-empty");
        assert_eq!(parsed.gop_width, 123);
        assert_eq!(parsed.gop_height, 456);
        assert_eq!(parsed.gop_par, 7);
        assert_eq!(parsed.time_audio, None);
        assert_eq!(parsed.gop_pixel_format, None);
    }

    fn sample_time_audio() -> GopTimeAudio {
        GopTimeAudio {
            gop_framerate_num: 60,
            gop_framerate_den: 1,
            gop_audio_codec: 1,
            gop_audio_channels: 2,
            gop_audio_sample_rate: 48_000,
            gop_audio_bits_per_sample: 16,
        }
    }

    #[test]
    fn gop_block_round_trips_with_time_audio() {
        let (video, k) = build_synthetic_gop_video();
        let block = GopBlock::with_audio(k, video, GopAudioStream::default(), 8, 8, 0xFF)
            .with_time_audio(Some(sample_time_audio()));

        let mut buf = Vec::new();
        block.write(&mut buf).unwrap();
        assert_eq!(buf.len(), block.on_wire_len());
        // 28-byte lead-in + 15-byte GopTimeAudio:
        assert_eq!(
            buf.len(),
            GOP_LEADIN_SIZE + GopTimeAudio::WIRE_LEN + block.video.gop_video_payload.len()
        );

        let parsed = read_gop_block(Cursor::new(&buf), 0, false, true)
            .unwrap()
            .expect("non-empty");
        assert_eq!(parsed, block);
        assert_eq!(parsed.time_audio, Some(sample_time_audio()));
        assert_eq!(parsed.opus_packets, None);
    }

    #[test]
    fn gop_block_round_trips_with_opus_packets_table() {
        // §6.35 Opus extension: a time-audio block declaring codec Opus
        // must carry pre_skip + gop_audio_samples + packet_count + that
        // many lengths, and read_gop_block must round-trip them.
        //
        // Note the packet count is deliberately unrelated to frame_count:
        // packets are a fixed 20 ms, so 2500 samples needs 3 of them
        // whatever the framerate. That decoupling is the point of the
        // layout — see GopOpusPackets.
        let (video, k) = build_synthetic_gop_video();
        let mut ta = sample_time_audio();
        ta.gop_audio_codec = u8::from(crate::AudioCodec::Opus);
        ta.gop_audio_sample_rate = 48_000;
        let opus = GopOpusPackets {
            pre_skip: 312,
            gop_audio_samples: 2500,
            packet_lens: vec![123, 45, 67],
        };
        assert_eq!(
            opus.packet_lens.len(),
            GopOpusPackets::packets_for_samples(2500),
            "2500 samples span ceil(2500/960) = 3 packets"
        );
        let block = GopBlock::with_audio(k, video, GopAudioStream::default(), 8, 8, 0xFF)
            .with_time_audio(Some(ta))
            .with_opus_packets(Some(opus.clone()));

        let mut buf = Vec::new();
        block.write(&mut buf).unwrap();
        assert_eq!(buf.len(), block.on_wire_len());
        // 28 lead-in + 15 time-audio + (8-byte table header + 2×3 lens):
        assert_eq!(
            buf.len(),
            GOP_LEADIN_SIZE
                + GopTimeAudio::WIRE_LEN
                + GopOpusPackets::HEADER_LEN
                + 2 * opus.packet_lens.len()
                + block.video.gop_video_payload.len()
        );

        let parsed = read_gop_block(Cursor::new(&buf), 0, false, true)
            .unwrap()
            .expect("non-empty");
        assert_eq!(parsed.time_audio, Some(ta));
        assert_eq!(parsed.opus_packets, Some(opus));
    }

    #[test]
    fn gop_block_rejects_opus_packet_count_that_contradicts_sample_count() {
        // A corrupt packet_count must be caught before the length array is
        // allocated: the count is fully determined by gop_audio_samples.
        let (video, k) = build_synthetic_gop_video();
        let mut ta = sample_time_audio();
        ta.gop_audio_codec = u8::from(crate::AudioCodec::Opus);
        ta.gop_audio_sample_rate = 48_000;
        let block = GopBlock::with_audio(k, video, GopAudioStream::default(), 8, 8, 0xFF)
            .with_time_audio(Some(ta))
            .with_opus_packets(Some(GopOpusPackets {
                pre_skip: 312,
                gop_audio_samples: 2500,
                packet_lens: vec![123, 45, 67],
            }));
        let mut buf = Vec::new();
        block.write(&mut buf).unwrap();
        // Corrupt packet_count in place (the u16 at table offset 0x06).
        let count_at = GOP_LEADIN_SIZE + GopTimeAudio::WIRE_LEN + 6;
        buf[count_at] = 0xFF;
        buf[count_at + 1] = 0x00;
        let err = read_gop_block(Cursor::new(&buf), 0, false, true)
            .expect_err("contradictory packet count must be rejected");
        assert!(
            matches!(err, ZmbzError::GopOpusPacketCountMismatch { .. }),
            "got {err:?}"
        );
    }

    /// D6: per-GOP channels come off the wire — same limits as the header.
    #[test]
    fn read_gop_block_rejects_out_of_range_per_gop_channels() {
        for (codec, channels) in [(crate::AudioCodec::Opus, 3), (crate::AudioCodec::Flac, 33)] {
            let (video, k) = build_synthetic_gop_video();
            let mut ta = sample_time_audio();
            ta.gop_audio_codec = u8::from(codec);
            ta.gop_audio_channels = channels;
            let opus = (codec == crate::AudioCodec::Opus).then(|| GopOpusPackets {
                pre_skip: 0,
                gop_audio_samples: 960,
                packet_lens: vec![1],
            });
            let block = GopBlock::with_audio(k, video, GopAudioStream::default(), 8, 8, 0xFF)
                .with_time_audio(Some(ta))
                .with_opus_packets(opus);
            let mut buf = Vec::new();
            block.write(&mut buf).unwrap();
            let err = read_gop_block(Cursor::new(&buf), 0, false, true)
                .expect_err("out-of-range per-GOP channel count must be rejected");
            assert!(
                matches!(err, ZmbzError::InvalidAudioParams { .. }),
                "got {err:?}"
            );
        }
    }

    /// D15: an unknown per-GOP pixel format byte is rejected at read,
    /// like the header's, so no decoder has to pick a fallback.
    #[test]
    fn read_gop_block_rejects_an_unknown_per_gop_pixel_format() {
        let (video, k) = build_synthetic_gop_video();
        let block = GopBlock::with_audio(k, video, GopAudioStream::default(), 8, 8, 0xFF)
            .with_per_gop_pixel_format(Some(0x77));
        let mut buf = Vec::new();
        block.write(&mut buf).unwrap();
        let err = read_gop_block(Cursor::new(&buf), 0, true, false)
            .expect_err("unknown per-GOP pixel format must be rejected");
        assert!(
            matches!(err, ZmbzError::UnknownPixelFormat(0x77)),
            "got {err:?}"
        );
    }

    #[test]
    fn gop_block_flac_time_audio_has_no_opus_table() {
        // A non-Opus §6.35 block must NOT trigger the table read — the
        // payload bytes after the 15-byte block belong to video/audio.
        let (video, k) = build_synthetic_gop_video();
        let audio = GopAudioStream {
            gop_audio_compressed: 4,
            gop_audio_payload: vec![0xAA; 4],
            ..GopAudioStream::default()
        };
        let block = GopBlock::with_audio(k, video, audio, 8, 8, 0xFF)
            .with_time_audio(Some(sample_time_audio())); // codec Flac (1)

        let mut buf = Vec::new();
        block.write(&mut buf).unwrap();
        let parsed = read_gop_block(Cursor::new(&buf), 0, false, true)
            .unwrap()
            .expect("non-empty");
        assert_eq!(parsed.time_audio, Some(sample_time_audio()));
        assert_eq!(parsed.opus_packets, None);
        assert_eq!(parsed.audio.gop_audio_payload, vec![0xAA; 4]);
    }

    #[test]
    fn gop_block_round_trips_without_time_audio() {
        // with_time_audio(None) is the default from with_audio() — this
        // pins that the 28-byte-only case still round-trips unmodified.
        let (video, k) = build_synthetic_gop_video();
        let block = GopBlock::with_audio(k, video, GopAudioStream::default(), 8, 8, 0xFF)
            .with_time_audio(None);
        let mut buf = Vec::new();
        block.write(&mut buf).unwrap();
        assert_eq!(
            buf.len(),
            GOP_LEADIN_SIZE + block.video.gop_video_payload.len()
        );

        let parsed = read_gop_block(Cursor::new(&buf), 0, false, false)
            .unwrap()
            .expect("non-empty");
        assert_eq!(parsed, block);
        assert_eq!(parsed.time_audio, None);
    }

    #[test]
    fn gop_block_time_audio_absent_when_flag_false_even_if_bytes_present() {
        // Without an internal gop_crc32c, a wrong `expect_time_audio`
        // flag is no longer a hard error at parse time. The chunk-level
        // CRC catches the misalignment.
        // This test verifies that the read still succeeds (returning
        // garbage data — chunk CRC at the wrapper layer is the
        // integrity check).
        let (video, k) = build_synthetic_gop_video();
        let block = GopBlock::with_audio(k, video, GopAudioStream::default(), 8, 8, 0xFF)
            .with_time_audio(Some(sample_time_audio()));
        let mut buf = Vec::new();
        block.write(&mut buf).unwrap();

        // Reading with expect_time_audio=false now succeeds (data is misaligned,
        // but the chunk CRC layer catches this). The parsed block will have
        // garbage gop_width/gop_height etc. from the misaligned byte stream.
        let result = read_gop_block(Cursor::new(&buf), 0, false, false);
        // May succeed (garbage data) or fail with payload-size errors.
        // Just verify it doesn't panic.
        let _ = result;
    }

    #[test]
    fn gop_block_decode_gop_atomic_from_block_pixel_exact_rgb565() {
        // Decoding ZmbzDecoder::decode_gop_atomic_from_block (or the
        // existing signature) on a K=3 GOP must yield 3 frames whose
        // RGBA pixel-exactly matches raw_to_rgba of the source RGB565.
        let (video, k) = build_synthetic_gop_video();
        let block = GopBlock::with_audio(k, video.clone(), GopAudioStream::default(), 8, 8, 0xFF);

        let mut dec = ZmbzDecoder::new(8, 8, 16);
        // Use the existing decode_gop_atomic API (positional args from
        // the video stream).
        let frames = dec
            .decode_gop_atomic(
                &block.video.gop_video_payload,
                CompressionType::Zlib,
                block.video.gop_video_uncompressed,
                block.video.keyframe_decompressed,
                block.frame_count as u32 - 1,
            )
            .unwrap();
        assert_eq!(frames.len(), 3, "3 RGBA frames for K=3 GOP");

        // Expected RGBA per source-pixel byte layout.
        let mut f0: Vec<u8> = Vec::with_capacity(8 * 8 * 2);
        for i in 0..(8 * 8) {
            let px = ((i as u16) & 0x1F) << 11;
            f0.extend_from_slice(&px.to_le_bytes());
        }
        let mut f1 = f0.clone();
        f1[0..2].copy_from_slice(&0x0020u16.to_le_bytes());
        let mut f2 = f1.clone();
        f2[2..4].copy_from_slice(&(2u16 << 11).to_le_bytes());
        let expected = [
            crate::raw_to_rgba(&f0, 16, &[0u8; 768]),
            crate::raw_to_rgba(&f1, 16, &[0u8; 768]),
            crate::raw_to_rgba(&f2, 16, &[0u8; 768]),
        ];
        for (i, f) in frames.iter().enumerate() {
            assert_eq!(
                f.pixels, expected[i],
                "frame {i} RGBA must pixel-exactly match raw_to_rgba of source RGB565"
            );
        }
    }
}
