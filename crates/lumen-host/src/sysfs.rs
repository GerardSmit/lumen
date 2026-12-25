//! The few file-system and process queries the runtime layer makes outside `node:fs`: module
//! loading, config discovery, the working directory. Natively they are `std`; on
//! `wasm32-unknown-unknown`, where `std::fs` always fails, they read the in-memory [`lumen_os::vfs::mem`].
//! Inside [`with_files`] they read the file system of one runtime instead.

use lumen_os::access::Files;
use lumen_os::fs::{S_IFDIR, S_IFLNK, S_IFMT, S_IFREG};
use std::cell::RefCell;
use std::io;
use std::path::{Path, PathBuf};

thread_local! {
    static FILES: RefCell<Files> = RefCell::new(Files::host());
}

/// Runs `f` with every query of this module answered by `files`.
pub fn with_files<R>(files: &Files, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<Files>);
    impl Drop for Restore {
        fn drop(&mut self) {
            if let Some(files) = self.0.take() {
                FILES.with(|current| current.replace(files));
            }
        }
    }
    let _restore = Restore(Some(FILES.with(|current| current.replace(files.clone()))));
    f()
}

/// The files of [`with_files`], unless they are the process's own.
fn scoped() -> Option<Files> {
    FILES.with(|files| Some(files.borrow().clone()).filter(|files| !files.is_host()))
}

/// The file type bits of `path` in `files` (0: there is none).
fn kind(files: &Files, path: &Path, follow: bool) -> u32 {
    files.stat(&path.to_string_lossy(), follow).map_or(0, |s| s.mode & S_IFMT)
}

pub fn read_to_string(path: impl AsRef<Path>) -> io::Result<String> {
    let bytes = read(path)?;
    String::from_utf8(bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

pub fn read(path: impl AsRef<Path>) -> io::Result<Vec<u8>> {
    FILES
        .with(|files| files.borrow().clone())
        .read_file(&path.as_ref().to_string_lossy(), 0)
        .map_err(io::Error::from)
}

#[cfg(not(target_arch = "wasm32"))]
pub fn current_dir() -> io::Result<PathBuf> {
    if let Some(files) = scoped() {
        return files.cwd().map(PathBuf::from).map_err(io::Error::from);
    }
    std::env::current_dir()
}

#[cfg(target_arch = "wasm32")]
pub fn current_dir() -> io::Result<PathBuf> {
    use lumen_os::vfs::FileSystem;
    if let Some(files) = scoped() {
        return files.cwd().map(PathBuf::from).map_err(io::Error::from);
    }
    lumen_os::vfs::mem()
        .cwd()
        .map(PathBuf::from)
        .map_err(io::Error::from)
}

pub fn is_dir(path: impl AsRef<Path>) -> bool {
    match scoped() {
        Some(files) => kind(&files, path.as_ref(), true) == S_IFDIR,
        None if cfg!(target_arch = "wasm32") => kind(&Files::host(), path.as_ref(), true) == S_IFDIR,
        None => path.as_ref().is_dir(),
    }
}

/// Whether `path` exists and is not itself a symbolic link.
pub fn exists_not_symlink(path: impl AsRef<Path>) -> bool {
    let plain = |files: &Files| !matches!(kind(files, path.as_ref(), false), 0 | S_IFLNK);
    match scoped() {
        Some(files) => plain(&files),
        None if cfg!(target_arch = "wasm32") => plain(&Files::host()),
        None => std::fs::symlink_metadata(&path).is_ok_and(|m| !m.file_type().is_symlink()),
    }
}

/// The OS process id; `std::process::id` panics where there are no processes.
#[cfg(not(target_arch = "wasm32"))]
pub fn process_id() -> u32 {
    std::process::id()
}

#[cfg(target_arch = "wasm32")]
pub fn process_id() -> u32 {
    1
}

/// `path` with links followed in the files of [`with_files`]; `None` when those are the process's.
pub(crate) fn scoped_realpath(path: &Path) -> Option<io::Result<PathBuf>> {
    let files = scoped()?;
    Some(files.follow_links(&path.to_string_lossy()).map(PathBuf::from).map_err(io::Error::from))
}

/// `Path::is_file` / `is_dir`, answered from the in-memory file system on wasm.
pub trait PathExt {
    fn fs_is_file(&self) -> bool;
    fn fs_is_dir(&self) -> bool;
}

impl PathExt for Path {
    fn fs_is_file(&self) -> bool {
        match scoped() {
            Some(files) => kind(&files, self, true) == S_IFREG,
            None if cfg!(target_arch = "wasm32") => kind(&Files::host(), self, true) == S_IFREG,
            None => self.is_file(),
        }
    }

    fn fs_is_dir(&self) -> bool {
        is_dir(self)
    }
}

impl PathExt for PathBuf {
    fn fs_is_file(&self) -> bool {
        self.as_path().fs_is_file()
    }

    fn fs_is_dir(&self) -> bool {
        is_dir(self)
    }
}
