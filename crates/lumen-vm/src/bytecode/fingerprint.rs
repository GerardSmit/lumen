//! Op table fingerprint shared by hosted and freestanding images.
//! Evaluate at compile time for fixed layouts to keep the names out of ROM.
use super::op::{Aux, Format, Op, EXT_BASE};

pub(super) const fn layout(format: u32, size: usize, payload: usize, codec: u64) -> u64 {
    let mut h = Fnv(lumen_common::fasthash::FNV1A64_OFFSET);
    h.u64(format as u64);
    h.u64(size as u64);
    h.u64(payload as u64);
    let mut b = 0;
    while b < EXT_BASE as usize {
        if b < Op::COUNT {
            let i = Op::ALL[b].info();
            h.bytes(i.name.as_bytes());
            h.u64(match i.format {
                Format::Abc => 1,
                Format::Ad => 2,
                Format::E => 3,
            });
            h.u64(match i.aux {
                Aux::None => 1,
                Aux::One => 2,
                Aux::KeyIc => 3,
            });
            h.u64(i.flags as u64);
        } else {
            h.u64(0);
        }
        b += 1;
    }
    h.u64(codec);
    h.0
}

pub(super) struct Fnv(u64);

#[cfg(feature = "jit")]
impl core::hash::Hasher for Fnv {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        self.bytes(bytes);
    }
}

#[cfg(feature = "jit")]
impl Default for Fnv {
    fn default() -> Self {
        Fnv(lumen_common::fasthash::FNV1A64_OFFSET)
    }
}

impl Fnv {
    /// Length-prefixed, so adjacent fields cannot run together.
    const fn bytes(&mut self, b: &[u8]) {
        self.u64(b.len() as u64);
        self.0 = lumen_common::fasthash::fnv1a64(self.0, b);
    }
    const fn u64(&mut self, v: u64) {
        self.0 = lumen_common::fasthash::fnv1a64(self.0, &v.to_le_bytes());
    }
}
