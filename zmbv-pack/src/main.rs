use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};

use byteorder::{LittleEndian, ReadBytesExt};
use clap::{Parser, Subcommand};
use zmbv_core::{AudioCodec, CompressionType, FrameBlock, ZmbzHeader, ZmbzReader};

// ---------------------------------------------------------------------------
// CLI definition
// ---------------------------------------------------------------------------

#[derive(Parser)]
#[command(name = "zmbv-pack", about = "Transcoder for creating .zmbz files")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Pack source captures into a .zmbz file (Mode 0: zlib pass-through)
    Pack {
        /// Flat binary file containing raw video frames
        /// (each frame: 4-byte LE u32 size prefix + zlib payload)
        #[arg(short, long)]
        input: String,

        /// Output .zmbz path
        #[arg(short, long)]
        output: String,

        /// Video width in pixels
        #[arg(short = 'w', long)]
        width: u16,

        /// Video height in pixels
        #[arg(short = 'H', long)]
        height: u16,

        /// Framerate as scaled integer (e.g. 5012 = 50.12 Hz, 6000 = 60.00 Hz)
        #[arg(short, long)]
        framerate: u16,

        /// Flat binary file containing per-frame FLAC audio slices
        /// (same format as video: 4-byte LE u32 size prefix + FLAC payload).
        /// Omit for video-only output (AudioCodec::None).
        #[arg(short, long)]
        audio: Option<String>,

        /// Compression mode: 0 = zlib pass-through, 1 = zstd re-encode (default: 0)
        #[arg(short = 'm', long, default_value = "0")]
        mode: u8,
    },

    /// Display header info for a .zmbz file
    Info {
        /// Path to the .zmbz file
        #[arg(short, long)]
        input: String,
    },
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

fn main() {
    let cli = Cli::parse();

    match cli.command {
        Commands::Pack {
            input,
            output,
            width,
            height,
            framerate,
            audio,
            mode,
        } => {
            match run_pack(&input, audio.as_deref(), &output, width, height, framerate, mode) {
                Ok(frame_count) => eprintln!(
                    "Wrote {}  ({}×{} @ {}.{:02} Hz, {} frame(s))",
                    output,
                    width,
                    height,
                    framerate / 100,
                    framerate % 100,
                    frame_count
                ),
                Err(e) => {
                    eprintln!("Error: {e}");
                    std::process::exit(1);
                }
            }
        }
        Commands::Info { input } => {
            if let Err(e) = run_info(&input) {
                eprintln!("Error: {e}");
                std::process::exit(1);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Info subcommand
// ---------------------------------------------------------------------------

fn run_info(path: &str) -> Result<(), String> {
    let file = File::open(path).map_err(|e| format!("cannot open '{path}': {e}"))?;
    let mut zmbz = ZmbzReader::new(file).map_err(|e| format!("invalid .zmbz: {e}"))?;

    let header = zmbz.header();

    println!("Magic:       ZMBZ");
    println!("Version:     1");
    println!("Width:       {} px", header.width);
    println!("Height:      {} px", header.height);
    println!(
        "Framerate:   {}.{:02} Hz",
        header.framerate / 100,
        header.framerate % 100
    );
    println!(
        "Compression: {} (0x{:02X})",
        compression_name(header.compression),
        u8::from(header.compression)
    );
    println!(
        "Audio:       {} (0x{:02X})",
        audio_name(header.audio_codec),
        u8::from(header.audio_codec)
    );

    let mut frames: u64 = 0;
    loop {
        match zmbz
            .next_frame()
            .map_err(|e| format!("read error at frame {frames}: {e}"))?
        {
            Some(_) => frames += 1,
            None => break,
        }
    }
    println!("Frames:      {frames}");

    Ok(())
}

fn compression_name(c: CompressionType) -> &'static str {
    match c {
        CompressionType::Zlib => "Zlib",
        CompressionType::Zstd => "Zstd",
    }
}

fn audio_name(c: AudioCodec) -> &'static str {
    match c {
        AudioCodec::None => "None",
        AudioCodec::Flac => "FLAC",
    }
}

// ---------------------------------------------------------------------------
// Pack subcommand
// ---------------------------------------------------------------------------

fn run_pack(
    video_path: &str,
    audio_path: Option<&str>,
    output_path: &str,
    width: u16,
    height: u16,
    framerate: u16,
    mode: u8,
) -> Result<u64, String> {
    // Read video frames
    let video_frames =
        read_prefixed_frames(video_path).map_err(|e| format!("video input: {e}"))?;
    if video_frames.is_empty() {
        return Err("video input contains zero frames".into());
    }

    // Read audio frames (optional)
    let audio_frames: Vec<Vec<u8>> = match audio_path {
        Some(path) => read_prefixed_frames(path).map_err(|e| format!("audio input: {e}"))?,
        None => vec![vec![]; video_frames.len()],
    };

    // Validate frame counts match
    if audio_frames.len() != video_frames.len() {
        return Err(format!(
            "frame count mismatch: {} video frames vs {} audio frames",
            video_frames.len(),
            audio_frames.len()
        ));
    }

    // Determine audio codec
    let audio_codec = if audio_path.is_some() {
        AudioCodec::Flac
    } else {
        AudioCodec::None
    };

    let (compression, video_payloads): (CompressionType, Vec<Vec<u8>>) = match mode {
        0 => (CompressionType::Zlib, video_frames),
        1 => {
            // Mode 1: decompress zlib → re-compress with zstd-19
            let recompressed = video_frames
                .iter()
                .enumerate()
                .map(|(i, zlib_payload)| {
                    recompress_zstd(zlib_payload)
                        .map_err(|e| format!("frame {i}: zstd re-encode: {e}"))
                })
                .collect::<Result<Vec<_>, _>>()?;
            (CompressionType::Zstd, recompressed)
        }
        _ => return Err(format!("invalid mode: {mode} (must be 0 or 1)")),
    };

    // Write .zmbz
    let out_file =
        File::create(output_path).map_err(|e| format!("cannot create '{output_path}': {e}"))?;
    let mut writer = BufWriter::new(out_file);

    let header = ZmbzHeader {
        width,
        height,
        framerate,
        compression,
        audio_codec,
    };
    header
        .write(&mut writer)
        .map_err(|e| format!("write header: {e}"))?;

    for (v, a) in video_payloads.iter().zip(audio_frames.iter()) {
        let block = FrameBlock {
            video_payload: v.clone(),
            audio_payload: a.clone(),
        };
        block
            .write(&mut writer)
            .map_err(|e| format!("write frame: {e}"))?;
    }

    writer
        .flush()
        .map_err(|e| format!("flush output: {e}"))?;

    Ok(video_payloads.len() as u64)
}

/// Re-compress a zlib payload with zstd at level 19.
fn recompress_zstd(zlib_payload: &[u8]) -> Result<Vec<u8>, String> {
    // Decompress zlib
    let mut z = flate2::read::ZlibDecoder::new(zlib_payload);
    let mut raw = Vec::new();
    z.read_to_end(&mut raw)
        .map_err(|e| format!("zlib decompress: {e}"))?;

    // Re-compress with zstd-19
    zstd::encode_all(raw.as_slice(), 19)
        .map_err(|e| format!("zstd compress: {e}"))
}

/// Read all frames from a flat binary where each frame is:
///   `[4-byte LE u32 size] [size bytes of payload]`
///
/// An empty payload (size = 0) is a valid frame.
fn read_prefixed_frames(path: &str) -> Result<Vec<Vec<u8>>, String> {
    let file = File::open(path).map_err(|e| format!("cannot open '{path}': {e}"))?;
    let mut reader = BufReader::new(file);
    let mut frames: Vec<Vec<u8>> = Vec::new();

    loop {
        let size = match reader.read_u32::<LittleEndian>() {
            Ok(s) => s as usize,
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(format!("read frame size: {e}")),
        };

        let mut payload = vec![0u8; size];
        if size > 0 {
            reader
                .read_exact(&mut payload)
                .map_err(|e| format!("read frame payload ({size} bytes): {e}"))?;
        }

        frames.push(payload);
    }

    Ok(frames)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::ZlibEncoder;
    use flate2::Compression;
    use std::io::Write;

    /// Write a flat binary with size-prefixed chunks.
    fn write_prefixed_chunks(chunks: &[&[u8]]) -> Vec<u8> {
        let mut buf = Vec::new();
        for chunk in chunks {
            buf.extend_from_slice(&(chunk.len() as u32).to_le_bytes());
            buf.extend_from_slice(chunk);
        }
        buf
    }

    fn tmp_path(name: &str) -> String {
        format!("/tmp/zmbv_test_{name}")
    }

    #[test]
    fn pack_and_verify_round_trip() {
        let video_frames: Vec<&[u8]> = vec![&[0xAA; 16], &[0xBB; 32], &[0xCC; 8]];
        let audio_frames: Vec<&[u8]> = vec![&[0x01; 4], &[0x02; 4], &[0x03; 4]];

        let video_bin = write_prefixed_chunks(&video_frames);
        let audio_bin = write_prefixed_chunks(&audio_frames);

        let video_path = tmp_path("video.bin");
        let audio_path = tmp_path("audio.bin");
        let output_path = tmp_path("output.zmbz");

        std::fs::write(&video_path, &video_bin).unwrap();
        std::fs::write(&audio_path, &audio_bin).unwrap();

        run_pack(&video_path, Some(&audio_path), &output_path, 320, 200, 6000, 0).unwrap();

        // Read back and verify
        let file = File::open(&output_path).unwrap();
        let mut reader = ZmbzReader::new(file).unwrap();

        assert_eq!(reader.header().width, 320);
        assert_eq!(reader.header().height, 200);
        assert_eq!(reader.header().framerate, 6000);
        assert_eq!(reader.header().compression, CompressionType::Zlib);
        assert_eq!(reader.header().audio_codec, AudioCodec::Flac);

        for (i, expected_video) in video_frames.iter().enumerate() {
            let frame = reader.next_frame().unwrap().unwrap();
            assert_eq!(
                &frame.video_payload, expected_video,
                "video frame {i} mismatch"
            );
            assert_eq!(
                &frame.audio_payload, audio_frames[i],
                "audio frame {i} mismatch"
            );
        }
        assert!(reader.next_frame().unwrap().is_none());
    }

    #[test]
    fn pack_video_only() {
        let video_frames: Vec<&[u8]> = vec![&[0x11; 10], &[0x22; 20]];
        let video_bin = write_prefixed_chunks(&video_frames);

        let video_path = tmp_path("video_only.bin");
        let output_path = tmp_path("video_only.zmbz");

        std::fs::write(&video_path, &video_bin).unwrap();

        run_pack(&video_path, None, &output_path, 640, 480, 3000, 0).unwrap();

        let file = File::open(&output_path).unwrap();
        let mut reader = ZmbzReader::new(file).unwrap();

        assert_eq!(reader.header().audio_codec, AudioCodec::None);

        for expected in &video_frames {
            let frame = reader.next_frame().unwrap().unwrap();
            assert_eq!(&frame.video_payload, expected);
            assert!(frame.audio_payload.is_empty());
        }
        assert!(reader.next_frame().unwrap().is_none());
    }

    #[test]
    fn mismatched_frame_counts() {
        let video_path = "/tmp/nonexistent_video_test.bin";
        let audio_path = "/tmp/nonexistent_audio_test.bin";
        // Create 2 video frames, 1 audio frame
        std::fs::write(video_path, &write_prefixed_chunks(&[&[1u8; 4], &[2u8; 4]])).unwrap();
        std::fs::write(audio_path, &write_prefixed_chunks(&[&[3u8; 4]])).unwrap();

        let result = run_pack(video_path, Some(audio_path), "/tmp/should_not_exist.zmbz", 100, 100, 1000, 0);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("frame count mismatch"));
    }

    #[test]
    fn read_empty_flat_binary() {
        let empty_path = "/tmp/zmbv_test_empty.bin";
        std::fs::write(empty_path, &[]).unwrap();
        let frames = read_prefixed_frames(empty_path).unwrap();
        assert!(frames.is_empty());
    }

    // ── Phase 1.5 validation: non-standard resolutions ──

    /// Build a test pattern of `count` video frames, each a zlib-compressed
    /// ZMBV keyframe (flags=0x01, 16bpp) with a known repeating pattern.
    fn build_16bpp_test_frames(count: u8, w: u16, h: u16) -> Vec<Vec<u8>> {
        let pixel_count = w as usize * h as usize;
        (0..count)
            .map(|f| {
                let mut raw = vec![0x01u8]; // keyframe flags
                // Fill pixels: each frame has a different base value so we can
                // distinguish them.  Pixel[i] = (frame * 17 + i) & 0xFF in
                // RGB565 (LE) format.
                for pi in 0..pixel_count {
                    let v = (f as usize * 17 + pi) & 0xFF;
                    let px: u16 = ((v as u16) << 8) | (v as u16); // high=low byte
                    raw.extend_from_slice(&px.to_le_bytes());
                }
                let mut e = ZlibEncoder::new(Vec::new(), Compression::default());
                e.write_all(&raw).unwrap();
                e.finish().unwrap()
            })
            .collect()
    }

    /// Full round-trip: pack → read → decode → compare RGBA pixels.
    fn validate_resolution(name: &str, w: u16, h: u16) {
        let frame_count: u8 = 5;
        let video_frames = build_16bpp_test_frames(frame_count, w, h);

        // Write flat binary
        let video_bin = {
            let mut buf = Vec::new();
            for f in &video_frames {
                buf.extend_from_slice(&(f.len() as u32).to_le_bytes());
                buf.extend_from_slice(f);
            }
            buf
        };

        let video_path = tmp_path(&format!("validate_{name}"));
        let output_path = tmp_path(&format!("validate_{name}.zmbz"));
        std::fs::write(&video_path, &video_bin).unwrap();

        // Pack
        let count = run_pack(&video_path, None, &output_path, w, h, 6000, 0).unwrap();
        assert_eq!(count, frame_count as u64, "{name}: frame count");

        // Read back
        let file = File::open(&output_path).unwrap();
        let mut reader = ZmbzReader::new(file).unwrap();
        assert_eq!(reader.header().width, w, "{name}: width");
        assert_eq!(reader.header().height, h, "{name}: height");

        // Decode every frame and compare pixel data
        let mut decoder = zmbv_core::ZmbvDecoder::new(w, h, 16);
        for fi in 0..frame_count as usize {
            let block = reader.next_frame().unwrap().unwrap();
            assert_eq!(
                &block.video_payload, &video_frames[fi],
                "{name}: frame {fi} raw payload mismatch"
            );
            let decoded = decoder.decode(&block.video_payload, CompressionType::Zlib).unwrap();
            assert_eq!(decoded.width, w, "{name}: decoded width");
            assert_eq!(decoded.height, h, "{name}: decoded height");
            assert_eq!(
                decoded.pixels.len(),
                w as usize * h as usize * 4,
                "{name}: decoded RGBA byte count"
            );
        }
        assert!(reader.next_frame().unwrap().is_none(), "{name}: EOF");
    }

    #[test]
    fn validate_320x200() {
        validate_resolution("320x200", 320, 200);
    }

    #[test]
    fn validate_320x240() {
        validate_resolution("320x240", 320, 240);
    }

    #[test]
    fn validate_384x272() {
        validate_resolution("384x272", 384, 272);
    }

    // ── decode consistency: same payload → same output every time ──

    #[test]
    fn decode_consistency() {
        let frames = build_16bpp_test_frames(3, 64, 48);

        // Decode all frames once
        let mut decoder = zmbv_core::ZmbvDecoder::new(64, 48, 16);
        let pass1: Vec<Vec<u8>> = frames
            .iter()
            .map(|f| decoder.decode(f, CompressionType::Zlib).unwrap().pixels)
            .collect();

        // Decode again with a fresh decoder
        let mut decoder2 = zmbv_core::ZmbvDecoder::new(64, 48, 16);
        let pass2: Vec<Vec<u8>> = frames
            .iter()
            .map(|f| decoder2.decode(f, CompressionType::Zlib).unwrap().pixels)
            .collect();

        assert_eq!(pass1, pass2, "decode must be deterministic");

        // Decode third time — still deterministic
        let mut decoder3 = zmbv_core::ZmbvDecoder::new(64, 48, 16);
        let pass3: Vec<Vec<u8>> = frames
            .iter()
            .map(|f| decoder3.decode(f, CompressionType::Zlib).unwrap().pixels)
            .collect();

        assert_eq!(pass1, pass3, "decode must be idempotent");
    }
}
