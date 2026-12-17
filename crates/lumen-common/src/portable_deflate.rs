//! zlib, raw deflate and gzip streams in one shot over `miniz_oxide`, which needs no std. The
//! streaming codec of `compress` serves hosted builds; programs without std use these.
use crate::crc32::crc32_from;
use alloc::{format, string::String, vec::Vec};
use miniz_oxide::deflate::{compress_to_vec, compress_to_vec_zlib};
use miniz_oxide::inflate::{decompress_to_vec_with_limit, decompress_to_vec_zlib_with_limit};

/// zlib's default level.
pub const DEFAULT_LEVEL: i32 = -1;

fn level(level: i32) -> Result<u8, String> {
    match level {
        -1 => Ok(6),
        0..=9 => Ok(level as u8),
        _ => Err(String::from("Bad compression level")),
    }
}

/// Adler-32 of `data`, continued from `seed` (1 for a fresh checksum).
pub fn adler32_from(seed: u32, data: &[u8]) -> u32 {
    let mut sum = adler2::Adler32::from_checksum(seed);
    sum.write_slice(data);
    sum.checksum()
}

pub fn zlib_compress(data: &[u8], lvl: i32) -> Result<Vec<u8>, String> {
    Ok(compress_to_vec_zlib(data, level(lvl)?))
}

pub fn deflate(data: &[u8], lvl: i32) -> Result<Vec<u8>, String> {
    Ok(compress_to_vec(data, level(lvl)?))
}

pub fn gzip_compress(data: &[u8], lvl: i32) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(data.len() / 2 + 32);
    out.extend_from_slice(&[0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 255]);
    out.extend_from_slice(&compress_to_vec(data, level(lvl)?));
    out.extend_from_slice(&crc32_from(0, data).to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    Ok(out)
}

/// `limit` bounds the output length.
pub fn zlib_decompress(data: &[u8], limit: usize) -> Result<Vec<u8>, String> {
    decompress_to_vec_zlib_with_limit(data, limit).map_err(|e| format!("Error -3 while decompressing data: {:?}", e.status))
}

pub fn inflate(data: &[u8], limit: usize) -> Result<Vec<u8>, String> {
    decompress_to_vec_with_limit(data, limit).map_err(|e| format!("Error -3 while decompressing data: {:?}", e.status))
}

pub fn gzip_decompress(data: &[u8], limit: usize) -> Result<Vec<u8>, String> {
    let bad = || String::from("Not a gzipped file");
    if data.len() < 18 || data[0] != 0x1f || data[1] != 0x8b || data[2] != 8 {
        return Err(bad());
    }
    let flags = data[3];
    let mut at = 10;
    if flags & 4 != 0 {
        let n = usize::from(*data.get(at).ok_or_else(bad)?) | usize::from(*data.get(at + 1).ok_or_else(bad)?) << 8;
        at += 2 + n;
    }
    for bit in [8, 16] {
        if flags & bit != 0 {
            at += data.get(at..).ok_or_else(bad)?.iter().position(|&b| b == 0).ok_or_else(bad)? + 1;
        }
    }
    if flags & 2 != 0 {
        at += 2;
    }
    let body = data.get(at..data.len() - 8).ok_or_else(bad)?;
    let out = inflate(body, limit)?;
    let trailer = &data[data.len() - 8..];
    if u32::from_le_bytes([trailer[0], trailer[1], trailer[2], trailer[3]]) != crc32_from(0, &out) {
        return Err(String::from("CRC check failed"));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        let data: Vec<u8> = (0..20_000u32).map(|i| (i % 251) as u8).collect();
        assert_eq!(zlib_decompress(&zlib_compress(&data, -1).unwrap(), usize::MAX).unwrap(), data);
        assert_eq!(inflate(&deflate(&data, 9).unwrap(), usize::MAX).unwrap(), data);
        assert_eq!(gzip_decompress(&gzip_compress(&data, 6).unwrap(), usize::MAX).unwrap(), data);
        assert_eq!(adler32_from(1, b"Wikipedia"), 0x11e6_0398);
    }
}
