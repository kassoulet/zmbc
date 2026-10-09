//! Writes small valid seed inputs to `seeds/<target>/` (gitignored), so no
//! binaries are committed: the conformance vectors, synthesized `.zmbc` files
//! covering each audio codec, zlib, per-GOP pixel formats and a META chunk,
//! and the first frames of the pal8 ZMBV AVI fixture (as AVI and as raw
//! zmbv chunks).
//!
//!     cargo run --example gen_seeds   # from crates/zmbc-core/fuzz

use std::{fs, io::Cursor, path::Path};
use zmbc_avi::avi::AviReader;
use zmbc_core::{
    gop_sample_span, split_opus_packets, write_chunk, AudioCodec, CompressionType, ContainerBlock,
    Framerate, GopAudioStream, GopBlock, GopOpusPackets, GopTimeAudio, HeaderFlags, PixelFormat,
    SeekableZmbcReader, ZmbcHeader, ZmbzEncoder, CHUNK_HEADER_SIZE, PAR_SQUARE,
};

const W: u16 = 13; // not a block multiple: exercises edge blocks
const H: u16 = 11;
const FPS: Framerate = Framerate {
    num: 70_086,
    den: 1000,
};

fn main() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let out = |target: &str, name: &str, bytes: &[u8]| {
        let dir = root.join("seeds").join(target);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(name), bytes).unwrap();
    };

    for e in fs::read_dir(root.join("../tests/vectors")).unwrap() {
        let p = e.unwrap().path();
        if p.extension().is_some_and(|x| x == "zmbc") {
            let name = p.file_name().unwrap().to_str().unwrap();
            out("fuzz_decode_file", name, &fs::read(&p).unwrap());
        }
    }
    let (zstd, zlib) = (CompressionType::Zstd, CompressionType::Zlib);
    for (name, codec, comp, per_gop_pf) in [
        ("flac_zstd.zmbc", AudioCodec::Flac, zstd, false),
        ("opus_zstd.zmbc", AudioCodec::Opus, zstd, false),
        ("pcm_zlib.zmbc", AudioCodec::Pcm, zlib, false),
        ("per_gop_pf.zmbc", AudioCodec::None, zstd, true),
    ] {
        out("fuzz_decode_file", name, &build(codec, comp, per_gop_pf));
    }

    let avi_path =
        root.join("../../zmbc-encoder/test-fixtures/generated/pal8_zmbv_native_fixture.avi");
    let avi = fs::read(avi_path).unwrap();
    // Keyframe + 3 deltas only: every extra frame costs a full decode per
    // exec. The truncated `movi` just ends early (next_chunk → None).
    let (mut reader, info, _) = AviReader::open(Cursor::new(&avi)).unwrap();
    let mut end = avi.windows(4).position(|w| w == b"movi").unwrap() + 4;
    // fuzz_zmbv layout: [w-1 u16][h-1 u16] then [len u16][chunk]...
    let mut zmbv = [
        (info.width - 1).to_le_bytes(),
        (info.height - 1).to_le_bytes(),
    ]
    .concat();
    for _ in 0..4 {
        let (_, chunk) = reader.next_chunk().unwrap().unwrap();
        end += 8 + chunk.len() + chunk.len() % 2;
        zmbv.extend_from_slice(&u16::try_from(chunk.len()).unwrap().to_le_bytes());
        zmbv.extend_from_slice(&chunk);
    }
    out("fuzz_avi", "pal8_zmbv_native_fixture.avi", &avi[..end]);
    out("fuzz_zmbv", "pal8_zmbv_native_fixture", &zmbv);
}

/// Two 3-frame GOPs at 13×11, at-start index layout (ZMBC | ZIDX | GOP… | META).
fn build(codec: AudioCodec, comp: CompressionType, per_gop_pf: bool) -> Vec<u8> {
    let (channels, rate, bits) = match codec {
        AudioCodec::None => (0, 0, 0),
        AudioCodec::Opus => (2, 48_000, 16),
        _ => (2, 8_000, 16),
    };
    let opus = codec == AudioCodec::Opus;
    let (k, gops) = (3u16, 2u32);
    let mut blocks = Vec::new();
    for gop in 0..gops {
        // per-GOP pixel format: a pal8 GOP inside an XRGB8888 header.
        let pf = if per_gop_pf && gop == 0 {
            PixelFormat::Pal8
        } else if per_gop_pf {
            PixelFormat::Xrgb8888
        } else {
            PixelFormat::Rgb565
        };
        let n = usize::from(W) * usize::from(H) * pf.bpp_bytes();
        let frames: Vec<Vec<u8>> = (0..k)
            .map(|f| {
                (0..n)
                    .map(|i| (i * 7 + usize::from(f) * 31) as u8)
                    .collect()
            })
            .collect();
        let refs: Vec<&[u8]> = frames.iter().map(Vec::as_slice).collect();
        let palette = [0x55u8; 768];
        let video = ZmbzEncoder::new(W, H, pf, comp)
            .encode_gop_atomic_video(&refs, (pf == PixelFormat::Pal8).then_some(&palette))
            .unwrap();

        let start = gop * u32::from(k);
        let span = gop_sample_span(start.into(), k, FPS, rate);
        let (payload, table) = match codec {
            AudioCodec::None => (Vec::new(), None),
            AudioCodec::Flac => ([&b"fLaC"[..], &[0x22; 60]].concat(), None),
            AudioCodec::Pcm => (vec![0x11; span * 2 * 2], None),
            AudioCodec::Opus => {
                let pre_skip = 312;
                let count = GopOpusPackets::packets_for_span(span, pre_skip);
                let table = GopOpusPackets {
                    pre_skip,
                    gop_audio_samples: span as u32,
                    packet_lens: vec![3; count],
                };
                (vec![0xFC; count * 3], Some(table))
            }
        };
        let audio = GopAudioStream {
            gop_audio_compressed: payload.len() as u32,
            gop_audio_uncompressed: payload.len() as u32,
            gop_audio_payload: payload,
        };
        let time_audio = opus.then_some(GopTimeAudio {
            gop_framerate_num: FPS.num,
            gop_framerate_den: FPS.den,
            gop_audio_codec: codec.into(),
            gop_audio_channels: channels,
            gop_audio_sample_rate: rate,
            gop_audio_bits_per_sample: bits,
        });
        let block = GopBlock::with_audio(k, video, audio, W, H, 0xFF)
            .with_time_audio(time_audio)
            .with_opus_packets(table)
            .with_per_gop_pixel_format(per_gop_pf.then_some(pf.into()));
        let mut bytes = Vec::new();
        block.write(&mut bytes).unwrap();
        blocks.push(bytes);
    }

    let header = ZmbcHeader {
        width: W,
        height: H,
        pixel_format: if per_gop_pf {
            PixelFormat::Xrgb8888
        } else {
            PixelFormat::Rgb565
        },
        compression: comp,
        audio_codec: codec,
        audio_channels: channels,
        audio_sample_rate: rate,
        audio_bits_per_sample: bits,
        framerate: FPS,
        frame_count: gops * u32::from(k),
        flags: HeaderFlags::EMPTY
            .with_audio_payload_raw(codec != AudioCodec::None)
            .with_per_gop_audio(opus)
            .with_per_gop_pixel_format(per_gop_pf),
        display_aspect_ratio: PAR_SQUARE,
        gop_count: gops,
    };
    let mut header_bytes = Vec::new();
    header.write(&mut header_bytes).unwrap();
    let mut buf = Vec::new();
    write_chunk(&mut buf, b"ZMBC", &header_bytes[4..]).unwrap();
    let mut zidx = gops.to_le_bytes().to_vec();
    for b in &blocks {
        zidx.extend_from_slice(&((CHUNK_HEADER_SIZE + b.len()) as u32).to_le_bytes());
        zidx.push(k as u8);
    }
    write_chunk(&mut buf, b"ZIDX", &zidx).unwrap();
    for b in &blocks {
        write_chunk(&mut buf, b"GOP\0", b).unwrap();
    }
    write_chunk(&mut buf, b"META", b"title=seed\0author=fuzz").unwrap();

    // A seed the decoder rejects only teaches the fuzzer an error path.
    let mut r = SeekableZmbcReader::new(Cursor::new(&buf)).unwrap();
    while let Some(ContainerBlock::Gop(g)) = r.next_frame().unwrap() {
        if let Some(t) = &g.opus_packets {
            split_opus_packets(&g.audio.gop_audio_payload, t).unwrap();
        }
    }
    r.seek_to_frame(u64::from(header.frame_count) - 1).unwrap();
    buf
}
