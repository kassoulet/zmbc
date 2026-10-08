//! D7 (OPUS.md): `verify` and `encode --from-zmbc` (catalog-sync's recompress
//! of user uploads) must decode a GOP one frame at a time, not collect all of
//! its frames as RGBA first — that is 255 × w·h·4 bytes per GOP (~2 GiB at 4K
//! 32bpp) from a file of a few KB of SKIP deltas.
//!
//! Recompress must also stream across GOPs: decode a GOP, re-encode it, write
//! it, drop it — not hold every frame of the file in native format.
//!
//! The fixture is 6 GOPs of 255 identical 480×360 pal8 frames: a whole GOP
//! of RGBA is 176 MB, one frame 0.7 MB, one GOP in pal8 44 MB and the whole
//! file in pal8 264 MB. The child's peak RSS is read back with `wait4`.
#![cfg(target_os = "linux")]

use std::path::Path;
use std::process::{Command, Stdio};

use zmbc_core::{
    chunk::CHUNK_HEADER_SIZE, write_chunk, CompressionType, Framerate, GopAudioStream, GopBlock,
    HeaderFlags, PixelFormat, ZmbcHeader, ZmbzEncoder, PAR_SQUARE,
};

const W: u16 = 480;
const H: u16 = 360;
const K: u16 = 255;
const GOPS: u32 = 6;

fn write_fixture(path: &Path) {
    let frame = vec![0u8; W as usize * H as usize];
    let frames: Vec<&[u8]> = vec![&frame; K as usize];
    let video = ZmbzEncoder::new(W, H, PixelFormat::Pal8, CompressionType::Zstd)
        .encode_gop_atomic_video(&frames, Some(&[0x40; 768]))
        .expect("encode GOP");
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
        frame_count: GOPS * u32::from(K),
        flags: HeaderFlags::EMPTY,
        audio_bits_per_sample: 0,
        display_aspect_ratio: PAR_SQUARE,
        gop_count: GOPS,
    };
    let mut header_bytes = Vec::new();
    header.write(&mut header_bytes).unwrap();
    let mut buf = Vec::new();
    write_chunk(&mut buf, b"ZMBC", &header_bytes[4..]).unwrap();
    let mut zidx = GOPS.to_le_bytes().to_vec();
    for _ in 0..GOPS {
        zidx.extend_from_slice(&((CHUNK_HEADER_SIZE + block.len()) as u32).to_le_bytes());
        zidx.push(K as u8);
    }
    write_chunk(&mut buf, b"ZIDX", &zidx).unwrap();
    for _ in 0..GOPS {
        write_chunk(&mut buf, b"GOP\0", &block).unwrap();
    }
    std::fs::write(path, buf).unwrap();
}

/// Run the encoder CLI and return its peak RSS in MiB (asserting success).
// Reaped by `wait4` below, which std cannot see.
#[allow(clippy::zombie_processes)]
fn peak_rss_mib(args: &[&str]) -> u64 {
    let child = Command::new(env!("CARGO_BIN_EXE_zmbc-encoder"))
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn zmbc-encoder");
    let mut status = 0;
    // SAFETY: plain FFI call on our own child's pid with valid out-pointers.
    let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
    let pid = unsafe { libc::wait4(child.id() as i32, &mut status, 0, &mut ru) };
    assert_eq!(pid, child.id() as i32, "wait4 failed");
    assert!(
        libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0,
        "zmbc-encoder {args:?} failed (status {status})"
    );
    ru.ru_maxrss as u64 / 1024
}

#[test]
fn verify_and_recompress_stream_frames_instead_of_buffering_the_gop() {
    let dir = std::env::temp_dir().join(format!("zmbc_d7_rss_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let src = dir.join("src.zmbc");
    let dst = dir.join("dst.zmbc");
    write_fixture(&src);
    let (src_s, dst_s) = (src.to_str().unwrap(), dst.to_str().unwrap());

    let verify = peak_rss_mib(&["verify", "-i", src_s]);
    let pack = peak_rss_mib(&[
        "encode",
        "--from-zmbc",
        src_s,
        "--zstd-level",
        "3",
        "-o",
        dst_s,
    ]);
    let _ = std::fs::remove_dir_all(&dir);
    eprintln!("peak RSS: verify {verify} MiB, recompress {pack} MiB");

    // A whole GOP of RGBA alone is 168 MiB.
    assert!(verify < 64, "verify peaked at {verify} MiB");
    // The whole file is 252 MiB of pal8 frames, one GOP 42 MiB: recompress
    // holds a GOP's encoded stream per worker, never the file's frames.
    assert!(pack < 128, "recompress peaked at {pack} MiB");
}
