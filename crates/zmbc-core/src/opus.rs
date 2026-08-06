//! Shared §6.35 Opus packet-table handling.
//!
//! The two shipping decoders cannot share their *decode call*: `zmbc-decoder-wasm`
//! uses the pure-Rust `opus-decoder` crate (libopus is C, so it cannot go in a
//! wasm build) and `zmbc-player` uses libopus via `opus`. `zmbc-core` must stay
//! wasm-safe, so it hosts neither.
//!
//! What it does host is everything *around* the decode — the table validation
//! and the trim arithmetic. That is where this format's bugs have actually
//! lived: the defect `1c4e80b` fixed was dropping `pre_skip` per packet instead
//! of once, and `OPUS.md` F5 was two sides disagreeing about which framerate
//! sizes a GOP. Both are arithmetic, not codec, and both were duplicated.
//!
//! The `zmbc-encoder` e2e test deliberately keeps its own independent copy —
//! an oracle that shares code with the implementation cannot disagree with it.
//! See `OPUS-REVIEW.md` R3.

use crate::gop_block::GopOpusPackets;
use crate::header::Framerate;

/// Exact number of audio samples per channel a GOP's frames span, from the R.8
/// floor math at the GOP's **absolute** start frame.
///
/// Absolute, not GOP-relative: `floor` is non-linear, so
/// `cumulative_samples(k)` is not `cumulative_samples(start + k) −
/// cumulative_samples(start)` in general. The fractional carry at the GOP's
/// position in the file matters, and getting it wrong drifts against the
/// player's timeline.
pub fn gop_sample_span(
    gop_start_frame: u64,
    frame_count: u16,
    fr: Framerate,
    sample_rate: u32,
) -> usize {
    let start = crate::cumulative_samples(gop_start_frame as usize, fr, sample_rate);
    let end = crate::cumulative_samples(
        gop_start_frame as usize + frame_count as usize,
        fr,
        sample_rate,
    );
    end.saturating_sub(start)
}

/// Split a GOP's payload into its raw Opus packets, validating the table.
///
/// Every failure mode here is a corrupt or hand-built table, and each one is
/// rejected rather than allowed to misalign the decode:
///
/// * `packet_count` disagreeing with `ceil(gop_audio_samples / 960)` — the
///   count is fully determined by the sample count, so a mismatch is bogus.
/// * a length running past the end of the payload.
/// * lengths that do not consume the payload exactly (an under-read means the
///   table and the payload disagree about how many packets there are).
/// * a zero-length packet: the encoder's contract is one non-empty packet per
///   slot, so this would silently shift every later packet.
pub fn split_opus_packets<'a>(
    payload: &'a [u8],
    table: &GopOpusPackets,
) -> Result<Vec<&'a [u8]>, String> {
    let expected = GopOpusPackets::packets_for_samples(table.gop_audio_samples as usize);
    if table.packet_lens.len() != expected {
        return Err(format!(
            "Opus packet table: {} packets for {} samples (expected {expected})",
            table.packet_lens.len(),
            table.gop_audio_samples
        ));
    }
    let mut out = Vec::with_capacity(table.packet_lens.len());
    let mut pos = 0usize;
    for (i, &len) in table.packet_lens.iter().enumerate() {
        let end = pos + len as usize;
        if end > payload.len() {
            return Err(format!(
                "Opus packet table overruns payload at packet {i} ({end} > {})",
                payload.len()
            ));
        }
        if len == 0 {
            return Err(format!("Opus packet table: zero-length packet at {i}"));
        }
        out.push(&payload[pos..end]);
        pos = end;
    }
    if pos != payload.len() {
        return Err(format!(
            "Opus packet table under-reads payload: {pos} of {} bytes",
            payload.len()
        ));
    }
    Ok(out)
}

/// Per-frame slice offsets within a GOP's continuous PCM, in **interleaved**
/// sample units (already × channels).
///
/// Packets carry no frame-boundary information — they are a fixed 20 ms each,
/// unrelated to the video framerate — so per-frame boundaries are R.8 floor math
/// over the decoded stream, exactly as they are for FLAC. Offsets advance by
/// each frame's *own* count.
///
/// That last point is the whole of it: advancing by the packet's decoded length
/// instead was correct only while packets *were* frames. At 70.086 fps a frame
/// spans ~685 samples against a 960-sample packet, so doing it per packet reads
/// every frame progressively later and truncates the output to the packet count.
///
/// Spans are exact and unclamped; the caller decides its own tail policy (pad a
/// short final frame with silence, or let the last frame absorb a residual).
pub fn gop_frame_spans(
    gop_start_frame: u64,
    frame_count: u16,
    fr: Framerate,
    sample_rate: u32,
    channels: usize,
) -> Vec<(usize, usize)> {
    let base = crate::cumulative_samples(gop_start_frame as usize, fr, sample_rate);
    (0..frame_count as usize)
        .map(|f| {
            let s = crate::cumulative_samples(gop_start_frame as usize + f, fr, sample_rate);
            let e = crate::cumulative_samples(gop_start_frame as usize + f + 1, fr, sample_rate);
            ((s - base) * channels, (e - base) * channels)
        })
        .collect()
}

/// Where a GOP's real audio sits inside the concatenated decoded stream.
///
/// Both values are in **interleaved** sample units (already × channels), which
/// is how every decoder indexes its accumulation buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpusTrim {
    /// Samples to discard from the head of the accumulated stream — the
    /// encoder's lookahead, dropped **once**. Opus is stream-delayed: content
    /// bleeds across packet boundaries, so trimming per packet misaligns
    /// everything after the first (the `1c4e80b` defect).
    pub drop: usize,
    /// Exact length to end up with: truncate a padded tail, zero-pad a short
    /// one. The GOP must fill its slot on the playback timeline either way, or
    /// the next GOP starts late.
    pub want: usize,
}

/// Trim offsets for a GOP, in interleaved samples.
pub fn opus_trim(table: &GopOpusPackets, channels: usize) -> OpusTrim {
    OpusTrim {
        drop: table.pre_skip as usize * channels,
        want: table.gop_audio_samples as usize * channels,
    }
}

/// Check the table's declared sample count against the R.8 span of the GOP's
/// frames, which is the slot the player schedules for it.
///
/// `gop_audio_samples` drives decoding, so a decoder needs no framerate math —
/// but if the file's count and the timeline's expectation disagree, the decoded
/// buffer cannot fill its slot and the boundary gains a hole or an overlap.
/// That is the defect class `OPUS.md` investigated, so it is checked rather
/// than assumed.
pub fn check_gop_sample_count(
    table: &GopOpusPackets,
    gop_start_frame: u64,
    frame_count: u16,
    fr: Framerate,
    sample_rate: u32,
) -> Result<(), String> {
    let expected = gop_sample_span(gop_start_frame, frame_count, fr, sample_rate);
    if table.gop_audio_samples as usize != expected {
        return Err(format!(
            "GOP audio sample count {} disagrees with the R.8 expectation {expected} for \
             frames {}..{}",
            table.gop_audio_samples,
            gop_start_frame,
            gop_start_frame + frame_count as u64
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(samples: u32, lens: Vec<u16>) -> GopOpusPackets {
        GopOpusPackets {
            pre_skip: 312,
            gop_audio_samples: samples,
            packet_lens: lens,
        }
    }

    #[test]
    fn splits_a_well_formed_table() {
        // 2500 samples spans ceil(2500/960) = 3 packets.
        let t = table(2500, vec![2, 3, 4]);
        let payload = [1u8, 2, 3, 4, 5, 6, 7, 8, 9];
        let packets = split_opus_packets(&payload, &t).expect("valid");
        assert_eq!(packets.len(), 3);
        assert_eq!(packets[0], &[1, 2]);
        assert_eq!(packets[1], &[3, 4, 5]);
        assert_eq!(packets[2], &[6, 7, 8, 9]);
    }

    #[test]
    fn rejects_a_count_that_contradicts_the_sample_count() {
        let e = split_opus_packets(&[1, 2, 3], &table(2500, vec![1, 2])).expect_err("2 != 3");
        assert!(e.contains("expected 3"), "got: {e}");
    }

    #[test]
    fn rejects_overrun_underread_and_zero_length() {
        let e = split_opus_packets(&[1, 2], &table(960, vec![9])).expect_err("overrun");
        assert!(e.contains("overruns"), "got: {e}");

        let e = split_opus_packets(&[1, 2, 3], &table(960, vec![2])).expect_err("under-read");
        assert!(e.contains("under-reads"), "got: {e}");

        let e = split_opus_packets(&[1, 2, 3], &table(1920, vec![0, 3])).expect_err("zero-length");
        assert!(e.contains("zero-length"), "got: {e}");
    }

    #[test]
    fn trim_is_in_interleaved_units() {
        let t = table(1000, vec![1, 2]);
        assert_eq!(
            opus_trim(&t, 2),
            OpusTrim {
                drop: 624,
                want: 2000
            }
        );
        assert_eq!(
            opus_trim(&t, 1),
            OpusTrim {
                drop: 312,
                want: 1000
            }
        );
    }

    #[test]
    fn span_uses_the_absolute_start_frame() {
        // 29.97 fps at 48 kHz: 1601.6 samples/frame, so where a GOP starts
        // decides where the floor lands.
        let fr = Framerate {
            num: 30_000,
            den: 1001,
        };
        assert_eq!(gop_sample_span(0, 1, fr, 48_000), 1601);
        assert_eq!(gop_sample_span(1, 1, fr, 48_000), 1602);
        // Spans tile the timeline exactly — no accumulated drift.
        let total: usize = (0..10).map(|f| gop_sample_span(f, 1, fr, 48_000)).sum();
        assert_eq!(total, crate::cumulative_samples(10, fr, 48_000));
    }

    #[test]
    fn frame_spans_tile_the_gop_contiguously() {
        // 70.086 fps at 48 kHz: ~685 samples/frame, deliberately not a packet
        // multiple.
        let fr = Framerate {
            num: 1_095_103,
            den: 15_625,
        };
        let spans = gop_frame_spans(0, 10, fr, 48_000, 2);
        assert_eq!(spans.len(), 10);
        assert_eq!(spans[0].0, 0);
        // Contiguous: each frame starts where the previous ended.
        for w in spans.windows(2) {
            assert_eq!(w[0].1, w[1].0);
        }
        // And they tile the GOP's whole span exactly.
        assert_eq!(spans[9].1, gop_sample_span(0, 10, fr, 48_000) * 2);
        // Consecutive frames really do differ in length — the reason the
        // cumulative form is required.
        assert_ne!(spans[0].1 - spans[0].0, spans[1].1 - spans[1].0);
    }

    #[test]
    fn frame_spans_respect_the_absolute_start_frame() {
        let fr = Framerate {
            num: 30_000,
            den: 1001,
        };
        let a = gop_frame_spans(0, 2, fr, 48_000, 1);
        let b = gop_frame_spans(1, 2, fr, 48_000, 1);
        // Both start at 0 (GOP-relative) but carry different lengths, because
        // the floor lands differently at each absolute position.
        assert_eq!(a[0].0, 0);
        assert_eq!(b[0].0, 0);
        assert_ne!(a[0].1, b[0].1);
    }

    #[test]
    fn sample_count_check_accepts_the_r8_span_and_rejects_anything_else() {
        let fr = Framerate { num: 30, den: 1 };
        // 30 fps at 48 kHz = 1600 samples/frame, so 3 frames = 4800.
        check_gop_sample_count(&table(4800, vec![]), 0, 3, fr, 48_000).expect("exact span");
        let e = check_gop_sample_count(&table(4801, vec![]), 0, 3, fr, 48_000)
            .expect_err("off by one must be caught");
        assert!(e.contains("R.8 expectation"), "got: {e}");
    }

    #[test]
    fn packet_count_follows_the_sample_count() {
        assert_eq!(GopOpusPackets::packets_for_samples(0), 0);
        assert_eq!(GopOpusPackets::packets_for_samples(1), 1);
        assert_eq!(
            GopOpusPackets::packets_for_samples(crate::OPUS_PACKET_SAMPLES_48K),
            1
        );
        assert_eq!(
            GopOpusPackets::packets_for_samples(crate::OPUS_PACKET_SAMPLES_48K + 1),
            2
        );
    }
}
