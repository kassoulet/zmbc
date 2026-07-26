//! Headless smoke-test backdoor — decode up to `N` frames from a `.zmbc`
//! file without initializing eframe/egui or opening a window.
//!
//! Activated by the env var `ZMBC_PLAYER_HEADLESS_FRAMES=<N>`.
//!
//! * `N > 0` — decode at most `N` frames, then exit successfully.
//! * `N = 0` — decode every frame in the file.
//!
//! This lets CI run a lightweight end-to-end decode check on a real
//! `.zmbc` artifact without needing a display server.

use std::fs::File;
use std::path::Path;

use zmbc_core::{decompress, ContainerBlock, GopStreamDecoder, SeekableZmbcReader, ZmbzDecoder};

/// Outcome of the [`try_headless_smoke`] dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SmokeOutcome {
    /// Backdoor ran and the smoke decode completed — caller should exit.
    Handled,
    /// Env-var not set or empty — caller should fall through to the
    /// regular `PlayerApp` eframe path.
    NotApplicable,
}

/// Probe `ZMBC_PLAYER_HEADLESS_FRAMES`. If set, decode up to that many
/// frames of the `.zmbc` supplied as argv[1] and exit before eframe
/// takes over. Missing-argv is consumed internally with exit code 2
/// (matching the screenshot backdoor convention).
///
/// Errors are plain `String`s carrying decode / IO failures.
pub(crate) fn try_headless_smoke(args: &[String]) -> Result<SmokeOutcome, String> {
    let mode = match std::env::var("ZMBC_PLAYER_HEADLESS_FRAMES") {
        Ok(m) if !m.is_empty() => m,
        _ => return Ok(SmokeOutcome::NotApplicable),
    };

    if args.len() < 2 {
        eprintln!("ZMBC_PLAYER_HEADLESS_FRAMES requires: zmbc-player <file.zmbc>");
        std::process::exit(2);
    }

    let max_frames: u64 = mode
        .parse()
        .map_err(|e| format!("invalid ZMBC_PLAYER_HEADLESS_FRAMES value '{mode}': {e}"))?;

    let input = Path::new(&args[1]);
    let (decoded, total) = smoke_decode(input, max_frames)?;

    eprintln!("headless smoke: decoded {decoded}/{total} frames OK");
    Ok(SmokeOutcome::Handled)
}

/// Decode up to `max_frames` frames (0 = all) of `input.zmbc`. Returns
/// the number of frames actually decoded plus the total frame count
/// from the header.
///
/// The implementation intentionally mirrors the screenshot backdoor:
/// Frame blocks feed the persistent delta decoder, GOP blocks are
/// self-contained and recreate the decoder with the per-GOP dimensions.
pub(crate) fn smoke_decode(input: &Path, max_frames: u64) -> Result<(u64, u64), String> {
    let file = File::open(input).map_err(|e| format!("open {input:?}: {e}"))?;
    let mut reader = SeekableZmbcReader::new(file).map_err(|e| format!("read {input:?}: {e}"))?;
    let header = reader.header().clone();

    // Lazily initialize the decoder and track its dimensions so that
    // delta state is preserved across consecutive legacy Frame blocks
    // while every GOP still gets a fresh decoder sized to its own
    // resolution.
    let mut decoder: Option<ZmbzDecoder> = None;
    let mut decoded: u64 = 0;

    while let Some(block) = reader.next_frame().map_err(|e| format!("walk: {e}"))? {
        if max_frames > 0 && decoded >= max_frames {
            break;
        }

        match block {
            ContainerBlock::Frame(f) => {
                let dec = decoder.get_or_insert_with(|| {
                    ZmbzDecoder::new_with_pixel_format(
                        header.width,
                        header.height,
                        header.pixel_format,
                    )
                });
                dec.decode(&f.video_payload, header.compression)
                    .map_err(|e| format!("decode frame {decoded}: {e}"))?;
                decoded += 1;
            }
            ContainerBlock::Gop(g) => {
                let mut dec = ZmbzDecoder::new_with_pixel_format(
                    g.gop_width,
                    g.gop_height,
                    header.pixel_format,
                );
                let data = decompress(
                    &g.video.gop_video_payload,
                    header.compression,
                    g.video.gop_video_uncompressed as usize,
                )
                .map_err(|e| format!("decompress GOP at frame {decoded}: {e}"))?;
                let n_minus_one = (g.frame_count as u32).saturating_sub(1);
                let mut stream = GopStreamDecoder::new(
                    &mut dec,
                    &data,
                    g.video.keyframe_decompressed,
                    n_minus_one,
                );
                loop {
                    match stream.try_next() {
                        Ok(Some(_df)) => {
                            decoded += 1;
                            if max_frames > 0 && decoded >= max_frames {
                                break;
                            }
                        }
                        Ok(None) => break,
                        Err(e) => {
                            return Err(format!("decode GOP at frame {decoded}: {e}"));
                        }
                    }
                }
                // GOPs are self-contained; do not keep a GOP-sized decoder
                // around for subsequent legacy Frame blocks. A following
                // Frame block will lazily create a header-sized decoder.
                decoder = None;
            }
            _ => {
                return Err(
                    "unknown ContainerBlock variant — file may be from a newer format version"
                        .to_string(),
                );
            }
        }
    }

    Ok((decoded, header.frame_count as u64))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::NamedTempFile;
    use zmbc_core::{
        chunk::{write_chunk, CHUNK_HEADER_SIZE},
        AudioCodec, CompressionType, Framerate, GopAudioStream, GopBlock, GopVideoStream,
        HeaderFlags, PixelFormat, ZmbzEncoder, ZmbzHeader,
    };

    /// Encode a synthetic GOP of `k` frames at `w×h` in RGB565 / zlib.
    fn encode_gop(k: u16, w: u16, h: u16) -> GopBlock {
        let n = (w as u32 * h as u32) as usize;
        let mut frames = Vec::with_capacity(k as usize);
        for i in 0..k {
            let frame: Vec<u8> = (0..n)
                .flat_map(|px| {
                    let v = ((px + i as usize) & 0xFF) as u16;
                    let px_val: u16 = ((v & 0x1F) << 11) | ((v & 0x3F) << 5) | (v & 0x1F);
                    px_val.to_le_bytes()
                })
                .collect();
            frames.push(frame);
        }
        let refs: Vec<&[u8]> = frames.iter().map(|f| f.as_slice()).collect();
        let mut enc = ZmbzEncoder::new(w, h, PixelFormat::Rgb565, CompressionType::Zlib);
        let video: GopVideoStream = enc.encode_gop_atomic_video(&refs, None).unwrap();
        GopBlock::with_audio(k, video, GopAudioStream::default(), w, h, 0xFF)
    }

    /// Write a minimal chunked `.zmbc` file containing the provided GOPs.
    fn write_test_zmbc(path: &std::path::Path, width: u16, height: u16, gops: &[GopBlock]) {
        let total_frames: u32 = gops.iter().map(|g| g.frame_count as u32).sum();
        let header = ZmbzHeader {
            width,
            height,
            pixel_format: PixelFormat::Rgb565,
            compression: CompressionType::Zlib,
            audio_codec: AudioCodec::None,
            audio_channels: 0,
            audio_sample_rate: 0,
            framerate: Framerate { num: 60, den: 1 },
            frame_count: total_frames,
            flags: HeaderFlags::FOOTER_PRESENT,
            audio_bits_per_sample: 0,
            display_aspect_ratio: 0x00,
        };

        let mut buf = Vec::new();

        // ZMBC chunk: header content is the 36-byte header minus the
        // 4-byte magic (the reader prepends the magic itself).
        let mut full_header = Vec::new();
        header.write(&mut full_header).unwrap();
        assert_eq!(full_header.len(), 36);
        write_chunk(&mut buf, b"ZMBC", &full_header[4..]).unwrap();

        // GOP chunks.
        let mut gop_bytes = Vec::with_capacity(gops.len());
        for g in gops {
            let mut gb = Vec::new();
            g.write(&mut gb).unwrap();
            gop_bytes.push(gb);
        }
        for gb in &gop_bytes {
            write_chunk(&mut buf, b"GOP\0", gb).unwrap();
        }

        // ZIDX chunk: per-GOP on-disk sizes + sentinel.
        let mut index_content = Vec::new();
        for gb in &gop_bytes {
            let size = (CHUNK_HEADER_SIZE + gb.len()) as u32;
            index_content.extend_from_slice(&size.to_le_bytes());
        }
        index_content.extend_from_slice(b"ZMBC");
        write_chunk(&mut buf, b"ZIDX", &index_content).unwrap();

        std::fs::write(path, &buf).unwrap();
    }

    #[test]
    fn smoke_decodes_all_frames_when_max_is_zero() {
        let file = NamedTempFile::new().unwrap();
        let gops = vec![encode_gop(3, 8, 8), encode_gop(4, 8, 8)];
        write_test_zmbc(file.path(), 8, 8, &gops);

        let (decoded, _total) = smoke_decode(file.path(), 0).unwrap();
        assert_eq!(decoded, 7);
    }

    #[test]
    fn smoke_decodes_requested_frame_count() {
        let file = NamedTempFile::new().unwrap();
        let gops = vec![encode_gop(3, 8, 8), encode_gop(4, 8, 8)];
        write_test_zmbc(file.path(), 8, 8, &gops);

        assert_eq!(smoke_decode(file.path(), 2).unwrap().0, 2);
        assert_eq!(smoke_decode(file.path(), 3).unwrap().0, 3);
        assert_eq!(smoke_decode(file.path(), 5).unwrap().0, 5);
        assert_eq!(smoke_decode(file.path(), 7).unwrap().0, 7);
    }

    #[test]
    fn smoke_handles_multi_resolution_gops() {
        let file = NamedTempFile::new().unwrap();
        let gops = vec![encode_gop(2, 8, 8), encode_gop(3, 16, 16)];
        // Header reports the maximum dimensions.
        write_test_zmbc(file.path(), 16, 16, &gops);

        let (decoded, _total) = smoke_decode(file.path(), 0).unwrap();
        assert_eq!(decoded, 5);
    }
}
