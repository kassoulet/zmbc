use std::io::Read;

use flate2::read::ZlibDecoder;
use zstd::stream::read::Decoder as ZstdDecoder;

use crate::error::ZmbzError;
use crate::header::CompressionType;

/// Frame type indicator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameType {
    Keyframe,
    Delta,
}

/// A fully decoded frame ready for display — always RGBA8888.
///
/// `pixels` is laid out row-major with 4 bytes per pixel (R, G, B, A).
#[derive(Debug, Clone)]
pub struct DecodedFrame {
    pub width: u16,
    pub height: u16,
    pub pixels: Vec<u8>, // RGBA, row-major
}

/// Stateful ZMBV decoder that tracks previous frame and palette.
pub struct ZmbvDecoder {
    width: u16,
    height: u16,
    pub bpp: u8, // bits per pixel: 8, 15, 16, 32
    prev_frame: Vec<u8>,
    palette: [u8; 768], // 256 × RGB
}

impl ZmbvDecoder {
    /// Create a new decoder for a stream with the given resolution and
    /// bits-per-pixel.  Valid `bpp` values are 8, 15, 16, and 32.
    pub fn new(width: u16, height: u16, bpp: u8) -> Self {
        assert!(
            [8, 15, 16, 32].contains(&bpp),
            "unsupported bpp: {bpp} (expected 8, 15, 16, or 32)"
        );
        let pixel_count = width as usize * height as usize;
        Self {
            width,
            height,
            bpp,
            prev_frame: vec![0u8; pixel_count * bg_bytes_per_pixel(bpp)],
            palette: [0u8; 768],
        }
    }

    /// Decode a compressed ZMBV frame payload into an RGBA [`DecodedFrame`].
    ///
    /// `compression` selects the decompression algorithm (zlib or zstd).
    /// Delta frames are not yet supported and will return an error.
    pub fn decode(
        &mut self,
        compressed: &[u8],
        compression: CompressionType,
    ) -> Result<DecodedFrame, ZmbzError> {
        // 1. Decompress
        let decompressed = decompress(compressed, compression)?;
        if decompressed.is_empty() {
            return Err(ZmbzError::EmptyFrame);
        }

        // 2. Parse flags
        let flags = decompressed[0];
        let is_keyframe = (flags & 0x01) != 0;
        let has_palette = (flags & 0x02) != 0;

        let mut offset: usize = 1;

        // 3. Palette update (optional)
        if has_palette {
            let pal_end = offset + 768;
            if decompressed.len() < pal_end {
                return Err(ZmbzError::TruncatedFrame {
                    expected: pal_end,
                    got: decompressed.len(),
                });
            }
            self.palette.copy_from_slice(&decompressed[offset..pal_end]);
            offset = pal_end;
        }

        // 4. Decode
        if is_keyframe {
            self.decode_keyframe(&decompressed[offset..])?;
            let rgba = raw_to_rgba(&self.prev_frame, self.bpp, &self.palette);
            Ok(DecodedFrame {
                width: self.width,
                height: self.height,
                pixels: rgba,
            })
        } else {
            Err(ZmbzError::DeltaNotSupported)
        }
    }

    /// Borrow the current 256-entry RGB palette (only meaningful for 8 bpp).
    pub fn palette(&self) -> &[u8; 768] {
        &self.palette
    }

    fn decode_keyframe(&mut self, data: &[u8]) -> Result<(), ZmbzError> {
        let expected_len = self.width as usize * self.height as usize * bg_bytes_per_pixel(self.bpp);
        if data.len() != expected_len {
            return Err(ZmbzError::TruncatedFrame {
                expected: expected_len,
                got: data.len(),
            });
        }
        self.prev_frame.copy_from_slice(data);
        Ok(())
    }
}

// ── helpers ────────────────────────────────────────────────────────────────

fn bg_bytes_per_pixel(bpp: u8) -> usize {
    match bpp {
        8 => 1,
        15 | 16 => 2,
        32 => 4,
        _ => 0,
    }
}

fn decompress(data: &[u8], compression: CompressionType) -> Result<Vec<u8>, ZmbzError> {
    match compression {
        CompressionType::Zlib => zlib_decompress(data),
        CompressionType::Zstd => zstd_decompress(data),
    }
}

fn zlib_decompress(data: &[u8]) -> Result<Vec<u8>, ZmbzError> {
    let mut decoder = ZlibDecoder::new(data);
    let mut out = Vec::new();
    decoder
        .read_to_end(&mut out)
        .map_err(|e| ZmbzError::Io(e))?;
    Ok(out)
}

fn zstd_decompress(data: &[u8]) -> Result<Vec<u8>, ZmbzError> {
    let mut decoder = ZstdDecoder::new(data)
        .map_err(|e| ZmbzError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, e)))?;
    let mut out = Vec::new();
    decoder
        .read_to_end(&mut out)
        .map_err(|e| ZmbzError::Io(e))?;
    Ok(out)
}

/// Convert a raw pixel buffer (in the source BPP) into RGBA8888.
///
/// `palette` is only used when `bpp == 8`.
pub fn raw_to_rgba(raw: &[u8], bpp: u8, palette: &[u8; 768]) -> Vec<u8> {
    let pixel_count = raw.len() / bg_bytes_per_pixel(bpp);
    let mut rgba = Vec::with_capacity(pixel_count * 4);

    match bpp {
        8 => {
            for &idx in raw {
                let pi = idx as usize * 3;
                rgba.push(palette[pi]);     // R
                rgba.push(palette[pi + 1]); // G
                rgba.push(palette[pi + 2]); // B
                rgba.push(255);             // A
            }
        }
        15 => {
            for chunk in raw.chunks_exact(2) {
                let p = u16::from_le_bytes([chunk[0], chunk[1]]);
                let r = ((p >> 10) & 0x1F) as u8;
                let g = ((p >> 5) & 0x1F) as u8;
                let b = (p & 0x1F) as u8;
                // Scale 5-bit → 8-bit
                rgba.push((r << 3) | (r >> 2));
                rgba.push((g << 3) | (g >> 2));
                rgba.push((b << 3) | (b >> 2));
                rgba.push(255);
            }
        }
        16 => {
            for chunk in raw.chunks_exact(2) {
                let p = u16::from_le_bytes([chunk[0], chunk[1]]);
                let r = ((p >> 11) & 0x1F) as u8;
                let g = ((p >> 5) & 0x3F) as u8;
                let b = (p & 0x1F) as u8;
                // Scale: 5→8, 6→8, 5→8
                rgba.push((r << 3) | (r >> 2));
                rgba.push((g << 2) | (g >> 4));
                rgba.push((b << 3) | (b >> 2));
                rgba.push(255);
            }
        }
        32 => {
            for chunk in raw.chunks_exact(4) {
                // XRGB → RGBA (source is little-endian: B G R X)
                rgba.push(chunk[2]); // R
                rgba.push(chunk[1]); // G
                rgba.push(chunk[0]); // B
                rgba.push(255);      // A (discard X)
            }
        }
        _ => {}
    }

    rgba
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::ZlibEncoder;
    use flate2::Compression;
    use std::io::Write;

    /// Build a zlib-compressed ZMBV keyframe payload.
    fn zmbv_keyframe(flags: u8, palette: Option<&[u8; 768]>, pixels: &[u8]) -> Vec<u8> {
        let mut raw = vec![flags];
        if let Some(pal) = palette {
            raw.extend_from_slice(pal);
        }
        raw.extend_from_slice(pixels);

        let mut e = ZlibEncoder::new(Vec::new(), Compression::default());
        e.write_all(&raw).unwrap();
        e.finish().unwrap()
    }

    #[test]
    fn decode_8bpp_keyframe() {
        // 2×1 pixel, 8bpp: indices [0, 1]
        let palette: [u8; 768] = {
            let mut p = [0u8; 768];
            p[0..3].copy_from_slice(&[255, 0, 0]); // red
            p[3..6].copy_from_slice(&[0, 255, 0]); // green
            p
        };
        let pixels: Vec<u8> = vec![0, 1];
        // flags 0x03 = keyframe (bit 0) + palette (bit 1)
        let compressed = zmbv_keyframe(0x03, Some(&palette), &pixels);

        let mut decoder = ZmbvDecoder::new(2, 1, 8);
        let frame = decoder.decode(&compressed, CompressionType::Zlib).unwrap();

        assert_eq!(frame.width, 2);
        assert_eq!(frame.height, 1);
        // Pixel 0: red → RGBA
        assert_eq!(&frame.pixels[0..4], &[255, 0, 0, 255]);
        // Pixel 1: green → RGBA
        assert_eq!(&frame.pixels[4..8], &[0, 255, 0, 255]);
    }

    #[test]
    fn decode_16bpp_keyframe() {
        let w: u16 = 4;
        let h: u16 = 1;
        let pixel_count = w as usize * h as usize;
        // Generate test pixels (RGB565, LE)
        let mut raw = Vec::with_capacity(pixel_count * 2);
        for _i in 0..pixel_count {
            let p: u16 = 0xF800; // pure red in RGB565
            raw.extend_from_slice(&p.to_le_bytes());
        }

        let compressed = zmbv_keyframe(0x01, None, &raw);
        let mut decoder = ZmbvDecoder::new(w, h, 16);
        let frame = decoder.decode(&compressed, CompressionType::Zlib).unwrap();

        assert_eq!(frame.pixels.len(), pixel_count * 4);
        for chunk in frame.pixels.chunks_exact(4) {
            // RGB565 0xF800 = pure red → 8-bit: 255
            assert_eq!(chunk[0], 255); // R
            assert_eq!(chunk[1], 0);   // G
            assert_eq!(chunk[2], 0);   // B
            assert_eq!(chunk[3], 255); // A
        }
    }

    #[test]
    fn decode_32bpp_keyframe() {
        let w: u16 = 2;
        let h: u16 = 1;
        // XRGB LE: [B, G, R, 0]
        let raw: Vec<u8> = vec![0xFF, 0x80, 0x40, 0x00, 0x11, 0x22, 0x33, 0x00];
        let compressed = zmbv_keyframe(0x01, None, &raw);

        let mut decoder = ZmbvDecoder::new(w, h, 32);
        let frame = decoder.decode(&compressed, CompressionType::Zlib).unwrap();

        assert_eq!(frame.pixels.len(), 8);
        // First pixel
        assert_eq!(&frame.pixels[0..4], &[0x40, 0x80, 0xFF, 255]); // R, G, B, A
        // Second pixel
        assert_eq!(&frame.pixels[4..8], &[0x33, 0x22, 0x11, 255]);
    }

    #[test]
    fn delta_frames_not_supported() {
        // flags = 0x00 → delta frame
        let raw = vec![0x00, 0xAA, 0xBB];
        let mut e = ZlibEncoder::new(Vec::new(), Compression::default());
        e.write_all(&raw).unwrap();
        let compressed = e.finish().unwrap();

        let mut decoder = ZmbvDecoder::new(4, 1, 8);
        match decoder.decode(&compressed, CompressionType::Zlib) {
            Err(ZmbzError::DeltaNotSupported) => {}
            other => panic!("expected DeltaNotSupported, got {other:?}"),
        }
    }

    #[test]
    fn decode_zstd_keyframe() {
        // Same test as decode_16bpp_keyframe but compressed with zstd
        use zstd::encode_all;
        let w: u16 = 4;
        let h: u16 = 1;
        let pixel_count = w as usize * h as usize;
        let mut raw = Vec::with_capacity(pixel_count * 2 + 1);
        raw.push(0x01); // flags: keyframe, no palette
        for _i in 0..pixel_count {
            raw.extend_from_slice(&0xF800u16.to_le_bytes());
        }
        let compressed = encode_all(raw.as_slice(), 1).unwrap();

        let mut decoder = ZmbvDecoder::new(w, h, 16);
        let frame = decoder.decode(&compressed, CompressionType::Zstd).unwrap();

        assert_eq!(frame.pixels.len(), pixel_count * 4);
        for chunk in frame.pixels.chunks_exact(4) {
            assert_eq!(chunk[0], 255); // R
            assert_eq!(chunk[1], 0);
            assert_eq!(chunk[2], 0);
            assert_eq!(chunk[3], 255);
        }
    }

    #[test]
    fn zlib_and_zstd_produce_same_output() {
        // Encode the same raw data with both zlib and zstd, decode both, assert identical
        use flate2::write::ZlibEncoder;
        use flate2::Compression;
        use std::io::Write;

        let w: u16 = 4;
        let h: u16 = 1;
        let pixel_count = w as usize * h as usize;
        let mut raw = vec![0x01u8];
        for i in 0..pixel_count {
            let px: u16 = (i as u16 * 37) & 0xFFFF;
            raw.extend_from_slice(&px.to_le_bytes());
        }

        // Zlib
        let mut ez = ZlibEncoder::new(Vec::new(), Compression::default());
        ez.write_all(&raw).unwrap();
        let zlib_compressed = ez.finish().unwrap();

        // Zstd
        let zstd_compressed = zstd::encode_all(raw.as_slice(), 1).unwrap();

        let mut dzl = ZmbvDecoder::new(w, h, 16);
        let zlib_frame = dzl.decode(&zlib_compressed, CompressionType::Zlib).unwrap();

        let mut dzs = ZmbvDecoder::new(w, h, 16);
        let zstd_frame = dzs.decode(&zstd_compressed, CompressionType::Zstd).unwrap();

        assert_eq!(
            zlib_frame.pixels, zstd_frame.pixels,
            "zlib and zstd should produce identical output"
        );
    }

    #[test]
    fn palette_persistence() {
        let palette: [u8; 768] = {
            let mut p = [0u8; 768];
            p[0..3].copy_from_slice(&[100, 101, 102]);
            p
        };

        // Frame 1: set palette + keyframe with pixel index 0
        let pixels1 = vec![0u8; 1]; // 1×1 image
        let compressed1 = zmbv_keyframe(0x03, Some(&palette), &pixels1);

        let mut decoder = ZmbvDecoder::new(1, 1, 8);
        let frame1 = decoder.decode(&compressed1, CompressionType::Zlib).unwrap();
        assert_eq!(&frame1.pixels[0..3], &[100, 101, 102]);

        // Frame 2: keyframe without palette → should still use palette from frame 1
        let pixels2 = vec![0u8; 1];
        let compressed2 = zmbv_keyframe(0x01, None, &pixels2);
        let frame2 = decoder.decode(&compressed2, CompressionType::Zlib).unwrap();
        assert_eq!(&frame2.pixels[0..3], &[100, 101, 102]);
    }
}
