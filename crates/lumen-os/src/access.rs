//! What one runtime may reach: its capabilities and its file system. Every language runtime
//! holds an [`Access`]; an embedder that runs scripts it does not trust starts from
//! [`Access::none`] and adds what they need. `docs/security.md` is the guide.

use std::io::{self, Read, Seek, SeekFrom, Write};
use std::ops::Deref;
use std::sync::Arc;

pub use lumen_common::access::Caps;

use crate::errno::FsError;
use crate::fs::flags::{O_CREAT, O_TRUNC, O_WRONLY};
use crate::vfs::{self, FileSystem, Restricted, Unsupported};

/// The file system of one runtime. Natives take it as a parameter (`files: Files`), so calls
/// that finish on a worker thread keep using the file system of the runtime that made them.
#[derive(Clone)]
pub struct Files(Option<Arc<dyn FileSystem>>);

impl Files {
    pub fn new(fs: Arc<dyn FileSystem>) -> Files {
        Files(Some(fs))
    }

    /// The process's own file system ([`vfs::host`]).
    pub fn host() -> Files {
        Files(None)
    }

    /// No files: every operation fails.
    pub fn none() -> Files {
        Files::new(Arc::new(Unsupported))
    }

    /// The same files for an owner that shares them itself.
    pub fn shared(&self) -> Arc<dyn FileSystem> {
        self.0.clone().unwrap_or_else(|| Arc::new(vfs::OsFs))
    }

    /// A new file at `path`, or the old one emptied, to write to.
    pub fn create(&self, path: &str) -> Result<OpenFile, FsError> {
        self.open_file(path, O_WRONLY | O_CREAT | O_TRUNC)
    }

    /// The file at `path`, opened with the `O_*` flags of [`crate::fs::flags`].
    pub fn open_file(&self, path: &str, flags: i32) -> Result<OpenFile, FsError> {
        let fd = self.open(path, flags, 0o666)?;
        Ok(OpenFile {
            files: self.clone(),
            fd,
        })
    }

    /// Whether these are the process's own files.
    pub fn is_host(&self) -> bool {
        self.0.is_none()
    }
}

impl Deref for Files {
    type Target = dyn FileSystem;
    fn deref(&self) -> &(dyn FileSystem + 'static) {
        match &self.0 {
            Some(fs) => &**fs,
            None => vfs::host(),
        }
    }
}

/// A file of [`Files`]. Dropping it closes the file.
pub struct OpenFile {
    files: Files,
    fd: i32,
}

impl OpenFile {
    /// Cuts the file to `len` bytes, or fills it up with zeros.
    pub fn set_len(&mut self, len: u64) -> Result<(), FsError> {
        self.files.ftruncate(self.fd, len)
    }
}

impl Read for OpenFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        Ok(self.files.read(self.fd, buf, None)?)
    }
}

impl Seek for OpenFile {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let (offset, whence) = match to {
            SeekFrom::Start(n) => (i64::try_from(n).map_err(|_| io::ErrorKind::InvalidInput)?, 0),
            SeekFrom::Current(n) => (n, 1),
            SeekFrom::End(n) => (n, 2),
        };
        Ok(self.files.lseek(self.fd, offset, whence)?)
    }
}

impl Write for OpenFile {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        Ok(self.files.write(self.fd, data, None)?)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for OpenFile {
    fn drop(&mut self) {
        let _ = self.files.close(self.fd);
    }
}

/// The access of one runtime. The default is [`Access::none`].
#[derive(Clone)]
pub struct Access {
    caps: Caps,
    files: Files,
}

impl Default for Access {
    fn default() -> Access {
        Access::none()
    }
}

impl Access {
    /// Everything the process itself may do.
    pub fn full() -> Access {
        Access {
            caps: Caps::ALL,
            files: Files::host(),
        }
    }

    /// The language only: no files, processes, native code, network or host settings.
    pub fn none() -> Access {
        Access {
            caps: Caps::NONE,
            files: Files::none(),
        }
    }

    pub fn allow(mut self, caps: Caps) -> Access {
        self.caps = self.caps | caps;
        self
    }

    pub fn deny(mut self, caps: Caps) -> Access {
        self.caps = self.caps.without(caps);
        self
    }

    /// Gives scripts `fs` for their files. This takes [`Caps::DISK`] away, because natives that
    /// need it do not look at `fs`.
    pub fn with_files(mut self, fs: Arc<dyn FileSystem>) -> Access {
        self.files = Files::new(fs);
        self.deny(Caps::DISK)
    }

    pub fn caps(&self) -> Caps {
        self.caps
    }

    pub fn files(&self) -> &Files {
        &self.files
    }
}

/// The command-line options that restrict a script. They are Node's, for every language.
#[derive(Default)]
pub struct AccessOptions {
    on: bool,
    /// The first option that has no meaning without `--permission`.
    allowed: Option<String>,
    caps: Caps,
    read: Vec<String>,
    write: Vec<String>,
}

impl AccessOptions {
    pub const USAGE: &'static str = "\
  --permission             allow only what the options below allow
  --allow-fs-read=PATH     read PATH and what is below it (`*`: everything; repeatable)
  --allow-fs-write=PATH    create, change and delete there
  --allow-child-process    start and signal processes
  --allow-addons           load native libraries
  --allow-net              use the network
  --allow-system           read the environment, read and change host settings
";

    /// Whether `arg` is one of these options; it then counts.
    pub fn take(&mut self, arg: &str) -> bool {
        let (name, value) = arg
            .split_once('=')
            .map_or((arg, None), |(n, v)| (n, Some(v)));
        match (name, value) {
            ("--permission" | "--experimental-permission", None) => {
                self.on = true;
                return true;
            }
            ("--allow-fs-read", Some(path)) => self.read.push(path.into()),
            ("--allow-fs-write", Some(path)) => self.write.push(path.into()),
            ("--allow-child-process", None) => self.caps = self.caps | Caps::PROCESS,
            ("--allow-addons", None) => self.caps = self.caps | Caps::NATIVE,
            ("--allow-net", None) => self.caps = self.caps | Caps::NET,
            ("--allow-system", None) => self.caps = self.caps | Caps::SYSTEM,
            _ => return false,
        }
        self.allowed.get_or_insert_with(|| name.into());
        true
    }

    /// Takes these options out of the ones before the script in `args`. The script itself may
    /// always be read.
    pub fn split(args: &[String]) -> Result<(Access, Vec<String>), String> {
        let mut options = AccessOptions::default();
        let script = args
            .iter()
            .position(|a| !a.starts_with('-'))
            .unwrap_or(args.len());
        let mut rest: Vec<String> = args[..script]
            .iter()
            .filter(|a| !options.take(a))
            .cloned()
            .collect();
        rest.extend_from_slice(&args[script..]);
        options.read.extend(
            args.get(script)
                .filter(|path| !path.ends_with('*'))
                .cloned(),
        );
        Ok((options.access()?, rest))
    }

    /// Everything without `--permission`, else what the options allow.
    pub fn access(&self) -> Result<Access, String> {
        if !self.on {
            return match &self.allowed {
                Some(option) => Err(format!("--permission is required for {option}")),
                None => Ok(Access::full()),
            };
        }
        let all = |paths: &[String]| paths.iter().any(|p| p == "*");
        if all(&self.read) && all(&self.write) {
            return Ok(Access::full().deny(Caps::ALL).allow(self.caps | Caps::DISK));
        }
        let mut fs = Restricted::new(Arc::new(vfs::OsFs));
        for (paths, write) in [(&self.read, false), (&self.write, true)] {
            for path in paths {
                let done = if write {
                    fs.allow_write(path)
                } else {
                    fs.allow_read(path)
                };
                fs = done.map_err(|e| format!("{path}: {}", crate::errno::message(e.code())))?;
            }
        }
        Ok(Access::none().allow(self.caps).with_files(Arc::new(fs)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vfs::MemFs;

    #[test]
    fn options() {
        let split = |args: &[&str]| {
            AccessOptions::split(&args.iter().map(|a| a.to_string()).collect::<Vec<_>>())
        };
        let (access, rest) = split(&["--check", "a.pas", "--permission"]).unwrap();
        assert_eq!((access.caps(), rest.len()), (Caps::ALL, 3));
        let dir = std::env::temp_dir();
        let read = format!("--allow-fs-read={}", dir.display());
        let (access, rest) = split(&[
            "--permission",
            "--check",
            "--allow-net",
            &read,
            "a.pas",
            "--allow-addons",
        ])
        .unwrap();
        assert_eq!(access.caps(), Caps::NET);
        assert_eq!(rest, ["--check", "a.pas", "--allow-addons"]);
        assert!(access.files().readdir(&dir.to_string_lossy()).is_ok());
        assert_eq!(
            access
                .files()
                .mkdtemp(&dir.join("x-").to_string_lossy())
                .unwrap_err()
                .code(),
            "EACCES"
        );
        let (access, _) =
            split(&["--permission", "--allow-fs-read=*", "--allow-fs-write=*"]).unwrap();
        assert_eq!(access.caps(), Caps::DISK);
        assert!(access.files().is_host());
        assert!(split(&["--allow-net", "x"]).is_err_and(|e| e.contains("--allow-net")));
    }

    #[test]
    fn a_file_system_replaces_the_disk() {
        let full = Access::full();
        assert!(full.caps().contains(Caps::DISK) && full.files().is_host());
        let fs = MemFs::new();
        fs.write_file(
            "/a",
            b"x",
            crate::fs::flags::O_WRONLY | crate::fs::flags::O_CREAT,
            0o666,
        )
        .unwrap();
        let mem = full.with_files(Arc::new(fs));
        assert_eq!(mem.caps(), Caps::ALL.without(Caps::DISK));
        assert_eq!(mem.files().read_file("/a", 0).unwrap(), b"x");
    }

    #[test]
    fn nothing_is_the_default() {
        let none = Access::default();
        assert!(none.caps().is_empty());
        assert!(!none.files().exists("."));
    }
}
