//! 1:1 port of `trzsz/comm.go` string codec (lines 187-214) and `writeAll`
//! (lines 633-644).
//!
//! Wire format: payloads carried by `#TYPE:` lines are zlib-compressed and then
//! standard-base64 encoded. Peers decode them with plain zlib + base64, so the
//! encoding must stay byte-identical (same compression level, same alphabet).

use std::io::{Read, Write};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;

use super::error::TrzszError;

/// Go's `zlib.NewWriter` default level (6).
const ZLIB_LEVEL: u32 = 6;

/// Port of Go `encodeBytes`: zlib deflate, then standard base64.
pub fn encode_bytes(buf: &[u8]) -> String {
    let mut encoder = ZlibEncoder::new(
        Vec::with_capacity(buf.len() + 0x10),
        Compression::new(ZLIB_LEVEL),
    );
    // Writing into a Vec cannot fail; ignore the result like Go does.
    let _ = encoder.write_all(buf);
    let compressed = encoder.finish().unwrap_or_default();
    STANDARD.encode(compressed)
}

/// Port of Go `encodeString`.
pub fn encode_string(s: &str) -> String {
    encode_bytes(s.as_bytes())
}

/// Port of Go `decodeString`: base64, then zlib inflate.
pub fn decode_string(s: &str) -> Result<Vec<u8>, TrzszError> {
    let compressed = STANDARD
        .decode(s)
        .map_err(|e| TrzszError::simple(e.to_string()))?;
    let mut decoder = ZlibDecoder::new(compressed.as_slice());
    let mut out = Vec::with_capacity(compressed.len() << 2);
    decoder
        .read_to_end(&mut out)
        .map_err(|e| TrzszError::simple(e.to_string()))?;
    Ok(out)
}

/// Port of Go `writeAll`: keep writing until the whole buffer is consumed.
pub fn write_all<W: Write + ?Sized>(dst: &mut W, data: &[u8]) -> Result<(), TrzszError> {
    let mut written = 0;
    while written < data.len() {
        match dst.write(&data[written..]) {
            Ok(0) => {
                return Err(TrzszError::simple("WriteAll error: write zero"));
            }
            Ok(n) => written += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                return Err(TrzszError::simple(format!("WriteAll error: {e}")));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_various_inputs() {
        let mut inputs: Vec<Vec<u8>> = vec![
            Vec::new(),
            b"a".to_vec(),
            b"test message".to_vec(),
            (0u8..=255).collect(),
            "中文".as_bytes().to_vec(),
        ];
        let pattern: Vec<u8> = (0..300 * 1024).map(|i| (i % 251) as u8).collect();
        inputs.push(pattern);

        for input in inputs {
            let encoded = encode_bytes(&input);
            assert_eq!(decode_string(&encoded).unwrap(), input);
        }
    }

    #[test]
    fn decodes_standard_zlib_vectors() {
        // Produced by CPython's `zlib.compress` + standard base64. Go uses the
        // same zlib format, so this anchors cross-implementation compatibility
        // even though the compressed bytes themselves need not match.
        assert_eq!(decode_string("eJwDAAAAAAE=").unwrap(), b"");
        assert_eq!(
            decode_string("eJwrSS0uUchNLS5OTE8FAB8fBMY=").unwrap(),
            b"test message"
        );
    }

    #[test]
    fn rejects_invalid_base64() {
        let err = decode_string("not base64 !!").unwrap_err();
        assert!(!err.to_string().is_empty());
    }

    #[test]
    fn write_all_handles_partial_writes() {
        struct Trickle {
            chunks: Vec<usize>,
            out: Vec<u8>,
        }
        impl Write for Trickle {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                let n = self.chunks.remove(0).min(buf.len());
                self.out.extend_from_slice(&buf[..n]);
                Ok(n)
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let mut w = Trickle {
            chunks: vec![1, 2, 1024],
            out: Vec::new(),
        };
        write_all(&mut w, b"abcdef").unwrap();
        assert_eq!(w.out, b"abcdef");
    }
}
