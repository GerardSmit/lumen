//! Optional file storage for the command-line hosts. An embedder can use
//! profile::begin directly with storage selected by its own access policy.

use super::profile;
use lumen_common::image::reader::{self, ReadAt};
use lumen_os::image::ImageFile;
use std::cell::RefCell;
use std::io;
use std::path::{Path, PathBuf};

struct Session {
    path: PathBuf,
    recording: profile::Recording,
}

thread_local! {
    static SESSION: RefCell<Option<Session>> = const { RefCell::new(None) };
}

fn load(path: &Path) -> io::Result<Vec<u8>> {
    let source = match ImageFile::open(path) {
        Ok(source) => source,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    reader::read(&source, 0..source.extent(), profile::MAX_BYTES)
        .map_err(|why| io::Error::new(io::ErrorKind::InvalidData, why))
}

/// Read the host setting before running any program or applying its environment.
/// An invalid or inaccessible directory disables feedback for this launch.
pub fn start() {
    let Some(dir) = std::env::var_os("LUMEN_JIT_PROFILE_DIR").filter(|d| !d.is_empty()) else {
        return;
    };
    let Ok(dir) = std::path::absolute(dir) else {
        return;
    };
    let path = dir.join("lumen-guards-v1.bin");
    let bytes = match load(&path) {
        Ok(bytes) => bytes,
        Err(e) => {
            eprintln!("Cannot read JIT feedback from {}: {e}", path.display());
            return;
        }
    };
    SESSION.with_borrow_mut(|slot| {
        if slot.is_none() {
            *slot = Some(Session {
                path,
                recording: profile::begin(&bytes),
            });
        }
    });
}

/// Publish one complete profile on a successful program exit. Never append
/// records to an open file or consult an environment modified by the program.
pub fn finish() {
    let Some(session) = SESSION.with_borrow_mut(Option::take) else {
        return;
    };
    let bytes = session.recording.finish();
    if !bytes.is_empty() {
        if let Err(e) = lumen_os::fs::replace_file(&session.path, &bytes, false) {
            eprintln!(
                "Cannot save JIT feedback to {}: {e}",
                session.path.display()
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unavailable_profile_is_optional_and_a_directory_is_never_an_image() {
        let path = std::env::temp_dir();
        assert!(load(&path).is_err());
        assert!(load(&path.join(lumen_os::fs::unique_name()))
            .unwrap()
            .is_empty());
    }
}
