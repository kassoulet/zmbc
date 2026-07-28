#![no_main]

use libfuzzer_sys::fuzz_target;
use std::io::Cursor;
use zmbc_core::ZmbcHeader;

fuzz_target!(|data: &[u8]| {
    // ZmbcHeader::read only needs Read; feed it arbitrary bytes and
    // ensure it never panics. Malformed headers are expected to return
    // Err(...).
    let _ = ZmbcHeader::read(Cursor::new(data));
});
