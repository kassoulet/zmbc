//! D7 (OPUS.md): `seek_to_frame` must stream the GOP up to the target frame,
//! not decode all of its frames as RGBA first (255 × w·h·4 — ~2 GiB at 4K
//! 32bpp — from a few KB of SKIP deltas). A counting allocator records the
//! peak live heap during the seek; its own binary keeps other tests out.

use std::alloc::{GlobalAlloc, Layout, System};
use std::io::Cursor;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use zmbc_core::{
    chunk::CHUNK_HEADER_SIZE, write_chunk, CompressionType, Framerate, GopAudioStream, GopBlock,
    HeaderFlags, PixelFormat, SeekableZmbcReader, ZmbcHeader, ZmbzEncoder, PAR_SQUARE,
};

struct Counting;
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let live = LIVE.fetch_add(l.size(), Relaxed) + l.size();
        PEAK.fetch_max(live, Relaxed);
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size(), Relaxed);
        unsafe { System.dealloc(p, l) }
    }
}

#[global_allocator]
static A: Counting = Counting;

#[test]
fn seek_to_frame_peak_memory_is_a_few_frames_not_a_gop() {
    const W: u16 = 320;
    const H: u16 = 240;
    const K: u16 = 255;
    let frame = vec![0u8; W as usize * H as usize];
    let frames: Vec<&[u8]> = vec![&frame; K as usize];
    let video = ZmbzEncoder::new(W, H, PixelFormat::Pal8, CompressionType::Zstd)
        .encode_gop_atomic_video(&frames, Some(&[0x40; 768]))
        .unwrap();
    let mut block = Vec::new();
    GopBlock::with_audio(K, video, GopAudioStream::default(), W, H, 0xFF)
        .write(&mut block)
        .unwrap();
    let header = ZmbcHeader {
        width: W,
        height: H,
        pixel_format: PixelFormat::Pal8,
        compression: CompressionType::Zstd,
        audio_codec: zmbc_core::AudioCodec::None,
        audio_channels: 0,
        audio_sample_rate: 0,
        framerate: Framerate { num: 60, den: 1 },
        frame_count: u32::from(K),
        flags: HeaderFlags::EMPTY,
        audio_bits_per_sample: 0,
        display_aspect_ratio: PAR_SQUARE,
        gop_count: 1,
    };
    let mut header_bytes = Vec::new();
    header.write(&mut header_bytes).unwrap();
    let mut buf = Vec::new();
    write_chunk(&mut buf, b"ZMBC", &header_bytes[4..]).unwrap();
    let mut zidx = 1u32.to_le_bytes().to_vec();
    zidx.extend_from_slice(&((CHUNK_HEADER_SIZE + block.len()) as u32).to_le_bytes());
    zidx.push(K as u8);
    write_chunk(&mut buf, b"ZIDX", &zidx).unwrap();
    write_chunk(&mut buf, b"GOP\0", &block).unwrap();

    let mut reader = SeekableZmbcReader::new(Cursor::new(buf)).unwrap();
    let base = LIVE.load(Relaxed);
    PEAK.store(base, Relaxed);
    let last = reader.seek_to_frame(u64::from(K) - 1).unwrap();
    let peak = PEAK.load(Relaxed) - base;

    let rgba = W as usize * H as usize * 4;
    assert_eq!(last.pixels.len(), rgba);
    // A whole GOP of RGBA is 255 frames; streaming needs a handful.
    assert!(
        peak < 8 * rgba,
        "seek_to_frame peaked at {peak} B = {:.1} frames",
        peak as f64 / rgba as f64
    );
}
