//! `TStream` and the streams over memory, text and files. A `String` that stands for bytes
//! (`Read`, `Write`) has one character per byte; text (`TStringStream`, the string lists) is
//! UTF-8. Files go through the runtime's `Options::access`.

use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};

use lumen_bind::Out;
use lumen_os::access::{Files, OpenFile};
use lumen_os::fs::flags::{O_CREAT, O_RDWR, O_TRUNC, O_WRONLY};
use lumen_os::FsError;

use crate::cli::decode_source;
use crate::ops::{self, R};
use crate::system::kind;
use crate::value::Value;

fn failed(message: &str) -> Value {
    ops::throw(kind::EXCEPTION, message)
}

pub(super) fn file_error(action: &str, name: &str, e: FsError) -> Value {
    failed(&format!("Cannot {action} file \"{name}\". {}", lumen_os::errno::message(e.code())))
}

fn read_error(_: io::Error) -> Value {
    failed("Stream read error")
}

fn write_error(_: io::Error) -> Value {
    failed("Stream write error")
}

fn seek_error(_: io::Error) -> Value {
    failed("Invalid stream position")
}

/// What a stream reads and writes.
trait Store: Read + Write + Seek {
    fn resize(&mut self, len: u64) -> io::Result<()>;

    /// The bytes and the position of one that is in memory.
    fn memory(&self) -> Option<(&[u8], u64)> {
        None
    }
}

#[derive(Default)]
struct Memory(Cursor<Vec<u8>>);

impl Memory {
    /// Makes room for `len` bytes, or fails when there is no memory for them.
    fn reserve(&mut self, len: u64) -> io::Result<()> {
        let bytes = self.0.get_mut();
        let len = usize::try_from(len).map_err(|_| io::ErrorKind::OutOfMemory)?;
        Ok(bytes.try_reserve(len.saturating_sub(bytes.len())).map_err(|_| io::ErrorKind::OutOfMemory)?)
    }
}

impl Read for Memory {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
}

impl Write for Memory {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.reserve(self.0.position().saturating_add(data.len() as u64))?;
        self.0.write(data)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for Memory {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.0.seek(to)
    }
}

impl Store for Memory {
    fn resize(&mut self, len: u64) -> io::Result<()> {
        self.reserve(len)?;
        self.0.get_mut().resize(len as usize, 0);
        Ok(())
    }

    fn memory(&self) -> Option<(&[u8], u64)> {
        Some((self.0.get_ref(), self.0.position()))
    }
}

impl Store for OpenFile {
    fn resize(&mut self, len: u64) -> io::Result<()> {
        Ok(self.set_len(len)?)
    }
}

fn at_least_zero(n: i64) -> u64 {
    u64::try_from(n).unwrap_or(0)
}

fn bytes_of(text: &str, count: i32) -> R<Vec<u8>> {
    let wanted = at_least_zero(count.into()) as usize;
    let bytes: Option<Vec<u8>> = text.chars().take(wanted).map(|c| u8::try_from(c).ok()).collect();
    match bytes {
        Some(bytes) if bytes.len() == wanted => Ok(bytes),
        Some(_) => Err(failed("Stream write error: the buffer is shorter than Count")),
        None => Err(failed("Stream write error: the buffer has a character that is no byte (above #255)")),
    }
}

fn string_of(bytes: Vec<u8>) -> String {
    bytes.into_iter().map(char::from).collect()
}

#[lumen_bind::module(name = "classes")]
pub mod fns {
    use super::*;

    #[class(rename(pascal = "TStream"))]
    pub struct Stream {
        /// `None` once the stream is freed.
        store: Option<Box<dyn Store>>,
    }

    impl Stream {
        fn over(store: impl Store + 'static) -> Stream {
            Stream { store: Some(Box::new(store)) }
        }

        /// What a state keeps: nothing for a freed stream. `Err` for a stream over a file.
        pub(crate) fn saved(&self) -> Result<Option<(&[u8], u64)>, ()> {
            self.store.as_ref().map(|store| store.memory().ok_or(())).transpose()
        }

        /// A stream in memory with the bytes and position of [`Stream::saved`], or a freed one.
        pub(crate) fn restored(parts: Option<(Vec<u8>, u64)>) -> Stream {
            let store = parts.map(|(bytes, at)| {
                let mut cursor = Cursor::new(bytes);
                cursor.set_position(at);
                Box::new(Memory(cursor)) as Box<dyn Store>
            });
            Stream { store }
        }

        fn store(&mut self) -> R<&mut Box<dyn Store>> {
            self.store.as_mut().ok_or_else(|| failed("The stream is freed"))
        }

        fn len(&mut self) -> R<u64> {
            let at = self.at()?;
            let len = self.store()?.seek(SeekFrom::End(0)).map_err(seek_error)?;
            self.go(at)?;
            Ok(len)
        }

        fn at(&mut self) -> R<u64> {
            self.store()?.stream_position().map_err(seek_error)
        }

        fn go(&mut self, at: u64) -> R<()> {
            self.store()?.seek(SeekFrom::Start(at)).map(drop).map_err(seek_error)
        }

        /// The next bytes, `count` of them or as many as there are.
        fn take(&mut self, count: u64) -> R<Vec<u8>> {
            let mut bytes = Vec::new();
            self.store()?.take(count).read_to_end(&mut bytes).map_err(read_error)?;
            Ok(bytes)
        }

        /// Everything after the current position.
        pub(in crate::system) fn rest(&mut self) -> R<Vec<u8>> {
            self.take(u64::MAX)
        }

        /// Everything in the stream; the position stays where it is.
        fn whole(&mut self) -> R<Vec<u8>> {
            let at = self.at()?;
            self.go(0)?;
            let bytes = self.rest()?;
            self.go(at)?;
            Ok(bytes)
        }

        pub(in crate::system) fn put(&mut self, bytes: &[u8]) -> R<()> {
            self.store()?.write_all(bytes).map_err(write_error)
        }
    }

    #[methods]
    impl Stream {
        /// Up to `count` bytes go to `buffer`; the result is how many there were.
        pub fn read(&mut self, buffer: &mut Out<String>, count: i32) -> R<i32> {
            let bytes = self.take(at_least_zero(count.into()))?;
            let read = bytes.len() as i32;
            buffer.0 = string_of(bytes);
            Ok(read)
        }

        pub fn write(&mut self, buffer: &str, count: i32) -> R<i32> {
            let bytes = bytes_of(buffer, count)?;
            self.put(&bytes)?;
            Ok(bytes.len() as i32)
        }

        /// As `read`, but fewer than `count` bytes are an error.
        pub fn read_buffer(&mut self, buffer: &mut Out<String>, count: i32) -> R<()> {
            if i64::from(self.read(buffer, count)?) < i64::from(count) {
                return Err(failed("Stream read error"));
            }
            Ok(())
        }

        pub fn write_buffer(&mut self, buffer: &str, count: i32) -> R<()> {
            self.write(buffer, count).map(drop)
        }

        pub fn seek(&mut self, offset: i64, origin: u16) -> R<i64> {
            let to = match origin {
                0 => SeekFrom::Start(u64::try_from(offset).map_err(|_| failed("Invalid stream position"))?),
                1 => SeekFrom::Current(offset),
                2 => SeekFrom::End(offset),
                _ => return Err(failed("Invalid origin of a stream position")),
            };
            self.store()?.seek(to).map(|at| at as i64).map_err(seek_error)
        }

        /// The next `count` bytes of `source`, or all of `source` when `count` is 0.
        pub fn copy_from(&mut self, source: &mut Stream, count: i64) -> R<i64> {
            let bytes = if count <= 0 {
                source.go(0)?;
                source.rest()?
            } else {
                source.take(count as u64)?
            };
            if (bytes.len() as i64) < count {
                return Err(failed("Stream read error"));
            }
            self.put(&bytes)?;
            Ok(bytes.len() as i64)
        }

        /// Closes the file, or gives the memory back.
        pub fn free(&mut self) {
            self.store = None;
        }

        #[getter]
        pub fn position(&mut self) -> R<i64> {
            self.at().map(|at| at as i64)
        }

        #[setter(name = "Position")]
        pub fn set_position(&mut self, position: i64) -> R<()> {
            self.seek(position, 0).map(drop)
        }

        #[getter]
        pub fn size(&mut self) -> R<i64> {
            self.len().map(|len| len as i64)
        }

        #[setter(name = "Size")]
        pub fn set_size(&mut self, size: i64) -> R<()> {
            let len = at_least_zero(size);
            self.store()?.resize(len).map_err(|_| failed("Cannot change the size of the stream"))?;
            let at = self.at()?;
            self.go(at.min(len))
        }
    }

    #[class(rename(pascal = "TMemoryStream"), extends = Stream)]
    pub struct MemoryStream {
        base: Stream,
    }

    impl MemoryStream {
        pub(crate) fn over(base: Stream) -> MemoryStream {
            MemoryStream { base }
        }

        pub(crate) fn stream(&self) -> &Stream {
            &self.base
        }

        fn with(bytes: Vec<u8>) -> MemoryStream {
            MemoryStream { base: Stream::over(Memory(Cursor::new(bytes))) }
        }

        fn replace(&mut self, bytes: Vec<u8>) -> R<()> {
            let at = self.base.at()?.min(bytes.len() as u64);
            self.base = MemoryStream::with(bytes).base;
            self.base.go(at)
        }
    }

    #[methods]
    impl MemoryStream {
        #[constructor]
        pub fn create() -> Self {
            MemoryStream::with(Vec::new())
        }

        pub fn clear(&mut self) -> R<()> {
            self.replace(Vec::new())
        }

        #[method(rename(pascal = "SetSize"))]
        pub fn change_size(&mut self, new_size: i64) -> R<()> {
            self.base.set_size(new_size)
        }

        /// All of `stream` in place of what was here.
        pub fn load_from_stream(&mut self, stream: &mut Stream) -> R<()> {
            stream.go(0)?;
            let bytes = stream.rest()?;
            self.replace(bytes)
        }

        pub fn load_from_file(&mut self, files: Files, file_name: String) -> R<()> {
            let bytes = files.read_file(&file_name, 0).map_err(|e| file_error("open", &file_name, e))?;
            self.replace(bytes)
        }

        pub fn save_to_stream(&mut self, stream: &mut Stream) -> R<()> {
            let bytes = self.base.whole()?;
            stream.put(&bytes)
        }

        pub fn save_to_file(&mut self, files: Files, file_name: String) -> R<()> {
            let bytes = self.base.whole()?;
            files
                .write_file(&file_name, &bytes, O_WRONLY | O_CREAT | O_TRUNC, 0o666)
                .map_err(|e| file_error("create", &file_name, e))
        }
    }

    #[class(rename(pascal = "TStringStream"), extends = MemoryStream)]
    pub struct StringStream {
        base: MemoryStream,
    }

    impl StringStream {
        pub(crate) fn over(base: MemoryStream) -> StringStream {
            StringStream { base }
        }

        pub(crate) fn stream(&self) -> &Stream {
            &self.base.base
        }
    }

    #[methods]
    impl StringStream {
        #[constructor]
        pub fn create(a_string: Option<String>) -> Self {
            StringStream { base: MemoryStream::with(a_string.unwrap_or_default().into_bytes()) }
        }

        #[getter]
        pub fn data_string(&mut self) -> R<String> {
            Ok(decode_source(&self.base.base.whole()?))
        }

        /// The text in the next `count` bytes.
        pub fn read_string(&mut self, count: i32) -> R<String> {
            Ok(decode_source(&self.base.base.take(at_least_zero(count.into()))?))
        }

        pub fn write_string(&mut self, a_string: &str) -> R<()> {
            self.base.base.put(a_string.as_bytes())
        }
    }

    #[class(rename(pascal = "TFileStream"), extends = Stream)]
    pub struct FileStream {
        base: Stream,
    }

    impl FileStream {
        pub(crate) fn over(base: Stream) -> FileStream {
            FileStream { base }
        }

        pub(crate) fn stream(&self) -> &Stream {
            &self.base
        }
    }

    #[methods]
    impl FileStream {
        /// `mode` is `fmCreate` or one of the `fmOpen...`; the `fmShare...` change nothing.
        #[constructor]
        pub fn create(files: Files, file_name: String, mode: u16) -> R<Self> {
            let creates = mode & FM_CREATE as u16 == FM_CREATE as u16;
            let (action, flags) = match mode & 3 {
                _ if creates => ("create", O_RDWR | O_CREAT | O_TRUNC),
                0 => ("open", 0),
                1 => ("open", O_WRONLY),
                2 => ("open", O_RDWR),
                _ => return Err(failed("Invalid mode of a file stream")),
            };
            let file = files.open_file(&file_name, flags).map_err(|e| file_error(action, &file_name, e))?;
            Ok(FileStream { base: Stream::over(file) })
        }
    }

    #[constant(name = "soFromBeginning")]
    pub const SO_FROM_BEGINNING: i32 = 0;
    #[constant(name = "soFromCurrent")]
    pub const SO_FROM_CURRENT: i32 = 1;
    #[constant(name = "soFromEnd")]
    pub const SO_FROM_END: i32 = 2;

    #[constant(name = "fmCreate")]
    pub const FM_CREATE: i32 = 0xff00;
    #[constant(name = "fmOpenRead")]
    pub const FM_OPEN_READ: i32 = 0;
    #[constant(name = "fmOpenWrite")]
    pub const FM_OPEN_WRITE: i32 = 1;
    #[constant(name = "fmOpenReadWrite")]
    pub const FM_OPEN_READ_WRITE: i32 = 2;
    #[constant(name = "fmShareExclusive")]
    pub const FM_SHARE_EXCLUSIVE: i32 = 0x10;
    #[constant(name = "fmShareDenyWrite")]
    pub const FM_SHARE_DENY_WRITE: i32 = 0x20;
    #[constant(name = "fmShareDenyNone")]
    pub const FM_SHARE_DENY_NONE: i32 = 0x40;
}
