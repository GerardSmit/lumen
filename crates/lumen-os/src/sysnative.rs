//! The value-level contract of .NET's `libSystem.Native` (its PAL), on top of this crate.
//!
//! `System.Private.CoreLib` and `System.Console` call `SystemNative_*` entry points with their own
//! stable numbering: PAL error codes, `OpenFlags`, a fixed `FileStatus` record, directory entry types
//! and three clocks. A runtime that hosts .NET code (or anything else that speaks that ABI) maps each
//! entry point onto [`crate::fs`], [`crate::proc`] and friends; this module is the translation of the
//! values, so the mapping is the same on every host. Values are from `pal_io.h`, `pal_time.h`,
//! `pal_datetime.h` and `pal_error_common.h` of dotnet/runtime.

use crate::errno::{self, FsError};
use crate::fs::{flags, DirentKind, Stat};
use std::sync::OnceLock;
use web_time::{Instant, SystemTime, UNIX_EPOCH};

/// `Error_*` of the PAL, with the libuv name each stands for. Names the platform has no errno for map
/// to `ENONSTANDARD` on the way in and to -1 on the way out.
const PAL_ERRORS: &[(i32, &str)] = &[
    (0x10001, "E2BIG"), (0x10002, "EACCES"), (0x10003, "EADDRINUSE"), (0x10004, "EADDRNOTAVAIL"),
    (0x10005, "EAFNOSUPPORT"), (0x10006, "EAGAIN"), (0x10007, "EALREADY"), (0x10008, "EBADF"),
    (0x10009, "EBADMSG"), (0x1000A, "EBUSY"), (0x1000B, "ECANCELED"), (0x1000C, "ECHILD"),
    (0x1000D, "ECONNABORTED"), (0x1000E, "ECONNREFUSED"), (0x1000F, "ECONNRESET"), (0x10010, "EDEADLK"),
    (0x10011, "EDESTADDRREQ"), (0x10012, "EDOM"), (0x10013, "EDQUOT"), (0x10014, "EEXIST"),
    (0x10015, "EFAULT"), (0x10016, "EFBIG"), (0x10017, "EHOSTUNREACH"), (0x10018, "EIDRM"),
    (0x10019, "EILSEQ"), (0x1001A, "EINPROGRESS"), (0x1001B, "EINTR"), (0x1001C, "EINVAL"),
    (0x1001D, "EIO"), (0x1001E, "EISCONN"), (0x1001F, "EISDIR"), (0x10020, "ELOOP"),
    (0x10021, "EMFILE"), (0x10022, "EMLINK"), (0x10023, "EMSGSIZE"), (0x10024, "EMULTIHOP"),
    (0x10025, "ENAMETOOLONG"), (0x10026, "ENETDOWN"), (0x10027, "ENETRESET"), (0x10028, "ENETUNREACH"),
    (0x10029, "ENFILE"), (0x1002A, "ENOBUFS"), (0x1002C, "ENODEV"), (0x1002D, "ENOENT"),
    (0x1002E, "ENOEXEC"), (0x1002F, "ENOLCK"), (0x10030, "ENOLINK"), (0x10031, "ENOMEM"),
    (0x10032, "ENOMSG"), (0x10033, "ENOPROTOOPT"), (0x10034, "ENOSPC"), (0x10037, "ENOSYS"),
    (0x10038, "ENOTCONN"), (0x10039, "ENOTDIR"), (0x1003A, "ENOTEMPTY"), (0x1003B, "ENOTRECOVERABLE"),
    (0x1003C, "ENOTSOCK"), (0x1003D, "ENOTSUP"), (0x1003E, "ENOTTY"), (0x1003F, "ENXIO"),
    (0x10040, "EOVERFLOW"), (0x10041, "EOWNERDEAD"), (0x10042, "EPERM"), (0x10043, "EPIPE"),
    (0x10044, "EPROTO"), (0x10045, "EPROTONOSUPPORT"), (0x10046, "EPROTOTYPE"), (0x10047, "ERANGE"),
    (0x10048, "EROFS"), (0x10049, "ESPIPE"), (0x1004A, "ESRCH"), (0x1004B, "ESTALE"),
    (0x1004D, "ETIMEDOUT"), (0x1004E, "ETXTBSY"), (0x1004F, "EXDEV"), (0x1005E, "ESOCKTNOSUPPORT"),
    (0x10060, "EPFNOSUPPORT"), (0x1006C, "ESHUTDOWN"), (0x10070, "EHOSTDOWN"), (0x10071, "ENODATA"),
];

pub const ERROR_SUCCESS: i32 = 0;
pub const ERROR_ENONSTANDARD: i32 = 0x1FFFF;
pub const ERROR_EHOSTNOTFOUND: i32 = 0x20001;
pub const ERROR_ESOCKETERROR: i32 = 0x20002;

/// `SystemNative_ConvertErrorPlatformToPal`.
pub fn platform_errno_to_pal(errno: i32) -> i32 {
    match errno {
        0 => ERROR_SUCCESS,
        e if e == -ERROR_EHOSTNOTFOUND => ERROR_EHOSTNOTFOUND,
        e if e == -ERROR_ESOCKETERROR => ERROR_ESOCKETERROR,
        e => errno::code_of_errno(e)
            .and_then(|code| pal_of_code(code))
            .unwrap_or(ERROR_ENONSTANDARD),
    }
}

/// `SystemNative_ConvertErrorPalToPlatform`: -1 for a code the platform has no errno for.
pub fn pal_to_platform_errno(pal: i32) -> i32 {
    match pal {
        ERROR_SUCCESS => 0,
        ERROR_EHOSTNOTFOUND | ERROR_ESOCKETERROR => -pal,
        _ => PAL_ERRORS
            .iter()
            .find(|(p, _)| *p == pal)
            .and_then(|(_, code)| errno::errno_of_code(code))
            .unwrap_or(-1),
    }
}

/// The PAL code for a libuv error name (`ENOENT`, ...); `EOPNOTSUPP` and `EWOULDBLOCK` share their
/// twins' codes, as in the PAL.
pub fn pal_of_code(code: &str) -> Option<i32> {
    let code = match code {
        "EOPNOTSUPP" => "ENOTSUP",
        "EWOULDBLOCK" => "EAGAIN",
        c => c,
    };
    PAL_ERRORS.iter().find(|(_, c)| *c == code).map(|(p, _)| *p)
}

/// The PAL code of a file-system error.
pub fn pal_of_error(e: FsError) -> i32 {
    pal_of_code(e.code()).unwrap_or(ERROR_ENONSTANDARD)
}

pub const PAL_O_RDONLY: i32 = 0x0000;
pub const PAL_O_WRONLY: i32 = 0x0001;
pub const PAL_O_RDWR: i32 = 0x0002;
pub const PAL_O_ACCESS_MODE_MASK: i32 = 0x000F;
pub const PAL_O_CLOEXEC: i32 = 0x0010;
pub const PAL_O_CREAT: i32 = 0x0020;
pub const PAL_O_EXCL: i32 = 0x0040;
pub const PAL_O_TRUNC: i32 = 0x0080;
pub const PAL_O_SYNC: i32 = 0x0100;
pub const PAL_O_NOFOLLOW: i32 = 0x0200;
pub const PAL_O_DIRECTORY: i32 = 0x1000;

/// `SystemNative_Open`'s flag translation: PAL `OpenFlags` to the `O_*` bits [`fs::open`] takes.
/// `EINVAL` for an access mode or a bit the PAL does not define; close-on-exec and sync have no
/// effect here (descriptors are not inherited, writes go through).
pub fn open_flags_to_fs(pal: i32) -> Result<i32, FsError> {
    let known = PAL_O_ACCESS_MODE_MASK | PAL_O_CLOEXEC | PAL_O_CREAT | PAL_O_EXCL | PAL_O_TRUNC | PAL_O_SYNC | PAL_O_NOFOLLOW | PAL_O_DIRECTORY;
    if pal & !known != 0 {
        return Err(FsError("EINVAL"));
    }
    let mut fl = match pal & PAL_O_ACCESS_MODE_MASK {
        PAL_O_RDONLY => 0,
        PAL_O_WRONLY => flags::O_WRONLY,
        PAL_O_RDWR => flags::O_RDWR,
        _ => return Err(FsError("EINVAL")),
    };
    for (pal_bit, bit) in [
        (PAL_O_CREAT, flags::O_CREAT),
        (PAL_O_EXCL, flags::O_EXCL),
        (PAL_O_TRUNC, flags::O_TRUNC),
        (PAL_O_NOFOLLOW, flags::O_NOFOLLOW),
        (PAL_O_DIRECTORY, flags::O_DIRECTORY),
    ] {
        if pal & pal_bit != 0 {
            fl |= bit;
        }
    }
    Ok(fl)
}

pub const FILESTATUS_FLAGS_HAS_BIRTHTIME: i32 = 1;

/// `FileStatus` of `pal_io.h`, field for field.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FileStatus {
    pub flags: i32,
    pub mode: i32,
    pub uid: u32,
    pub gid: u32,
    pub size: i64,
    pub atime: i64,
    pub atime_nsec: i64,
    pub mtime: i64,
    pub mtime_nsec: i64,
    pub ctime: i64,
    pub ctime_nsec: i64,
    pub birth_time: i64,
    pub birth_time_nsec: i64,
    pub dev: i64,
    pub rdev: i64,
    pub ino: i64,
    pub user_flags: u32,
    pub hard_link_count: u32,
}

impl FileStatus {
    /// The PAL view of a `stat`. `mode` keeps the `S_IF*` bits, which are the PAL's own values.
    pub fn from_stat(s: &Stat) -> FileStatus {
        let birth = s.birthtime.sec != 0 || s.birthtime.nsec != 0;
        FileStatus {
            flags: if birth { FILESTATUS_FLAGS_HAS_BIRTHTIME } else { 0 },
            mode: s.mode as i32,
            uid: s.uid,
            gid: s.gid,
            size: s.size as i64,
            atime: s.atime.sec,
            atime_nsec: s.atime.nsec as i64,
            mtime: s.mtime.sec,
            mtime_nsec: s.mtime.nsec as i64,
            ctime: s.ctime.sec,
            ctime_nsec: s.ctime.nsec as i64,
            birth_time: s.birthtime.sec,
            birth_time_nsec: s.birthtime.nsec as i64,
            dev: s.dev as i64,
            rdev: s.rdev as i64,
            ino: s.ino as i64,
            user_flags: 0,
            hard_link_count: s.nlink as u32,
        }
    }
}

/// `PAL_DT_*` of a directory entry.
pub fn dirent_type(kind: DirentKind) -> i32 {
    match kind {
        DirentKind::Unknown => 0,
        DirentKind::Fifo => 1,
        DirentKind::Char => 2,
        DirentKind::Dir => 4,
        DirentKind::Block => 6,
        DirentKind::File => 8,
        DirentKind::Link => 10,
        DirentKind::Socket => 12,
    }
}

pub const PAL_SC_CLK_TCK: i32 = 1;
pub const PAL_SC_PAGESIZE: i32 = 2;

/// `SystemNative_SysConf`: clock ticks per second and the page size; `None` for any other name.
pub fn sysconf(name: i32) -> Option<i64> {
    match name {
        PAL_SC_CLK_TCK => Some(100),
        PAL_SC_PAGESIZE => Some(page_size()),
        _ => None,
    }
}

#[cfg(unix)]
fn page_size() -> i64 {
    // SAFETY: sysconf takes a plain integer.
    match unsafe { libc::sysconf(libc::_SC_PAGESIZE) } {
        n if n > 0 => n as i64,
        _ => 4096,
    }
}

#[cfg(not(unix))]
fn page_size() -> i64 {
    if cfg!(target_arch = "wasm32") {
        65536
    } else {
        4096
    }
}

const TICKS_PER_SECOND: i64 = 10_000_000;
const NANOS_PER_TICK: i64 = 100;

/// `SystemNative_GetSystemTimeAsTicks`: 100 ns ticks since the Unix epoch (CoreLib adds the 0001-01-01
/// offset itself); 0 if the clock reads before the epoch.
pub fn system_time_ticks() -> i64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_secs() as i64 * TICKS_PER_SECOND + d.subsec_nanos() as i64 / NANOS_PER_TICK,
        Err(_) => 0,
    }
}

fn origin() -> Instant {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    *ORIGIN.get_or_init(Instant::now)
}

/// Nanoseconds the high-resolution timestamp ticks at: `Stopwatch.Frequency` is this many per second.
pub const TIMESTAMP_FREQUENCY: i64 = 1_000_000_000;

/// `SystemNative_GetTimestamp`: a monotonic counter in nanoseconds, counted from the first call.
pub fn timestamp() -> i64 {
    origin().elapsed().as_nanos() as i64
}

/// `SystemNative_GetLowResolutionTimestamp`: monotonic milliseconds (`Environment.TickCount64`).
pub fn low_res_timestamp_ms() -> i64 {
    timestamp() / 1_000_000
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs::Timespec;

    #[test]
    fn errors_round_trip_through_the_pal() {
        assert_eq!(platform_errno_to_pal(0), 0);
        let enoent = errno::errno_of_code("ENOENT").unwrap();
        assert_eq!(platform_errno_to_pal(enoent), 0x1002D);
        assert_eq!(pal_to_platform_errno(0x1002D), enoent);
        assert_eq!(platform_errno_to_pal(1_000_000), ERROR_ENONSTANDARD);
        assert_eq!(pal_to_platform_errno(0x12345), -1);
        assert_eq!(pal_to_platform_errno(ERROR_EHOSTNOTFOUND), -ERROR_EHOSTNOTFOUND);
        assert_eq!(platform_errno_to_pal(-ERROR_ESOCKETERROR), ERROR_ESOCKETERROR);
        assert_eq!(pal_of_code("EWOULDBLOCK"), pal_of_code("EAGAIN"));
        assert_eq!(pal_of_code("EOPNOTSUPP"), Some(0x1003D));
        assert_eq!(pal_of_error(FsError("EEXIST")), 0x10014);
        assert_eq!(pal_of_error(FsError("EOF")), ERROR_ENONSTANDARD);
    }

    #[test]
    fn pal_codes_are_unique_and_known() {
        for (i, (p, _)) in PAL_ERRORS.iter().enumerate() {
            assert!(PAL_ERRORS[i + 1..].iter().all(|(q, _)| q != p));
        }
        let common = ["ENOENT", "EEXIST", "EACCES", "EINVAL", "EISDIR", "ENOTDIR", "ENOTEMPTY", "EBADF"];
        assert!(common.iter().all(|c| errno::errno_of_code(c).is_some() && pal_of_code(c).is_some()));
    }

    #[test]
    fn open_flags() {
        assert_eq!(open_flags_to_fs(PAL_O_RDONLY | PAL_O_CLOEXEC), Ok(0));
        assert_eq!(
            open_flags_to_fs(PAL_O_RDWR | PAL_O_CREAT | PAL_O_TRUNC),
            Ok(flags::O_RDWR | flags::O_CREAT | flags::O_TRUNC)
        );
        assert_eq!(open_flags_to_fs(PAL_O_WRONLY | PAL_O_EXCL | PAL_O_CREAT), Ok(flags::O_WRONLY | flags::O_EXCL | flags::O_CREAT));
        assert_eq!(open_flags_to_fs(3), Err(FsError("EINVAL")));
        assert_eq!(open_flags_to_fs(0x4000), Err(FsError("EINVAL")));
    }

    #[test]
    fn file_status_from_stat() {
        let st = Stat {
            mode: 0o100644,
            size: 12,
            uid: 5,
            nlink: 2,
            mtime: Timespec { sec: 10, nsec: 20 },
            birthtime: Timespec { sec: 3, nsec: 4 },
            ..Stat::default()
        };
        let f = FileStatus::from_stat(&st);
        assert_eq!((f.mode, f.size, f.uid, f.hard_link_count), (0x81A4, 12, 5, 2));
        assert_eq!((f.mtime, f.mtime_nsec, f.flags), (10, 20, FILESTATUS_FLAGS_HAS_BIRTHTIME));
        assert_eq!(FileStatus::from_stat(&Stat::default()).flags, 0);
    }

    #[test]
    fn dirent_types_and_sysconf() {
        assert_eq!(dirent_type(DirentKind::File), 8);
        assert_eq!(dirent_type(DirentKind::Dir), 4);
        assert_eq!(dirent_type(DirentKind::Link), 10);
        assert_eq!(sysconf(PAL_SC_CLK_TCK), Some(100));
        assert!(sysconf(PAL_SC_PAGESIZE).unwrap() >= 4096);
        assert_eq!(sysconf(99), None);
    }

    #[test]
    fn clocks() {
        let ticks = system_time_ticks();
        // After 2020-01-01, before 2200.
        assert!(ticks > 1_577_836_800 * TICKS_PER_SECOND && ticks < 7_258_118_400 * TICKS_PER_SECOND);
        let a = timestamp();
        std::thread::sleep(std::time::Duration::from_millis(3));
        let b = timestamp();
        assert!(b - a >= 3_000_000);
        assert!(low_res_timestamp_ms() >= b / 1_000_000);
    }
}
