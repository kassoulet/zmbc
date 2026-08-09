//! Native timing probe for the pure-Rust Opus decoder.
//!
//! Browser telemetry showed a 255-frame GOP costing ~6700 ms inside
//! `decode_frame_block`, of which 97% was the Opus decode (the ZMBV video
//! decode was 53 ms for the same GOP). This probe decodes the same shape of
//! payload — 255 packets of 960 samples, stereo, 48 kHz — natively, to tell a
//! slow crate apart from a wasm-specific pathology. Ignored by default: it is
//! a measurement, not an assertion.
use std::time::Instant;

#[test]
#[ignore = "timing probe, run explicitly with --ignored --nocapture"]
fn opus_decode_throughput() {
    const PACKETS: usize = 255;
    const FRAME: usize = 960;
    let mut enc = opus::Encoder::new(48_000, opus::Channels::Stereo, opus::Application::Audio)
        .expect("encoder");
    let mut pcm = vec![0i16; FRAME * 2];
    let mut packets: Vec<Vec<u8>> = Vec::with_capacity(PACKETS);
    for p in 0..PACKETS {
        for f in 0..FRAME {
            let t = (p * FRAME + f) as f32 / 48_000.0;
            let v = ((t * 440.0 * std::f32::consts::TAU).sin() * 8000.0) as i16;
            pcm[f * 2] = v;
            pcm[f * 2 + 1] = v;
        }
        packets.push(enc.encode_vec(&pcm, 4000).expect("encode"));
    }
    let bytes: usize = packets.iter().map(|p| p.len()).sum();

    let mut dec = opus_decoder::OpusDecoder::new(48_000, 2).expect("decoder");
    let mut scratch = vec![0.0f32; opus_decoder::OpusDecoder::MAX_FRAME_SIZE_48K * 2];
    let t0 = Instant::now();
    let mut total = 0usize;
    for p in &packets {
        total += dec.decode_float(p, &mut scratch, false).expect("decode");
    }
    let ms = t0.elapsed().as_secs_f64() * 1000.0;
    let audio_ms = total as f64 / 48.0;
    eprintln!(
        "\n  {PACKETS} packets ({} KiB) -> {total} samples = {audio_ms:.0} ms of audio\n  \
         decoded in {ms:.1} ms  =  {:.2} ms/packet  =  {:.0}x real-time\n",
        bytes / 1024,
        ms / PACKETS as f64,
        audio_ms / ms,
    );
}
