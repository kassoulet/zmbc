#![no_main]
//! Whole-file decode: header → ZIDX → every GOP → every frame and its audio,
//! then `seek_to_frame`. Drives the same zmbc-core calls as `verify` / `pack`
//! / `thumbgrid` and the wasm decoder's streaming path (`decompress_gop_video`,
//! `GopStream`), so an attacker-sized allocation anywhere in them trips
//! `-rss_limit_mb`.

use libfuzzer_sys::fuzz_target;
use std::io::Cursor;
use zmbc_core::{
    compute_chunk_crc, compute_pcm_frame_offsets, decompress, decompress_audio, decompress_prefix,
    fit_gop_span, gop_frame_spans, max_gop_video_uncompressed, read_metadata, split_opus_packets,
    AudioCodec, ContainerBlock, GopBlock, GopStreamDecoder, PixelFormat, SeekableZmbcReader,
    ZmbcHeader, ZmbzDecoder, CHUNK_HEADER_SIZE,
};

/// The wasm decoder's per-GOP ceiling (`MAX_GOP_BYTES` in decoder.rs).
const MAX_GOP_BYTES: u64 = 1 << 30;

fuzz_target!(|data: &[u8]| {
    let data = fix_chunk_crcs(data);
    let Ok(mut reader) = SeekableZmbcReader::new(Cursor::new(&data)) else {
        return;
    };
    let h = reader.header().clone();
    let mut start = 0u32;
    while let Ok(Some(ContainerBlock::Gop(g))) = reader.next_frame() {
        video(&h, &g);
        audio(&h, &g, start);
        start = start.saturating_add(g.frame_count.into());
    }
    for t in [0, h.frame_count / 2, h.frame_count.saturating_sub(1)] {
        let _ = reader.seek_to_frame(t.into());
    }
});

/// Rewrite every chunk's CRC-32C so mutations reach the parsers behind it
/// (an attacker recomputes CRCs too), parsing META chunks on the way.
fn fix_chunk_crcs(data: &[u8]) -> Vec<u8> {
    let mut out = data.to_vec();
    if !ZmbcHeader::is_chunked(data) {
        return out;
    }
    let mut pos = 0;
    while pos + CHUNK_HEADER_SIZE <= out.len() {
        let len = u32::from_le_bytes(out[pos + 4..pos + 8].try_into().unwrap()) as usize;
        let body = pos + CHUNK_HEADER_SIZE;
        let Some(end) = body.checked_add(len).filter(|&e| e <= out.len()) else {
            break;
        };
        if &out[pos..pos + 4] == b"META" {
            let _ = read_metadata(&out[body..end]);
        }
        let crc = compute_chunk_crc(&out[body..end]);
        out[pos + 8..body].copy_from_slice(&crc.to_le_bytes());
        pos = end;
    }
    out
}

fn video(h: &ZmbcHeader, g: &GopBlock) {
    let pf = g
        .gop_pixel_format
        .and_then(|b| PixelFormat::try_from(b).ok())
        .unwrap_or(h.pixel_format);
    let v = &g.video;
    let new_decoder = || ZmbzDecoder::new_with_pixel_format(g.gop_width, g.gop_height, pf);

    // Keyframe early-stop (thumbgrid).
    if let Ok(prefix) = decompress_prefix(
        &v.gop_video_payload,
        h.compression,
        v.keyframe_decompressed as usize,
    ) {
        let mut dec = new_decoder();
        let _ = GopStreamDecoder::new(&mut dec, &prefix, prefix.len() as u32, 0).try_next();
    }

    // Whole GOP, two frames per batch through `resume` (wasm `GopStream`).
    let declared = u64::from(v.gop_video_uncompressed);
    let bound = max_gop_video_uncompressed(g.gop_width, g.gop_height, 4, g.frame_count.into());
    if declared > bound.min(MAX_GOP_BYTES) {
        return;
    }
    let Ok(body) = decompress(&v.gop_video_payload, h.compression, declared as usize) else {
        return;
    };
    let kd = v.keyframe_decompressed;
    let mut dec = new_decoder();
    let mut pos = None;
    loop {
        let mut s = match pos {
            None => GopStreamDecoder::new(
                &mut dec,
                &body,
                kd,
                u32::from(g.frame_count).saturating_sub(1),
            ),
            Some((cursor, left)) => GopStreamDecoder::resume(&mut dec, &body, kd, cursor, left),
        };
        if !matches!(s.try_next(), Ok(Some(_))) || !matches!(s.try_next(), Ok(Some(_))) {
            return;
        }
        pos = Some(s.position());
    }
}

fn audio(h: &ZmbcHeader, g: &GopBlock, start: u32) {
    let a = &g.audio;
    if h.audio_codec == AudioCodec::None || a.gop_audio_payload.is_empty() {
        return;
    }
    let cap = h.gop_audio_cap(start, g.frame_count, a.gop_audio_uncompressed);
    let raw = h.flags.has_audio_payload_raw();
    let Ok(pcm) = decompress_audio(&a.gop_audio_payload, h.compression, raw, cap) else {
        return;
    };
    let ch = usize::from(h.audio_channels);
    match &g.opus_packets {
        // player / pack Opus path.
        Some(table) => {
            let _ = split_opus_packets(&pcm, table);
            let fit = fit_gop_span(table, start.into(), g.frame_count, h.framerate, 48_000);
            let _ = fit.trim(table, ch);
            let _ = gop_frame_spans(start.into(), g.frame_count, h.framerate, 48_000, ch);
        }
        // pack's rational-framerate split of decoded PCM (the FLAC decode lives in
        // zmbc-encoder; ≥ 1 byte per sample, so bytes bound the count).
        None => {
            let _ = compute_pcm_frame_offsets(pcm.len() / ch, h.framerate, h.audio_sample_rate);
        }
    }
}
