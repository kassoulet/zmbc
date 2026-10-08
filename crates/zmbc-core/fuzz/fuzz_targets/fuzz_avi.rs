#![no_main]
//! AVI demux + ZMBV decode, as the native encoder walks an upload
//! (`native_avi.rs`): open → every `movi` chunk → video chunks to zmbv.

use libfuzzer_sys::fuzz_target;
use std::io::Cursor;
use zmbc_avi::avi::AviReader;

fuzz_target!(|data: &[u8]| {
    let Ok((mut reader, info, _)) = AviReader::open(Cursor::new(data)) else {
        return;
    };
    let mut dec = zmbv_decoder::Decoder::new(info.width, info.height);
    while let Ok(Some((tag, payload))) = reader.next_chunk() {
        if &tag == b"00dc" || &tag == b"00db" {
            let _ = dec.decode(&payload);
        }
    }
});
