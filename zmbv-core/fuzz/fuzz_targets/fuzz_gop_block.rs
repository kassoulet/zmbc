#![no_main]

use libfuzzer_sys::fuzz_target;
use std::io::Cursor;
use zmbv_core::read_gop_block;

fuzz_target!(|data: &[u8]| {
    // read_gop_block needs Read + Seek; feed it arbitrary bytes and
    // ensure it never panics. Malformed GOP blocks are expected to
    // return Err(...).
    let _ = read_gop_block(Cursor::new(data), 0);
});
