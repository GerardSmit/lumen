//! Operations on runs of little-endian elements. A rest of the bytes that is no whole element stays as it is.

use super::format::{load_f64, load_int, ByteOrder, ElemKind};

fn arrays<const N: usize>(bytes: &mut [u8]) -> &mut [[u8; N]] {
    // SAFETY: an array of bytes has the alignment of a byte, and this many of them lie in `bytes`.
    unsafe { core::slice::from_raw_parts_mut(bytes.as_mut_ptr().cast(), bytes.len() / N) }
}

/// Put the elements in the opposite order.
pub fn reverse_elements(kind: ElemKind, bytes: &mut [u8]) {
    match kind.size() {
        2 => arrays::<2>(bytes).reverse(),
        4 => arrays::<4>(bytes).reverse(),
        8 => arrays::<8>(bytes).reverse(),
        _ => bytes.reverse(),
    }
}

/// A key that orders the bits of a float of `width` bits, where `infinity` are those of infinity: by value,
/// -0 before +0, every NaN last.
fn float_key(bits: u64, width: u32, infinity: u64) -> u64 {
    let sign = 1 << (width - 1);
    if bits & !sign > infinity {
        u64::MAX
    } else if bits & sign != 0 {
        !bits & (u64::MAX >> (64 - width))
    } else {
        bits | sign
    }
}

/// Sort the elements by ascending value. Floats have -0 before +0 and NaNs, which keep their bits, last.
pub fn sort_elements(kind: ElemKind, bytes: &mut [u8]) {
    macro_rules! by {
        ($int:ty) => {
            arrays(bytes).sort_unstable_by_key(|&e| <$int>::from_le_bytes(e))
        };
        ($int:ty, $infinity:expr) => {
            arrays(bytes).sort_unstable_by_key(|&e| float_key(<$int>::from_le_bytes(e).into(), <$int>::BITS, $infinity))
        };
    }
    match kind {
        ElemKind::I8 => bytes.sort_unstable_by_key(|&b| b as i8),
        ElemKind::U8 | ElemKind::U8Clamped | ElemKind::Bool | ElemKind::Char => bytes.sort_unstable(),
        ElemKind::I16 => by!(i16),
        ElemKind::U16 => by!(u16),
        ElemKind::I32 => by!(i32),
        ElemKind::U32 => by!(u32),
        ElemKind::I64 => by!(i64),
        ElemKind::U64 => by!(u64),
        ElemKind::F16 => by!(u16, 0x7c00),
        ElemKind::F32 => by!(u32, 0x7f80_0000),
        ElemKind::F64 => by!(u64, 0x7ff0_0000_0000_0000),
    }
}

/// The index of the last element that equals `needle` as a number. NaN equals nothing.
pub fn rfind_number(kind: ElemKind, bytes: &[u8], needle: f64) -> Option<usize> {
    bytes.chunks_exact(kind.size()).rposition(|e| load_f64(kind, e, ByteOrder::Little) == needle)
}

/// The index of the first element of an integer kind that is exactly `needle`, or of the last with `from_end`.
pub fn find_integer(kind: ElemKind, bytes: &[u8], needle: i128, from_end: bool) -> Option<usize> {
    let mut all = bytes.chunks_exact(kind.size()).map(|e| load_int(kind, e, ByteOrder::Little));
    if from_end {
        all.rposition(|n| n == needle)
    } else {
        all.position(|n| n == needle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reverses_whole_elements() {
        let mut bytes = [1, 2, 3, 4, 5, 6, 7];
        reverse_elements(ElemKind::U16, &mut bytes);
        assert_eq!(bytes, [5, 6, 3, 4, 1, 2, 7]);
        reverse_elements(ElemKind::U8, &mut bytes);
        assert_eq!(bytes, [7, 2, 1, 4, 3, 6, 5]);
    }

    #[test]
    fn sorts_integers_by_value() {
        let mut bytes = [1, 0xff, 0x80, 0x7f];
        sort_elements(ElemKind::I8, &mut bytes);
        assert_eq!(bytes, [0x80, 0xff, 1, 0x7f]);
        sort_elements(ElemKind::U8, &mut bytes);
        assert_eq!(bytes, [1, 0x7f, 0x80, 0xff]);
        let mut bytes = [0, 1, 0xff, 0xff, 2, 0];
        sort_elements(ElemKind::I16, &mut bytes);
        assert_eq!(bytes, [0xff, 0xff, 2, 0, 0, 1]);
    }

    #[test]
    fn sorts_floats_with_signed_zeros_and_nans() {
        let nan = f32::from_bits(0xffc0_0001);
        let given = [nan, 0.0, f32::INFINITY, -0.0, -1.0, f32::NEG_INFINITY, 1.0];
        let sorted = [f32::NEG_INFINITY, -1.0, -0.0, 0.0, 1.0, f32::INFINITY, nan];
        let mut bytes = [0; 28];
        for (e, n) in bytes.chunks_exact_mut(4).zip(given) {
            e.copy_from_slice(&n.to_le_bytes());
        }
        sort_elements(ElemKind::F32, &mut bytes);
        for (e, n) in bytes.chunks_exact(4).zip(sorted) {
            assert_eq!(e, n.to_le_bytes());
        }
    }

    #[test]
    fn finds_from_either_end() {
        let bytes = [3, 0, 4, 0, 3, 0];
        assert_eq!(rfind_number(ElemKind::U16, &bytes, 3.0), Some(2));
        assert_eq!(rfind_number(ElemKind::U16, &bytes, 3.5), None);
        assert_eq!(find_integer(ElemKind::U16, &bytes, 3, false), Some(0));
        assert_eq!(find_integer(ElemKind::U16, &bytes, 3, true), Some(2));
        assert_eq!(find_integer(ElemKind::U16, &bytes, -1, false), None);
    }
}
