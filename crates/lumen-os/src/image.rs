//! File-backed images. Keep a single open handle, so replacing an application
//! file cannot redirect an existing function to the new application's bytes.
use lumen_common::image::reader::ReadAt;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Mutex;
use std::time::SystemTime;

/// A read-only handle to a trusted immutable file. Length and modification
/// checks catch accidental in-place changes. Publish updates by replacement.
pub struct ImageFile {
    file: Mutex<File>,
    extent: usize,
    modified: SystemTime,
}

impl ImageFile {
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        Self::from_file(File::open(path)?)
    }

    /// The caller can supply a file already opened through its host policy.
    pub fn from_file(file: File) -> io::Result<Self> {
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected a regular image file",
            ));
        }
        let extent = usize::try_from(metadata.len()).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "image too large for this target",
            )
        })?;
        Ok(Self {
            file: Mutex::new(file),
            extent,
            modified: metadata.modified()?,
        })
    }

    fn check(&self, file: &File) -> Result<(), &'static str> {
        let metadata = file.metadata().map_err(|_| "image metadata unavailable")?;
        if metadata.len() != self.extent as u64 || metadata.modified().ok() != Some(self.modified) {
            return Err("image changed while in use");
        }
        Ok(())
    }
}

impl ReadAt for ImageFile {
    fn extent(&self) -> usize {
        self.extent
    }

    fn read_exact_at(&self, offset: usize, dst: &mut [u8]) -> Result<(), &'static str> {
        if offset > self.extent || dst.len() > self.extent - offset {
            return Err("image read out of bounds");
        }
        let mut file = self.file.lock().map_err(|_| "image reader unavailable")?;
        self.check(&file)?;
        file.seek(SeekFrom::Start(offset as u64))
            .map_err(|_| "image seek failed")?;
        file.read_exact(dst).map_err(|_| "image read failed")?;
        self.check(&file)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_open_image_supports_out_of_order_reads_and_refuses_overruns() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/image.rs");
        let file = ImageFile::open(path).unwrap();
        let data = include_bytes!("image.rs");
        assert_eq!(file.extent(), data.len());
        let mut buf = [0; 16];
        for i in [68, 0, data.len() - 16, 1, 68] {
            file.read_exact_at(i, &mut buf).unwrap();
            assert_eq!(buf, data[i..i + 16]);
        }
        assert!(file.read_exact_at(file.extent(), &mut []).is_ok());
        assert!(file.read_exact_at(file.extent() - 15, &mut buf).is_err());
        assert!(file.read_exact_at(usize::MAX, &mut buf).is_err());
    }
}
