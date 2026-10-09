//! Shared Opus packet-table handling.
//!
//! The two shipping decoders cannot share their *decode call*: `zmbc-decoder-wasm`
//! does not decode Opus at all — it hands raw packets to the browser's WebCodecs
//! `AudioDecoder` (libopus is C, so it cannot go in a wasm build, and the
//! pure-Rust `opus-decoder` fallback was dropped after measuring
//! 0.76× real-time). `zmbc-player` uses libopus via `opus`. `zmbc-core` must
//! stay wasm-safe, so it hosts neither.
//!
//! What it does host is everything *around* the decode — the table validation
//! and the trim arithmetic. That is where this format's bugs have actually
//! lived: the defect `1c4e80b` fixed was dropping `pre_skip` per packet instead
//! of once, and another was two sides disagreeing about which framerate
//! sizes a GOP. Both are arithmetic, not codec, and both were duplicated.
//!
//! The `zmbc-encoder` e2e test deliberately keeps its own independent copy —
//! an oracle that shares code with the implementation cannot disagree with it.

use crate::gop_block::GopOpusPackets;
use crate::header::Framerate;

/// Exact number of audio samples per channel a GOP's frames span, from the
/// rational-framerate floor math at the GOP's **absolute** start frame.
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
/// * `packet_count` matching neither the current count nor the legacy one —
///   the count is fully determined by `gop_audio_samples` and `pre_skip`
///   (see [`GopOpusPackets::accepts_packet_count`]), so anything else is bogus.
/// * a length running past the end of the payload.
/// * lengths that do not consume the payload exactly (an under-read means the
///   table and the payload disagree about how many packets there are).
/// * a zero-length packet: the encoder's contract is one non-empty packet per
///   slot, so this would silently shift every later packet.
pub fn split_opus_packets<'a>(
    payload: &'a [u8],
    table: &GopOpusPackets,
) -> Result<Vec<&'a [u8]>, String> {
    let expected =
        GopOpusPackets::packets_for_span(table.gop_audio_samples as usize, table.pre_skip);
    if !GopOpusPackets::accepts_packet_count(
        table.packet_lens.len(),
        table.gop_audio_samples as usize,
        table.pre_skip,
    ) {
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
/// unrelated to the video framerate — so per-frame boundaries are floor math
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

/// Widest divergence attributable to an encoder that sized a GOP **relative**
/// to its own first frame instead of absolutely: one sample.
///
/// This is provable, not a guessed fudge factor. For any reals `x`, `y`:
///
/// ```text
/// floor(x + y) − floor(x) ∈ { floor(y), floor(y) + 1 }
/// ```
///
/// With `x = start · R` and `y = k · R`, the absolute span is the left-hand
/// side and a GOP-relative one is `floor(y)` (relative floor) or `floor(y) + 1`
/// (relative ceil). So the whole relative-vs-absolute defect class is exactly
/// `delta ∈ {−1, 0, +1}` — one sample covers all of it and nothing else.
/// Anything wider is a *different* bug and must stay visible.
pub const SPAN_ROUNDING_TOLERANCE: i64 = 1;

/// How a GOP's declared sample count compares to the timeline span it must fill.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpanVerdict {
    /// The table and the timeline agree.
    Exact,
    /// Within [`SPAN_ROUNDING_TOLERANCE`] — the relative-vs-absolute defect
    /// class. Absorbed silently.
    Rounding,
    /// Past rounding but inside one 20 ms packet. Still fittable (the seam
    /// stays under the A/V perceptibility floor) but worth reporting, because
    /// it is not explained by the known defect class.
    Divergent,
    /// More than a packet out: the table does not describe this GOP. Fitting
    /// would pad seconds of silence or drop real audio, so callers reject.
    Gross,
}

/// A GOP's declared count measured against the timeline span it is scheduled into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GopSpanFit {
    /// Timeline span at the GOP's absolute start frame, per channel. This is the
    /// slot the player schedules, so it is the length to produce.
    pub expected: usize,
    /// The table's `gop_audio_samples`, per channel.
    pub declared: usize,
    /// `declared − expected`.
    pub delta: i64,
    pub verdict: SpanVerdict,
}

impl GopSpanFit {
    /// Classify a table against an already-computed timeline span.
    ///
    /// [`fit_gop_span`] is the usual entry point; this exists for callers that
    /// already have the span in hand (the desktop player computes it for its
    /// per-frame slicing anyway) so the banding lives in exactly one place.
    pub fn from_span(table: &GopOpusPackets, expected: usize) -> Self {
        let declared = table.gop_audio_samples as usize;
        // `usize` is 32-bit on wasm32, so widen before subtracting — a usize
        // difference would wrap instead of going negative.
        let delta = declared as i64 - expected as i64;
        let verdict = match delta.abs() {
            0 => SpanVerdict::Exact,
            d if d <= SPAN_ROUNDING_TOLERANCE => SpanVerdict::Rounding,
            // One 20 ms packet. Beyond bounding the seam below the
            // perceptibility floor, this is what keeps the padding bounded: the
            // decoded stream is at most `packet_count × 960` samples and
            // `packet_count` is bounded by the payload bytes (every packet is
            // non-empty), so a corrupt frame_count/framerate pair cannot demand
            // an unbounded buffer.
            d if d <= crate::OPUS_PACKET_SAMPLES_48K as i64 => SpanVerdict::Divergent,
            _ => SpanVerdict::Gross,
        };
        Self {
            expected,
            declared,
            delta,
            verdict,
        }
    }

    /// Whether the GOP can be fitted to its slot rather than rejected.
    pub fn is_fittable(&self) -> bool {
        !matches!(self.verdict, SpanVerdict::Gross)
    }

    /// Trim offsets that make the GOP fill its scheduled slot **by
    /// construction**: `want` is the timeline span, never the declared count.
    ///
    /// This is the difference from [`opus_trim`]. Sizing the output from the
    /// timeline instead of from the file turns "the boundary residual is zero"
    /// from a checked hope into a structural property — a table that is off by
    /// a sample can no longer misplace the audio, so it need not be fatal.
    pub fn trim(&self, table: &GopOpusPackets, channels: usize) -> OpusTrim {
        OpusTrim {
            drop: table.pre_skip as usize * channels,
            want: self.expected * channels,
        }
    }
}

/// Measure a GOP's declared sample count against the timeline span of its frames and
/// classify the divergence.
///
/// `gop_audio_samples` drives decoding, so a decoder needs no framerate math —
/// but if the file's count and the timeline's expectation disagree, a buffer
/// sized from the file cannot fill its slot and the boundary gains a hole or an
/// overlap. That is a defect class this format has hit before. Rather than only
/// detecting it, [`GopSpanFit::trim`] lets a caller size the output from the
/// timeline and make the boundary correct regardless.
pub fn fit_gop_span(
    table: &GopOpusPackets,
    gop_start_frame: u64,
    frame_count: u16,
    fr: Framerate,
    sample_rate: u32,
) -> GopSpanFit {
    let expected = gop_sample_span(gop_start_frame, frame_count, fr, sample_rate);
    GopSpanFit::from_span(table, expected)
}

/// Check the table's declared sample count against the timeline span of the GOP's
/// frames, which is the slot the player schedules for it.
///
/// Strict: anything but an exact match is an error. Callers that would rather
/// absorb the known ±1 defect class than reject the file want [`fit_gop_span`]
/// and [`GopSpanFit::trim`] instead.
pub fn check_gop_sample_count(
    table: &GopOpusPackets,
    gop_start_frame: u64,
    frame_count: u16,
    fr: Framerate,
    sample_rate: u32,
) -> Result<(), String> {
    let fit = fit_gop_span(table, gop_start_frame, frame_count, fr, sample_rate);
    if fit.verdict != SpanVerdict::Exact {
        return Err(format!(
            "GOP audio sample count {} disagrees with the timeline expectation {} for \
             frames {}..{}",
            fit.declared,
            fit.expected,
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
        assert!(e.contains("timeline expectation"), "got: {e}");
    }

    #[test]
    fn fit_bands_run_exact_rounding_divergent_gross() {
        let fr = Framerate { num: 30, den: 1 };
        // 30 fps at 48 kHz = 1600 samples/frame, so 3 frames = 4800.
        let verdict =
            |declared: u32| fit_gop_span(&table(declared, vec![]), 0, 3, fr, 48_000).verdict;
        assert_eq!(verdict(4800), SpanVerdict::Exact);
        // The whole relative-vs-absolute class, both directions.
        assert_eq!(verdict(4801), SpanVerdict::Rounding);
        assert_eq!(verdict(4799), SpanVerdict::Rounding);
        assert_eq!(verdict(4802), SpanVerdict::Divergent);
        // One 20 ms packet still fits; one sample past it does not.
        assert_eq!(verdict(4800 + 960), SpanVerdict::Divergent);
        assert_eq!(verdict(4800 + 961), SpanVerdict::Gross);
        assert_eq!(verdict(4800 - 960), SpanVerdict::Divergent);
        assert_eq!(verdict(4800 - 961), SpanVerdict::Gross);

        assert!(fit_gop_span(&table(4801, vec![]), 0, 3, fr, 48_000).is_fittable());
        assert!(!fit_gop_span(&table(9999, vec![]), 0, 3, fr, 48_000).is_fittable());
    }

    #[test]
    fn fit_reports_the_signed_delta_against_the_span() {
        let fr = Framerate { num: 30, den: 1 };
        let fit = fit_gop_span(&table(4801, vec![]), 0, 3, fr, 48_000);
        assert_eq!(fit.expected, 4800);
        assert_eq!(fit.declared, 4801);
        assert_eq!(fit.delta, 1);
        assert_eq!(
            fit_gop_span(&table(4799, vec![]), 0, 3, fr, 48_000).delta,
            -1
        );
    }

    /// The number that justifies [`SPAN_ROUNDING_TOLERANCE`].
    ///
    /// A GOP-relative span is `cumulative_samples(k)`; the absolute one is
    /// `gop_sample_span(start, k)`. `floor(x+y) − floor(x) ∈ {floor(y),
    /// floor(y)+1}` bounds their difference at one sample for *every* position
    /// and length — so a tolerance of 1 covers the entire defect class exactly.
    /// Shrink the tolerance or widen the class and this fails.
    #[test]
    fn rounding_band_covers_the_entire_relative_span_defect_class() {
        let rates = [
            Framerate {
                num: 30_000,
                den: 1001,
            },
            Framerate {
                num: 1_095_103,
                den: 15_625,
            },
            // The rate from the reported incident, ~50.1245 fps.
            Framerate {
                num: 50_124_516,
                den: 1_000_000,
            },
        ];
        for fr in rates {
            for k in [1u16, 30, 255] {
                let relative = crate::cumulative_samples(k as usize, fr, 48_000) as i64;
                for start in 0..2_000u64 {
                    let absolute = gop_sample_span(start, k, fr, 48_000) as i64;
                    assert!(
                        (relative - absolute).abs() <= SPAN_ROUNDING_TOLERANCE,
                        "fr={fr:?} k={k} start={start}: relative {relative} vs absolute \
                         {absolute} exceeds the tolerance"
                    );
                }
            }
        }
    }

    #[test]
    fn fit_trim_wants_the_span_not_the_declared_count() {
        let fr = Framerate { num: 30, den: 1 };
        // Declared is off by one; the trim must still ask for the timeline span, so
        // the GOP fills its scheduled slot by construction.
        let t = table(4801, vec![]);
        let fit = fit_gop_span(&t, 0, 3, fr, 48_000);
        assert_eq!(
            fit.trim(&t, 2),
            OpusTrim {
                drop: 624,
                want: 9600,
            }
        );
        // `opus_trim` still reports the file's own count — the two differ, and
        // that difference is the whole point.
        assert_eq!(opus_trim(&t, 2).want, 9602);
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

    #[test]
    fn span_packet_count_leaves_room_for_the_pre_skip_drop() {
        const PKT: usize = crate::OPUS_PACKET_SAMPLES_48K;
        // The case that produced the boundary click: a span that is an exact
        // multiple of the packet size leaves the encoder no room at all, so the
        // legacy count is one packet short of what the drop needs.
        assert_eq!(GopOpusPackets::packets_for_samples(10 * PKT), 10);
        assert_eq!(GopOpusPackets::packets_for_span(10 * PKT, 312), 11);
        // Enough room in the final packet already: the counts agree.
        assert_eq!(GopOpusPackets::packets_for_span(10 * PKT - 400, 312), 10);
        // A stream that is dropped in full still needs its packets.
        assert_eq!(GopOpusPackets::packets_for_span(0, 0), 0);
        assert_eq!(GopOpusPackets::packets_for_span(1, 0), 1);
    }

    #[test]
    fn a_span_count_is_never_below_the_legacy_one() {
        const PKT: usize = crate::OPUS_PACKET_SAMPLES_48K;
        for samples in [0, 1, 959, PKT, PKT + 1, 9600, 174_642] {
            for pre_skip in [0u16, 1, 312, 959] {
                assert!(
                    GopOpusPackets::packets_for_span(samples, pre_skip)
                        >= GopOpusPackets::packets_for_samples(samples),
                    "{samples} samples, pre_skip {pre_skip}"
                );
            }
        }
    }

    #[test]
    fn both_packet_count_conventions_stay_readable() {
        const PKT: usize = crate::OPUS_PACKET_SAMPLES_48K;
        // Files encoded before the tail fix carry the legacy count. Rejecting
        // them would make every already-encoded file unplayable.
        assert!(GopOpusPackets::accepts_packet_count(10, 10 * PKT, 312));
        assert!(GopOpusPackets::accepts_packet_count(11, 10 * PKT, 312));
        // Anything else is a corrupt table.
        assert!(!GopOpusPackets::accepts_packet_count(9, 10 * PKT, 312));
        assert!(!GopOpusPackets::accepts_packet_count(12, 10 * PKT, 312));
    }

    #[test]
    fn split_accepts_a_legacy_short_table() {
        // A pre-fix file: 2 packets for a 2-packet span, one short of the 3 the
        // pre_skip drop needs. It must still split rather than fail to play.
        let t = GopOpusPackets {
            pre_skip: 312,
            gop_audio_samples: (2 * crate::OPUS_PACKET_SAMPLES_48K) as u32,
            packet_lens: vec![3, 4],
        };
        let payload = vec![0u8; 7];
        assert_eq!(split_opus_packets(&payload, &t).unwrap().len(), 2);
    }
}
