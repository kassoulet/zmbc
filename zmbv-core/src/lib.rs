//! `zmbv-core` — self-describing ZMBC container + inner ZMBV codec.
//!
//! Layers (outside → in):
//!
//! 1. **Container header** ([`header`])   — 32-byte self-describing header.
//! 2. **Container frame block** ([`frame`]) — 13-byte lead-in + payloads
//!    with per-block CRC-32C integrity.
//! 3. **Footer seek index** ([`footer`])   — optional index + trailer at EOF
//!    for `seek_to_frame` random-access.
//! 4. **Inner ZMBV codec** ([`decode`] / [`encode`]) — keyframe +
//!    motion-vector / per-pixel XOR-delta / raw-block encoding with
//!    FFmpeg-style bw×bh block walks for bpp 8 / 15 / 16 / 32.
//!
//! See [`SPEC.md`](../SPEC.md) §3.1 for the wire layout.

pub mod container_block;
pub mod decode;
pub mod encode;
pub mod error;
pub mod footer;
pub mod frame;
pub mod gop_block;
pub mod header;
pub mod reader;
pub mod seekable;

pub use container_block::{read_container_block, ContainerBlock};
pub use decode::{
    apply_xor_record, block_dims_for_bpp, block_pixel_index, copy_block_raw, copy_motion_block,
    raw_to_rgba, DecodedFrame, FrameType, ZmbvDecoder,
};
pub use encode::ZmbvEncoder;
pub use error::ZmbzError;
pub use footer::{IndexEntry, Trailer, ZmbzIndex, FOOTER_MAGIC, INDEX_ENTRY_SIZE, TRAILER_SIZE};
pub use frame::{FrameBlock, FrameFlags};
pub use gop_block::{read_gop_block, GopAudioStream, GopBlock, GopVideoStream};
pub use header::{
    AudioCodec, CompressionType, Framerate, HeaderFlags, PixelFormat, ZmbzHeader,
    FLAG_FOOTER_INDEX_PRESENT, HEADER_SIZE, MAGIC, VERSION,
};
pub use reader::ZmbzReader;
pub use seekable::SeekableZmbcReader;

// ── Renamed exports (ZMBZ → ZMBC) ─────────────────────────────────────────

pub use decode::ZmbvDecoder as ZmbzDecoder;
pub use encode::ZmbvEncoder as ZmbzEncoder;
pub use header::ZmbzHeader as ZmbcHeader;
pub use reader::ZmbzReader as ZmbcReader;
pub use seekable::SeekableZmbcReader as SeekableZmbzReader;

/// Trailer magic for zstd-compressed indexes (same value as FOOTER_MAGIC
/// in the current format; reserved for future format evolution).
pub const FOOTER_MAGIC_ZSTD: [u8; 4] = FOOTER_MAGIC;
