//! Zstandard streams, with the pure Rust implementation on targets without libzstd.
use super::OUTPUT_LIMIT;

#[cfg(not(any(target_arch = "wasm32", target_os = "none", target_env = "musl")))]
pub fn zstd_compress(data: &[u8]) -> Vec<u8> {
    zstd::stream::encode_all(data, 0).expect("in-memory zstd compression")
}
/// Read `reader` to its end, stopping with [`OUTPUT_LIMIT`] one byte past `limit`.
fn read_limited(reader: &mut impl std::io::Read, limit: usize) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let mut out = Vec::new();
    reader
        .take((limit as u64).saturating_add(1))
        .read_to_end(&mut out)
        .map_err(|e| e.to_string())?;
    if out.len() > limit {
        return Err(OUTPUT_LIMIT.into());
    }
    Ok(out)
}

pub fn zstd_decompress(data: &[u8]) -> Result<Vec<u8>, String> {
    zstd_decompress_limited(data, usize::MAX)
}
/// [`zstd_decompress`], failing with [`OUTPUT_LIMIT`] once the output passes `limit` bytes.
#[cfg(not(any(target_arch = "wasm32", target_os = "none", target_env = "musl")))]
pub fn zstd_decompress_limited(data: &[u8], limit: usize) -> Result<Vec<u8>, String> {
    let mut decoder = zstd::stream::read::Decoder::new(data).map_err(|e| e.to_string())?;
    read_limited(&mut decoder, limit)
}
#[cfg(any(target_arch = "wasm32", target_os = "none", target_env = "musl"))]
pub fn zstd_compress(data: &[u8]) -> Vec<u8> {
    ruzstd::encoding::compress_to_vec(data, ruzstd::encoding::CompressionLevel::Fastest)
}
#[cfg(any(target_arch = "wasm32", target_os = "none", target_env = "musl"))]
pub fn zstd_decompress_limited(data: &[u8], limit: usize) -> Result<Vec<u8>, String> {
    let mut decoder = ruzstd::decoding::StreamingDecoder::new(data).map_err(|e| e.to_string())?;
    read_limited(&mut decoder, limit)
}

/// A Zstandard decompressor fed in pieces: `zstd`'s streaming context, or `ruzstd`'s frame
/// decoder on the targets that have no C library (it buffers input until a whole block is there).
#[cfg(not(any(target_arch = "wasm32", target_os = "none", target_env = "musl")))]
pub struct ZstdDecoder {
    inner: zstd::stream::raw::Decoder<'static>,
}

#[cfg(not(any(target_arch = "wasm32", target_os = "none", target_env = "musl")))]
impl ZstdDecoder {
    pub fn new() -> Result<Self, String> {
        Ok(ZstdDecoder {
            inner: zstd::stream::raw::Decoder::new().map_err(|e| e.to_string())?,
        })
    }

    /// Returns `(consumed, produced, finished)`; `finished` once the frame is complete and every
    /// byte of it has been handed out. `input_ended` says no further input will follow.
    pub fn run(
        &mut self,
        input: &[u8],
        output: &mut [u8],
        _input_ended: bool,
    ) -> Result<(usize, usize, bool), String> {
        use zstd::stream::raw::{InBuffer, OutBuffer, Operation};
        let mut source = InBuffer::around(input);
        let mut sink = OutBuffer::around(output);
        let hint = self
            .inner
            .run(&mut source, &mut sink)
            .map_err(|e| e.to_string())?;
        Ok((source.pos(), sink.pos(), hint == 0))
    }
}

#[cfg(any(target_arch = "wasm32", target_os = "none", target_env = "musl"))]
pub struct ZstdDecoder {
    frame: ruzstd::decoding::FrameDecoder,
    pending: Vec<u8>,
    started: bool,
}

#[cfg(any(target_arch = "wasm32", target_os = "none", target_env = "musl"))]
impl ZstdDecoder {
    /// Largest block (128 KiB) plus its header and the largest frame header.
    const WINDOW: usize = (128 << 10) + 3 + 18;

    pub fn new() -> Result<Self, String> {
        Ok(ZstdDecoder {
            frame: ruzstd::decoding::FrameDecoder::new(),
            pending: Vec::new(),
            started: false,
        })
    }

    /// As the `zstd` build's `run`. All of `input` is taken in; at most one block window of it is
    /// decoded per call, so the output of a step stays bounded by what that window can expand to.
    pub fn run(
        &mut self,
        input: &[u8],
        output: &mut [u8],
        input_ended: bool,
    ) -> Result<(usize, usize, bool), String> {
        self.pending.extend_from_slice(input);
        loop {
            let window = &self.pending[..self.pending.len().min(Self::WINDOW)];
            if !self.started && !input_ended && window.len() < 18 {
                return Ok((input.len(), 0, false));
            }
            let (read, written) = self
                .frame
                .decode_from_to(window, output)
                .map_err(|e| e.to_string())?;
            self.started = true;
            self.pending.drain(..read);
            let finished = self.frame.is_finished() && self.frame.can_collect() == 0;
            if written > 0 || read == 0 || finished {
                return Ok((input.len(), written, finished));
            }
        }
    }
}
