//! A file system that only reaches the paths it was given.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use super::{FileSystem, R};
use crate::errno::FsError;
use crate::fs::flags::{O_APPEND, O_CREAT, O_RDWR, O_TRUNC, O_WRONLY};
use crate::fs::{DirentKind, Stat, StatFs, Timespec, S_IFDIR, S_IFLNK, S_IFMT};

const DENIED: FsError = FsError("EACCES");
const W_OK: u32 = 2;

/// The paths one permission covers.
enum Rule {
    All,
    /// This path and everything below it.
    Tree(PathBuf),
    /// Every path whose text starts like this (`/logs/app-*`).
    Prefix(String),
}

impl Rule {
    fn covers(&self, path: &Path) -> bool {
        match self {
            Rule::All => true,
            Rule::Tree(root) => below(path, root),
            Rule::Prefix(prefix) => {
                let text = path.to_string_lossy();
                text.get(..prefix.len())
                    .is_some_and(|head| same(head, prefix))
            }
        }
    }
}

/// Whether `rule`, written like those of [`Restricted::allow_read`], covers `path`. Both are absolute and
/// taken as they are written: no link is followed, so this is for a language that reports what is denied
/// in its own words, and [`Restricted`] is what denies it.
pub fn covers(rule: &str, path: &str) -> bool {
    let rule = match rule.strip_suffix('*') {
        Some("") => Rule::All,
        Some(prefix) => Rule::Prefix(prefix.into()),
        None => Rule::Tree(rule.into()),
    };
    rule.covers(Path::new(path))
}

#[derive(Default)]
struct Rules(Vec<Rule>);

impl Rules {
    fn all(&self) -> bool {
        self.0.iter().any(|rule| matches!(rule, Rule::All))
    }

    fn allow(&self, path: &Path) -> bool {
        self.0.iter().any(|rule| rule.covers(path))
    }
}

/// Names compare as the platform compares them.
fn same(a: &str, b: &str) -> bool {
    if cfg!(windows) {
        a.eq_ignore_ascii_case(b) || a.to_lowercase() == b.to_lowercase()
    } else {
        a == b
    }
}

fn below(path: &Path, root: &Path) -> bool {
    let mut parts = path.components();
    root.components().all(|r| {
        parts.next().is_some_and(|p| {
            same(
                &p.as_os_str().to_string_lossy(),
                &r.as_os_str().to_string_lossy(),
            )
        })
    })
}

/// Lets a script reach only the paths [`Restricted::allow_read`] and [`Restricted::allow_write`]
/// name, on top of another file system. Paths are resolved first, so neither `..` nor a symbolic link
/// leads outside, and the resolved path is the one used. Descriptors it did not open are not
/// its own: they are `EBADF`. It has a working directory of its own.
///
/// A symbolic link can only be made to an absolute path that may itself be read and written, unless
/// every path may. A program outside the runtime that swaps directories for links while a call runs is not guarded against.
pub struct Restricted {
    inner: Arc<dyn FileSystem>,
    read: Rules,
    write: Rules,
    cwd: Mutex<String>,
    /// The open descriptors, and whether each was opened for writing.
    open: Mutex<HashMap<i32, bool>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Restricted {
    /// Nothing is allowed yet.
    pub fn new(inner: Arc<dyn FileSystem>) -> Restricted {
        let cwd = inner.cwd().unwrap_or_else(|_| "/".into());
        Restricted {
            inner,
            read: Rules::default(),
            write: Rules::default(),
            cwd: Mutex::new(cwd),
            open: Mutex::default(),
        }
    }

    /// Reads and writes in `folder`, which is also the working directory.
    pub fn folder(inner: Arc<dyn FileSystem>, folder: &str) -> R<Restricted> {
        let fs = Restricted::new(inner)
            .allow_read(folder)?
            .allow_write(folder)?;
        fs.chdir(folder)?;
        Ok(fs)
    }

    /// Allows reading `path` and everything below it; `*` allows every path, and a path that
    /// ends in `*` every path that starts like it. A relative path is one of the working directory.
    pub fn allow_read(mut self, path: &str) -> R<Restricted> {
        let rule = self.rule(path)?;
        self.read.0.push(rule);
        Ok(self)
    }

    /// Like [`Restricted::allow_read`], for creating, changing and deleting. It does not allow
    /// reading.
    pub fn allow_write(mut self, path: &str) -> R<Restricted> {
        let rule = self.rule(path)?;
        self.write.0.push(rule);
        Ok(self)
    }

    fn rule(&self, path: &str) -> R<Rule> {
        if path == "*" {
            return Ok(Rule::All);
        }
        let Some(prefix) = path.strip_suffix('*') else {
            return Ok(Rule::Tree(self.real(&self.absolute(path)?)?));
        };
        let split = prefix.rfind(std::path::is_separator).map_or(0, |i| i + 1);
        let (dir, name) = prefix.split_at(split);
        let dir = self.real(&self.absolute(if dir.is_empty() { "." } else { dir })?)?;
        // Joining an empty name leaves the separator that ends the directory.
        Ok(Rule::Prefix(dir.join(name).to_string_lossy().into_owned()))
    }

    fn absolute(&self, path: &str) -> R<PathBuf> {
        if path.is_empty() {
            return Err(FsError("ENOENT"));
        }
        let given = Path::new(path);
        let absolute = if given.has_root() {
            given.to_path_buf()
        } else if matches!(given.components().next(), Some(Component::Prefix(_))) {
            // `C:name` is relative to a directory only the process knows.
            return Err(DENIED);
        } else {
            Path::new(lock(&self.cwd).as_str()).join(given)
        };
        Ok(if cfg!(windows) {
            fold(&absolute)
        } else {
            absolute
        })
    }

    /// Whether looking `path` up stays on this machine's disks. On Windows a path can also name
    /// another computer, a pipe or a device, and asking whether it exists already connects to it;
    /// so that needs a rule for the same place.
    fn may_look_up(&self, path: &Path) -> bool {
        if !cfg!(windows) || self.read.all() || self.write.all() {
            return true;
        }
        let place = |path: &Path| {
            let Some(Component::Prefix(p)) = path.components().next() else {
                return None;
            };
            match p.kind() {
                Prefix::Disk(_) | Prefix::VerbatimDisk(_) => None,
                Prefix::UNC(host, share) | Prefix::VerbatimUNC(host, share) => Some(format!(
                    r"\\{}\{}",
                    host.to_string_lossy(),
                    share.to_string_lossy()
                )),
                _ => Some(p.as_os_str().to_string_lossy().into_owned()),
            }
        };
        let named = place(path).is_none_or(|wanted| {
            self.read.0.iter().chain(&self.write.0).any(|rule| {
                let root = match rule {
                    Rule::All => return true,
                    Rule::Tree(root) => place(root),
                    Rule::Prefix(prefix) => place(Path::new(prefix)),
                };
                root.is_some_and(|root| same(&root, &wanted))
            })
        });
        named && !path.components().any(|part| matches!(part, Component::Normal(name) if is_device(&name.to_string_lossy())))
    }

    /// The real path `path` stands for. Its last part may be missing; with `follow` off it is
    /// not looked through when it is a link.
    fn resolve(&self, path: &str, follow: bool) -> R<PathBuf> {
        let absolute = self.absolute(path)?;
        if !self.may_look_up(&absolute) {
            return Err(DENIED);
        }
        if !follow {
            if let (Some(dir), Some(name)) = (absolute.parent(), absolute.file_name()) {
                if !ends_in_dots(&absolute) {
                    return Ok(self.real(dir)?.join(name));
                }
            }
        }
        self.real(&absolute)
    }

    /// `path` without links, for as far as it exists; what is missing is added as it is written.
    fn real(&self, path: &Path) -> R<PathBuf> {
        let mut missing = Vec::new();
        let mut at = path;
        loop {
            match self.inner.realpath(&at.to_string_lossy()) {
                Ok(found) => {
                    let mut out = PathBuf::from(found);
                    if let Some(first) = missing.last() {
                        // A link whose target is missing would be created through.
                        let next = out.join(first);
                        let link = self.inner.stat(&next.to_string_lossy(), false);
                        if link.is_ok_and(|s| s.mode & S_IFMT == S_IFLNK) {
                            return Err(DENIED);
                        }
                    }
                    out.extend(missing.iter().rev());
                    return Ok(out);
                }
                Err(e) if matches!(e.code(), "ENOENT" | "ENOTDIR") => {
                    let (Some(dir), Some(name)) = (at.parent(), at.file_name()) else {
                        return Err(e);
                    };
                    if ends_in_dots(at) {
                        return Err(e);
                    }
                    missing.push(name.to_owned());
                    at = dir;
                }
                Err(e) => return Err(e),
            }
        }
    }

    fn checked(&self, path: &str, follow: bool, read: bool, write: bool) -> R<String> {
        let real = self.resolve(path, follow)?;
        if (read && !self.read.allow(&real)) || (write && !self.write.allow(&real)) {
            return Err(DENIED);
        }
        Ok(real.to_string_lossy().into_owned())
    }

    fn to_read(&self, path: &str) -> R<String> {
        self.checked(path, true, true, false)
    }

    fn to_write(&self, path: &str) -> R<String> {
        self.checked(path, true, false, true)
    }

    /// The path to pass on for an `open` with these flags, and whether it can write.
    fn to_open(&self, path: &str, flags: i32) -> R<(String, bool)> {
        let mode = flags & (O_WRONLY | O_RDWR);
        let write = mode != 0 || flags & (O_CREAT | O_TRUNC | O_APPEND) != 0;
        Ok((self.checked(path, true, mode != O_WRONLY, write)?, write))
    }

    fn own(&self, fd: i32) -> R<()> {
        if lock(&self.open).contains_key(&fd) {
            Ok(())
        } else {
            Err(FsError("EBADF"))
        }
    }

    /// Changing a file through a descriptor takes one that was opened for writing.
    fn own_writable(&self, fd: i32) -> R<()> {
        match lock(&self.open).get(&fd) {
            Some(true) => Ok(()),
            Some(false) => Err(DENIED),
            None => Err(FsError("EBADF")),
        }
    }
}

/// `file_name` is `None` for a path that ends in `..`, and skips a final `.`.
fn ends_in_dots(path: &Path) -> bool {
    let text = path.to_string_lossy();
    let last = text.rsplit(std::path::is_separator).next().unwrap_or("");
    matches!(last, "." | "..")
}

/// The names Windows gives to devices in every directory, whatever extension follows.
fn is_device(name: &str) -> bool {
    let stem = name
        .split(['.', ':'])
        .next()
        .unwrap_or("")
        .trim_end_matches(' ')
        .to_uppercase();
    let port = stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"));
    matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || port.is_some_and(|n| {
        n.chars().count() == 1 && n.contains(|c: char| c.is_ascii_digit() || "¹²³".contains(c))
    })
}

/// Windows takes `..` off a path before it looks at the disk.
fn fold(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            part => out.push(part),
        }
    }
    out
}

impl FileSystem for Restricted {
    fn open(&self, path: &str, flags: i32, mode: u32) -> R<i32> {
        let (path, write) = self.to_open(path, flags)?;
        let fd = self.inner.open(&path, flags, mode)?;
        lock(&self.open).insert(fd, write);
        Ok(fd)
    }
    fn close(&self, fd: i32) -> R<()> {
        // Forgotten first: once closed, another `open` may get the same number.
        if lock(&self.open).remove(&fd).is_none() {
            return Err(FsError("EBADF"));
        }
        self.inner.close(fd)
    }
    fn is_open(&self, fd: i32) -> bool {
        lock(&self.open).contains_key(&fd)
    }
    fn os_fd(&self, fd: i32) -> Option<i32> {
        self.own(fd).ok()?;
        self.inner.os_fd(fd)
    }
    fn read(&self, fd: i32, buf: &mut [u8], pos: Option<u64>) -> R<usize> {
        self.own(fd)?;
        self.inner.read(fd, buf, pos)
    }
    fn write(&self, fd: i32, data: &[u8], pos: Option<u64>) -> R<usize> {
        self.own(fd)?;
        self.inner.write(fd, data, pos)
    }
    fn lseek(&self, fd: i32, offset: i64, whence: i32) -> R<u64> {
        self.own(fd)?;
        self.inner.lseek(fd, offset, whence)
    }
    fn dup(&self, fd: i32) -> R<i32> {
        let write = *lock(&self.open).get(&fd).ok_or(FsError("EBADF"))?;
        let new = self.inner.dup(fd)?;
        lock(&self.open).insert(new, write);
        Ok(new)
    }
    fn fstat(&self, fd: i32) -> R<Stat> {
        self.own(fd)?;
        self.inner.fstat(fd)
    }
    fn ftruncate(&self, fd: i32, len: u64) -> R<()> {
        self.own_writable(fd)?;
        self.inner.ftruncate(fd, len)
    }
    fn fsync(&self, fd: i32, data_only: bool) -> R<()> {
        self.own(fd)?;
        self.inner.fsync(fd, data_only)
    }
    fn fchmod(&self, fd: i32, mode: u32) -> R<()> {
        self.own_writable(fd)?;
        self.inner.fchmod(fd, mode)
    }
    fn fchown(&self, fd: i32, uid: u32, gid: u32) -> R<()> {
        self.own_writable(fd)?;
        self.inner.fchown(fd, uid, gid)
    }
    fn futimes(&self, fd: i32, atime: Timespec, mtime: Timespec) -> R<()> {
        self.own_writable(fd)?;
        self.inner.futimes(fd, atime, mtime)
    }
    fn stat(&self, path: &str, follow: bool) -> R<Stat> {
        self.inner
            .stat(&self.checked(path, follow, true, false)?, follow)
    }
    fn statfs(&self, path: &str) -> R<StatFs> {
        self.inner.statfs(&self.to_read(path)?)
    }
    fn access(&self, path: &str, mode: u32) -> R<()> {
        self.inner
            .access(&self.checked(path, true, true, mode & W_OK != 0)?, mode)
    }
    fn chmod(&self, path: &str, mode: u32) -> R<()> {
        self.inner.chmod(&self.to_write(path)?, mode)
    }
    fn chown(&self, path: &str, uid: u32, gid: u32, follow: bool) -> R<()> {
        self.inner
            .chown(&self.checked(path, follow, false, true)?, uid, gid, follow)
    }
    fn utimes(&self, path: &str, atime: Timespec, mtime: Timespec, follow: bool) -> R<()> {
        self.inner.utimes(
            &self.checked(path, follow, false, true)?,
            atime,
            mtime,
            follow,
        )
    }
    fn mkdir(&self, path: &str, mode: u32, recursive: bool) -> R<Option<String>> {
        self.inner.mkdir(&self.to_write(path)?, mode, recursive)
    }
    fn mkdtemp(&self, prefix: &str) -> R<String> {
        const RANDOM: &str = "XXXXXX";
        let real = self.checked(&format!("{prefix}{RANDOM}"), false, false, true)?;
        let made = self
            .inner
            .mkdtemp(real.strip_suffix(RANDOM).ok_or(DENIED)?)?;
        let name = made
            .get(made.len().saturating_sub(RANDOM.len())..)
            .unwrap_or("");
        Ok(format!("{prefix}{name}"))
    }
    fn rmdir(&self, path: &str) -> R<()> {
        self.inner.rmdir(&self.checked(path, false, false, true)?)
    }
    fn unlink(&self, path: &str) -> R<()> {
        self.inner.unlink(&self.checked(path, false, false, true)?)
    }
    fn rename(&self, from: &str, to: &str) -> R<()> {
        // Moving a file to where it can be read reads it.
        let from = self.checked(from, false, true, true)?;
        self.inner
            .rename(&from, &self.checked(to, false, false, true)?)
    }
    fn link(&self, existing: &str, path: &str) -> R<()> {
        let existing = self.checked(existing, true, true, true)?;
        self.inner
            .link(&existing, &self.checked(path, false, false, true)?)
    }
    fn symlink(&self, target: &str, path: &str, flags: u32) -> R<()> {
        let link = self.checked(path, false, false, true)?;
        if self.read.all() && self.write.all() {
            return self.inner.symlink(target, &link, flags);
        }
        // Moving a relative link changes where it leads.
        if !Path::new(target).has_root() {
            return Err(DENIED);
        }
        self.inner
            .symlink(&self.checked(target, true, true, true)?, &link, flags)
    }
    fn readlink(&self, path: &str) -> R<String> {
        self.inner
            .readlink(&self.checked(path, false, true, false)?)
    }
    fn realpath(&self, path: &str) -> R<String> {
        self.inner.realpath(&self.to_read(path)?)
    }
    fn follow_links(&self, path: &str) -> R<String> {
        self.to_read(path)?;
        self.inner.follow_links(&self.absolute(path)?.to_string_lossy())
    }
    fn copy_file(&self, src: &str, dst: &str, mode: u32) -> R<()> {
        self.inner
            .copy_file(&self.to_read(src)?, &self.to_write(dst)?, mode)
    }
    fn readdir(&self, path: &str) -> R<Vec<(String, DirentKind)>> {
        self.inner.readdir(&self.to_read(path)?)
    }
    fn read_file(&self, path: &str, flags: i32) -> R<Vec<u8>> {
        self.inner.read_file(&self.to_open(path, flags)?.0, flags)
    }
    fn write_file(&self, path: &str, data: &[u8], flags: i32, mode: u32) -> R<()> {
        self.inner
            .write_file(&self.to_open(path, flags)?.0, data, flags, mode)
    }
    fn cwd(&self) -> R<String> {
        Ok(lock(&self.cwd).clone())
    }
    fn chdir(&self, path: &str) -> R<()> {
        let path = self.to_read(path)?;
        if self.inner.stat(&path, true)?.mode & S_IFMT != S_IFDIR {
            return Err(FsError("ENOTDIR"));
        }
        *lock(&self.cwd) = path;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vfs::OsFs;

    const CREATE: i32 = O_WRONLY | O_CREAT | O_TRUNC;

    /// `base/in` (allowed) next to `base/out`, each with a file.
    struct Dirs(String);

    impl Dirs {
        fn new() -> Dirs {
            let tmp = std::env::temp_dir().join("lumen-restricted-");
            let base = OsFs
                .realpath(&OsFs.mkdtemp(&tmp.to_string_lossy()).unwrap())
                .unwrap();
            for d in ["in", "in/sub", "out"] {
                OsFs.mkdir(&format!("{base}/{d}"), 0o755, true).unwrap();
            }
            OsFs.write_file(&format!("{base}/in/a"), b"inside", CREATE, 0o644)
                .unwrap();
            OsFs.write_file(&format!("{base}/out/s"), b"secret", CREATE, 0o644)
                .unwrap();
            Dirs(base)
        }
        fn at(&self, p: &str) -> String {
            format!("{}/{p}", self.0)
        }
        fn folder(&self) -> Restricted {
            Restricted::folder(Arc::new(OsFs), &self.at("in")).unwrap()
        }
    }

    #[test]
    fn links_are_followed_where_reading_is_allowed() {
        let dirs = Dirs::new();
        OsFs.symlink(&dirs.at("in/sub").replace('/', std::path::MAIN_SEPARATOR_STR), &dirs.at("in/link"), 2).unwrap();
        let fs = dirs.folder();
        assert_eq!(Path::new(&fs.follow_links(&dirs.at("in/link")).unwrap()), Path::new(&dirs.at("in/sub")));
        assert_eq!(fs.follow_links(&dirs.at("out/s")).unwrap_err().code(), "EACCES");
        // Another spelling of a name stays: the program knows the file by it.
        #[cfg(windows)]
        assert_eq!(Path::new(&fs.follow_links(&dirs.at("in/A")).unwrap()), Path::new(&dirs.at("in/A")));
    }

    #[test]
    fn a_rule_covers_what_is_below_it() {
        let at = |p: &str| std::path::absolute(p).unwrap().to_string_lossy().into_owned();
        let below = at("data/logs/app.txt");
        assert!(covers("*", &below) && covers(&at("data"), &below) && covers(&below, &below));
        assert!(covers(&format!("{}*", at("data/lo")), &below));
        assert!(!covers(&at("dat"), &below) && !covers(&at("data/lo"), &below) && !covers(&below, &at("data")));
    }

    impl Drop for Dirs {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn code<T>(r: R<T>) -> &'static str {
        r.err().map_or("ok", |e| e.code())
    }

    #[test]
    fn a_folder_works_from_its_own_directory() {
        let d = Dirs::new();
        let fs = d.folder();
        assert_eq!(fs.read_file("a", 0).unwrap(), b"inside");
        assert_eq!(fs.read_file("sub/../a", 0).unwrap(), b"inside");
        assert_eq!(fs.read_file(&d.at("in/a"), 0).unwrap(), b"inside");
        fs.write_file("sub/new", b"n", CREATE, 0o644).unwrap();
        fs.mkdir("x/y", 0o755, true).unwrap();
        fs.rename("sub/new", "x/y/new").unwrap();
        assert!(fs.exists("x/y/new") && !fs.exists("sub/new"));
        fs.chdir("x").unwrap();
        assert!(fs.exists("y/new"));
        assert_eq!(code(fs.chdir("../a")), "ENOTDIR");
        let made = fs.mkdtemp("t-").unwrap();
        assert!(made.starts_with("t-") && fs.exists(&made));
    }

    #[test]
    fn nothing_outside_is_reached() {
        let d = Dirs::new();
        let fs = d.folder();
        for p in [
            "../out/s".to_string(),
            d.at("out/s"),
            d.at("in/../out/s"),
            d.at("out"),
            "..".into(),
            "sub/../../out/s".into(),
        ] {
            assert_eq!(code(fs.read_file(&p, 0)), "EACCES", "{p}");
            assert_eq!(code(fs.stat(&p, true)), "EACCES", "{p}");
            assert_eq!(code(fs.stat(&p, false)), "EACCES", "{p}");
            assert!(!fs.exists(&p), "{p}");
        }
        assert_eq!(
            code(fs.write_file(&d.at("out/new"), b"", CREATE, 0o644)),
            "EACCES"
        );
        assert_eq!(code(fs.rename(&d.at("out/s"), "s")), "EACCES");
        assert_eq!(code(fs.rename("a", &d.at("out/a"))), "EACCES");
        assert_eq!(code(fs.copy_file(&d.at("out/s"), "s", 0)), "EACCES");
        assert_eq!(code(fs.link(&d.at("out/s"), "s")), "EACCES");
        assert_eq!(code(fs.unlink(&d.at("out/s"))), "EACCES");
        assert_eq!(code(fs.symlink(&d.at("out"), "l", 0)), "EACCES");
        assert_eq!(code(fs.chdir("..")), "EACCES");
        // A name that only starts like the folder's is another folder.
        OsFs.mkdir(&d.at("in2"), 0o755, false).unwrap();
        assert_eq!(code(fs.readdir(&d.at("in2"))), "EACCES");
        assert_eq!(OsFs.read_file(&d.at("out/s"), 0).unwrap(), b"secret");
    }

    #[test]
    fn links_are_looked_through() {
        let d = Dirs::new();
        // Windows needs a privilege for links; without it there is nothing to test.
        if OsFs.symlink(&d.at("out"), &d.at("in/dir"), 1).is_err() {
            return;
        }
        OsFs.symlink(&d.at("out/s"), &d.at("in/file"), 0).unwrap();
        OsFs.symlink(&d.at("out/missing"), &d.at("in/dangling"), 0)
            .unwrap();
        OsFs.symlink(&d.at("in/a"), &d.at("in/good"), 0).unwrap();
        let fs = d.folder();
        assert_eq!(code(fs.read_file("dir/s", 0)), "EACCES");
        assert_eq!(code(fs.read_file("file", 0)), "EACCES");
        assert_eq!(
            code(fs.write_file("dangling", b"x", CREATE, 0o644)),
            "EACCES"
        );
        assert!(!OsFs.exists(&d.at("out/missing")));
        assert_eq!(fs.read_file("good", 0).unwrap(), b"inside");
        // The link itself is inside.
        assert!(fs.stat("file", false).is_ok() && fs.readlink("file").is_ok());
        fs.unlink("file").unwrap();
        assert!(OsFs.exists(&d.at("out/s")));

        fs.symlink(&d.at("in/a"), "mine", 0).unwrap();
        assert_eq!(fs.read_file("mine", 0).unwrap(), b"inside");
        for target in [
            "a",
            "../out/s",
            &d.at("out/s"),
            &d.at("in/../out/s"),
            &d.at("in/dir/s"),
        ] {
            assert_eq!(code(fs.symlink(target, "no", 0)), "EACCES", "{target}");
        }
    }

    #[test]
    fn reading_and_writing_are_separate() {
        let d = Dirs::new();
        let fs = Restricted::new(Arc::new(OsFs))
            .allow_read(&d.at("in"))
            .unwrap()
            .allow_write(&d.at("out"))
            .unwrap();
        assert_eq!(
            code(fs.write_file(&d.at("in/a"), b"", CREATE, 0o644)),
            "EACCES"
        );
        assert_eq!(code(fs.open(&d.at("in/a"), O_CREAT, 0o644)), "EACCES");
        assert_eq!(code(fs.read_file(&d.at("out/s"), 0)), "EACCES");
        assert_eq!(code(fs.open(&d.at("out/s"), O_RDWR, 0)), "EACCES");
        // Moving a file out of the unreadable folder would read it.
        assert_eq!(code(fs.rename(&d.at("out/s"), &d.at("out/t"))), "EACCES");
        let fd = fs.open(&d.at("in/a"), 0, 0).unwrap();
        assert_eq!(code(fs.fchmod(fd, 0o600)), "EACCES");
        assert_eq!(code(fs.ftruncate(fd, 0)), "EACCES");
        fs.close(fd).unwrap();
    }

    #[test]
    fn other_descriptors_are_not_its_own() {
        let d = Dirs::new();
        let fs = d.folder();
        let host = OsFs.open(&d.at("out/s"), 0, 0).unwrap();
        let mut buf = [0; 8];
        assert_eq!(code(fs.read(host, &mut buf, None)), "EBADF");
        assert_eq!(code(fs.dup(host)), "EBADF");
        assert_eq!(code(fs.close(host)), "EBADF");
        assert!(!fs.is_open(host) && fs.os_fd(host).is_none());
        OsFs.close(host).unwrap();
        let fd = fs.open("a", 0, 0).unwrap();
        assert_eq!(fs.os_fd(fd), Some(fd));
        assert_eq!(fs.read(fd, &mut buf, None).unwrap(), 6);
        fs.close(fd).unwrap();
        assert_eq!(code(fs.read(fd, &mut buf, None)), "EBADF");
    }

    #[test]
    fn patterns() {
        let d = Dirs::new();
        OsFs.write_file(&d.at("out/app-1.log"), b"log", CREATE, 0o644)
            .unwrap();
        let fs = Restricted::new(Arc::new(OsFs))
            .allow_read(&d.at("out/app-*"))
            .unwrap();
        assert!(fs.exists(&d.at("out/app-1.log")));
        assert!(!fs.exists(&d.at("out/s")) && !fs.exists(&d.at("out")));
        let all = Restricted::new(Arc::new(OsFs)).allow_read("*").unwrap();
        assert!(all.exists(&d.at("out/s")));
        assert_eq!(code(all.unlink(&d.at("out/s"))), "EACCES");
    }

    #[cfg(windows)]
    #[test]
    fn windows_names() {
        let d = Dirs::new();
        let fs = d.folder();
        assert!(fs.exists(&d.at("IN/A").replace('/', "\\")));
        assert_eq!(code(fs.read_file("C:a", 0)), "EACCES");
        for p in [r"\\.\PhysicalDrive0", r"..\out\s", r"sub\..\..\out\s"] {
            assert!(fs.open(p, 0, 0).is_err(), "{p}");
        }
        for p in [
            "COM1",
            "con.txt",
            "sub/LPT9 .x",
            "nul",
            "COM\u{b9}",
            r"\\.\COM1",
        ] {
            assert_eq!(code(fs.open(p, O_RDWR | O_CREAT, 0)), "EACCES", "{p}");
        }
        assert_eq!(code(fs.stat("COM10", true)), "ENOENT");
    }

    /// Looking up such a path would already talk to whoever serves it.
    #[cfg(windows)]
    #[test]
    fn other_places_are_refused_before_they_are_asked() {
        struct Asked(Mutex<Vec<String>>);
        impl FileSystem for Asked {
            fn realpath(&self, path: &str) -> R<String> {
                lock(&self.0).push(path.into());
                Ok(path.into())
            }
            fn stat(&self, path: &str, _follow: bool) -> R<Stat> {
                lock(&self.0).push(path.into());
                Err(FsError("ENOENT"))
            }
        }
        let asked = Arc::new(Asked(Mutex::default()));
        let fs = Restricted::new(asked.clone())
            .allow_read(r"C:\in")
            .unwrap()
            .allow_write(r"\\mine\share\in")
            .unwrap();
        lock(&asked.0).clear();
        for p in [
            r"\\.\pipe\x",
            r"\\?\pipe\x",
            "//./pipe/x",
            r"\\host\share\x",
            "//host/share/x",
            r"\/host\share\x",
            r"\\?\UNC\host\share\x",
            r"\\mine\other\x",
            r"\\?\GLOBALROOT\Device\x",
            r"\\localhost\C$\in\a",
        ] {
            assert_eq!(code(fs.stat(p, true)), "EACCES", "{p}");
            assert_eq!(code(fs.stat(p, false)), "EACCES", "{p}");
            assert_eq!(code(fs.realpath(p)), "EACCES", "{p}");
        }
        assert_eq!(*lock(&asked.0), [""; 0]);
        assert_eq!(code(fs.stat(r"\\MINE\share\in\x", true)), "EACCES");
        assert_eq!(code(fs.stat(r"\\?\UNC\mine\share\in\x", true)), "EACCES");
        assert_eq!(lock(&asked.0).len(), 2);
        assert_eq!(code(fs.stat(r"C:\in\x", true)), "ENOENT");
    }
}
