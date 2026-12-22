//! The POSIX process calls on Windows: children are kept until something waits for them, and exit
//! codes and terminations are reported as `wait(2)` status words.

use super::R;
use crate::errno::FsError;
use std::collections::BTreeMap;
use std::os::windows::io::{AsHandle, AsRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::process::{Child, Command};
#[cfg(any(feature = "spawn", test))]
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Mutex, MutexGuard};

pub(crate) const WNOHANG: i32 = 1;

const SIGINT: i32 = 2;
const SIGQUIT: i32 = 3;
const SIGILL: i32 = 4;
const SIGFPE: i32 = 8;
const SIGKILL: i32 = 9;
const SIGSEGV: i32 = 11;
const SIGTERM: i32 = 15;
const SIGABRT: i32 = 22;

/// The exit code of a process that a signal ended, as libuv uses it.
const TERMINATED: u32 = 1;

type Handle = isize;

#[link(name = "kernel32")]
extern "system" {
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> Handle;
    fn TerminateProcess(process: Handle, code: u32) -> i32;
    fn GetExitCodeProcess(process: Handle, code: *mut u32) -> i32;
    fn CloseHandle(handle: Handle) -> i32;
    fn WaitForMultipleObjects(count: u32, handles: *const Handle, all: i32, ms: u32) -> u32;
}

#[cfg_attr(not(any(feature = "spawn", test)), allow(dead_code))]
enum State {
    Running(Child),
    Exited(i32),
}

struct Kid {
    state: State,
    /// The signal [`kill`] ended it with, or 0.
    signal: i32,
}

static KIDS: Mutex<BTreeMap<i32, Kid>> = Mutex::new(BTreeMap::new());

fn kids() -> MutexGuard<'static, BTreeMap<i32, Kid>> {
    KIDS.lock().unwrap_or_else(|p| p.into_inner())
}

/// Keeps `child` for [`waitpid`]; its pid.
#[cfg(any(feature = "spawn", test))]
pub(crate) fn adopt(child: Child) -> i32 {
    let pid = child.id() as i32;
    kids().insert(pid, Kid { state: State::Running(child), signal: 0 });
    pid
}

/// The pid of a child that ended with `code` before it ran a program.
#[cfg(any(feature = "spawn", test))]
pub(crate) fn adopt_failed(code: u32) -> i32 {
    // The pids of processes are multiples of four.
    static NEXT: AtomicI32 = AtomicI32::new(1);
    let pid = NEXT.fetch_add(4, Ordering::Relaxed) & i32::MAX;
    kids().insert(pid, Kid { state: State::Exited(status(code, 0)), signal: 0 });
    pid
}

/// The wait status of a process that ended with `code`, after [`kill`] sent it `signal`.
fn status(code: u32, signal: i32) -> i32 {
    if signal != 0 && code == TERMINATED {
        return signal;
    }
    match code {
        0xC000_0005 | 0xC000_0006 | 0xC000_00FD => SIGSEGV,
        0xC000_001D | 0xC000_0096 => SIGILL,
        0xC000_008D..=0xC000_0095 => SIGFPE,
        0xC000_0409 | 0x4000_0015 => SIGABRT,
        0xC000_013A => SIGINT,
        // A status has room for eight bits, and a failure must not become a success.
        code => (if code != 0 && code & 0xff == 0 { 0xff } else { code & 0xff } as i32) << 8,
    }
}

/// The status of `pid` (-1: any child) when it has ended, which forgets it. `Err` gives the
/// handles to wait for.
fn reap(pid: i32) -> R<Result<(i32, i32), Vec<OwnedHandle>>> {
    let mut kids = kids();
    let mut running = Vec::new();
    let mut ended = None;
    for (&id, kid) in kids.iter_mut().filter(|(&id, _)| pid == -1 || id == pid) {
        match &mut kid.state {
            State::Exited(status) => ended = Some((id, *status)),
            State::Running(child) => match child.try_wait()? {
                Some(exit) => ended = Some((id, status(exit.code().unwrap_or(0) as u32, kid.signal))),
                None => running.push(child.as_handle().try_clone_to_owned()?),
            },
        }
        if ended.is_some() {
            break;
        }
    }
    match ended {
        Some(found) => {
            kids.remove(&found.0);
            Ok(Ok(found))
        }
        None if running.is_empty() => Err(FsError("ECHILD")),
        None => Ok(Err(running)),
    }
}

pub(super) fn waitpid(pid: i32, options: i32) -> R<(i32, i32)> {
    const MAXIMUM_WAIT_OBJECTS: usize = 64;
    // Another thread can start a child while this one waits for any.
    const SLICE_MS: u32 = 100;
    if pid == 0 || pid < -1 {
        return Err(FsError("ENOSYS"));
    }
    loop {
        let running = match reap(pid)? {
            Ok(found) => return Ok(found),
            Err(_) if options & WNOHANG != 0 => return Ok((0, 0)),
            Err(running) => running,
        };
        let handles: Vec<Handle> = running.iter().take(MAXIMUM_WAIT_OBJECTS).map(|h| h.as_raw_handle() as Handle).collect();
        // SAFETY: the handles stay open until `running` drops after the call.
        unsafe { WaitForMultipleObjects(handles.len() as u32, handles.as_ptr(), 0, SLICE_MS) };
    }
}

/// As libuv's `uv_kill`: signal 0 checks that the process is alive; `SIGTERM`, `SIGKILL`, `SIGINT`
/// and `SIGQUIT` terminate it; other signals are `ENOSYS`. Process 0 is this one.
pub(super) fn kill(pid: i32, sig: i32) -> R<()> {
    const PROCESS_TERMINATE: u32 = 0x0001;
    const PROCESS_QUERY_INFORMATION: u32 = 0x0400;
    const SYNCHRONIZE: u32 = 0x0010_0000;
    const STILL_ACTIVE: u32 = 259;
    const ERROR_ACCESS_DENIED: i32 = 5;
    const ERROR_INVALID_PARAMETER: i32 = 87;

    if !matches!(sig, 0 | SIGINT | SIGQUIT | SIGKILL | SIGTERM) {
        return Err(FsError("ENOSYS"));
    }
    if pid < 0 {
        return Err(FsError("EINVAL"));
    }
    let failed = || {
        FsError(match std::io::Error::last_os_error().raw_os_error() {
            Some(ERROR_INVALID_PARAMETER) => "ESRCH",
            Some(ERROR_ACCESS_DENIED) => "EPERM",
            _ => "UNKNOWN",
        })
    };
    let target = if pid == 0 { std::process::id() } else { pid as u32 };
    // Held until the signal is noted, so that a thread that waits for the child sees it.
    let mut kids = kids();
    // SAFETY: plain Win32 calls; the handle is closed on every path below.
    let handle = unsafe { OpenProcess(PROCESS_TERMINATE | PROCESS_QUERY_INFORMATION | SYNCHRONIZE, 0, target) };
    if handle == 0 {
        return Err(failed());
    }
    let mut code = 0u32;
    // SAFETY: `handle` is open; `code` is a valid out pointer.
    let alive = unsafe { GetExitCodeProcess(handle, &mut code) } != 0 && code == STILL_ACTIVE;
    let result = if !alive {
        Err(FsError("ESRCH"))
    // SAFETY: `handle` is open with PROCESS_TERMINATE.
    } else if sig == 0 || unsafe { TerminateProcess(handle, TERMINATED) } != 0 {
        Ok(())
    } else {
        Err(failed())
    };
    // SAFETY: `handle` came from OpenProcess and is not used afterwards.
    unsafe { CloseHandle(handle) };
    if let (Ok(()), Some(kid)) = (result, kids.get_mut(&pid)) {
        kid.signal = sig;
    }
    result
}

/// The command interpreter with `line`, which reaches it as written.
pub(crate) fn shell(line: &str) -> Command {
    let program = std::env::var_os("ComSpec").filter(|p| !p.is_empty()).unwrap_or_else(|| "cmd.exe".into());
    let mut command = Command::new(program);
    command.raw_arg("/d /s /c").raw_arg(format!("\"{line}\""));
    command
}

pub(super) fn system(line: &str) -> R<i32> {
    if line.contains('\0') {
        return Err(FsError("EINVAL"));
    }
    Ok(status(shell(line).status()?.code().unwrap_or(0) as u32, 0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proc::wait;

    #[test]
    fn statuses_keep_failures_and_crashes() {
        assert_eq!(wait::exit_status(status(0, 0)), 0);
        assert_eq!(wait::exit_status(status(7, 0)), 7);
        assert_eq!(wait::exit_status(status(0x100, 0)), 0xff);
        assert_eq!(wait::term_sig(status(0xC000_0005, 0)), SIGSEGV);
        assert_eq!(wait::term_sig(status(TERMINATED, SIGTERM)), SIGTERM);
        assert_eq!(wait::exit_status(status(3, SIGTERM)), 3);
    }

    #[test]
    fn children_are_reported_once() {
        assert_eq!(system("exit 3").unwrap(), 3 << 8);
        let pid = adopt(shell("exit 5").spawn().unwrap());
        assert_eq!(waitpid(pid, 0).unwrap(), (pid, 5 << 8));
        assert_eq!(waitpid(pid, 0), Err(FsError("ECHILD")));
        let pid = adopt_failed(255);
        assert_eq!(waitpid(pid, WNOHANG).unwrap(), (pid, 255 << 8));
    }

    #[test]
    fn a_killed_child_reports_its_signal() {
        let child = Command::new("ping").args(["-n", "30", "127.0.0.1"]).stdout(std::process::Stdio::null()).spawn().unwrap();
        let pid = adopt(child);
        assert_eq!(waitpid(pid, WNOHANG).unwrap(), (0, 0));
        kill(pid, 0).unwrap();
        assert_eq!(kill(pid, 28), Err(FsError("ENOSYS")));
        kill(pid, SIGTERM).unwrap();
        assert_eq!(waitpid(pid, 0).unwrap(), (pid, SIGTERM));
        assert_eq!(kill(-5, SIGTERM), Err(FsError("EINVAL")));
    }
}
