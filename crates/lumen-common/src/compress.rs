//! Shared compression streams and bounded one-shot codecs.
pub use crate::crc32::crc32_from;

#[cfg(feature = "bzip2")]
pub mod bz2;
#[cfg(feature = "http-compression")]
mod content_decoder;
#[cfg(feature = "brotli")]
mod modern;
#[cfg(feature = "lzma")]
pub mod xz;
#[cfg(feature = "deflate")]
mod zlib;
#[cfg(feature = "zstd")]
mod zstandard;

#[cfg(feature = "http-compression")]
pub use content_decoder::*;
#[cfg(feature = "brotli")]
pub use modern::*;
#[cfg(feature = "deflate")]
pub use zlib::*;
#[cfg(feature = "zstd")]
pub use zstandard::*;

/// The error every `*_limited` decoder returns once its output would pass the limit.
pub const OUTPUT_LIMIT: &str = "output exceeds the length limit";

#[cfg(any(feature = "deflate", feature = "brotli"))]
/// Output window for the next decode step: one byte past the limit is the most a step may add,
/// so a stream that passes `limit` is caught without decoding further.
fn step_window(out_len: usize, want: usize, limit: usize) -> usize {
    want.min(limit.saturating_sub(out_len).saturating_add(1))
}

#[cfg(all(test, any(feature = "deflate", feature = "brotli", feature = "zstd")))]
mod tests {
    use super::*;

    #[cfg(feature = "deflate")]
    #[test]
    fn zlib_round_trips() {
        let data: Vec<u8> = (0..50_000u32).map(|i| (i % 251) as u8).collect();
        assert_eq!(zlib_decompress(&zlib_compress(&data)).unwrap(), data);
        assert_eq!(gzip_decompress(&gzip_compress(&data)).unwrap(), data);
        assert_eq!(inflate(&deflate(&data)).unwrap(), data);
        assert!(zlib_decompress(&zlib_compress(&data)[..20]).is_err());
    }

    #[cfg(feature = "deflate")]
    #[test]
    fn limited_decoders_stop_past_the_limit() {
        let data = vec![7u8; 100_000];
        let err = Some(OUTPUT_LIMIT.to_string());
        for (packed, f) in [
            (
                zlib_compress(&data),
                zlib_decompress_limited as fn(&[u8], usize) -> _,
            ),
            (gzip_compress(&data), gzip_decompress_limited),
            (deflate(&data), inflate_limited),
            #[cfg(feature = "zstd")]
            (zstd_compress(&data), zstd_decompress_limited),
        ] {
            assert_eq!(f(&packed, 99_999).err(), err);
            assert_eq!(f(&packed, 100_000).unwrap(), data);
        }
    }

    #[cfg(feature = "zstd")]
    #[test]
    fn zstd_round_trips() {
        let data = b"hello hello hello hello".to_vec();
        assert_eq!(zstd_decompress(&zstd_compress(&data)).unwrap(), data);
    }

    #[cfg(feature = "brotli")]
    #[test]
    fn brotli_round_trips() {
        let data = b"hello hello hello hello hello".to_vec();
        let mut enc = BrotliEncoder::new(&[]);
        let mut packed = vec![0u8; 256];
        let (consumed, produced) = enc.run(2, &data, &mut packed).unwrap();
        assert_eq!(consumed, data.len());
        assert!(enc.is_finished());
        let mut dec = BrotliDecoder::new();
        let mut out = vec![0u8; 256];
        let (status, _, n) = dec.run(&packed[..produced], &mut out);
        assert_eq!(status, BrotliStatus::Success);
        assert_eq!(&out[..n], &data[..]);
    }

    #[cfg(feature = "brotli")]
    #[test]
    fn brotli_stops_at_the_declared_font_or_module_length() {
        let bytes = vec![b'x'; 65_537];
        let packed = brotli_compress(&bytes, 4, 17);
        for limit in [0, 65_535, 65_536] {
            assert_eq!(brotli_decompress_limited(&packed, limit).unwrap_err(), OUTPUT_LIMIT);
        }
        assert_eq!(brotli_decompress_limited(&packed, bytes.len()).unwrap(), bytes);
        assert!(brotli_decompress_limited(&packed[..packed.len() - 1], bytes.len()).is_err());
    }

    #[cfg(feature = "deflate")]
    #[test]
    fn sized_gzip_decode_matches_and_survives_wrong_estimates() {
        let data: Vec<u8> = (0..70_000u32).map(|i| (i % 253) as u8).collect();
        let gz = gzip_compress(&data);
        assert_eq!(gzip_declared_len(&gz), Some(data.len()));
        let exact = gzip_decompress_sized(&gz, data.len()).unwrap();
        assert_eq!(exact, data);
        assert_eq!(exact.capacity(), data.len() + 1);
        assert_eq!(gzip_decompress_sized(&gz, 10).unwrap(), data);
        assert_eq!(gzip_decompress_sized(&gz, data.len() * 4).unwrap(), data);
        assert_eq!(gzip_decompress_sized(&gz, 0).unwrap(), data);
        assert!(gzip_decompress_sized(&gz[..gz.len() - 9], data.len()).is_err());
    }

    #[cfg(feature = "deflate")]
    #[test]
    fn declared_gzip_length_rejects_impossible_figures() {
        assert_eq!(gzip_declared_len(&[1, 2]), None);
        assert_eq!(gzip_declared_len(&[0, 0, 0, 0xff, 0xff, 0xff, 0xff]), None);
        assert_eq!(gzip_declared_len(&[0; 5]), Some(0));
    }
}
