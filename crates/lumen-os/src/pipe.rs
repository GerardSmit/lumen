//! Pipes and other files of Windows as descriptors: how much a pipe holds or has room for, which
//! Windows does not let a program wait for, and reads and writes that do not block.

use crate::errno::FsError;
use crate::poll::{POLLERR, POLLHUP, POLLIN, POLLOUT};
use std::ffi::c_void;
use std::fs::File;
use std::os::windows::io::{AsRawHandle, FromRawHandle};

type R<T> = Result<T, FsError>;
type Handle = *mut c_void;

const CAPACITY: u32 = 64 * 1024;
/// A write of this many bytes does not block once a pipe is reported to have room (`PIPE_BUF`).
pub(crate) const ATOMIC: u32 = 512;

const HANDLE_FLAG_INHERIT: u32 = 1;
const FILE_TYPE_CHAR: u32 = 2;
const FILE_TYPE_PIPE: u32 = 3;
const PIPE_WAIT: u32 = 0;
const PIPE_NOWAIT: u32 = 1;
const FILE_PIPE_CLOSING_STATE: u32 = 4;
const FILE_PIPE_LOCAL_INFORMATION: u32 = 24;
const WAIT_TIMEOUT: u32 = 0x102;

#[repr(C)]
#[derive(Default)]
struct PipeInfo {
    kind: u32,
    configuration: u32,
    maximum_instances: u32,
    current_instances: u32,
    inbound_quota: u32,
    read_data_available: u32,
    outbound_quota: u32,
    write_quota_available: u32,
    state: u32,
    end: u32,
}

#[link(name = "kernel32")]
extern "system" {
    fn CreatePipe(read: *mut Handle, write: *mut Handle, security: *mut c_void, size: u32) -> i32;
    fn GetFileType(h: Handle) -> u32;
    fn PeekNamedPipe(h: Handle, buf: *mut c_void, size: u32, read: *mut u32, avail: *mut u32, left: *mut u32) -> i32;
    fn SetNamedPipeHandleState(h: Handle, mode: *const u32, collect: *const u32, timeout: *const u32) -> i32;
    fn GetHandleInformation(h: Handle, flags: *mut u32) -> i32;
    fn SetHandleInformation(h: Handle, mask: u32, flags: u32) -> i32;
    fn WaitForSingleObject(h: Handle, ms: u32) -> u32;
}

#[link(name = "ntdll")]
extern "system" {
    fn NtQueryInformationFile(h: Handle, status: *mut [usize; 2], out: *mut PipeInfo, size: u32, class: u32) -> i32;
}

fn last_error() -> FsError {
    std::io::Error::last_os_error().into()
}

/// The read and the write end of a new pipe, which children do not inherit.
pub(crate) fn create() -> R<(File, File)> {
    let (mut r, mut w) = (std::ptr::null_mut(), std::ptr::null_mut());
    // SAFETY: both out pointers are valid; the default security makes private handles.
    if unsafe { CreatePipe(&mut r, &mut w, std::ptr::null_mut(), CAPACITY) } == 0 {
        return Err(last_error());
    }
    // SAFETY: both handles are fresh and owned by the new `File`s only.
    Ok(unsafe { (File::from_raw_handle(r), File::from_raw_handle(w)) })
}

pub(crate) fn inheritable(file: &File) -> R<bool> {
    let mut flags = 0;
    // SAFETY: `file` is open and `flags` is a valid out pointer.
    if unsafe { GetHandleInformation(file.as_raw_handle(), &mut flags) } == 0 {
        return Err(last_error());
    }
    Ok(flags & HANDLE_FLAG_INHERIT != 0)
}

pub(crate) fn set_inheritable(file: &File, inheritable: bool) -> R<()> {
    // SAFETY: only changes a flag of an open handle.
    if unsafe { SetHandleInformation(file.as_raw_handle(), HANDLE_FLAG_INHERIT, u32::from(inheritable)) } == 0 {
        return Err(last_error());
    }
    Ok(())
}

/// The bytes a read of the pipe `h` finds, or `None` when nothing will come any more or `h` is not
/// the end to read from.
pub(crate) fn waiting(h: Handle) -> Option<u32> {
    let null = std::ptr::null_mut();
    let mut available = 0;
    // SAFETY: a peek without a buffer; `available` is a valid out pointer.
    let ok = unsafe { PeekNamedPipe(h, null, 0, std::ptr::null_mut(), &mut available, std::ptr::null_mut()) };
    (ok != 0).then_some(available)
}

/// Whether a read of the console or device `h` would return within `ms`.
pub(crate) fn signaled(h: Handle, ms: u32) -> bool {
    // SAFETY: `h` is a handle the caller keeps open.
    unsafe { WaitForSingleObject(h, ms) != WAIT_TIMEOUT }
}

#[derive(PartialEq)]
pub(crate) enum Kind {
    Pipe,
    Device,
    Other,
}

pub(crate) fn kind(h: Handle) -> Kind {
    // SAFETY: `h` is a handle the caller keeps open.
    match unsafe { GetFileType(h) } {
        FILE_TYPE_PIPE => Kind::Pipe,
        FILE_TYPE_CHAR => Kind::Device,
        _ => Kind::Other,
    }
}

fn info(h: Handle) -> Option<PipeInfo> {
    let mut info = PipeInfo::default();
    let size = std::mem::size_of::<PipeInfo>() as u32;
    // SAFETY: the out structures are valid and `size` is the size of the second.
    let status = unsafe { NtQueryInformationFile(h, &mut [0; 2], &mut info, size, FILE_PIPE_LOCAL_INFORMATION) };
    (status >= 0 && info.state != FILE_PIPE_CLOSING_STATE).then_some(info)
}

/// How many bytes a write to the end `h` of a pipe takes without waiting.
fn room(h: Handle, info: &PipeInfo) -> u32 {
    let quota = info.write_quota_available;
    if quota >= ATOMIC {
        return quota;
    }
    // A reader that waits takes its request off the quota, so an empty pipe can look like a full
    // one. Only an empty one lets its mode change.
    // SAFETY: changes the wait mode of an open pipe, and back; the modes live through the calls.
    let empty = unsafe {
        SetNamedPipeHandleState(h, &PIPE_NOWAIT, std::ptr::null(), std::ptr::null()) != 0
            && SetNamedPipeHandleState(h, &PIPE_WAIT, std::ptr::null(), std::ptr::null()) != 0
    };
    if empty { info.inbound_quota.max(info.outbound_quota).max(ATOMIC) } else { quota }
}

/// `EAGAIN` when a read would wait.
pub(crate) fn check_read(file: &File) -> R<()> {
    let h = file.as_raw_handle();
    if kind(h) == Kind::Pipe && waiting(h) == Some(0) { Err(FsError("EAGAIN")) } else { Ok(()) }
}

/// How many of `len` bytes to write so that the write does not wait, `EAGAIN` when none.
pub(crate) fn check_write(file: &File, len: usize) -> R<usize> {
    let h = file.as_raw_handle();
    if len == 0 || kind(h) != Kind::Pipe {
        return Ok(len);
    }
    let Some(info) = info(h) else { return Ok(len) };
    let room = room(h, &info) as usize;
    // Small writes are not split.
    if room >= len || len > ATOMIC as usize && room > 0 { Ok(len.min(room)) } else { Err(FsError("EAGAIN")) }
}

/// Which of the poll `events` the open file has.
pub(crate) fn ready(file: &File, events: i16) -> i16 {
    let h = file.as_raw_handle();
    match kind(h) {
        Kind::Other => events & (POLLIN | POLLOUT),
        Kind::Device => events & if signaled(h, 0) { POLLIN | POLLOUT } else { POLLOUT },
        Kind::Pipe => {
            let info = info(h);
            let mut found = 0;
            if events & POLLIN != 0 {
                found |= match waiting(h) {
                    Some(0) => 0,
                    Some(_) => POLLIN,
                    None if info.is_none() => POLLHUP,
                    None => 0,
                };
            }
            if events & POLLOUT != 0 {
                found |= match info {
                    Some(info) if room(h, &info) < ATOMIC => 0,
                    Some(_) => POLLOUT,
                    None => POLLOUT | POLLERR,
                };
            }
            found
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::fdctl::{dup2, get_blocking, set_blocking};
    use crate::fs::{close, pipe, read, write};
    use crate::poll::{poll, select, PollFd, POLLERR, POLLHUP, POLLIN, POLLOUT};
    use std::time::{Duration, Instant};

    fn events(fd: i32, events: i16) -> i16 {
        let mut fds = [PollFd::new(fd, events)];
        poll(&mut fds, 0).unwrap();
        fds[0].revents
    }

    #[test]
    fn polls_what_a_pipe_holds_and_when_it_ends() {
        let (r, w) = pipe().unwrap();
        assert_eq!((events(r, POLLIN), events(w, POLLOUT)), (0, POLLOUT));
        write(w, b"ab", None).unwrap();
        assert_eq!(events(r, POLLIN), POLLIN);
        assert_eq!(select([&[r], &[w], &[]], 0).unwrap(), [vec![true], vec![true], vec![]]);
        close(w).unwrap();
        assert_eq!(events(r, POLLIN), POLLIN);
        let mut buf = [0; 8];
        assert_eq!(read(r, &mut buf, None).unwrap(), 2);
        assert_eq!(events(r, POLLIN), POLLHUP);
        assert_eq!(read(r, &mut buf, None).unwrap(), 0);
        close(r).unwrap();

        let (r, w) = pipe().unwrap();
        close(r).unwrap();
        assert_eq!(events(w, POLLOUT), POLLOUT | POLLERR);
        assert_eq!(write(w, b"x", None).unwrap_err().code(), "EPIPE");
        close(w).unwrap();
    }

    #[test]
    fn a_wait_ends_when_something_arrives() {
        let (r, w) = pipe().unwrap();
        let writer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            write(w, b"x", None).unwrap();
        });
        let mut fds = [PollFd::new(r, POLLIN)];
        assert_eq!(poll(&mut fds, -1).unwrap(), 1);
        writer.join().unwrap();
        close(r).unwrap();
        close(w).unwrap();
    }

    /// A program that is fed whenever its pipe has room gets everything, however it reads.
    #[test]
    fn fed_pipes_do_not_block_the_writer() {
        const TOTAL: usize = 1 << 20;
        for request in [100, 4096, 200_000] {
            let (r, w) = pipe().unwrap();
            let reader = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(30));
                let (mut buf, mut all) = (vec![0; request], 0);
                while let n @ 1.. = read(r, &mut buf, None).unwrap() { all += n; }
                all
            });
            let (mut sent, started) = (0, Instant::now());
            while sent < TOTAL {
                let mut fds = [PollFd::new(w, POLLOUT)];
                poll(&mut fds, -1).unwrap();
                let before = Instant::now();
                sent += write(w, &[7; 512][..512.min(TOTAL - sent)], None).unwrap();
                assert!(before.elapsed() < Duration::from_millis(25), "a write waited");
            }
            assert!(started.elapsed() < Duration::from_secs(20));
            close(w).unwrap();
            assert_eq!(reader.join().unwrap(), TOTAL);
            close(r).unwrap();
        }
    }

    #[test]
    fn descriptors_that_do_not_block_say_so() {
        let (r, w) = pipe().unwrap();
        set_blocking(r, false).unwrap();
        set_blocking(w, false).unwrap();
        assert!(!get_blocking(r).unwrap());
        let mut buf = [0; 8];
        assert_eq!(read(r, &mut buf, None).unwrap_err().code(), "EAGAIN");
        let mut held = 0;
        let full = loop {
            match write(w, &[1; 4096], None) {
                Ok(n) => held += n,
                Err(e) => break e,
            }
        };
        assert_eq!(full.code(), "EAGAIN");
        assert!(held >= 4096);
        assert_eq!(read(r, &mut buf, None).unwrap(), 8);
        close(r).unwrap();
        close(w).unwrap();
    }

    #[test]
    fn a_descriptor_can_be_replaced() {
        let (r, w) = pipe().unwrap();
        let far = r.max(w) + 20;
        assert_eq!(dup2(w, far, false).unwrap(), far);
        close(w).unwrap();
        write(far, b"far", None).unwrap();
        let mut buf = [0; 8];
        assert_eq!(read(r, &mut buf, None).unwrap(), 3);
        close(far).unwrap();
        assert_eq!(read(r, &mut buf, None).unwrap(), 0);
        close(r).unwrap();
    }
}
