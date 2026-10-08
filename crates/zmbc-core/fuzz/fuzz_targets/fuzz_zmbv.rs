#![no_main]
//! ZMBV bitstream decoder on its own: `[w u16][h u16]` then frames as
//! `[len u16][chunk]`, fed in order (inflate + reference state carry over).

use libfuzzer_sys::fuzz_target;
use zmbv_decoder::Decoder;

fuzz_target!(|data: &[u8]| {
    let Some((dims, mut rest)) = data.split_first_chunk::<4>() else {
        return;
    };
    // Bounded dims keep execs fast; fuzz_avi covers the full 8192 range.
    let w = u16::from_le_bytes([dims[0], dims[1]]) % 1024 + 1;
    let h = u16::from_le_bytes([dims[2], dims[3]]) % 1024 + 1;
    let mut dec = Decoder::new(w, h);
    while let Some((len, tail)) = rest.split_first_chunk::<2>() {
        let n = usize::from(u16::from_le_bytes(*len)).min(tail.len());
        let _ = dec.decode(&tail[..n]);
        rest = &tail[n..];
    }
});
