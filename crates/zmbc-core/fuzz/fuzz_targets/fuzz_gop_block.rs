#![no_main]

use libfuzzer_sys::fuzz_target;
use std::io::Cursor;
use zmbc_core::read_gop_block;

fuzz_target!(|data: &[u8]| {
    // read_gop_block needs Read + Seek; feed it arbitrary bytes and
    // ensure it never panics. Malformed GOP blocks are expected to
    // return Err(...). Derive expect_time_audio from the input itself
    // (rather than hardcoding one value) so corpus mutation exercises
    // both the time/audio-block-present and -absent code paths.
    let expect_time_audio = data.first().is_some_and(|b| b & 0x01 != 0);
    let _ = read_gop_block(Cursor::new(data), 0, false, expect_time_audio);
});
