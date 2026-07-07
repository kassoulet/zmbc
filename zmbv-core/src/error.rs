/// Error type for ZMBZ parsing, decoding, and I/O operations.
#[derive(Debug)]
pub enum ZmbzError {
    /// Underlying I/O error (read/write failures, EOF, etc.)
    Io(std::io::Error),
    /// The file does not start with the expected "ZMBZ" magic bytes.
    BadMagic([u8; 4]),
    /// The version field is not supported by this parser.
    UnsupportedVersion(u16),
    /// The compression type byte was not recognised.
    UnknownCompressionType(u8),
    /// The audio codec byte was not recognised.
    UnknownAudioCodec(u8),
    /// A zlib-decompressed frame payload was empty.
    EmptyFrame,
    /// Frame payload was truncated (expected vs actual length).
    TruncatedFrame { expected: usize, got: usize },
    /// Delta (inter) frames are not yet supported by this decoder.
    DeltaNotSupported,
}

impl std::fmt::Display for ZmbzError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "I/O error: {e}"),
            Self::BadMagic(bytes) => {
                write!(f, "bad magic bytes: {bytes:02X?} (expected ZMBZ)")
            }
            Self::UnsupportedVersion(v) => write!(f, "unsupported version: {v}"),
            Self::UnknownCompressionType(b) => {
                write!(f, "unknown compression type: 0x{b:02X}")
            }
            Self::UnknownAudioCodec(b) => {
                write!(f, "unknown audio codec: 0x{b:02X}")
            }
            Self::EmptyFrame => write!(f, "empty frame payload"),
            Self::TruncatedFrame { expected, got } => {
                write!(f, "truncated frame: expected {expected} bytes, got {got}")
            }
            Self::DeltaNotSupported => {
                write!(f, "delta frames are not yet supported")
            }
        }
    }
}

impl std::error::Error for ZmbzError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for ZmbzError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}
