#![no_main]

use libfuzzer_sys::fuzz_target;
use std::io::Cursor;
use zmbc_core::SeekableZmbcReader;

fuzz_target!(|data: &[u8]| {
    // SeekableZmbcReader::new needs Read + Seek; feed it arbitrary bytes
    // and ensure it never panics. Malformed files are expected to return
    // Err(...).
    let _ = SeekableZmbcReader::new(Cursor::new(data));
});
