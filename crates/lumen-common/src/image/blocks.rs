//! Byte ranges within an image store. The table contains one encoded length
//! per independently packed block. A block size of zero denotes raw bytes.
use alloc::vec::Vec;
use core::ops::Range;

pub enum Layout {
    Raw(Range<usize>),
    Packed(Index),
}

pub struct Index {
    pub(super) block_size: usize,
    pub(super) raw_len: usize,
    pub(super) frames: Vec<Range<usize>>,
}

impl Layout {
    pub fn parse(bytes: &[u8], max_block: usize) -> Result<Self, &'static str> {
        let mut pos = 0;
        Self::decode(bytes.len(), max_block, usize::MAX, |_| {
            let n = super::read_varint(bytes, &mut pos)?;
            Ok((usize::try_from(n).map_err(|_| "bad store integer")?, pos))
        })
    }

    #[cfg(feature = "image-reader")]
    pub fn read<R: super::reader::ReadAt + ?Sized>(
        source: &R,
        max_block: usize,
        max_frames: usize,
    ) -> Result<Self, &'static str> {
        let mut reader = super::reader::IndexReader::new(source);
        Self::decode(source.extent(), max_block, max_frames, |remaining| {
            Ok((reader.number(remaining)?, reader.position()))
        })
    }

    fn decode(
        extent: usize,
        max_block: usize,
        max_frames: usize,
        mut next: impl FnMut(usize) -> Result<(usize, usize), &'static str>,
    ) -> Result<Self, &'static str> {
        let (block_size, _) = next(2)?;
        let (raw_len, mut pos) = next(1)?;
        if block_size == 0 {
            if pos.checked_add(raw_len) != Some(extent) {
                return Err("bad raw store");
            }
            return Ok(Self::Raw(pos..extent));
        }
        let count;
        (count, pos) = next(1)?;
        if block_size > max_block
            || count != raw_len.div_ceil(block_size)
            || count > extent.saturating_sub(pos)
            || count > max_frames
        {
            return Err("bad store header");
        }
        let mut frames = Vec::new();
        frames
            .try_reserve_exact(count)
            .map_err(|_| "store index allocation failed")?;
        // Offsets accumulate relative to the data area until we know the
        // encoded size of the whole length table.
        let mut offset = 0usize;
        for remaining in (1..=count).rev() {
            let (len, at) = next(remaining)?;
            pos = at;
            let end = offset.checked_add(len).ok_or("store block out of bounds")?;
            frames.push(offset..end);
            offset = end;
        }
        if offset > extent.saturating_sub(pos) {
            return Err("store block out of bounds");
        }
        for frame in &mut frames {
            frame.start += pos;
            frame.end += pos;
        }
        Ok(Self::Packed(Index {
            block_size,
            raw_len,
            frames,
        }))
    }

    pub fn raw_len(&self) -> usize {
        match self {
            Self::Raw(bytes) => bytes.len(),
            Self::Packed(index) => index.raw_len,
        }
    }
}

impl Index {
    pub fn block_size(&self) -> usize {
        self.block_size
    }
    pub fn raw_len(&self) -> usize {
        self.raw_len
    }
    pub fn frame(&self, block: usize) -> Option<Range<usize>> {
        self.frames.get(block).cloned()
    }

    /// Walk only blocks that intersect a checked logical range. The visitor
    /// sees the expected decoded block length and the part needed by the caller.
    pub fn visit<E: From<&'static str>>(
        &self,
        offset: usize,
        len: usize,
        mut visit: impl FnMut(usize, usize, Range<usize>) -> Result<(), E>,
    ) -> Result<(), E> {
        let end = offset
            .checked_add(len)
            .filter(|&n| n <= self.raw_len)
            .ok_or("store slice out of bounds")?;
        if len == 0 {
            return Ok(());
        }
        for block in offset / self.block_size..=(end - 1) / self.block_size {
            let base = block * self.block_size;
            let size = self.block_size.min(self.raw_len - base);
            visit(
                block,
                size,
                offset.saturating_sub(base)..size.min(end - base),
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn block_ranges_cover_only_requested_bytes() {
        let store = [4, 10, 3, 2, 1, 1, 99, 88, 77, 66];
        let Layout::Packed(index) = Layout::parse(&store, 4).unwrap() else {
            panic!()
        };
        assert_eq!(index.frames, [6..8, 8..9, 9..10]);
        let mut parts = Vec::new();
        index
            .visit::<&str>(3, 6, |i, size, range| {
                parts.push((i, size, range));
                Ok(())
            })
            .unwrap();
        assert_eq!(parts, [(0, 4, 3..4), (1, 4, 0..4), (2, 2, 0..1)]);
        index.visit::<&str>(10, 0, |_, _, _| panic!()).unwrap();
        assert!(index.visit::<&str>(10, 1, |_, _, _| panic!()).is_err());
        assert!(index
            .visit::<&str>(usize::MAX, 2, |_, _, _| panic!())
            .is_err());
        assert!(Layout::parse(&store, 3).is_err());
        assert!(Layout::parse(&[0, 2, 1], 4).is_err());
        assert!(Layout::parse(&[4, 4, 1, 8, 2], 4).is_err());
        #[cfg(feature = "image-reader")]
        {
            let Layout::Packed(other) = Layout::read(&store[..], 4, 3).unwrap() else {
                panic!()
            };
            assert_eq!(index.frames, other.frames);
            assert!(Layout::read(&store[..], 4, 2).is_err());
            for n in 0..store.len() {
                assert!(Layout::read(&store[..n], 4, 3).is_err());
            }
        }
    }
}
