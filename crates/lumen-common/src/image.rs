//! Format-6 section tables, shared with the hosted AOT containers.
//! Fixed-size consumers can validate a table without allocating from
//! untrusted counts. Producers and variable-size readers opt in separately.

#[cfg(any(feature = "hosted", feature = "image-writer"))]
use alloc::vec::Vec;

#[cfg(feature = "hosted")]
pub mod saved;
#[cfg(feature = "image-blocks")]
pub mod blocks;
#[cfg(feature = "image-reader")]
pub mod reader;
#[cfg(feature = "image-cache")]
pub mod stream;
pub mod wire;

pub const MAGIC: &[u8; 8] = b"LUMENAOT";
pub const FORMAT_VERSION: u32 = 6;
pub const HEADER_LEN: usize = 48;
pub const SECTION_ENTRY_LEN: usize = 24;
#[cfg(any(feature = "hosted", feature = "image-writer"))]
pub const SEC_NATIVE_CODE: u32 = 4;

/// Read an unsigned LEB128 field, rejecting overflow before shifting.
pub fn read_varint(bytes: &[u8], pos: &mut usize) -> Result<u64, &'static str> {
    read_varint_with(|| {
        let byte = *bytes.get(*pos).ok_or("truncated varint")?;
        *pos += 1;
        Ok(byte)
    })
}

pub(crate) fn read_varint_with(mut next: impl FnMut() -> Result<u8, &'static str>) -> Result<u64, &'static str> {
    let mut value = 0;
    for shift in (0..70).step_by(7) {
        let byte = next()?;
        if shift == 63 && byte > 1 {
            return Err("varint overflow");
        }
        value |= ((byte & 127) as u64) << shift;
        if byte & 128 == 0 {
            if shift != 0 && byte == 0 {
                return Err("non-canonical varint");
            }
            return Ok(value);
        }
    }
    Err("varint overflow")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub codec_version: u32,
    pub layout_fp: u64,
    pub lumen_version: [u8; 16],
}

pub fn version_bytes(version: &str) -> [u8; 16] {
    let mut bytes = [0; 16];
    let len = version.len().min(bytes.len());
    bytes[..len].copy_from_slice(&version.as_bytes()[..len]);
    bytes
}

#[derive(Clone, Copy, Debug)]
pub struct Section<'a> {
    pub kind: u32,
    pub flags: u32,
    pub data: &'a [u8],
}

const EMPTY: Section<'static> = Section {
    kind: 0,
    flags: 0,
    data: &[],
};

fn header(bytes: &[u8]) -> Result<Header, &'static str> {
    if bytes.len() < HEADER_LEN || &bytes[..8] != MAGIC {
        return Err("not a lumen precompiled blob");
    }
    let u32_at = |at| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
    let u64_at = |at| u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap());
    if u32_at(8) != FORMAT_VERSION {
        return Err("container format version mismatch (rebuild with this lumen)");
    }
    if u32_at(12) != 0 {
        return Err("unsupported container flags");
    }
    Ok(Header {
        codec_version: u32_at(16),
        layout_fp: u64_at(24),
        lumen_version: bytes[32..48].try_into().unwrap(),
    })
}

/// Read exactly N sections. The two fixed arrays are the only table
/// storage. Payloads borrow the input even on unaligned or big-endian hosts.
#[cfg(feature = "portable-image")]
pub fn fixed<const N: usize>(bytes: &[u8]) -> Result<(Header, [Section<'_>; N]), &'static str> {
    let header = header(bytes)?;
    if section_count(bytes, HEADER_LEN, bytes.len())? != N {
        return Err("wrong section count");
    }
    let mut sections = [EMPTY; N];
    read_sections(bytes, HEADER_LEN, &mut sections, &mut [(0, 0); N])?;
    Ok((header, sections))
}

#[cfg(feature = "hosted")]
#[derive(Debug)]
pub struct Container<'a> {
    pub header: Header,
    pub sections: Vec<Section<'a>>,
}

#[cfg(feature = "hosted")]
impl<'a> Container<'a> {
    /// Validate all ranges before handing borrowed payloads to a language decoder.
    /// Unknown section kinds are retained for forward-compatible consumers.
    pub fn parse(bytes: &'a [u8]) -> Result<Self, &'static str> {
        Ok(Self {
            header: header(bytes)?,
            sections: parse_sections(bytes, HEADER_LEN)?,
        })
    }
}

fn section_count(bytes: &[u8], header_len: usize, extent: usize) -> Result<usize, &'static str> {
    let count = u32::from_le_bytes(bytes[20..24].try_into().unwrap()) as usize;
    count
        .checked_mul(SECTION_ENTRY_LEN)
        .and_then(|n| header_len.checked_add(n))
        .filter(|&end| end <= extent)
        .ok_or("truncated section table")?;
    Ok(count)
}

#[cfg(feature = "hosted")]
pub(crate) fn parse_sections(
    bytes: &[u8],
    header_len: usize,
) -> Result<Vec<Section<'_>>, &'static str> {
    let count = section_count(bytes, header_len, bytes.len())?;
    let mut sections = vec![EMPTY; count];
    let mut ranges = vec![(0, 0); count];
    read_sections(bytes, header_len, &mut sections, &mut ranges)?;
    Ok(sections)
}

// Both callers checked section_count and provided exactly that much space.
// Keep the overlap check identical to that of variable-size native images.
fn read_sections<'a>(
    bytes: &'a [u8],
    header_len: usize,
    sections: &mut [Section<'a>],
    ranges: &mut [(usize, usize)],
) -> Result<(), &'static str> {
    read_table(&bytes[header_len..], header_len, bytes.len(), ranges, |i, kind, flags, range| {
        sections[i] = Section { kind, flags, data: &bytes[range] };
    })
}

// In-memory and positional readers share the boundary and overlap checks.
// For a positional source only the table itself has to be resident.
fn read_table(
    bytes: &[u8],
    header_len: usize,
    extent: usize,
    ranges: &mut [(usize, usize)],
    mut emit: impl FnMut(usize, u32, u32, core::ops::Range<usize>),
) -> Result<(), &'static str> {
    let u32_at = |at| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
    let u64_at = |at| u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap());
    let table_end = header_len + ranges.len() * SECTION_ENTRY_LEN;
    for (i, range) in ranges.iter_mut().enumerate() {
        let at = i * SECTION_ENTRY_LEN;
        let off = usize::try_from(u64_at(at + 8)).map_err(|_| "section out of bounds")?;
        let len = usize::try_from(u64_at(at + 16)).map_err(|_| "section out of bounds")?;
        let end = off
            .checked_add(len)
            .filter(|&end| end <= extent)
            .ok_or("section out of bounds")?;
        if off < table_end {
            return Err("section overlaps header or table");
        }
        if len != 0 {
            *range = (off, end);
        }
        emit(i, u32_at(at), u32_at(at + 4), off..end);
    }
    ranges.sort_unstable();
    if ranges.windows(2).any(|w| w[0].1 > w[1].0) {
        return Err("overlapping sections");
    }
    Ok(())
}

#[cfg(any(feature = "hosted", feature = "image-writer"))]
/// Deterministic section-table encoding, shared by host producers.
pub fn encode(header: Header, sections: &[Section<'_>]) -> Result<Vec<u8>, &'static str> {
    let mut out = Vec::with_capacity(HEADER_LEN);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&header.codec_version.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&header.layout_fp.to_le_bytes());
    out.extend_from_slice(&header.lumen_version);
    encode_sections(out, sections)
}

#[cfg(any(feature = "hosted", feature = "image-writer"))]
fn encode_sections(out: Vec<u8>, sections: &[Section<'_>]) -> Result<Vec<u8>, &'static str> {
    encode_sections_aligned(out, sections, 1)
}

#[cfg(any(feature = "hosted", feature = "image-writer"))]
pub(crate) fn encode_sections_aligned(
    mut out: Vec<u8>,
    sections: &[Section<'_>],
    code_alignment: usize,
) -> Result<Vec<u8>, &'static str> {
    let count = u32::try_from(sections.len()).map_err(|_| "too many sections")?;
    let table_end = sections
        .len()
        .checked_mul(SECTION_ENTRY_LEN)
        .and_then(|n| out.len().checked_add(n))
        .ok_or("container too large")?;
    let mut offsets = Vec::with_capacity(sections.len());
    let mut total = table_end;
    for section in sections {
        if section.kind == SEC_NATIVE_CODE && code_alignment != 1 {
            total = total
                .checked_add(code_alignment - 1)
                .map(|n| n & !(code_alignment - 1))
                .ok_or("container too large")?;
        }
        offsets.push(total);
        total = total
            .checked_add(section.data.len())
            .ok_or("container too large")?;
    }
    out[20..24].copy_from_slice(&count.to_le_bytes());
    out.reserve(total - out.len());
    for (s, &offset) in sections.iter().zip(&offsets) {
        out.extend_from_slice(&s.kind.to_le_bytes());
        out.extend_from_slice(&s.flags.to_le_bytes());
        out.extend_from_slice(
            &u64::try_from(offset)
                .map_err(|_| "container too large")?
                .to_le_bytes(),
        );
        out.extend_from_slice(
            &u64::try_from(s.data.len())
                .map_err(|_| "container too large")?
                .to_le_bytes(),
        );
    }
    for (s, &offset) in sections.iter().zip(&offsets) {
        out.resize(offset, 0);
        out.extend_from_slice(s.data);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varint_boundaries() {
        let mut pos = 0;
        assert_eq!(
            read_varint(
                &[0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 1],
                &mut pos
            ),
            Ok(u64::MAX)
        );
        for last in [2, 127, 128, 255] {
            let mut bytes = [255; 10];
            bytes[9] = last;
            assert!(read_varint(&bytes, &mut 0).is_err());
        }
        assert!(read_varint(&[128], &mut 0).is_err());
        assert!(read_varint(&[128, 0], &mut 0).is_err());
    }

    #[cfg(feature = "portable-image")]
    #[test]
    fn exact_count_and_truncation_before_borrow() {
        let mut bytes = [0; HEADER_LEN + SECTION_ENTRY_LEN + 2];
        bytes[..8].copy_from_slice(MAGIC);
        bytes[8..12].copy_from_slice(&FORMAT_VERSION.to_le_bytes());
        bytes[20] = 1;
        bytes[56] = (HEADER_LEN + SECTION_ENTRY_LEN) as u8;
        bytes[64] = 2;
        bytes[72..].copy_from_slice(b"ok");
        let (_, [section]) = fixed::<1>(&bytes).unwrap();
        assert_eq!(section.data, b"ok");
        assert!(fixed::<0>(&bytes).is_err());
        assert!(fixed::<2>(&bytes).is_err());
        for len in 0..bytes.len() {
            assert!(fixed::<1>(&bytes[..len]).is_err());
        }
        bytes[56] -= 1;
        assert!(fixed::<1>(&bytes).is_err());
        bytes[20..24].fill(0xff);
        assert!(fixed::<1>(&bytes).is_err());
    }

    #[cfg(all(feature = "portable-image", feature = "hosted"))]
    #[test]
    fn empty_payloads_and_range_errors_match_the_native_reader() {
        let h = Header {
            codec_version: 12,
            layout_fp: 9,
            lumen_version: [0; 16],
        };
        let row = Section {
            kind: 7,
            flags: 4,
            data: b"abcd",
        };
        let mut bytes = encode(h, &[row, EMPTY, row]).unwrap();
        for offset in [124, 120, 122, 64, 0, u64::MAX] {
            bytes[104..112].copy_from_slice(&offset.to_le_bytes());
            let fixed = fixed::<3>(&bytes);
            let hosted = Container::parse(&bytes);
            assert_eq!(fixed.is_ok(), offset == 124);
            assert_eq!(fixed.err(), hosted.err());
        }
    }
}
