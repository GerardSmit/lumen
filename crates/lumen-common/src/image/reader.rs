//! Random-access input for bytecode images. Opening reads just the header and
//! section table. A source must refer to the same immutable data for its lifetime.
use super::{header, read_table, section_count, Header, HEADER_LEN, SECTION_ENTRY_LEN};
use alloc::vec::Vec;
use core::ops::Range;

/// Positional I/O, supplied by a host (file, cartridge, or immutable ROM).
/// Implementations must fill the entire slice or return an error.
pub trait ReadAt {
    fn extent(&self) -> usize;
    fn read_exact_at(&self, offset: usize, dst: &mut [u8]) -> Result<(), &'static str>;
}

impl ReadAt for [u8] {
    fn extent(&self) -> usize {
        self.len()
    }

    fn read_exact_at(&self, offset: usize, dst: &mut [u8]) -> Result<(), &'static str> {
        let data = self
            .get(offset..)
            .and_then(|s| s.get(..dst.len()))
            .ok_or("truncated image")?;
        dst.copy_from_slice(data);
        Ok(())
    }
}

/// A checked subrange. Offsets used against this view start at zero.
pub struct Region<'a, R: ?Sized> {
    source: &'a R,
    start: usize,
    len: usize,
}

impl<'a, R: ReadAt + ?Sized> Region<'a, R> {
    pub fn new(source: &'a R, span: Range<usize>) -> Result<Self, &'static str> {
        if span.end > source.extent() || span.start > span.end {
            return Err("section out of bounds");
        }
        Ok(Self {
            source,
            start: span.start,
            len: span.len(),
        })
    }
}

impl<R: ReadAt + ?Sized> ReadAt for Region<'_, R> {
    fn extent(&self) -> usize {
        self.len
    }

    fn read_exact_at(&self, offset: usize, dst: &mut [u8]) -> Result<(), &'static str> {
        if offset > self.len || dst.len() > self.len - offset {
            return Err("section read out of bounds");
        }
        self.source.read_exact_at(self.start + offset, dst)
    }
}

/// Refuse oversize requests before allocating or touching storage.
pub fn read<R: ReadAt + ?Sized>(
    source: &R,
    range: Range<usize>,
    limit: usize,
) -> Result<Vec<u8>, &'static str> {
    let section = Region::new(source, range)?;
    if section.extent() > limit {
        return Err("image read exceeds limit");
    }
    let mut bytes = reserve(section.extent())?;
    bytes.resize(section.extent(), 0);
    if !bytes.is_empty() {
        section.read_exact_at(0, &mut bytes)?;
    }
    Ok(bytes)
}

fn reserve<T>(n: usize) -> Result<Vec<T>, &'static str> {
    let mut data = Vec::new();
    data.try_reserve_exact(n)
        .map_err(|_| "image allocation failed")?;
    Ok(data)
}

#[derive(Clone, Debug)]
pub struct Location {
    pub kind: u32,
    pub flags: u32,
    pub range: Range<usize>,
}

#[derive(Debug)]
pub struct Directory {
    pub header: Header,
    pub sections: Vec<Location>,
}

impl Directory {
    /// Check every entry against the length of the source, including unknown
    /// sections. The section count is bounded before any variable allocation.
    pub fn open<R: ReadAt + ?Sized>(source: &R, max_sections: usize) -> Result<Self, &'static str> {
        let mut bytes = [0; HEADER_LEN];
        source.read_exact_at(0, &mut bytes)?;
        let header = header(&bytes)?;
        let n = section_count(&bytes, HEADER_LEN, source.extent())?;
        if n > max_sections {
            return Err("too many image sections");
        }
        let end = HEADER_LEN + n * SECTION_ENTRY_LEN;
        let table = read(source, HEADER_LEN..end, end - HEADER_LEN)?;
        let mut sections = reserve(n)?;
        let mut ranges = reserve(n)?;
        ranges.resize(n, (0, 0));
        read_table(
            &table,
            HEADER_LEN,
            source.extent(),
            &mut ranges,
            |_, kind, flags, range| {
                sections.push(Location { kind, flags, range });
            },
        )?;
        Ok(Self { header, sections })
    }
}

/// A cursor over a variable-length index at the start of a section. Each
/// refill is limited to one byte per outstanding integer. This batches reads
/// without pulling the first block of payload into memory.
pub struct IndexReader<'a, R: ?Sized> {
    source: &'a R,
    pos: usize,
    offset: usize,
    used: usize,
    buf: [u8; 256],
}

impl<'a, R: ReadAt + ?Sized> IndexReader<'a, R> {
    pub fn new(source: &'a R) -> Self {
        Self {
            source,
            pos: 0,
            offset: 0,
            used: 0,
            buf: [0; 256],
        }
    }

    pub fn position(&self) -> usize {
        self.pos
    }

    /// `remaining` includes this integer. A one is sufficient when the
    /// number of entries in the index has not been read yet.
    pub fn number(&mut self, remaining: usize) -> Result<usize, &'static str> {
        let word = super::read_varint_with(|| {
            if self.offset == self.used {
                let left = self.source.extent().saturating_sub(self.pos);
                let n = remaining.max(1).min(self.buf.len()).min(left);
                if n == 0 {
                    return Err("truncated varint");
                }
                self.source.read_exact_at(self.pos, &mut self.buf[..n])?;
                self.used = n;
                self.offset = 0;
            }
            let byte = self.buf[self.offset];
            self.offset += 1;
            self.pos += 1;
            Ok(byte)
        })?;
        usize::try_from(word).map_err(|_| "image integer out of range")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::cell::Cell;

    struct Counted<'a>(&'a [u8], Cell<usize>);
    impl ReadAt for Counted<'_> {
        fn extent(&self) -> usize {
            self.0.len()
        }
        fn read_exact_at(&self, offset: usize, dst: &mut [u8]) -> Result<(), &'static str> {
            self.1.set(self.1.get() + dst.len());
            self.0.read_exact_at(offset, dst)
        }
    }

    #[test]
    fn bounded_ranges_do_not_read_past_the_directory() {
        let input = Counted(&[7, 42, 0xfa, 1, 0xff, 0xff, 2, 0xaa], Cell::new(0));
        let region = Region::new(&input, 1..8).unwrap();
        let mut cursor = IndexReader::new(&region);
        assert_eq!(cursor.number(3), Ok(42));
        assert_eq!(cursor.number(2), Ok(250));
        assert_eq!(cursor.number(1), Ok(49151));
        assert_eq!((cursor.position(), input.1.get()), (6, 6));
        assert!(read(&region, 0..7, 6).is_err());
        assert!(region.read_exact_at(usize::MAX, &mut [0]).is_err());
        assert!(region.read_exact_at(7, &mut [0]).is_err());
        assert!(Region::new(&region, 0..usize::MAX).is_err());
        assert_eq!(input.1.get(), 6);
        assert_eq!(read(&region, 6..7, 1).unwrap(), [0xaa]);
        for bad in [&[0x80][..], &[0x80, 0][..], &[0xff; 10][..]] {
            let error = super::super::read_varint(bad, &mut 0).unwrap_err();
            assert_eq!(IndexReader::new(bad).number(1), Err(error));
        }
    }

    #[cfg(any(feature = "image-writer", feature = "hosted"))]
    #[test]
    fn positional_and_slice_directories_agree_before_reading_any_payload() {
        use super::super::{encode, fixed, Section};
        let header = Header {
            codec_version: 99,
            layout_fp: 101,
            lumen_version: [7; 16],
        };
        let mut body = encode(
            header,
            &[
                Section {
                    kind: 2,
                    flags: 4,
                    data: b"first",
                },
                Section {
                    kind: 6,
                    flags: 0,
                    data: b"second",
                },
            ],
        )
        .unwrap();
        let file = Counted(&body, Cell::new(0));
        let dir = Directory::open(&file, 2).unwrap();
        assert_eq!(file.1.get(), HEADER_LEN + SECTION_ENTRY_LEN * 2);
        assert_eq!(dir.header, header);
        assert_eq!(dir.sections[0].flags, 4);
        assert_eq!(dir.sections[1].kind, 6);
        assert_eq!(
            read(&file, dir.sections[1].range.clone(), 6).unwrap(),
            b"second"
        );
        assert!(Directory::open(&file, 1).is_err());
        for split in 0..body.len() {
            let bytes = &body[..split];
            assert_eq!(Directory::open(bytes, 2).is_ok(), fixed::<2>(bytes).is_ok());
        }
        let first = HEADER_LEN + 8;
        let second = first + SECTION_ENTRY_LEN;
        body.copy_within(first..first + 8, second);
        assert_eq!(
            Directory::open(&body[..], 2).unwrap_err(),
            "overlapping sections"
        );
        body[first..first + 8].copy_from_slice(&u64::MAX.to_le_bytes());
        assert_eq!(
            Directory::open(&body[..], 2).unwrap_err(),
            "section out of bounds"
        );
    }
}
