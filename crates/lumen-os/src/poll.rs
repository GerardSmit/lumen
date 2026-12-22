//! Descriptor readiness through `poll(2)` and `select(2)`: the Python `select` module and the runtimes' parked
//! readers and stdin waits.

use crate::errno::FsError;

/// One `struct pollfd`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct PollFd {
    pub fd: i32,
    pub events: i16,
    pub revents: i16,
}

impl PollFd {
    pub fn new(fd: i32, events: i16) -> PollFd {
        PollFd {
            fd,
            events,
            revents: 0,
        }
    }
}

#[cfg(unix)]
mod imp {
    use super::*;

    pub const POLLIN: i16 = libc::POLLIN;
    pub const POLLPRI: i16 = libc::POLLPRI;
    pub const POLLOUT: i16 = libc::POLLOUT;
    pub const POLLERR: i16 = libc::POLLERR;
    pub const POLLHUP: i16 = libc::POLLHUP;
    pub const POLLNVAL: i16 = libc::POLLNVAL;
    pub const FD_SETSIZE: usize = libc::FD_SETSIZE;

    pub fn constants() -> &'static [(&'static str, i32)] {
        &[
            ("POLLIN", libc::POLLIN as i32),
            ("POLLPRI", libc::POLLPRI as i32),
            ("POLLOUT", libc::POLLOUT as i32),
            ("POLLERR", libc::POLLERR as i32),
            ("POLLHUP", libc::POLLHUP as i32),
            ("POLLNVAL", libc::POLLNVAL as i32),
            ("POLLRDNORM", libc::POLLRDNORM as i32),
            ("POLLRDBAND", libc::POLLRDBAND as i32),
            ("POLLWRNORM", libc::POLLWRNORM as i32),
            ("POLLWRBAND", libc::POLLWRBAND as i32),
            #[cfg(any(target_os = "linux", target_os = "android"))]
            ("POLLMSG", 0x400),
            #[cfg(any(target_os = "linux", target_os = "android"))]
            ("POLLRDHUP", libc::POLLRDHUP as i32),
            ("PIPE_BUF", libc::PIPE_BUF as i32),
        ]
    }

    /// Waits up to `timeout_ms` (negative: forever) for any of `select`'s descriptor lists to
    /// become ready; returns a ready flag per descriptor of each list. `EINVAL` when a descriptor
    /// is at or above `FD_SETSIZE`; `EINTR` as for [`poll`].
    pub fn select(lists: [&[i32]; 3], timeout_ms: i32) -> Result<[Vec<bool>; 3], FsError> {
        // SAFETY: zeroed fd_sets are valid empty sets, FD_SET/FD_ISSET get fds below
        // FD_SETSIZE only, and every pointer passed to select(2) is a live local.
        unsafe {
            let mut sets: [libc::fd_set; 3] = std::mem::zeroed();
            let mut nfds = 0;
            for (set, list) in sets.iter_mut().zip(lists) {
                for &fd in list {
                    if fd < 0 || fd as usize >= FD_SETSIZE {
                        return Err(FsError("EINVAL"));
                    }
                    libc::FD_SET(fd, set);
                    nfds = nfds.max(fd + 1);
                }
            }
            let mut tv = libc::timeval {
                tv_sec: (timeout_ms.max(0) / 1000) as _,
                tv_usec: ((timeout_ms.max(0) % 1000) * 1000) as _,
            };
            let tvp = if timeout_ms < 0 {
                std::ptr::null_mut()
            } else {
                &mut tv as *mut libc::timeval
            };
            let [r, w, x] = &mut sets;
            if libc::select(nfds, r, w, x, tvp) < 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            let flags = |set: &libc::fd_set, list: &[i32]| {
                list.iter().map(|&fd| libc::FD_ISSET(fd, set)).collect()
            };
            Ok([
                flags(&sets[0], lists[0]),
                flags(&sets[1], lists[1]),
                flags(&sets[2], lists[2]),
            ])
        }
    }

    /// Waits up to `timeout_ms` (negative: forever) for any of `fds`; returns how many have
    /// `revents` set. `EINTR` is returned as an error, for the caller to handle signals.
    pub fn poll(fds: &mut [PollFd], timeout_ms: i32) -> Result<usize, FsError> {
        // SAFETY: `PollFd` has `struct pollfd`'s layout and `fds` is a live slice.
        let n = unsafe {
            libc::poll(
                fds.as_mut_ptr().cast::<libc::pollfd>(),
                fds.len() as libc::nfds_t,
                timeout_ms,
            )
        };
        if n < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(n as usize)
    }
}

#[cfg(not(unix))]
mod imp {
    use super::*;

    pub const POLLIN: i16 = 0x100;
    pub const POLLPRI: i16 = 0x400;
    pub const POLLOUT: i16 = 0x10;
    pub const POLLERR: i16 = 0x1;
    pub const POLLHUP: i16 = 0x2;
    pub const POLLNVAL: i16 = 0x4;
    pub const FD_SETSIZE: usize = 64;

    pub fn constants() -> &'static [(&'static str, i32)] {
        #[cfg(windows)]
        return &[
            ("POLLIN", POLLIN as i32),
            ("POLLPRI", POLLPRI as i32),
            ("POLLOUT", POLLOUT as i32),
            ("POLLERR", POLLERR as i32),
            ("POLLHUP", POLLHUP as i32),
            ("POLLNVAL", POLLNVAL as i32),
            ("PIPE_BUF", crate::pipe::ATOMIC as i32),
        ];
        #[cfg(not(windows))]
        &[]
    }

    #[cfg(windows)]
    pub fn select(lists: [&[i32]; 3], timeout_ms: i32) -> Result<[Vec<bool>; 3], FsError> {
        super::win::select(lists, timeout_ms)
    }

    #[cfg(not(windows))]
    pub fn select(_lists: [&[i32]; 3], _timeout_ms: i32) -> Result<[Vec<bool>; 3], FsError> {
        Err(FsError("ENOSYS"))
    }

    #[cfg(windows)]
    pub fn poll(fds: &mut [PollFd], timeout_ms: i32) -> Result<usize, FsError> {
        super::win::poll(fds, timeout_ms)
    }

    #[cfg(not(windows))]
    pub fn poll(_fds: &mut [PollFd], _timeout_ms: i32) -> Result<usize, FsError> {
        Err(FsError("ENOSYS"))
    }
}

#[cfg(windows)]
pub(crate) mod win {
    use super::*;
    use std::sync::Once;
    use std::time::{Duration, Instant};

    /// `WSAPOLLFD`: unlike [`PollFd`] the descriptor is a full `SOCKET`.
    #[derive(Clone, Copy, Debug, Default)]
    #[repr(C)]
    pub(crate) struct WsaPollFd {
        pub socket: usize,
        pub events: i16,
        pub revents: i16,
    }

    #[repr(C, align(8))]
    struct WsaData([u8; 512]);

    #[link(name = "ws2_32")]
    extern "system" {
        fn WSAPoll(fds: *mut WsaPollFd, count: u32, timeout: i32) -> i32;
        fn WSAStartup(version: u16, data: *mut WsaData) -> i32;
        fn getsockopt(socket: usize, level: i32, name: i32, value: *mut i32, size: *mut i32) -> i32;
    }

    /// Winsock must be started before `WSAPoll`; `WSAStartup` is reference counted, so this
    /// coexists with the start `std::net` does on its first socket.
    pub(crate) fn ensure_winsock() {
        static START: Once = Once::new();
        START.call_once(|| {
            let mut data = WsaData([0; 512]);
            // SAFETY: `data` is larger than any `WSADATA` layout and outlives the call.
            unsafe { WSAStartup(0x0202, &mut data) };
        });
    }

    /// Blocks up to `timeout_ms` (negative: forever). `Err` carries the Winsock error.
    pub(crate) fn wsa_poll(fds: &mut [WsaPollFd], timeout_ms: i32) -> Result<usize, FsError> {
        ensure_winsock();
        // SAFETY: `WsaPollFd` has `WSAPOLLFD`'s layout and `fds` is a live slice.
        let n = unsafe { WSAPoll(fds.as_mut_ptr(), fds.len() as u32, timeout_ms) };
        if n < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(n as usize)
    }

    /// Whether `fd` is one of the table of [`crate::fs`] and no socket, which are handles: numbers
    /// divisible by four that Winsock knows.
    fn is_file(fd: i32) -> bool {
        const SOL_SOCKET: i32 = 0xffff;
        const SO_TYPE: i32 = 0x1008;
        if crate::fs::is_std(fd) {
            return true;
        }
        if !crate::fs::is_open(fd) {
            return false;
        }
        ensure_winsock();
        let (mut kind, mut size) = (0i32, 4i32);
        // SAFETY: the out pointers are valid for the sizes given; other numbers are refused.
        fd % 4 != 0 || unsafe { getsockopt(fd as usize, SOL_SOCKET, SO_TYPE, &mut kind, &mut size) } != 0
    }

    /// Sockets wait in Winsock. Nothing waits for a pipe, so those are asked in short intervals.
    pub(super) fn poll(fds: &mut [PollFd], timeout_ms: i32) -> Result<usize, FsError> {
        const LONGEST: Duration = Duration::from_millis(10);
        let deadline = u64::try_from(timeout_ms).ok().map(|ms| Instant::now() + Duration::from_millis(ms));
        let watched = || (0..fds.len()).filter(|&i| fds[i].fd >= 0);
        let (files, sockets): (Vec<usize>, Vec<usize>) = watched().partition(|&i| is_file(fds[i].fd));
        let mut wsa: Vec<WsaPollFd> = sockets
            .iter()
            .map(|&i| WsaPollFd { socket: fds[i].fd as usize, events: fds[i].events, revents: 0 })
            .collect();
        fds.iter_mut().for_each(|f| f.revents = 0);
        let mut pause = Duration::from_millis(1);
        loop {
            for &i in &files {
                let PollFd { fd, events, .. } = fds[i];
                fds[i].revents = crate::fs::table_only::with(fd, |file, _| Ok(crate::pipe::ready(file, events))).unwrap_or(POLLNVAL);
            }
            let found = files.iter().filter(|&&i| fds[i].revents != 0).count();
            let left = deadline.map(|d| d.saturating_duration_since(Instant::now()));
            let wait = match left {
                _ if found > 0 => Some(Duration::ZERO),
                left if files.is_empty() => left,
                left => Some(left.unwrap_or(pause).min(pause)),
            };
            let mut ready = found;
            if wsa.is_empty() {
                match wait {
                    Some(wait) => std::thread::sleep(wait),
                    None => loop {
                        std::thread::park();
                    },
                }
            } else {
                ready += wsa_poll(&mut wsa, wait.map_or(-1, |w| w.as_micros().div_ceil(1000) as i32))?;
            }
            if ready > 0 || deadline.is_some_and(|d| Instant::now() >= d) {
                for (&i, w) in sockets.iter().zip(&wsa) {
                    fds[i].revents = w.revents;
                }
                return Ok(ready);
            }
            pause = (pause * 2).min(LONGEST);
        }
    }

    pub(super) fn select(lists: [&[i32]; 3], timeout_ms: i32) -> Result<[Vec<bool>; 3], FsError> {
        let events = [POLLIN, POLLOUT, POLLPRI];
        let mut fds: Vec<PollFd> = lists.iter().zip(events).flat_map(|(list, e)| list.iter().map(move |&fd| PollFd::new(fd, e))).collect();
        poll(&mut fds, timeout_ms)?;
        if fds.iter().any(|f| f.revents & POLLNVAL != 0) {
            return Err(FsError("EBADF"));
        }
        let mut found = fds.iter();
        Ok(std::array::from_fn(|n| {
            let ended = if n == 2 { 0 } else { POLLERR | POLLHUP };
            found.by_ref().take(lists[n].len()).map(|f| f.revents & (events[n] | ended) != 0).collect()
        }))
    }
}

pub use imp::*;

/// Whether a read of the process's stdin would not block, waiting up to `timeout_ms`. A read of
/// a pipe nobody writes to cannot be cancelled, so callers that must stay interruptible wait here
/// in short slices first. Errors and end of input count as ready: the read then reports them.
pub fn stdin_ready(timeout_ms: u32) -> bool {
    #[cfg(unix)]
    {
        poll(&mut [PollFd::new(0, POLLIN)], timeout_ms as i32) != Ok(0)
    }
    #[cfg(windows)]
    {
        stdin_win::ready(timeout_ms)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = timeout_ms;
        true
    }
}

#[cfg(windows)]
mod stdin_win {
    use crate::pipe::{kind, signaled, waiting, Kind};
    use std::os::windows::io::AsRawHandle;
    use std::time::{Duration, Instant};

    pub(super) fn ready(timeout_ms: u32) -> bool {
        let h = std::io::stdin().as_raw_handle();
        if h.is_null() || h as isize == -1 {
            return true;
        }
        match kind(h) {
            Kind::Pipe => {
                let deadline = Instant::now() + Duration::from_millis(timeout_ms.into());
                while waiting(h) == Some(0) {
                    if Instant::now() >= deadline {
                        return false;
                    }
                    std::thread::sleep(Duration::from_millis(2));
                }
                true
            }
            Kind::Device => signaled(h, timeout_ms),
            Kind::Other => true,
        }
    }
}
