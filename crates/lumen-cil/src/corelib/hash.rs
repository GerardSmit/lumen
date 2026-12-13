//! Marvin32, the seeded hash behind .NET's `string.GetHashCode()` and `HashCode`'s string paths.
//!
//! CoreLib's managed version reads the data through `Unsafe.ReadUnaligned`; a CIL runtime replaces
//! `Marvin.ComputeHash32` by [`marvin32`] so hashing a dictionary key is one native call.

#[inline]
fn block(p0: &mut u32, p1: &mut u32) {
    *p1 ^= *p0;
    *p0 = p0.rotate_left(20);
    *p0 = p0.wrapping_add(*p1);
    *p1 = p1.rotate_left(9);
    *p1 ^= *p0;
    *p0 = p0.rotate_left(27);
    *p0 = p0.wrapping_add(*p1);
    *p1 = p1.rotate_left(19);
}

/// `Marvin.ComputeHash32(data, seed)`: the seed's low and high words start the two state words.
pub fn marvin32(data: &[u8], seed: u64) -> i32 {
    let (mut p0, mut p1) = (seed as u32, (seed >> 32) as u32);
    let mut chunks = data.chunks_exact(4);
    for c in &mut chunks {
        p0 = p0.wrapping_add(u32::from_le_bytes([c[0], c[1], c[2], c[3]]));
        block(&mut p0, &mut p1);
    }
    let mut last = 0x80u32;
    for &b in chunks.remainder().iter().rev() {
        last = last << 8 | b as u32;
    }
    p0 = p0.wrapping_add(last);
    block(&mut p0, &mut p1);
    block(&mut p0, &mut p1);
    (p1 ^ p0) as i32
}

/// `string.GetHashCode()` of UTF-16 `units` under `seed` (the code units, little-endian).
pub fn marvin32_utf16(units: &[u16], seed: u64) -> i32 {
    let (mut p0, mut p1) = (seed as u32, (seed >> 32) as u32);
    let mut pairs = units.chunks_exact(2);
    for c in &mut pairs {
        p0 = p0.wrapping_add(c[0] as u32 | (c[1] as u32) << 16);
        block(&mut p0, &mut p1);
    }
    let last = match pairs.remainder() {
        [u] => 0x80_0000 | *u as u32,
        _ => 0x80,
    };
    p0 = p0.wrapping_add(last);
    block(&mut p0, &mut p1);
    block(&mut p0, &mut p1);
    (p1 ^ p0) as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEED: u64 = 0xBEF4_05C1_4477_48BD;

    // `new string(units[..n]).GetHashCode()` under `Marvin.DefaultSeed == SEED`, from CoreCLR 10.
    const UNITS: [u16; 17] = [
        0x0061, 0x0068, 0x041F, 0x0076, 0x0063, 0x041A, 0x0071, 0x0078, 0x0415, 0x006C, 0x0073, 0x042A, 0x0067,
        0x006E, 0x0425, 0x0062, 0x0069,
    ];
    const EXPECTED: [i32; 18] = [
        -198663931, -1200681637, 1309398958, -1087267156, 36793207, -2027543330, -1979555789, 1924943889,
        1122746650, -379446297, -460968441, 958973754, 1292829834, -1068154964, 59127494, -1298894848,
        -1335306532, 375701602,
    ];

    #[test]
    fn string_hashes_match_coreclr() {
        for (n, want) in EXPECTED.iter().enumerate() {
            assert_eq!(marvin32_utf16(&UNITS[..n], SEED), *want, "length {n}");
        }
    }

    #[test]
    fn byte_and_unit_forms_agree() {
        for n in 0..=UNITS.len() {
            let bytes: Vec<u8> = UNITS[..n].iter().flat_map(|u| u.to_le_bytes()).collect();
            assert_eq!(marvin32(&bytes, SEED), marvin32_utf16(&UNITS[..n], SEED));
        }
    }
}
