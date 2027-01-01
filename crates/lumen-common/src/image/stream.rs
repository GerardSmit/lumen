//! Range-backed sections for hosted bytecode images. One handle owns the
//! directory and a byte-bounded cache shared by the sections of that image.
//! Keys never use filenames or addresses that could be recycled by a reload.
use super::blocks::Layout;
use super::reader::{self, Directory, Location, ReadAt, Region};
use super::Header;
use crate::byte_lru::ByteLru;
use crate::bytes::Bytes;
use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Maximum total decoded payload kept between reads. Zero disables caching.
    pub cache_bytes: usize,
    /// Maximum bytes in any one uncompressed request, including a unit header.
    pub request_bytes: usize,
    pub sections: usize,
    pub blocks_per_store: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            cache_bytes: crate::budget::retained(256 * 1024),
            request_bytes: 64 * 1024 * 1024,
            sections: 65536,
            blocks_per_store: 262144,
        }
    }
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Stats {
    pub reads: u64,
    pub bytes_read: u64,
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
    pub cached_bytes: usize,
    pub peak_cached_bytes: usize,
    pub block_index_bytes: usize,
}

/// The block format is fixed for the lifetime of an image.
#[derive(Clone, Copy)]
pub struct Codec {
    pub max_block: usize,
    pub decode: fn(&[u8], usize) -> Result<Vec<u8>, String>,
}

struct Input {
    codec: Codec,
    source: Box<dyn ReadAt>,
    stats: Cell<Stats>,
    cache: RefCell<ByteLru<(usize, usize), Rc<[u8]>>>,
    limits: Limits,
}

impl Input {
    fn update(&self, f: impl FnOnce(&mut Stats)) {
        let mut stats = self.stats.get();
        f(&mut stats);
        self.stats.set(stats);
    }
}

impl ReadAt for Input {
    fn extent(&self) -> usize {
        self.source.extent()
    }

    fn read_exact_at(&self, offset: usize, dst: &mut [u8]) -> Result<(), &'static str> {
        self.source.read_exact_at(offset, dst)?;
        self.update(|s| {
            s.reads = s.reads.saturating_add(1);
            s.bytes_read = s.bytes_read.saturating_add(dst.len() as u64);
        });
        Ok(())
    }
}

/// A control handle. Dropping it leaves live functions able to read their sections.
#[derive(Clone)]
pub struct Stream(Rc<Input>);

impl Stream {
    pub fn open(
        source: impl ReadAt + 'static,
        limits: Limits,
        codec: Codec,
    ) -> Result<(Self, Header, Vec<Section>), &'static str> {
        let input = Rc::new(Input {
            codec,
            source: Box::new(source),
            stats: Cell::default(),
            cache: RefCell::new(ByteLru::new(limits.cache_bytes)),
            limits,
        });
        let directory = Directory::open(&*input, limits.sections)?;
        let mut sections = Vec::new();
        sections
            .try_reserve_exact(directory.sections.len())
            .map_err(|_| "image allocation failed")?;
        for (id, location) in directory.sections.into_iter().enumerate() {
            sections.push(Section(Rc::new(Entry {
                input: input.clone(),
                id,
                location,
                index: OnceCell::new(),
            })));
        }
        Ok((Self(input), directory.header, sections))
    }

    pub fn stats(&self) -> Stats {
        self.0.stats.get()
    }

    /// Release decoded blocks immediately. Durable offsets and active calls
    /// are independent of these temporary buffers.
    pub fn clear(&self) {
        let mut cache = self.0.cache.borrow_mut();
        let n = cache.len();
        cache.set_budget(0);
        cache.set_budget(self.0.limits.cache_bytes);
        self.0.update(|s| {
            s.cached_bytes = 0;
            s.evictions = s.evictions.saturating_add(n as u64);
        });
    }
}

struct Entry {
    input: Rc<Input>,
    id: usize,
    location: Location,
    index: OnceCell<Layout>,
}

#[derive(Clone)]
pub struct Section(Rc<Entry>);

impl Section {
    pub fn location(&self) -> &Location {
        &self.0.location
    }

    fn view(&self) -> Result<Region<'_, Input>, &'static str> {
        Region::new(&*self.0.input, self.0.location.range.clone())
    }

    /// Read a plain section, such as a manifest or a single unit's headers.
    pub fn load(&self) -> Result<Bytes, &'static str> {
        let input = &*self.0.input;
        let bytes = reader::read(
            input,
            self.0.location.range.clone(),
            input.limits.request_bytes,
        )?;
        Ok(Bytes::owned(bytes.into()))
    }

    fn layout(&self) -> Result<&Layout, &'static str> {
        let input = &*self.0.input;
        if let Some(layout) = self.0.index.get() {
            return Ok(layout);
        }
        let layout = Layout::read(
            &self.view()?,
            input.codec.max_block,
            input.limits.blocks_per_store,
        )?;
        if let Layout::Packed(index) = &layout {
            input
                .update(|s| s.block_index_bytes += core::mem::size_of_val(index.frames.as_slice()));
        }
        self.0
            .index
            .set(layout)
            .map_err(|_| "recursive store index read")?;
        Ok(self.0.index.get().unwrap())
    }

    /// Read only the blocks intersecting a logical slice. The returned bytes
    /// are independent of the cache, even when the slice crosses many blocks.
    pub fn range(&self, offset: usize, len: usize) -> Result<Vec<u8>, String> {
        let input = &*self.0.input;
        if len > input.limits.request_bytes {
            return Err("image read exceeds limit".into());
        }
        let end = offset.checked_add(len).ok_or("store slice out of bounds")?;
        let layout = self.layout()?;
        if end > layout.raw_len() {
            return Err("store slice out of bounds".into());
        }
        let view = self.view()?;
        let index = match layout {
            Layout::Raw(span) => {
                return Ok(reader::read(
                    &view,
                    span.start + offset..span.start + end,
                    len,
                )?);
            }
            Layout::Packed(index) => index,
        };
        let mut out = Vec::new();
        out.try_reserve_exact(len)
            .map_err(|_| "image allocation failed")?;
        index.visit::<String>(offset, len, |block, expected, part| {
            let key = (self.0.id, block);
            let held = input.cache.borrow_mut().get(&key);
            if let Some(data) = held {
                input.update(|s| s.hits = s.hits.saturating_add(1));
                out.extend_from_slice(&data[part]);
                return Ok(());
            }
            input.update(|s| s.misses = s.misses.saturating_add(1));
            // An uncompressed block plus a method byte and a u64 length
            // bounds the frame size produced by the writer.
            let frame = reader::read(
                &view,
                index.frames[block].clone(),
                input.codec.max_block.saturating_add(11),
            )?;
            let data = (input.codec.decode)(&frame, expected)?;
            if data.len() != expected {
                return Err("bad store block".into());
            }
            out.extend_from_slice(&data[part]);
            let mut cache = input.cache.borrow_mut();
            if expected <= cache.budget() {
                let before = cache.len();
                cache.insert(key, data.into(), expected);
                input.update(|s| {
                    s.evictions = s
                        .evictions
                        .saturating_add((before + 1 - cache.len()) as u64);
                    s.cached_bytes = cache.bytes();
                    s.peak_cached_bytes = s.peak_cached_bytes.max(cache.bytes());
                });
            }
            Ok(())
        })?;
        Ok(out)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::{encode, Section as Payload};

    struct Rom(Vec<u8>);
    impl ReadAt for Rom {
        fn extent(&self) -> usize {
            self.0.len()
        }
        fn read_exact_at(&self, off: usize, dst: &mut [u8]) -> Result<(), &'static str> {
            self.0.as_slice().read_exact_at(off, dst)
        }
    }

    fn image(budget: usize) -> (Stream, Vec<Section>) {
        let header = Header {
            codec_version: 1,
            layout_fp: 2,
            lumen_version: [0; 16],
        };
        let rom = encode(
            header,
            &[
                Payload {
                    kind: 3,
                    flags: 0,
                    data: b"\x04\x0c\x03\x04\x04\x04abcdefghijkl",
                },
                Payload {
                    kind: 3,
                    flags: 0,
                    data: b"\x04\x04\x01\x04wxyz",
                },
                Payload {
                    kind: 3,
                    flags: 0,
                    data: b"\0\x05hello",
                },
                Payload {
                    kind: 3,
                    flags: 0,
                    data: b"\x04\x04\x01\x03bad",
                },
            ],
        )
        .unwrap();
        let limits = Limits {
            cache_bytes: budget,
            request_bytes: 16,
            ..Limits::default()
        };
        let codec = Codec {
            max_block: 4,
            decode: |data, _| Ok(data.to_vec()),
        };
        let (input, parsed, sections) = Stream::open(Rom(rom), limits, codec).unwrap();
        assert_eq!(parsed, header);
        (input, sections)
    }

    #[test]
    fn direct_lookup_and_cache_eviction_preserve_pinned_bytes() {
        let (image, sections) = image(8);
        let before = image.stats().bytes_read;
        assert_eq!(sections[0].range(4, 1).unwrap(), b"e");
        assert_eq!(image.stats().bytes_read - before, 6 + 4);
        let pinned = sections[0].range(3, 3).unwrap();
        assert_eq!(pinned, b"def");
        assert_eq!(image.stats().hits, 1);
        assert_eq!(sections[1].range(0, 4).unwrap(), b"wxyz");
        assert_eq!(image.stats().evictions, 1);
        let hits = image.stats().hits;
        assert_eq!(sections[0].range(5, 2).unwrap(), b"fg");
        assert_eq!(image.stats().hits, hits + 1);
        assert_eq!(sections[0].range(0, 12).unwrap(), b"abcdefghijkl");
        assert_eq!(image.stats().peak_cached_bytes, 8);
        assert_eq!(image.stats().cached_bytes, 8);
        image.clear();
        assert_eq!(image.stats().cached_bytes, 0);
        assert_eq!(pinned, b"def");
        let before = image.stats().bytes_read;
        assert_eq!(sections[2].range(1, 2).unwrap(), b"el");
        assert_eq!(image.stats().bytes_read - before, 2 + 2);
    }

    #[test]
    fn no_cache_oversize_or_failed_decodes_are_ever_retained() {
        for budget in [0, 3, 4] {
            let (image, sections) = image(budget);
            assert!(sections[0].range(usize::MAX, 1).is_err());
            assert!(sections[0].range(0, 17).is_err());
            assert!(sections[0].range(11, 2).is_err());
            assert!(sections[2].range(3, 3).is_err());
            for _ in 0..2 {
                assert!(sections[3].range(0, 4).is_err());
                assert_eq!(image.stats().cached_bytes, 0);
            }
            assert_eq!(sections[0].range(0, 4).unwrap(), b"abcd");
            assert_eq!(image.stats().cached_bytes, if budget < 4 { 0 } else { 4 });
            assert_eq!(image.stats().hits, 0);
            assert_eq!(image.stats().misses, 3);
        }
    }
}
