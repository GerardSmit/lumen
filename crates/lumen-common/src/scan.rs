//! Bounded byte/UTF-16 scans shared by parsers and string adapters.

use alloc::{string::String, vec, vec::Vec};

/// Length of the leading ASCII decimal digits and, for one through fifteen
/// digits, their value (exact in both i64 and binary64). The length is
/// available even when a lexer needs to continue into a longer literal.
#[cfg(any(feature = "hosted", feature = "json", feature = "portable-numbers-text"))]
#[inline]
pub fn decimal_prefix(bytes: &[u8]) -> (usize, Option<i64>) {
    let mut value = 0i64;
    let mut len = 0;
    for &byte in bytes {
        let digit = byte.wrapping_sub(b'0');
        if digit > 9 { break; }
        value = value.wrapping_mul(10).wrapping_add(i64::from(digit));
        len += 1;
    }
    (len, (1..=15).contains(&len).then_some(value))
}

/// Length and exact value of a short decimal integer at the start of source text.
/// Leave a possible fraction, digit separator, base prefix, exponent or suffix to
/// the caller's full lexer. Rules for leading zeros and Unicode remain with it too.
#[cfg(feature = "hosted")]
#[inline]
pub fn plain_decimal_integer(bytes: &[u8]) -> Option<(usize, i64)> {
    // One digit past the exact range of decimal_prefix suffices to decline a long literal.
    let (len, value) = decimal_prefix(&bytes[..bytes.len().min(16)]);
    let value = value?;
    if bytes.get(len).is_some_and(|&b| b == b'.' || ascii_identifier_part::<false>(b)) {
        return None;
    }
    Some((len, value))
}

/// An ASCII identifier continuation. The caller decides what can start a name.
#[inline]
pub const fn ascii_identifier_part<const DOLLAR: bool>(byte: u8) -> bool {
    byte.is_ascii_alphabetic() | byte.is_ascii_digit() | (byte == b'_') | (DOLLAR && byte == b'$')
}

/// Bytes up to the first non-ASCII byte, escape or other non-identifier byte.
/// Digits are accepted even in the first position, so check the start separately.
#[inline]
pub fn ascii_identifier_prefix<const DOLLAR: bool>(bytes: &[u8]) -> usize {
    #[cfg(any(
        all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"),
        all(any(target_arch = "x86", target_arch = "x86_64"), target_feature = "ssse3"),
        all(target_arch = "wasm32", target_feature = "simd128"),
    ))]
    {
        const fn names<const D: bool>() -> AsciiSet {
            let mut ok = [false; 128];
            let mut i = 0;
            while i < ok.len() {
                ok[i] = ascii_identifier_part::<D>(i as u8);
                i += 1;
            }
            AsciiSet::new(ok)
        }
        const { names::<DOLLAR>() }.prefix(bytes)
    }
    #[cfg(not(any(
        all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"),
        all(any(target_arch = "x86", target_arch = "x86_64"), target_feature = "ssse3"),
        all(target_arch = "wasm32", target_feature = "simd128"),
    )))]
    prefix_until(bytes, |b| !ascii_identifier_part::<DOLLAR>(b))
}

/// Offset of the first matching byte or the length of the slice. The
/// predicate may also see later bytes in the same block.
#[inline]
pub fn prefix_until(bytes: &[u8], stop: impl Fn(u8) -> bool) -> usize {
    let mut at = 0;
    if cfg!(any(target_feature = "neon", target_feature = "sse2", target_feature = "simd128")) {
        // A fixed-width, branchless mask lets LLVM vectorize the comparisons.
        // No padding is required, even when a run reaches the end of the source.
        while let Some(block) = bytes[at..].first_chunk::<16>() {
            let mut stops = 0u16;
            for (lane, &byte) in block.iter().enumerate() {
                stops |= u16::from(stop(byte)) << lane;
            }
            if stops != 0 {
                return at + stops.trailing_zeros() as usize;
            }
            at += block.len();
        }
    }
    at + bytes[at..].iter().take_while(|&&b| !stop(b)).count()
}

/// A fixed class of ASCII bytes. Each low nibble selects a byte of
/// membership bits indexed by the high nibble. A high bit always stops a run.
pub struct AsciiSet([u8; 16]);

impl AsciiSet {
    pub const fn new(members: [bool; 128]) -> Self {
        let mut table = [0; 16];
        let mut i = 0;
        while i < 128 {
            if members[i] { table[i & 15] |= 1 << (i >> 4); }
            i += 1;
        }
        Self(table)
    }

    /// The number of initial bytes belonging to this class.
    #[inline]
    pub fn prefix(&self, bytes: &[u8]) -> usize {
        #[allow(unused_mut)]
        let mut at = 0;
        #[cfg(any(
            all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"),
            all(any(target_arch = "x86", target_arch = "x86_64"), target_feature = "ssse3"),
            all(target_arch = "wasm32", target_feature = "simd128"),
        ))]
        const HIGH: [u8; 16] = [1, 2, 4, 8, 16, 32, 64, 128, 0, 0, 0, 0, 0, 0, 0, 0];
        #[cfg(all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"))]
        // SAFETY: NEON is enabled. The two tables and every input block
        // read below each contain exactly sixteen initialized bytes.
        unsafe {
            use core::arch::aarch64::*;
            let high = vld1q_u8(HIGH.as_ptr());
            let low = vld1q_u8(self.0.as_ptr());
            while let Some(block) = bytes[at..].first_chunk::<16>() {
                let b = vld1q_u8(block.as_ptr());
                let bits = vqtbl1q_u8(low, vandq_u8(b, vdupq_n_u8(15)));
                let bit = vqtbl1q_u8(high, vshrq_n_u8::<4>(b));
                let yes = vtstq_u8(bits, bit);
                // Keep four bits of each all-zero or all-one byte. The first
                // byte is the low nibble in the little-endian result.
                let pairs = vshrn_n_u16::<4>(vreinterpretq_u16_u8(yes));
                let mask = vget_lane_u64::<0>(vreinterpret_u64_u8(pairs));
                if mask != u64::MAX {
                    return at + (mask.trailing_ones() as usize >> 2);
                }
                at += 16;
            }
        }
        #[cfg(all(any(target_arch = "x86", target_arch = "x86_64"), target_feature = "ssse3"))]
        // SAFETY: SSSE3 is enabled. Both tables and every input block
        // are exactly sixteen bytes. No load needs alignment or padding.
        unsafe {
            #[cfg(target_arch = "x86")]
            use core::arch::x86::*;
            #[cfg(target_arch = "x86_64")]
            use core::arch::x86_64::*;
            let high = _mm_loadu_si128(HIGH.as_ptr().cast());
            let low = _mm_loadu_si128(self.0.as_ptr().cast());
            let nibble = _mm_set1_epi8(15);
            while let Some(block) = bytes[at..].first_chunk::<16>() {
                let b = _mm_loadu_si128(block.as_ptr().cast());
                let bits = _mm_shuffle_epi8(low, b);
                let bit = _mm_shuffle_epi8(high, _mm_and_si128(_mm_srli_epi16::<4>(b), nibble));
                let stop = _mm_cmpeq_epi8(_mm_and_si128(bits, bit), _mm_setzero_si128());
                let mask = _mm_movemask_epi8(stop);
                if mask != 0 { return at + mask.trailing_zeros() as usize; }
                at += 16;
            }
        }
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        // SAFETY: SIMD is enabled. Both tables and every input block
        // have all sixteen initialized bytes required by v128_load.
        unsafe {
            use core::arch::wasm32::*;
            let high = v128_load(HIGH.as_ptr().cast());
            let low = v128_load(self.0.as_ptr().cast());
            while let Some(block) = bytes[at..].first_chunk::<16>() {
                let b = v128_load(block.as_ptr().cast());
                let bits = i8x16_swizzle(low, v128_and(b, u8x16_splat(15)));
                let bit = i8x16_swizzle(high, u8x16_shr(b, 4));
                let mask = i8x16_bitmask(i8x16_eq(v128_and(bits, bit), u8x16_splat(0)));
                if mask != 0 { return at + mask.trailing_zeros() as usize; }
                at += 16;
            }
        }
        at + bytes[at..].iter().take_while(|&&b| {
            b < 128 && self.0[(b & 15) as usize] & (1 << (b >> 4)) != 0
        }).count()
    }
}

/// A lexer-local cache of short spellings and the immutable result of
/// classifying them, e.g. a keyword or an interned identifier. Key comparison
/// covers every byte, including zeros. Collisions just replace one entry.
pub struct WordCache<T> {
    short: Vec<Option<(u64, T)>>,
    long: Vec<Option<([u64; 2], T)>>,
}

impl<T> Default for WordCache<T> {
    fn default() -> Self {
        Self { short: Vec::new(), long: Vec::new() }
    }
}

impl<T: Clone> WordCache<T> {
    /// Classify the first `len` bytes of `rest`. The result must depend only
    /// on the spelling. Small inputs allocate no table.
    #[inline(always)]
    pub fn classify(&mut self, rest: &[u8], len: usize, read: impl FnOnce() -> T) -> T {
        // Encode a run of at most eight bytes. The last byte gives the
        // length unless it holds part of an eight-byte word. Decline
        // arbitrary binary strings that would make these ambiguous.
        #[inline(always)]
        fn pack(bytes: &[u8], len: usize) -> Option<u64> {
            let block = bytes.first_chunk::<8>()?;
            let bits = u64::from_le_bytes(*block);
            if len < 8 {
                Some((bits & ((1u64 << (len * 8)) - 1)) | (len as u64) << 56)
            } else if len == 8 && block[7] >= 8 {
                Some(bits)
            } else {
                None
            }
        }

        #[inline(always)]
        fn cached<K: Eq, T: Clone, const N: usize>(
            table: &mut Vec<Option<(K, T)>>, key: K, hash: u64,
            remaining: usize, read: impl FnOnce() -> T,
        ) -> T {
            // The hash selects one of N slots. Small sources use a
            // power-of-two subset to limit initialization and drop costs.
            if table.is_empty() {
                if remaining < 2048 { return read(); }
                let slots = if remaining < 8192 { N / 8 } else if remaining < 32768 { N / 2 } else { N };
                table.resize_with(slots, || None);
            }
            let slot = (hash.wrapping_mul(0x9e3779b97f4a7c15) >> (64 - N.ilog2())) as usize;
            let mask = table.len() - 1;
            let cell = &mut table[slot & mask];
            if let Some((old, token)) = cell {
                if key == *old { return token.clone(); }
            }
            let token = read();
            *cell = Some((key, token.clone()));
            token
        }

        if len <= 8 {
            let Some(key) = pack(rest, len) else { return read() };
            cached::<_, _, 1024>(&mut self.short, key, key, rest.len(), read)
        } else {
            let Some((start, tail)) = rest.split_first_chunk::<8>() else { return read() };
            let Some(high) = pack(tail, len - 8) else { return read() };
            let low = u64::from_le_bytes(*start);
            let hash = low.rotate_left(21) ^ high;
            cached::<_, _, 256>(&mut self.long, [low, high], hash, rest.len(), read)
        }
    }
}

/// Match a reserved word after ruling out impossible first-byte / length
/// pairs in a static table. Longer words share the last bit. The final
/// literal comparison also handles collisions and non-ASCII input.
#[macro_export]
macro_rules! keyword {
    ($text:expr, $($word:literal => $kind:expr),+ $(,)?) => {{
        const LENGTHS: [u16; 256] = {
            let mut lengths = [0u16; 256];
            $(
                let n = $word.len();
                lengths[$word.as_bytes()[0] as usize] |= 1 << if n < 15 { n } else { 15 };
            )+
            lengths
        };
        let name: &str = $text;
        if name.as_bytes().first().is_some_and(|&b| LENGTHS[b as usize] & (1 << name.len().min(15)) != 0) {
            match name {
                $($word => Some($kind),)+
                _ => None,
            }
        } else {
            None
        }
    }};
}

/// Initial space for a source file's tokens. Three bytes per token
/// leaves room for dense punctuation. Bound the estimate for large
/// comments, data literals and files whose function bodies will be skipped.
#[inline]
pub fn token_capacity(source_len: usize) -> usize {
    (source_len / 3 + 1).min(16 * 1024)
}

/// Append a syntax node to a list. A single argument, declaration or block
/// statement is common. If the parser sees its terminator already, the
/// first allocation need only hold one item. Longer lists grow normally.
#[inline]
pub fn push_node<T>(items: &mut Vec<T>, item: T, last: bool) {
    if items.capacity() == 0 && last {
        *items = vec![item];
    } else {
        items.push(item);
    }
}

/// A parser reads a nonempty token stream ending in an EOF sentinel.
/// Lookahead stops at the sentinel. Consuming a token borrows it so
/// advancing past unused text never clones a name, string or template.
pub trait TokenStream: core::ops::Index<usize> {
    fn token_count(&self) -> usize;

    #[inline]
    fn ahead(&self, pos: usize, n: usize) -> &Self::Output {
        &self[pos.saturating_add(n).min(self.token_count() - 1)]
    }

    #[inline]
    fn advance_token(&self, pos: &mut usize) -> &Self::Output {
        let at = *pos;
        if at + 1 < self.token_count() {
            *pos += 1;
        }
        &self[at]
    }
}

impl<T> TokenStream for [T] {
    #[inline]
    fn token_count(&self) -> usize {
        self.len()
    }
}

/// Fixed ASCII operators of one to four bytes. Entries in a bucket retain
/// source order, so putting longer operators first implements maximal munch.
/// A first-byte lookup gives the fallback single-character token and a
/// filter for possible second bytes. The filter can overestimate, so every
/// multi-byte match compares its full suffix. Slots are one-based.
pub struct AsciiTokens<const N: usize> {
    first: [Head; 128],
    suffixes: [Suffix; N],
}

#[derive(Clone, Copy)]
struct Head {
    single: u8,
    next: u8,
    seconds: u16,
}

#[derive(Clone, Copy)]
struct Suffix {
    bytes: [u8; 3],
    len: u8,
    next: u8,
}

impl<const N: usize> AsciiTokens<N> {
    pub const fn new(tokens: &[&str]) -> Self {
        assert!(tokens.len() == N && N <= u8::MAX as usize);
        let empty = Suffix { bytes: [0; 3], len: 0, next: 0 };
        let row = Head { single: 0, next: 0, seconds: 0 };
        let mut table = Self { first: [row; 128], suffixes: [empty; N] };
        let mut i = N;
        while i != 0 {
            i -= 1;
            let bytes = tokens[i].as_bytes();
            assert!(!bytes.is_empty() && bytes.len() <= 4 && bytes.is_ascii());
            let head = &mut table.first[bytes[0] as usize];
            let slot = i as u8 + 1;
            if bytes.len() == 1 {
                // A short spelling hides every later alternative in this bucket.
                *head = Head { single: slot, ..row };
            } else {
                let suffix = &mut table.suffixes[i];
                suffix.next = head.next;
                while (suffix.len as usize) + 1 < bytes.len() {
                    let k = suffix.len as usize;
                    suffix.bytes[k] = bytes[k + 1];
                    suffix.len += 1;
                }
                head.next = slot;
                head.seconds |= 1 << (bytes[1] & 15);
            }
        }
        table
    }

    /// Index of an unambiguous single-byte token. When any longer
    /// spelling takes priority, the lexer must use `find` instead.
    pub const fn single(&self, first: u8) -> Option<usize> {
        if first >= 128 { return None; }
        let head = self.first[first as usize];
        if head.single == 0 || head.next != 0 { None } else { Some(head.single as usize - 1) }
    }

    /// Index of the first matching token at the cursor. Accept either source
    /// bytes or decoded characters without converting the input.
    #[inline(always)]
    pub fn find<C: Copy + Into<u32>>(&self, input: &[C]) -> Option<usize> {
        let head = *self.first.get((*input.first()?).into() as usize)?;
        if head.next != 0 {
            if let Some(&next) = input.get(1) {
                let second = next.into();
                if head.seconds & (1 << (second & 15)) != 0 {
                    return self.longer(input, head, second);
                }
            }
        }
        head.single.checked_sub(1).map(usize::from)
    }

    #[inline(always)]
    fn longer<C: Copy + Into<u32>>(&self, input: &[C], head: Head, second: u32) -> Option<usize> {
        let at = |i| input.get(i).copied().map_or(256, Into::<u32>::into);
        let third = at(2);
        let mut slot = head.next;
        while slot != 0 {
            let i = slot as usize - 1;
            let suffix = self.suffixes[i];
            let [a, b, c] = suffix.bytes;
            if second == a as u32 && (suffix.len == 1
                || third == b as u32 && (suffix.len == 2 || at(3) == c as u32))
            {
                return Some(i);
            }
            slot = suffix.next;
        }
        head.single.checked_sub(1).map(usize::from)
    }
}

/// Whether a character is Unicode white space or the byte order mark, but not NEXT LINE (U+0085).
pub fn space_or_mark(c: char) -> bool {
    c.is_whitespace() && c != '\u{85}' || c == '\u{feff}'
}

/// Whether text is empty or consists only of WHATWG ASCII whitespace.
/// Non-ASCII spaces and vertical tab are not included. This borrows the input
/// and shares the exact byte classifier used by forgiving decoding and URLs.
#[cfg(feature = "hosted")]
pub fn is_ascii_whitespace_only(text: &str) -> bool {
    text.bytes().all(crate::codec::is_ascii_whitespace)
}

/// Strip and collapse WHATWG ASCII whitespace across borrowed text chunks.
/// Adjacent chunks remain adjacent unless the input contained whitespace.
/// Non-ASCII spaces and vertical tab are preserved. Only the result is stored.
pub fn strip_and_collapse_ascii_whitespace<'a>(parts: impl IntoIterator<Item = &'a str>) -> String {
    let mut result = String::new();
    let mut pending_space = false;
    for part in parts {
        for character in part.chars() {
            if matches!(character, '\t' | '\n' | '\u{000c}' | '\r' | ' ') {
                pending_space = !result.is_empty();
            } else {
                if pending_space {
                    result.push(' ');
                    pending_space = false;
                }
                result.push(character);
            }
        }
    }
    result
}

/// Append the leading BMP scalars as UTF-16; return the consumed UTF-8 bytes.
/// Supplementary scalars are left to the caller's string representation policy.
pub fn utf8_bmp_prefix(text: &str, out: &mut Vec<u16>) -> usize {
    let bytes = text.as_bytes();
    let mut at = 0;
    let (mut window, mut resume) = (16, usize::MAX);
    while at < bytes.len() {
        #[cfg(target_arch = "x86_64")]
        unsafe {
            use core::arch::x86_64::*;
            if bytes.len() - at >= 16 {
                let block = _mm_loadu_si128(bytes.as_ptr().add(at).cast());
                let zero = _mm_setzero_si128();
                if _mm_movemask_epi8(block) == 0 {
                    let mut units = [0; 16];
                    _mm_storeu_si128(units.as_mut_ptr().cast(), _mm_unpacklo_epi8(block, zero));
                    _mm_storeu_si128(
                        units.as_mut_ptr().add(8).cast(),
                        _mm_unpackhi_epi8(block, zero),
                    );
                    out.extend_from_slice(&units);
                    at += 16;
                    continue;
                }
                // Validated UTF-8 plus this lane pattern proves eight two-byte scalars.
                let pattern = _mm_and_si128(block, _mm_set1_epi16(0xc0e0u16 as i16));
                if _mm_movemask_epi8(_mm_cmpeq_epi16(pattern, _mm_set1_epi16(0x80c0u16 as i16)))
                    == 0xffff
                {
                    let units = _mm_or_si128(
                        _mm_slli_epi16::<6>(_mm_and_si128(block, _mm_set1_epi16(31))),
                        _mm_and_si128(_mm_srli_epi16::<8>(block), _mm_set1_epi16(63)),
                    );
                    let mut lanes = [0; 8];
                    _mm_storeu_si128(lanes.as_mut_ptr().cast(), units);
                    out.extend_from_slice(&lanes);
                    at += 16;
                    continue;
                }
                // Mixed block: take its ASCII prefix so mixed text does not retry per character.
                let ascii = (_mm_movemask_epi8(block) as u32).trailing_zeros() as usize;
                if ascii != 0 {
                    let mut units = [0; 16];
                    _mm_storeu_si128(units.as_mut_ptr().cast(), _mm_unpacklo_epi8(block, zero));
                    _mm_storeu_si128(
                        units.as_mut_ptr().add(8).cast(),
                        _mm_unpackhi_epi8(block, zero),
                    );
                    out.extend_from_slice(&units[..ascii]);
                    at += ascii;
                }
            }
        }
        #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
        unsafe {
            use core::arch::aarch64::*;
            if bytes.len() - at >= 16 {
                let block = vld1q_u8(bytes.as_ptr().add(at));
                if vmaxvq_u8(block) < 128 {
                    let mut units = [0; 16];
                    vst1q_u16(units.as_mut_ptr(), vmovl_u8(vget_low_u8(block)));
                    vst1q_u16(units.as_mut_ptr().add(8), vmovl_high_u8(block));
                    out.extend_from_slice(&units);
                    at += 16;
                    continue;
                }
                let pair = vld2_u8(bytes.as_ptr().add(at));
                if vminv_u8(pair.0) >= 0xc2
                    && vmaxv_u8(pair.0) <= 0xdf
                    && vminv_u8(vceq_u8(vand_u8(pair.1, vdup_n_u8(0xc0)), vdup_n_u8(0x80))) != 0
                {
                    let units = vorrq_u16(
                        vshlq_n_u16::<6>(vmovl_u8(vand_u8(pair.0, vdup_n_u8(31)))),
                        vmovl_u8(vand_u8(pair.1, vdup_n_u8(63))),
                    );
                    let mut block = [0; 8];
                    vst1q_u16(block.as_mut_ptr(), units);
                    out.extend_from_slice(&block);
                    at += 16;
                    continue;
                }
            }
            if bytes.len() - at >= 24 {
                let triple = vld3_u8(bytes.as_ptr().add(at));
                // `text` is validated UTF-8. The lane pattern ensures these are eight
                // complete three-byte scalars, so overlongs/surrogates are impossible.
                let continuations = vand_u8(triple.1, triple.2);
                let high = vorr_u8(triple.1, triple.2);
                if vminv_u8(triple.0) >= 0xe0
                    && vmaxv_u8(triple.0) <= 0xef
                    && vminv_u8(vceq_u8(
                        vand_u8(continuations, vdup_n_u8(0xc0)),
                        vdup_n_u8(0x80),
                    )) != 0
                    && vmaxv_u8(vand_u8(high, vdup_n_u8(0x40))) == 0
                {
                    let units = vorrq_u16(
                        vshlq_n_u16::<12>(vmovl_u8(vand_u8(triple.0, vdup_n_u8(15)))),
                        vorrq_u16(
                            vshlq_n_u16::<6>(vmovl_u8(vand_u8(triple.1, vdup_n_u8(63)))),
                            vmovl_u8(vand_u8(triple.2, vdup_n_u8(63))),
                        ),
                    );
                    let mut block = [0; 8];
                    vst1q_u16(block.as_mut_ptr(), units);
                    out.extend_from_slice(&block);
                    at += 24;
                    continue;
                }
            }
        }
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        unsafe {
            use core::arch::wasm32::*;
            if bytes.len() - at >= 16 {
                let block = v128_load(bytes.as_ptr().add(at).cast());
                if !v128_any_true(v128_and(block, u8x16_splat(0x80))) {
                    let mut units = [0; 16];
                    v128_store(units.as_mut_ptr().cast(), u16x8_extend_low_u8x16(block));
                    v128_store(units.as_mut_ptr().add(8).cast(), u16x8_extend_high_u8x16(block));
                    out.extend_from_slice(&units);
                    at += 16;
                    continue;
                }
                // Validated UTF-8 plus this lane pattern proves eight two-byte scalars.
                let pattern = v128_and(block, u16x8_splat(0xc0e0));
                if i16x8_all_true(i16x8_eq(pattern, u16x8_splat(0x80c0))) {
                    let units = v128_or(
                        u16x8_shl(v128_and(block, u16x8_splat(31)), 6),
                        v128_and(u16x8_shr(block, 8), u16x8_splat(63)),
                    );
                    let mut lanes = [0; 8];
                    v128_store(lanes.as_mut_ptr().cast(), units);
                    out.extend_from_slice(&lanes);
                    at += 16;
                    continue;
                }
                let ascii = (i8x16_bitmask(block) as u32).trailing_zeros() as usize;
                if ascii != 0 {
                    let mut units = [0; 16];
                    v128_store(units.as_mut_ptr().cast(), u16x8_extend_low_u8x16(block));
                    v128_store(units.as_mut_ptr().add(8).cast(), u16x8_extend_high_u8x16(block));
                    out.extend_from_slice(&units[..ascii]);
                    at += ascii;
                }
            }
        }
        // A block the vectors could not take: stay scalar for a while so mixed text does not pay
        // a failed vector attempt per character; the window grows while the vectors keep failing.
        window = if at.wrapping_sub(resume) < 16 { (window * 2).min(1024) } else { 16 };
        let end = (at + window).min(bytes.len());
        while at < end {
            let c = text[at..].chars().next().unwrap();
            if c as u32 >= 0x10000 {
                return at;
            }
            out.push(c as u16);
            at += c.len_utf8();
        }
        resume = at;
    }
    at
}

/// Append leading non-surrogate UTF-16 units as UTF-8; return consumed units.
/// Surrogates are left to the caller's pairing/replacement policy.
pub fn utf16_bmp_prefix(units: &[u16], out: &mut String) -> usize {
    let mut at = 0;
    let (mut window, mut resume) = (8, usize::MAX);
    while at < units.len() {
        #[cfg(target_arch = "x86_64")]
        unsafe {
            use core::arch::x86_64::*;
            let zero = _mm_setzero_si128();
            let non_ascii = _mm_set1_epi16(0xff80u16 as i16);
            // ASCII runs: 16 units per step straight into the string's buffer.
            let buffer = out.as_mut_vec();
            while units.len() - at >= 16 {
                let a = _mm_loadu_si128(units.as_ptr().add(at).cast());
                let b = _mm_loadu_si128(units.as_ptr().add(at + 8).cast());
                let high = _mm_and_si128(_mm_or_si128(a, b), non_ascii);
                if _mm_movemask_epi8(_mm_cmpeq_epi16(high, zero)) != 0xffff {
                    break;
                }
                buffer.reserve(16);
                _mm_storeu_si128(buffer.as_mut_ptr().add(buffer.len()).cast(), _mm_packus_epi16(a, b));
                buffer.set_len(buffer.len() + 16);
                at += 16;
            }
            if units.len() - at >= 8 {
                let block = _mm_loadu_si128(units.as_ptr().add(at).cast());
                let mut bytes = [0; 16];
                let ascii = _mm_cmpeq_epi16(_mm_and_si128(block, non_ascii), zero);
                let ascii_mask = _mm_movemask_epi8(ascii) as u32;
                let count = if ascii_mask == 0xffff {
                    _mm_storel_epi64(bytes.as_mut_ptr().cast(), _mm_packus_epi16(block, zero));
                    8
                } else if ascii_mask & 3 != 0 {
                    // Mixed block: take its ASCII prefix so mixed text does not retry per unit.
                    let prefix = (!ascii_mask).trailing_zeros() as usize / 2;
                    _mm_storel_epi64(bytes.as_mut_ptr().cast(), _mm_packus_epi16(block, zero));
                    out.push_str(core::str::from_utf8_unchecked(&bytes[..prefix]));
                    at += prefix;
                    0
                } else {
                    let high = _mm_and_si128(block, _mm_set1_epi16(0xf800u16 as i16));
                    let below = _mm_cmpeq_epi16(high, zero);
                    let above = _mm_cmpgt_epi16(block, _mm_set1_epi16(127));
                    if _mm_movemask_epi8(_mm_and_si128(below, above)) == 0xffff {
                        let lead = _mm_or_si128(_mm_srli_epi16::<6>(block), _mm_set1_epi16(0xc0));
                        let tail = _mm_or_si128(
                            _mm_slli_epi16::<8>(_mm_and_si128(block, _mm_set1_epi16(63))),
                            _mm_set1_epi16(0x8000u16 as i16),
                        );
                        _mm_storeu_si128(bytes.as_mut_ptr().cast(), _mm_or_si128(lead, tail));
                        16
                    } else {
                        0
                    }
                };
                if count != 0 {
                    out.push_str(core::str::from_utf8_unchecked(&bytes[..count]));
                    at += 8;
                    continue;
                }
            }
        }
        #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
        unsafe {
            use core::arch::aarch64::*;
            if units.len() - at >= 8 {
                let block = vld1q_u16(units.as_ptr().add(at));
                let min = vminvq_u16(block);
                let max = vmaxvq_u16(block);
                let mut bytes = [0; 24];
                let count = if max < 128 {
                    vst1_u8(bytes.as_mut_ptr(), vmovn_u16(block));
                    8
                } else if min >= 128 && max < 0x800 {
                    vst2_u8(
                        bytes.as_mut_ptr(),
                        uint8x8x2_t(
                            vorr_u8(vmovn_u16(vshrq_n_u16::<6>(block)), vdup_n_u8(0xc0)),
                            vorr_u8(vand_u8(vmovn_u16(block), vdup_n_u8(63)), vdup_n_u8(0x80)),
                        ),
                    );
                    16
                } else if min >= 0x800
                    && vmaxvq_u16(vceqq_u16(
                        vandq_u16(block, vdupq_n_u16(0xf800)),
                        vdupq_n_u16(0xd800),
                    )) == 0
                {
                    vst3_u8(
                        bytes.as_mut_ptr(),
                        uint8x8x3_t(
                            vorr_u8(vmovn_u16(vshrq_n_u16::<12>(block)), vdup_n_u8(0xe0)),
                            vorr_u8(
                                vand_u8(vmovn_u16(vshrq_n_u16::<6>(block)), vdup_n_u8(63)),
                                vdup_n_u8(0x80),
                            ),
                            vorr_u8(vand_u8(vmovn_u16(block), vdup_n_u8(63)), vdup_n_u8(0x80)),
                        ),
                    );
                    24
                } else {
                    0
                };
                if count != 0 {
                    // Lane ranges above produce only shortest, non-surrogate UTF-8.
                    out.push_str(core::str::from_utf8_unchecked(&bytes[..count]));
                    at += 8;
                    continue;
                }
            }
        }
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        unsafe {
            use core::arch::wasm32::*;
            let non_ascii = u16x8_splat(0xff80);
            let buffer = out.as_mut_vec();
            while units.len() - at >= 16 {
                let a = v128_load(units.as_ptr().add(at).cast());
                let b = v128_load(units.as_ptr().add(at + 8).cast());
                if v128_any_true(v128_and(v128_or(a, b), non_ascii)) {
                    break;
                }
                buffer.reserve(16);
                v128_store(buffer.as_mut_ptr().add(buffer.len()).cast(), u8x16_narrow_i16x8(a, b));
                buffer.set_len(buffer.len() + 16);
                at += 16;
            }
            if units.len() - at >= 8 {
                let block = v128_load(units.as_ptr().add(at).cast());
                let mut bytes = [0; 16];
                let ascii = i16x8_eq(v128_and(block, non_ascii), u16x8_splat(0));
                let ascii_mask = i16x8_bitmask(ascii) as u32;
                let count = if ascii_mask == 0xff {
                    v128_store(bytes.as_mut_ptr().cast(), u8x16_narrow_i16x8(block, block));
                    8
                } else if ascii_mask & 1 != 0 {
                    let prefix = (!ascii_mask).trailing_zeros() as usize;
                    v128_store(bytes.as_mut_ptr().cast(), u8x16_narrow_i16x8(block, block));
                    out.push_str(core::str::from_utf8_unchecked(&bytes[..prefix]));
                    at += prefix;
                    0
                } else if u16x8_all_true(v128_and(
                    i16x8_eq(v128_and(block, u16x8_splat(0xf800)), u16x8_splat(0)),
                    u16x8_gt(block, u16x8_splat(127)),
                )) {
                    let lead = v128_or(u16x8_shr(block, 6), u16x8_splat(0xc0));
                    let tail = v128_or(
                        u16x8_shl(v128_and(block, u16x8_splat(63)), 8),
                        u16x8_splat(0x8000),
                    );
                    v128_store(bytes.as_mut_ptr().cast(), v128_or(lead, tail));
                    16
                } else {
                    0
                };
                if count != 0 {
                    out.push_str(core::str::from_utf8_unchecked(&bytes[..count]));
                    at += 8;
                    continue;
                }
            }
        }
        window = if at.wrapping_sub(resume) < 8 { (window * 2).min(512) } else { 8 };
        let end = (at + window).min(units.len());
        while at < end {
            let Some(c) = char::from_u32(units[at] as u32) else {
                return at;
            };
            out.push(c);
            at += 1;
        }
        resume = at;
    }
    at
}

/// Widen Latin-1 bytes to UTF-16 units without interpreting UTF-8.
pub fn latin1_to_utf16(bytes: &[u8]) -> Vec<u16> {
    let mut out = vec![0; bytes.len()];
    #[allow(unused_mut)]
    let mut at = 0;
    #[cfg(target_arch = "x86_64")]
    unsafe {
        use core::arch::x86_64::*;
        let zero = _mm_setzero_si128();
        while bytes.len() - at >= 16 {
            let block = _mm_loadu_si128(bytes.as_ptr().add(at).cast());
            _mm_storeu_si128(
                out.as_mut_ptr().add(at).cast(),
                _mm_unpacklo_epi8(block, zero),
            );
            _mm_storeu_si128(
                out.as_mut_ptr().add(at + 8).cast(),
                _mm_unpackhi_epi8(block, zero),
            );
            at += 16;
        }
    }
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    unsafe {
        use core::arch::aarch64::*;
        while bytes.len() - at >= 16 {
            let block = vld1q_u8(bytes.as_ptr().add(at));
            vst1q_u16(out.as_mut_ptr().add(at), vmovl_u8(vget_low_u8(block)));
            vst1q_u16(out.as_mut_ptr().add(at + 8), vmovl_high_u8(block));
            at += 16;
        }
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    unsafe {
        use core::arch::wasm32::*;
        while bytes.len() - at >= 16 {
            let block = v128_load(bytes.as_ptr().add(at).cast());
            v128_store(out.as_mut_ptr().add(at).cast(), u16x8_extend_low_u8x16(block));
            v128_store(out.as_mut_ptr().add(at + 8).cast(), u16x8_extend_high_u8x16(block));
            at += 16;
        }
    }
    for k in at..bytes.len() {
        out[k] = bytes[k] as u16;
    }
    out
}

/// Narrow UTF-16 units to ASCII, rejecting all non-ASCII units and surrogates.
pub fn utf16_to_ascii(units: &[u16]) -> Option<String> {
    let mut out = vec![0; units.len()];
    #[allow(unused_mut)]
    let mut at = 0;
    #[cfg(target_arch = "x86_64")]
    unsafe {
        use core::arch::x86_64::*;
        while units.len() - at >= 16 {
            let a = _mm_loadu_si128(units.as_ptr().add(at).cast());
            let b = _mm_loadu_si128(units.as_ptr().add(at + 8).cast());
            let high = _mm_and_si128(_mm_or_si128(a, b), _mm_set1_epi16(0xff80u16 as i16));
            if _mm_movemask_epi8(_mm_cmpeq_epi16(high, _mm_setzero_si128())) != 0xffff {
                return None;
            }
            _mm_storeu_si128(out.as_mut_ptr().add(at).cast(), _mm_packus_epi16(a, b));
            at += 16;
        }
    }
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    unsafe {
        use core::arch::aarch64::*;
        while units.len() - at >= 16 {
            let a = vld1q_u16(units.as_ptr().add(at));
            let b = vld1q_u16(units.as_ptr().add(at + 8));
            if vmaxvq_u16(vorrq_u16(a, b)) >= 128 {
                return None;
            }
            vst1q_u8(
                out.as_mut_ptr().add(at),
                vcombine_u8(vmovn_u16(a), vmovn_u16(b)),
            );
            at += 16;
        }
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    unsafe {
        use core::arch::wasm32::*;
        while units.len() - at >= 16 {
            let a = v128_load(units.as_ptr().add(at).cast());
            let b = v128_load(units.as_ptr().add(at + 8).cast());
            if v128_any_true(v128_and(v128_or(a, b), u16x8_splat(0xff80))) {
                return None;
            }
            v128_store(out.as_mut_ptr().add(at).cast(), u8x16_narrow_i16x8(a, b));
            at += 16;
        }
    }
    for k in at..units.len() {
        if units[k] >= 128 {
            return None;
        }
        out[k] = units[k] as u8;
    }
    // Every byte was checked below 128.
    Some(unsafe { String::from_utf8_unchecked(out) })
}

/// Change ASCII letters while preserving all other UTF-8 bytes.
pub fn ascii_case(text: &str, upper: bool) -> String {
    let mut out = text.as_bytes().to_vec();
    #[allow(unused_mut)]
    let mut at = 0;
    #[cfg(target_arch = "x86_64")]
    unsafe {
        use core::arch::x86_64::*;
        let first = _mm_set1_epi8(if upper { b'a' as i8 } else { b'A' as i8 });
        while out.len() - at >= 16 {
            let block = _mm_loadu_si128(out.as_ptr().add(at).cast());
            let letters = _mm_cmpeq_epi8(
                _mm_subs_epu8(_mm_sub_epi8(block, first), _mm_set1_epi8(25)),
                _mm_setzero_si128(),
            );
            let result = _mm_xor_si128(block, _mm_and_si128(letters, _mm_set1_epi8(32)));
            _mm_storeu_si128(out.as_mut_ptr().add(at).cast(), result);
            at += 16;
        }
    }
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    unsafe {
        use core::arch::aarch64::*;
        let first = vdupq_n_u8(if upper { b'a' } else { b'A' });
        while out.len() - at >= 16 {
            let block = vld1q_u8(out.as_ptr().add(at));
            let letters = vcleq_u8(vsubq_u8(block, first), vdupq_n_u8(25));
            vst1q_u8(
                out.as_mut_ptr().add(at),
                veorq_u8(block, vandq_u8(letters, vdupq_n_u8(32))),
            );
            at += 16;
        }
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    unsafe {
        use core::arch::wasm32::*;
        let first = u8x16_splat(if upper { b'a' } else { b'A' });
        while out.len() - at >= 16 {
            let block = v128_load(out.as_ptr().add(at).cast());
            let letters = u8x16_le(u8x16_sub(block, first), u8x16_splat(25));
            v128_store(
                out.as_mut_ptr().add(at).cast(),
                v128_xor(block, v128_and(letters, u8x16_splat(32))),
            );
            at += 16;
        }
    }
    if upper {
        out[at..].make_ascii_uppercase();
    } else {
        out[at..].make_ascii_lowercase();
    }
    // ASCII case changes cannot alter UTF-8 validity.
    unsafe { String::from_utf8_unchecked(out) }
}

/// Whether one of these pairs has `word` as its second part, by a test without branches.
#[inline]
pub fn any_second(pairs: &[[u64; 2]; 16], word: u64) -> bool {
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    // SAFETY: all reads are within the pairs.
    unsafe {
        use core::arch::aarch64::*;
        let word = vdupq_n_u64(word);
        let mut any = vdupq_n_u64(0);
        for two in pairs.chunks_exact(2) {
            let seconds = vuzp2q_u64(vld1q_u64(two[0].as_ptr()), vld1q_u64(two[1].as_ptr()));
            any = vorrq_u64(any, vceqq_u64(seconds, word));
        }
        vmaxvq_u32(vreinterpretq_u32_u64(any)) != 0
    }
    #[cfg(not(all(target_arch = "aarch64", target_feature = "neon")))]
    pairs.iter().fold(false, |any, pair| any | (pair[1] == word))
}

/// Repeat an encoded element using bounded bulk copies.
#[allow(clippy::manual_is_multiple_of)] // is_multiple_of needs Rust 1.87; MSRV is 1.82.
pub fn fill_pattern(bytes: &mut [u8], pattern: &[u8]) {
    assert!(!pattern.is_empty() && bytes.len() % pattern.len() == 0);
    if bytes.is_empty() {
        return;
    }
    if pattern[1..].iter().all(|&b| b == pattern[0]) {
        bytes.fill(pattern[0]);
        return;
    }
    #[inline]
    fn fill<const N: usize>(bytes: &mut [u8], pattern: &[u8]) {
        let element: [u8; N] = pattern.try_into().unwrap();
        for part in bytes.chunks_exact_mut(N) {
            part.copy_from_slice(&element);
        }
    }
    match pattern.len() {
        2 => return fill::<2>(bytes, pattern),
        4 => return fill::<4>(bytes, pattern),
        8 => return fill::<8>(bytes, pattern),
        _ => {}
    }
    /// What is copied over and over: a part that stays in the first cache, so that only the target is
    /// read from or written to memory.
    const BLOCK: usize = 4096;
    let (block, rest) = bytes.split_at_mut(bytes.len().min((BLOCK / pattern.len()).max(1) * pattern.len()));
    block[..pattern.len()].copy_from_slice(pattern);
    let mut filled = pattern.len();
    while filled < block.len() {
        let count = filled.min(block.len() - filled);
        block.copy_within(..count, filled);
        filled += count;
    }
    for part in rest.chunks_mut(block.len()) {
        part.copy_from_slice(&block[..part.len()]);
    }
}

/// Find a Number in little-endian encoded buffer elements (optionally equating NaNs).
#[allow(clippy::manual_is_multiple_of)] // is_multiple_of needs Rust 1.87; MSRV is 1.82.
#[cfg(feature = "hosted")]
pub fn numeric_find(
    bytes: &[u8],
    kind: crate::buffer::ElemKind,
    needle: f64,
    nan_equal: bool,
) -> Option<usize> {
    use crate::buffer::{load_f64, ByteOrder};
    let width = kind.size();
    assert!(bytes.len() % width == 0 && !kind.is_64bit_int());
    #[allow(unused_mut)]
    let mut at = 0;
    #[cfg(target_arch = "x86_64")]
    unsafe {
        use crate::buffer::ElemKind;
        use core::arch::x86_64::*;
        match kind {
            ElemKind::U8 | ElemKind::U8Clamped => {
                if needle != needle as u8 as f64 {
                    return None;
                }
                let value = _mm_set1_epi8(needle as u8 as i8);
                while bytes.len() - at >= 16 {
                    let block = _mm_loadu_si128(bytes.as_ptr().add(at).cast());
                    let matches = _mm_movemask_epi8(_mm_cmpeq_epi8(block, value)) as u32;
                    if matches != 0 {
                        return Some(at + matches.trailing_zeros() as usize);
                    }
                    at += 16;
                }
            }
            ElemKind::I32 => {
                if needle != needle as i32 as f64 {
                    return None;
                }
                let value = _mm_set1_epi32(needle as i32);
                while bytes.len() - at >= 16 {
                    let block = _mm_loadu_si128(bytes.as_ptr().add(at).cast());
                    let matches = _mm_movemask_epi8(_mm_cmpeq_epi32(block, value)) as u32;
                    if matches != 0 {
                        return Some(at / 4 + matches.trailing_zeros() as usize / 4);
                    }
                    at += 16;
                }
            }
            ElemKind::F64 => {
                let value = _mm_set1_pd(needle);
                while bytes.len() - at >= 16 {
                    let block = _mm_loadu_pd(bytes.as_ptr().add(at).cast());
                    let mask = if nan_equal && needle.is_nan() {
                        _mm_cmpunord_pd(block, block)
                    } else {
                        _mm_cmpeq_pd(block, value)
                    };
                    let matches = _mm_movemask_pd(mask) as u32;
                    if matches != 0 {
                        return Some(at / 8 + matches.trailing_zeros() as usize);
                    }
                    at += 16;
                }
            }
            _ => {}
        }
    }
    #[cfg(all(
        target_arch = "aarch64",
        target_feature = "neon",
        target_endian = "little"
    ))]
    unsafe {
        use crate::buffer::ElemKind;
        use core::arch::aarch64::*;
        match kind {
            ElemKind::U8 | ElemKind::U8Clamped => {
                if needle != needle as u8 as f64 {
                    return None;
                }
                while bytes.len() - at >= 16 {
                    if vmaxvq_u8(vceqq_u8(
                        vld1q_u8(bytes.as_ptr().add(at)),
                        vdupq_n_u8(needle as u8),
                    )) != 0
                    {
                        break;
                    }
                    at += 16;
                }
            }
            ElemKind::I32 => {
                if needle != needle as i32 as f64 {
                    return None;
                }
                while bytes.len() - at >= 16 {
                    if vmaxvq_u32(vceqq_s32(
                        vld1q_s32(bytes.as_ptr().add(at).cast()),
                        vdupq_n_s32(needle as i32),
                    )) != 0
                    {
                        break;
                    }
                    at += 16;
                }
            }
            ElemKind::F64 => {
                while bytes.len() - at >= 16 {
                    let block = vld1q_f64(bytes.as_ptr().add(at).cast());
                    let matches = if nan_equal && needle.is_nan() {
                        veorq_u64(vceqq_f64(block, block), vdupq_n_u64(u64::MAX))
                    } else {
                        vceqq_f64(block, vdupq_n_f64(needle))
                    };
                    if vgetq_lane_u64(matches, 0) | vgetq_lane_u64(matches, 1) != 0 {
                        break;
                    }
                    at += 16;
                }
            }
            _ => {}
        }
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    unsafe {
        use crate::buffer::ElemKind;
        use core::arch::wasm32::*;
        match kind {
            ElemKind::U8 | ElemKind::U8Clamped => {
                if needle != needle as u8 as f64 {
                    return None;
                }
                let value = u8x16_splat(needle as u8);
                while bytes.len() - at >= 16 {
                    let matches = i8x16_eq(v128_load(bytes.as_ptr().add(at).cast()), value);
                    if v128_any_true(matches) {
                        return Some(at + i8x16_bitmask(matches).trailing_zeros() as usize);
                    }
                    at += 16;
                }
            }
            ElemKind::I32 => {
                if needle != needle as i32 as f64 {
                    return None;
                }
                let value = i32x4_splat(needle as i32);
                while bytes.len() - at >= 16 {
                    let matches = i32x4_eq(v128_load(bytes.as_ptr().add(at).cast()), value);
                    if v128_any_true(matches) {
                        return Some(at / 4 + i32x4_bitmask(matches).trailing_zeros() as usize);
                    }
                    at += 16;
                }
            }
            ElemKind::F64 => {
                let value = f64x2_splat(needle);
                while bytes.len() - at >= 16 {
                    let block = v128_load(bytes.as_ptr().add(at).cast());
                    let matches = if nan_equal && needle.is_nan() {
                        f64x2_ne(block, block)
                    } else {
                        f64x2_eq(block, value)
                    };
                    if v128_any_true(matches) {
                        return Some(at / 8 + i64x2_bitmask(matches).trailing_zeros() as usize);
                    }
                    at += 16;
                }
            }
            _ => {}
        }
    }
    bytes[at..]
        .chunks_exact(width)
        .position(|element| {
            let value = load_f64(kind, element, ByteOrder::Little);
            value == needle || (nan_equal && needle.is_nan() && value.is_nan())
        })
        .map(|index| at / width + index)
}

/// Bytes of a quoted string before its delimiter, a backslash, CR or LF.
/// An ASCII delimiter guarantees a UTF-8 boundary. Some sources end at NUL.
#[inline]
pub fn quoted_prefix(bytes: &[u8], quote: u8, nul_ends: bool) -> usize {
    prefix_until(bytes, |b| {
        (b == quote) | (b == b'\\') | (b == b'\r') | (b == b'\n') | (nul_ends & (b == 0))
    })
}

/// Bytes before a JSON quote, escape, or forbidden control character.
pub fn json_string_prefix(bytes: &[u8]) -> usize {
    json_prefix(bytes, false)
}

/// Printable ASCII bytes that can be copied directly into a JSON string.
pub fn json_ascii_prefix(bytes: &[u8]) -> usize {
    json_prefix(bytes, true)
}

fn json_prefix(bytes: &[u8], ascii: bool) -> usize {
    #[allow(unused_mut)]
    let mut at = 0;
    #[cfg(target_arch = "x86_64")]
    unsafe {
        use core::arch::x86_64::*;
        while bytes.len() - at >= 16 {
            let block = _mm_loadu_si128(bytes.as_ptr().add(at).cast());
            let control =
                _mm_cmpeq_epi8(_mm_subs_epu8(block, _mm_set1_epi8(31)), _mm_setzero_si128());
            let stop = _mm_or_si128(
                control,
                _mm_or_si128(
                    _mm_cmpeq_epi8(block, _mm_set1_epi8(b'"' as i8)),
                    _mm_cmpeq_epi8(block, _mm_set1_epi8(b'\\' as i8)),
                ),
            );
            let mask =
                (_mm_movemask_epi8(stop) | if ascii { _mm_movemask_epi8(block) } else { 0 }) as u32;
            if mask != 0 {
                return at + mask.trailing_zeros() as usize;
            }
            at += 16;
        }
    }
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    unsafe {
        use core::arch::aarch64::*;
        while bytes.len() - at >= 16 {
            let block = vld1q_u8(bytes.as_ptr().add(at));
            let mut stop = vorrq_u8(
                vcltq_u8(block, vdupq_n_u8(32)),
                vorrq_u8(
                    vceqq_u8(block, vdupq_n_u8(b'"')),
                    vceqq_u8(block, vdupq_n_u8(b'\\')),
                ),
            );
            if ascii {
                stop = vorrq_u8(stop, vcgeq_u8(block, vdupq_n_u8(128)));
            }
            if vmaxvq_u8(stop) != 0 {
                break;
            }
            at += 16;
        }
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    unsafe {
        use core::arch::wasm32::*;
        while bytes.len() - at >= 16 {
            let block = v128_load(bytes.as_ptr().add(at).cast());
            let mut stop = v128_or(
                u8x16_lt(block, u8x16_splat(32)),
                v128_or(
                    i8x16_eq(block, u8x16_splat(b'"')),
                    i8x16_eq(block, u8x16_splat(b'\\')),
                ),
            );
            if ascii {
                stop = v128_or(stop, block);
            }
            let mask = i8x16_bitmask(stop);
            if mask != 0 {
                return at + mask.trailing_zeros() as usize;
            }
            at += 16;
        }
    }
    at + json_tail(&bytes[at..], if ascii { 127 } else { 255 })
}

/// Whether at most 16 bytes are all copied as they are by [`json_tail`], a word at a time.
#[inline]
pub(crate) fn json_short_plain(bytes: &[u8], last: u8) -> bool {
    const ONES: u64 = u64::MAX / 255;
    const HIGH: u64 = ONES << 7;
    // A byte below `n`, or equal to it, leaves its high bit.
    let below = |w: u64, n: u8| w.wrapping_sub(ONES * u64::from(n)) & !w;
    let equal = |w: u64, c: u8| below(w ^ (ONES * u64::from(c)), 1);
    let stops = |w: u64| {
        let beyond = if last == 255 { 0 } else { w | if last < 127 { equal(w, 127) } else { 0 } };
        (below(w, 32) | equal(w, b'"') | equal(w, b'\\') | beyond) & HIGH
    };
    let n = bytes.len();
    if let (Some(a), Some(b), 8..=16) = (bytes.first_chunk::<8>(), bytes.last_chunk::<8>(), n) {
        return stops(u64::from_le_bytes(*a)) | stops(u64::from_le_bytes(*b)) == 0;
    }
    if let (Some(a), Some(b), 4..=7) = (bytes.first_chunk::<4>(), bytes.last_chunk::<4>(), n) {
        return stops(u64::from(u32::from_le_bytes(*a)) | u64::from(u32::from_le_bytes(*b)) << 32) == 0;
    }
    json_tail(bytes, last) == n
}

/// The first eight bytes as a little-endian number, with zeros for those that are not there.
#[inline(always)]
pub fn few(bytes: &[u8]) -> u64 {
    let n = bytes.len();
    let four = |at: usize| u64::from(u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])) << (8 * at);
    let one = |at: usize| u64::from(bytes[at]) << (8 * at);
    match n {
        0 => 0,
        1..=3 => one(0) | one(n / 2) | one(n - 1),
        _ => four(0) | four((n - 4).min(4)),
    }
}

/// The high bit of each byte of `word` that is ASCII and from `first` to `last`.
#[inline(always)]
fn within(word: u64, first: u8, last: u8) -> u64 {
    const ONES: u64 = u64::MAX / 0xff;
    const HIGH: u64 = ONES << 7;
    let low = word & !HIGH;
    ((low + ONES * u64::from(0x80 - first)) ^ (low + ONES * u64::from(0x7f - last))) & !word & HIGH
}

/// Eight bytes with the ASCII letters among them in lower case.
#[inline(always)]
pub fn lower(word: u64) -> u64 { word | within(word, b'A', b'Z') >> 2 }

/// Eight bytes with the ASCII letters among them in upper case.
#[inline(always)]
pub fn upper(word: u64) -> u64 { word & !(within(word, b'a', b'z') >> 2) }

/// Own a spelling such as a name or literal. Reserve exactly the source
/// length and use the same short copies as when appending to a buffer.
#[inline]
pub fn own_short(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    push_short(&mut out, text);
    out
}

/// Append text that is usually short without calling out for the copy.
#[inline]
pub fn push_short(out: &mut String, s: &str) {
    // SAFETY: only whole characters are added.
    append_short(unsafe { out.as_mut_vec() }, s.as_bytes());
}

/// [`push_short`] for bytes.
#[inline]
pub fn append_short(out: &mut Vec<u8>, bytes: &[u8]) {
    let n = bytes.len();
    let at = out.len();
    out.reserve(n);
    // SAFETY: the source cannot overlap the exclusive destination, which
    // now has space for n bytes. Only the initialized run becomes visible.
    unsafe {
        crate::short_bytes::copy_short(bytes.as_ptr(), out.as_mut_ptr().add(at), n);
        out.set_len(at + n);
    }
}

/// The scalar tail of a JSON span, also used for strings shorter than a block.
#[inline]
pub(crate) fn json_tail(bytes: &[u8], last: u8) -> usize {
    bytes.iter().position(|&b| b < 32 || b == b'"' || b == b'\\' || b > last).unwrap_or(bytes.len())
}

/// Exact byte equality, with bounded SIMD blocks on AArch64 and wasm (whose `memcmp` is a byte
/// loop).
pub fn bytes_equal(a: &[u8], b: &[u8]) -> bool {
    #[cfg(any(
        all(target_arch = "aarch64", target_feature = "neon"),
        all(target_arch = "wasm32", target_feature = "simd128")
    ))]
    {
        a.len() == b.len() && common_prefix(a, b) == a.len()
    }
    #[cfg(not(any(
        all(target_arch = "aarch64", target_feature = "neon"),
        all(target_arch = "wasm32", target_feature = "simd128")
    )))]
    {
        a == b
    }
}

/// Equal leading bytes, stopping before either slice ends.
pub fn common_prefix(a: &[u8], b: &[u8]) -> usize {
    let length = a.len().min(b.len());
    #[allow(unused_mut)]
    let mut at = 0;
    #[cfg(target_arch = "x86_64")]
    unsafe {
        use core::arch::x86_64::*;
        while length - at >= 16 {
            let x = _mm_loadu_si128(a.as_ptr().add(at).cast());
            let y = _mm_loadu_si128(b.as_ptr().add(at).cast());
            let mismatch = (!_mm_movemask_epi8(_mm_cmpeq_epi8(x, y)) as u32) & 0xffff;
            if mismatch != 0 {
                return at + mismatch.trailing_zeros() as usize;
            }
            at += 16;
        }
    }
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    unsafe {
        use core::arch::aarch64::*;
        while length - at >= 16 {
            let equal = vceqq_u8(vld1q_u8(a.as_ptr().add(at)), vld1q_u8(b.as_ptr().add(at)));
            if vminvq_u8(equal) == 0 {
                break;
            }
            at += 16;
        }
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    unsafe {
        use core::arch::wasm32::*;
        while length - at >= 32 {
            let e0 = i8x16_eq(
                v128_load(a.as_ptr().add(at).cast()),
                v128_load(b.as_ptr().add(at).cast()),
            );
            let e1 = i8x16_eq(
                v128_load(a.as_ptr().add(at + 16).cast()),
                v128_load(b.as_ptr().add(at + 16).cast()),
            );
            if !i8x16_all_true(v128_and(e0, e1)) {
                let mismatch = !(i8x16_bitmask(e0) as u32 | (i8x16_bitmask(e1) as u32) << 16);
                return at + mismatch.trailing_zeros() as usize;
            }
            at += 32;
        }
        if length - at >= 16 {
            let equal = i8x16_eq(
                v128_load(a.as_ptr().add(at).cast()),
                v128_load(b.as_ptr().add(at).cast()),
            );
            let mismatch = !i8x16_bitmask(equal) as u32 & 0xffff;
            if mismatch != 0 {
                return at + mismatch.trailing_zeros() as usize;
            }
            at += 16;
        }
    }
    let word = |text: &[u8], at: usize| u64::from_le_bytes(text[at..at + 8].try_into().unwrap());
    while length - at >= 8 {
        let different = word(a, at) ^ word(b, at);
        if different != 0 {
            return at + different.trailing_zeros() as usize / 8;
        }
        at += 8;
    }
    at + a[at..length]
        .iter()
        .zip(&b[at..length])
        .position(|(a, b)| a != b)
        .unwrap_or(length - at)
}

/// UTF-16 substring search, including lone surrogate units.
pub fn utf16_find(haystack: &[u16], needle: &[u16]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    let candidates = haystack.len().checked_sub(needle.len())? + 1;
    #[allow(unused_mut)]
    let mut at = 0;
    #[cfg(target_arch = "x86_64")]
    unsafe {
        use core::arch::x86_64::*;
        let first = _mm_set1_epi16(needle[0] as i16);
        while candidates - at >= 8 {
            let block = _mm_loadu_si128(haystack.as_ptr().add(at).cast());
            let mut mask = _mm_movemask_epi8(_mm_cmpeq_epi16(block, first)) as u32;
            while mask != 0 {
                let lane = mask.trailing_zeros() as usize / 2;
                let k = at + lane;
                if haystack[k..k + needle.len()] == *needle {
                    return Some(k);
                }
                mask &= !(3 << (lane * 2));
            }
            at += 8;
        }
    }
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    unsafe {
        use core::arch::aarch64::*;
        while candidates - at >= 8 {
            let matches = vceqq_u16(vld1q_u16(haystack.as_ptr().add(at)), vdupq_n_u16(needle[0]));
            if vmaxvq_u16(matches) != 0 {
                for k in at..at + 8 {
                    if haystack[k..k + needle.len()] == *needle {
                        return Some(k);
                    }
                }
            }
            at += 8;
        }
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    unsafe {
        use core::arch::wasm32::*;
        let first = u16x8_splat(needle[0]);
        while candidates - at >= 8 {
            let matches = i16x8_eq(v128_load(haystack.as_ptr().add(at).cast()), first);
            if v128_any_true(matches) {
                let mut mask = i16x8_bitmask(matches) as u32;
                while mask != 0 {
                    let k = at + mask.trailing_zeros() as usize;
                    if haystack[k..k + needle.len()] == *needle {
                        return Some(k);
                    }
                    mask &= mask - 1;
                }
            }
            at += 8;
        }
    }
    (at..candidates).find(|&k| haystack[k..k + needle.len()] == *needle)
}

/// Length of the leading JSON whitespace run (exactly SP, TAB, LF, CR).
pub fn json_whitespace_prefix(bytes: &[u8]) -> usize {
    #[allow(unused_mut)]
    let mut at = 0;
    #[cfg(target_arch = "x86_64")]
    unsafe {
        use core::arch::x86_64::*;
        while bytes.len() - at >= 16 {
            let block = _mm_loadu_si128(bytes.as_ptr().add(at).cast());
            let space = _mm_or_si128(
                _mm_cmpeq_epi8(block, _mm_set1_epi8(b' ' as i8)),
                _mm_or_si128(
                    _mm_cmpeq_epi8(block, _mm_set1_epi8(b'\t' as i8)),
                    _mm_or_si128(
                        _mm_cmpeq_epi8(block, _mm_set1_epi8(b'\n' as i8)),
                        _mm_cmpeq_epi8(block, _mm_set1_epi8(b'\r' as i8)),
                    ),
                ),
            );
            let mask = (!_mm_movemask_epi8(space) as u32) & 0xffff;
            if mask != 0 {
                return at + mask.trailing_zeros() as usize;
            }
            at += 16;
        }
    }
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    unsafe {
        use core::arch::aarch64::*;
        while bytes.len() - at >= 16 {
            let block = vld1q_u8(bytes.as_ptr().add(at));
            let space = vorrq_u8(
                vceqq_u8(block, vdupq_n_u8(b' ')),
                vorrq_u8(
                    vceqq_u8(block, vdupq_n_u8(b'\t')),
                    vorrq_u8(
                        vceqq_u8(block, vdupq_n_u8(b'\n')),
                        vceqq_u8(block, vdupq_n_u8(b'\r')),
                    ),
                ),
            );
            if vminvq_u8(space) == 0 {
                break;
            }
            at += 16;
        }
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    unsafe {
        use core::arch::wasm32::*;
        while bytes.len() - at >= 16 {
            let block = v128_load(bytes.as_ptr().add(at).cast());
            let space = v128_or(
                v128_or(
                    i8x16_eq(block, u8x16_splat(b' ')),
                    i8x16_eq(block, u8x16_splat(b'\t')),
                ),
                v128_or(
                    i8x16_eq(block, u8x16_splat(b'\n')),
                    i8x16_eq(block, u8x16_splat(b'\r')),
                ),
            );
            let mask = !i8x16_bitmask(space) as u32 & 0xffff;
            if mask != 0 {
                return at + mask.trailing_zeros() as usize;
            }
            at += 16;
        }
    }
    at + bytes[at..]
        .iter()
        .position(|byte| !matches!(byte, b' ' | b'\t' | b'\n' | b'\r'))
        .unwrap_or(bytes.len() - at)
}

/// Whether UTF-16 units can be represented as ASCII without surrogate handling.
pub fn utf16_is_ascii(units: &[u16]) -> bool {
    #[allow(unused_mut)]
    let mut at = 0;
    #[cfg(target_arch = "x86_64")]
    unsafe {
        use core::arch::x86_64::*;
        while units.len() - at >= 8 {
            let block = _mm_loadu_si128(units.as_ptr().add(at).cast());
            let high = _mm_and_si128(block, _mm_set1_epi16(0xff80u16 as i16));
            if _mm_movemask_epi8(_mm_cmpeq_epi16(high, _mm_setzero_si128())) != 0xffff {
                return false;
            }
            at += 8;
        }
    }
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    unsafe {
        use core::arch::aarch64::*;
        while units.len() - at >= 8 {
            if vmaxvq_u16(vld1q_u16(units.as_ptr().add(at))) >= 128 {
                return false;
            }
            at += 8;
        }
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    unsafe {
        use core::arch::wasm32::*;
        while units.len() - at >= 8 {
            let block = v128_load(units.as_ptr().add(at).cast());
            if v128_any_true(v128_and(block, u16x8_splat(0xff80))) {
                return false;
            }
            at += 8;
        }
    }
    units[at..].iter().all(|&unit| unit < 128)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_cache_compares_complete_words_and_not_the_suffix() {
        let mut words = WordCache::default();
        let mut bytes = vec![b' '; 4096];
        bytes[..9].copy_from_slice(b"xy\0z12345");
        assert_eq!(words.classify(&bytes, 2, || 1), 1);
        bytes[3] = b'q';
        assert_eq!(words.classify(&bytes, 2, || panic!("cached")), 1);
        assert_eq!(words.classify(&bytes, 3, || 2), 2);
        let mut words = WordCache::default();
        for n in 0..=9 {
            for i in 0..2048u64 {
                bytes[..8].copy_from_slice(&i.to_le_bytes());
                assert_eq!(words.classify(&bytes, n, || bytes[..n].to_vec()), &bytes[..n]);
            }
        }
        assert_eq!(words.classify(&bytes[..1], 1, || vec![99]), [99]);

        let mut words = WordCache::default();
        bytes[..8].copy_from_slice(b"function");
        assert_eq!(words.classify(&bytes, 8, || 1), 1);
        assert_eq!(words.classify(&bytes, 8, || panic!("cached")), 1);
        assert_eq!(words.classify(&bytes, 7, || 2), 2);
        bytes[7] = 7;
        assert_eq!(words.classify(&bytes, 8, || 3), 3);
        assert_eq!(words.classify(&bytes, 7, || panic!("cached")), 2);
    }
    #[test]
    fn longer_words_compare_both_halves_and_their_lengths() {
        let mut words = WordCache::default();
        let mut bytes = vec![b' '; 5000];
        bytes[..17].copy_from_slice(b"abcdefghijklmnoPQ");
        for len in 9..=16 {
            assert_eq!(words.classify(&bytes, len, || len), len);
            bytes[len] ^= 1;
            assert_eq!(words.classify(&bytes, len, || panic!("cached")), len);
            bytes[len] ^= 1;
            for at in 0..len {
                bytes[at] ^= 1;
                assert_eq!(words.classify(&bytes, len, || 32 + at), 32 + at);
                bytes[at] ^= 1;
                assert_eq!(words.classify(&bytes, len, || len), len);
            }
        }
        bytes[15] = 7;
        assert_eq!(words.classify(&bytes, 15, || 15), 15);
        assert_eq!(words.classify(&bytes, 16, || 16), 16);
        assert_eq!(words.classify(&bytes, 15, || panic!("cached")), 15);
        assert_eq!(words.classify(&bytes[..9], 9, || 0), 0);
        assert_eq!(words.classify(&bytes, 17, || 17), 17);
        bytes[16] ^= 1;
        assert_eq!(words.classify(&bytes, 17, || 18), 18);
    }

    #[test]
    fn word_filter_never_accepts_a_partial_or_wrong_keyword() {
        fn lookup(s: &str) -> Option<u8> {
            keyword!(s, "if" => 1, "in" => 2, "λ" => 3, "longer_than_sixteen" => 4)
        }
        for word in ["", "i", "ii", "iN", "iff", "β", "longer_than_sixteen_bytes"] {
            assert_eq!(lookup(word), None);
        }
        for (i, word) in ["if", "in", "λ", "longer_than_sixteen"].iter().enumerate() {
            assert_eq!(lookup(word), Some(i as u8 + 1));
        }
    }

    #[test]
    fn token_stream_borrows_and_keeps_the_sentinel() {
        #[derive(Debug, PartialEq)]
        struct Token(u8);
        let tokens = [Token(1), Token(2), Token(0)];
        let mut pos = 0;
        assert_eq!(tokens.ahead(pos, 1), &Token(2));
        assert!(core::ptr::eq(tokens.advance_token(&mut pos), &tokens[0]));
        assert_eq!(tokens.ahead(pos, usize::MAX), &Token(0));
        assert_eq!(tokens.advance_token(&mut pos), &Token(2));
        assert_eq!(tokens.advance_token(&mut pos), &Token(0));
        assert_eq!(tokens.advance_token(&mut pos), &Token(0));
        assert_eq!(pos, 2);
    }

    #[test]
    fn ascii_tokens_observe_priority_and_boundaries_on_bytes_and_characters() {
        const WORDS: &[&str] = &[">>>=", ">>", ">", "...", "??=", "==", "?", "??", ".", "=", "==", "::", "#\0", "#@", "#P", "#"];
        static TABLE: AsciiTokens<{ WORDS.len() }> = AsciiTokens::new(WORDS);
        for prefix in ["", "λ", "?", ".", ":", "=", "：", "#", ">", ">>", ">>>"] {
            for tail in WORDS.iter().copied().chain(["", "=", "??", "λ", "@", "P", "p", "0", " ", "\0"]) {
                let text = alloc::format!("{prefix}{tail}");
                let expected = WORDS.iter().position(|&s| text.starts_with(s));
                let chars: Vec<_> = text.chars().collect();
                assert_eq!(TABLE.find(text.as_bytes()), expected, "{text}");
                assert_eq!(TABLE.find(&chars), expected, "{text}");
            }
        }
    }

    #[cfg(feature = "hosted")]
    #[test]
    fn plain_decimal_integer_stops_at_exact_digits_and_defers_compound_literals() {
        assert_eq!(plain_decimal_integer(b"0"), Some((1, 0)));
        assert_eq!(plain_decimal_integer(b"0042+1"), Some((4, 42)));
        assert_eq!(plain_decimal_integer(b"999999999999999,"), Some((15, 999_999_999_999_999)));
        for s in ["", ".5", "1.", "1..", "2e3", "123E-1", "3n", "3j", "1_2", "0x1", "0b1", "0o1",
                  "1234567890123456", "123456789012345678901234567890"] {
            assert_eq!(plain_decimal_integer(s.as_bytes()), None, "{s}");
        }
    }

    #[test]
    fn finished_lists_do_not_overallocate_a_single_node() {
        let mut nodes = Vec::new();
        push_node(&mut nodes, [1u32; 32], true);
        assert_eq!(nodes.capacity(), 1);
        for i in 2..=10 {
            push_node(&mut nodes, [i; 32], i == 10);
        }
        assert!(nodes.iter().enumerate().all(|(i, a)| a[0] == i as u32 + 1));
    }

    #[test]
    fn token_estimate_accounts_for_eof_and_stays_bounded() {
        assert_eq!(token_capacity(0), 1);
        assert!(token_capacity(3000) >= 1000);
        assert!(token_capacity(9) > token_capacity(1));
        assert_eq!(token_capacity(usize::MAX), 16 * 1024);
    }

    #[test]
    fn ascii_sets_preserve_adjacent_nibbles_and_unaligned_tails() {
        let bytes = (0..256).map(|i| (i * 43) as u8).collect::<Vec<_>>();
        let mut all = [true; 128];
        for i in 0..128 {
            all[i] = false;
            let class = AsciiSet::new(all);
            for from in 0..32 {
                for len in [0, 1, 15, 16, 17, 31, 32, 33, 65] {
                    let part = &bytes[from..from + len];
                    let expected = part.iter().take_while(|&&b| b < 128 && b as usize != i).count();
                    assert_eq!(class.prefix(part), expected);
                }
            }
            all[i] = true;
        }
    }

    #[test]
    fn ascii_sets_match_scalar_membership_in_each_lane() {
        for mask in [0u8, 1, 7, 45, 127] {
            let members = core::array::from_fn(|b| (b as u8 & mask) == mask);
            let accepted = AsciiSet::new(members);
            for b in 0..=u8::MAX {
                for lane in 0..32 {
                    let mut block = [mask; 48];
                    let bytes = &mut block[lane % 16..];
                    bytes[lane] = b;
                    let want = if members.get(b as usize) == Some(&true) { bytes.len() } else { lane };
                    assert_eq!(accepted.prefix(bytes), want, "mask {mask}, byte {b}, lane {lane}");
                }
            }
        }
    }

    #[test]
    fn ascii_identifier_runs_stop_at_every_byte_and_block_boundary() {
        fn check<const DOLLAR: bool>() {
            let mut input = [b'_'; 64];
            for n in 0..=input.len() {
                assert_eq!(ascii_identifier_prefix::<DOLLAR>(&input[..n]), n);
            }
            for byte in 0..=u8::MAX {
                let allowed = byte.is_ascii_alphanumeric() || byte == b'_' || (DOLLAR && byte == b'$');
                for stop in 0..48 {
                    let offset = stop % 16;
                    input[offset + stop] = byte;
                    let bytes = &input[offset..offset + 48];
                    let expected = if allowed { bytes.len() } else { stop };
                    assert_eq!(ascii_identifier_prefix::<DOLLAR>(bytes), expected, "{byte} at {stop}");
                    input[offset + stop] = b'_';
                }
            }
            for n in [0, 1, 7, 8, 15, 16, 17, 31, 32, 33] {
                for tail in ["λ", "\\u0061", ".", "#", "\0"] {
                    let text = alloc::format!("{}{tail}rest", "x".repeat(n));
                    assert_eq!(ascii_identifier_prefix::<DOLLAR>(text.as_bytes()), n);
                }
            }
        }
        check::<false>();
        check::<true>();
    }

    #[test]
    fn eight_bytes_change_their_case_together() {
        for byte in 0..=u8::MAX {
            for other in [0, b'A', b'z', 0xff] {
                let mut bytes = [other; 8];
                bytes[usize::from(byte % 8)] = byte;
                let word = u64::from_le_bytes(bytes);
                assert_eq!(lower(word).to_le_bytes(), bytes.map(|b| b.to_ascii_lowercase()));
                assert_eq!(upper(word).to_le_bytes(), bytes.map(|b| b.to_ascii_uppercase()));
            }
        }
    }

    #[cfg(feature = "hosted")]
    #[test]
    fn whitespace_only_preserves_non_html_spaces_and_url_text() {
        for text in ["", " ", "\t", "\n", "\u{000c}", "\r", " \t\n\u{000c}\r "] {
            assert!(is_ascii_whitespace_only(text));
        }
        for text in ["\u{000b}", "\u{00a0}", "\u{2003}", "\u{0000}", " a.js "] {
            assert!(!is_ascii_whitespace_only(text));
        }
    }
    #[test]
    fn the_second_part_of_a_pair_is_found_at_every_place() {
        let word = 0xffff_0001_0000_0002;
        let mut pairs: [[u64; 2]; 16] = core::array::from_fn(|i| [word, word ^ 1 << (4 * i)]);
        assert!(!any_second(&pairs, word));
        for at in 0..16 {
            let old = core::mem::replace(&mut pairs[at][1], word);
            assert!(any_second(&pairs, word) && any_second(&pairs, word ^ 1 << (4 * ((at + 1) % 16))));
            pairs[at][1] = old;
        }
    }
    #[test]
    fn exact_length_copies_keep_utf8_and_existing_prefixes() {
        for n in 0..=40 {
            for suffix in ["", "λ", "\0", "🙂"] {
                let text = "a".repeat(n) + suffix;
                assert_eq!(own_short(&text), text);
                let mut out = String::with_capacity(2 + text.len());
                out.push('π');
                push_short(&mut out, &text);
                assert_eq!(out.strip_prefix('π'), Some(text.as_str()));
            }
        }
    }

    #[test]
    fn short_texts_are_checked_and_copied_like_long_ones() {
        let marks = ["a", " ", "\u{1f}", "\"", "\\", "#", "[", "\u{7f}", "\u{80}", "\0", "~", "!", "é"];
        for n in 0..=17 {
            for at in 0..=n {
                for mark in marks {
                    let text: String = ["x".repeat(at), mark.into(), "y".repeat(n - at)].concat();
                    for last in [126, 127, 255] {
                        if text.len() <= 16 {
                            assert_eq!(json_short_plain(text.as_bytes(), last), json_tail(text.as_bytes(), last) == text.len(), "{text:?} {last}");
                        }
                    }
                    for room in [0, 15, 16, 40] {
                        let mut out = String::with_capacity(3 + room);
                        out.push_str("abc");
                        push_short(&mut out, &text);
                        push_short(&mut out, "");
                        assert_eq!(out.strip_prefix("abc"), Some(&*text));
                    }
                }
            }
        }
    }

    #[test]
    fn fill_pattern_handles_repeated_bytes_and_partial_last_doublings() {
        for pattern in [&[0xff][..], &[0xff; 4], &[1, 2], &[0, 0, 0, 128], &[3, 4, 3, 4, 5, 6, 5, 6]] {
            let mut data = [42; 256];
            for n in 0..31 {
                let part = &mut data[1..1 + n * pattern.len()];
                fill_pattern(part, pattern);
                assert!(part.iter().enumerate().all(|(i, b)| *b == pattern[i % pattern.len()]));
            }
            assert_eq!((data[0], data[255]), (42, 42));
        }
    }

    #[test]
    fn patterns_cross_blocks() {
        for width in [2, 3, 4, 8, 4097] {
            let pattern = (0..width).map(|i| i as u8).collect::<Vec<_>>();
            let expected = pattern.repeat(8192 / width + 1);
            let mut data = vec![255; expected.len() + 2];
            fill_pattern(&mut data[1..=expected.len()], &pattern);
            assert_eq!(&data[1..=expected.len()], expected);
            assert_eq!((data[0], data[expected.len() + 1]), (255, 255));
        }
    }

    #[test]
    fn quoted_stops_match_scalar_at_each_lane_and_tail() {
        for offset in 0..16 {
            for at in 0..=32 {
                for b in [0, b'\r', b'\n', b'\\', b'\'', b'"', 0x80, 0xff] {
                    let mut data = [b'x'; 65];
                    let bytes = &mut data[offset..];
                    bytes[at] = b;
                    bytes[at + 1] = b'"';
                    for nul in [true, false] {
                        for input in [&bytes[..at], &bytes[..at + 1], &bytes[..]] {
                            let expected = input.iter().position(|&c| {
                                matches!(c, b'"' | b'\\' | b'\r' | b'\n') || (nul && c == 0)
                            });
                            assert_eq!(quoted_prefix(input, b'"', nul), expected.unwrap_or(input.len()));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn quoted_runs_keep_the_other_quote_and_optional_nul() {
        for q in [b'\'', b'"'] {
            let other = if q == b'\'' { b'"' } else { b'\'' };
            for n in 0..=33 {
                let mut bytes = vec![other; n];
                bytes.extend_from_slice("λ\t\u{2028}".as_bytes());
                let end = bytes.len();
                assert_eq!(quoted_prefix(&bytes, q, false), end);
                bytes.extend_from_slice(&[0, b'x', q]);
                assert_eq!(quoted_prefix(&bytes, q, false), end + 2);
                for stop in [0, b'\\', q, b'\r', b'\n'] {
                    bytes[end] = stop;
                    assert_eq!(quoted_prefix(&bytes, q, true), end);
                }
            }
        }
    }

    #[test]
    fn scans_match_scalar_at_every_length_alignment_and_stop() {
        for offset in 0..16 {
            for length in 0..80 {
                for stop in 0..=length {
                    for byte in [0, 31, b'"', b'\\', 0x80, 0xff] {
                        let mut bytes = vec![b'a'; offset + length];
                        if stop < length {
                            bytes[offset + stop] = byte;
                        }
                        let bytes = &bytes[offset..];
                        assert_eq!(
                            json_string_prefix(bytes),
                            bytes
                                .iter()
                                .position(|&byte| byte < 32 || byte == b'"' || byte == b'\\')
                                .unwrap_or(length)
                        );
                    }
                    let mut spaces: Vec<u8> = (0..offset + length)
                        .map(|index| b" \t\n\r"[index % 4])
                        .collect();
                    if stop < length {
                        spaces[offset + stop] = 11;
                    }
                    assert_eq!(json_whitespace_prefix(&spaces[offset..]), stop);
                    let mut ascii = vec![b'a'; offset + length];
                    if stop < length {
                        ascii[offset + stop] = 0x80;
                    }
                    assert_eq!(json_ascii_prefix(&ascii[offset..]), stop);
                    let other = vec![b'a'; length];
                    assert_eq!(common_prefix(&ascii[offset..], &other), stop);
                    assert_eq!(bytes_equal(&ascii[offset..], &other), stop == length);
                    let mut units = vec![127; offset + length];
                    assert!(utf16_is_ascii(&units[offset..]));
                    if stop < length {
                        units[offset + stop] = 128;
                        assert!(!utf16_is_ascii(&units[offset..]));
                    }
                }
            }
        }
    }

    fn mixed_text(seed: usize, length: usize) -> String {
        let pieces = ["a", "Z", "é", "ß", "\u{7ff}", "€", "\u{ffff}", "😀", "\u{80}", " "];
        let mut state = (seed as u64).wrapping_mul(6364136223846793005).wrapping_add(1);
        let mut text = String::new();
        for k in 0..length {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            // Long runs of one class exercise the vector paths; the switches exercise tails.
            let class = if (k / 20) % 3 == 0 { 0 } else if (k / 20) % 3 == 1 { 2 } else { 5 };
            let pick = if state >> 60 == 0 { (state >> 32) as usize % pieces.len() } else { class };
            text.push_str(pieces[pick]);
        }
        text
    }

    #[test]
    fn transcoding_matches_scalar() {
        for seed in 0..40 {
            for length in [0, 1, 7, 8, 15, 16, 17, 31, 33, 64, 100] {
                let text = mixed_text(seed, length);
                let mut units = Vec::new();
                let used = utf8_bmp_prefix(&text, &mut units);
                let stop = text.char_indices().find(|(_, c)| *c as u32 >= 0x10000).map_or(text.len(), |(i, _)| i);
                assert_eq!(used, stop);
                assert_eq!(units, text[..stop].encode_utf16().collect::<Vec<_>>());
                let all: Vec<u16> = text.encode_utf16().collect();
                let mut back = String::new();
                let consumed = utf16_bmp_prefix(&all, &mut back);
                let first_surrogate = all.iter().position(|u| (0xd800..0xe000).contains(u)).unwrap_or(all.len());
                assert_eq!(consumed, first_surrogate);
                assert_eq!(back, String::from_utf16(&all[..first_surrogate]).unwrap());
                let ascii_units: Vec<u16> = text.bytes().map(|b| (b & 0x7f) as u16).collect();
                for offset in 0..ascii_units.len().min(3) {
                    let units = &ascii_units[offset..];
                    let narrowed = utf16_to_ascii(units).unwrap();
                    assert_eq!(narrowed.encode_utf16().collect::<Vec<_>>(), units);
                    assert!(utf16_is_ascii(units));
                    if !units.is_empty() {
                        let mut bad = units.to_vec();
                        let at = seed % bad.len();
                        bad[at] = 0x100;
                        assert!(utf16_to_ascii(&bad).is_none());
                    }
                }
                let bytes = text.as_bytes();
                assert_eq!(latin1_to_utf16(bytes), bytes.iter().map(|&b| b as u16).collect::<Vec<_>>());
                assert_eq!(ascii_case(&text, true), text.to_ascii_uppercase());
                assert_eq!(ascii_case(&text, false), text.to_ascii_lowercase());
            }
        }
    }

    #[test]
    fn utf16_find_matches_scalar() {
        for seed in 0..20 {
            let hay: Vec<u16> = mixed_text(seed, 90).encode_utf16().collect();
            for start in [0, 3, 17, 40] {
                for len in [1, 2, 5] {
                    if start + len > hay.len() {
                        continue;
                    }
                    let needle = &hay[start..start + len];
                    for offset in 0..3 {
                        let hay = &hay[offset..];
                        let expect = (0..(hay.len() + 1).saturating_sub(len)).find(|&k| hay[k..k + len] == *needle);
                        assert_eq!(utf16_find(hay, needle), expect);
                    }
                }
            }
        }
    }

    #[cfg(feature = "hosted")]
    #[test]
    fn numeric_find_matches_scalar() {
        use crate::buffer::ElemKind;
        for length in 0..70usize {
            for hit in 0..=length {
                let mut u8s = vec![1u8; length];
                let mut i32s = vec![7i32; length];
                let mut f64s = vec![0.5f64; length];
                if hit < length {
                    u8s[hit] = 9;
                    i32s[hit] = -3;
                    f64s[hit] = f64::NAN;
                }
                let expect = (hit < length).then_some(hit);
                assert_eq!(numeric_find(&u8s, ElemKind::U8, 9.0, false), expect);
                let bytes: Vec<u8> = i32s.iter().flat_map(|v| v.to_le_bytes()).collect();
                assert_eq!(numeric_find(&bytes, ElemKind::I32, -3.0, false), expect);
                let bytes: Vec<u8> = f64s.iter().flat_map(|v| v.to_le_bytes()).collect();
                assert_eq!(numeric_find(&bytes, ElemKind::F64, f64::NAN, true), expect);
                assert_eq!(numeric_find(&bytes, ElemKind::F64, f64::NAN, false), None);
            }
        }
    }
}
