//! `libSystem.Native` (the .NET PAL) entry points CoreLib and `System.Console` import, over
//! `lumen_os` and the value contract in `corelib::sysnative`.
//!
//! File descriptors 0 to 2 are the runtime's own streams (captured output, the host's stderr);
//! `SystemNative_Dup` of one of them yields an alias so `Console` can own and close its handle.
//! Anything else goes to `lumen_os::fs`.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use super::super::mem;
use super::super::sysnative as sn;
use crate::bind::{Addr, CilCtx};
use crate::value::Value;

thread_local! {
    static ERRNO: Cell<i32> = const { Cell::new(0) };
    static ALIASES: RefCell<HashMap<isize, isize>> = RefCell::new(HashMap::new());
    static NEXT_ALIAS: Cell<isize> = const { Cell::new(0x100) };
}

pub(crate) fn set_last_error(e: i32) {
    ERRNO.with(|c| c.set(e));
}

pub(crate) fn last_error() -> i32 {
    ERRNO.with(Cell::get)
}

use set_last_error as set_errno;

fn target(fd: isize) -> isize {
    ALIASES.with(|a| a.borrow().get(&fd).copied().unwrap_or(fd))
}

fn fail(e: lumen_os::errno::FsError) -> i32 {
    set_errno(sn::pal_to_platform_errno(sn::pal_of_error(e)).max(1));
    -1
}

#[lumen_bind::module(name = "libSystem.Native")]
pub mod sys {
    use super::*;

    #[op(rename(cil = "libSystem.Native!SystemNative_GetErrNo"))]
    pub fn get_errno() -> i32 {
        ERRNO.with(Cell::get)
    }

    #[op(rename(cil = "libSystem.Native!SystemNative_SetErrNo"))]
    pub fn set_errno_op(errno: i32) {
        set_errno(errno);
    }

    #[op(rename(cil = "libSystem.Native!SystemNative_ConvertErrorPlatformToPal"))]
    pub fn platform_to_pal(errno: i32) -> i32 {
        sn::platform_errno_to_pal(errno)
    }

    #[op(rename(cil = "libSystem.Native!SystemNative_ConvertErrorPalToPlatform"))]
    pub fn pal_to_platform(pal: i32) -> i32 {
        sn::pal_to_platform_errno(pal)
    }

    #[op(rename(cil = "libSystem.Native!SystemNative_StrErrorR"))]
    pub fn str_error(errno: i32, buf: Addr, len: i32) -> Addr {
        let msg = lumen_os::errno::strerror(errno);
        let n = msg.len().min((len.max(1) - 1) as usize);
        // SAFETY: the caller passes a buffer of `len` writable bytes.
        unsafe {
            mem::bytes_mut(buf.0, n + 1)[..n].copy_from_slice(&msg.as_bytes()[..n]);
            mem::write::<u8>(buf.0 + n, 0);
        }
        buf
    }

    #[op(rename(cil = "libSystem.Native!SystemNative_SysConf"))]
    pub fn sysconf(name: i32) -> i64 {
        sn::sysconf(name).unwrap_or(-1)
    }

    #[op(rename(cil = "libSystem.Native!SystemNative_GetSystemTimeAsTicks"))]
    pub fn system_time_ticks() -> i64 {
        sn::system_time_ticks()
    }

    /// The Windows CoreLib getter resolves a system function pointer at
    /// runtime. Use the same portable clock as SystemNative instead. DateTime
    /// is a reference-free 64-bit count of 100 ns ticks with two kind bits.
    #[op(rename(cil = "override System.DateTime::get_UtcNow()"))]
    pub fn utc_now(rt: &mut CilCtx) -> Value {
        const UNIX_EPOCH_TICKS: u64 = 621_355_968_000_000_000;
        const KIND_UTC: u64 = 1 << 62;
        let ticks = UNIX_EPOCH_TICKS + sn::system_time_ticks() as u64;
        rt.vt.retbuf.clear();
        rt.vt.retbuf.push(ticks | KIND_UTC);
        Value::Ptr(rt.vt.retbuf.as_mut_ptr() as usize)
    }

    #[op(rename(cil = "libSystem.Native!SystemNative_GetTimestamp"))]
    pub fn timestamp() -> i64 {
        sn::timestamp()
    }

    #[op(rename(cil = "libSystem.Native!SystemNative_GetLowResolutionTimestamp"))]
    pub fn low_res_timestamp() -> i64 {
        sn::low_res_timestamp_ms()
    }

    #[op(rename(cil = "libSystem.Native!SystemNative_GetPid"))]
    pub fn get_pid() -> i32 {
        lumen_os::proc::getpid() as i32
    }

    #[op(rename(cil = "libSystem.Native!SystemNative_GetEUid"))]
    pub fn get_euid() -> u32 {
        0
    }

    #[op(rename(cil = "libSystem.Native!SystemNative_GetCryptographicallySecureRandomBytes"))]
    pub fn secure_random(buf: Addr, len: i32) -> i32 {
        // SAFETY: the caller passes a buffer of `len` writable bytes.
        let out = unsafe { mem::bytes_mut(buf.0, len.max(0) as usize) };
        match lumen_os::proc::entropy(out) {
            Ok(()) => 0,
            Err(_) => -1,
        }
    }

    #[op(rename(cil = "libSystem.Native!SystemNative_GetNonCryptographicallySecureRandomBytes"))]
    pub fn random(buf: Addr, len: i32) {
        // SAFETY: the caller passes a buffer of `len` writable bytes.
        let out = unsafe { mem::bytes_mut(buf.0, len.max(0) as usize) };
        let _ = lumen_os::proc::entropy(out);
    }

    #[op(rename(cil = "libSystem.Native!SystemNative_Malloc"))]
    pub fn malloc(size: usize) -> Addr {
        Addr(mem::malloc(size, 16, false))
    }

    #[op(rename(cil = "libSystem.Native!SystemNative_Calloc"))]
    pub fn calloc(count: usize, size: usize) -> Addr {
        Addr(count.checked_mul(size).map_or(0, |n| mem::malloc(n, 16, true)))
    }

    #[op(rename(cil = "libSystem.Native!SystemNative_Realloc"))]
    pub fn realloc(p: Addr, size: usize) -> Addr {
        Addr(mem::realloc_block(p.0, size, 16))
    }

    #[op(rename(cil = "libSystem.Native!SystemNative_Free"))]
    pub fn free(p: Addr) {
        mem::free(p.0);
    }

    #[op(rename(cil = "libSystem.Native!SystemNative_AlignedAlloc"))]
    pub fn aligned_alloc(align: usize, size: usize) -> Addr {
        Addr(mem::malloc(size, align.max(16), false))
    }

    #[op(rename(cil = "libSystem.Native!SystemNative_AlignedRealloc"))]
    pub fn aligned_realloc(p: Addr, align: usize, size: usize) -> Addr {
        Addr(mem::realloc_block(p.0, size, align.max(16)))
    }

    #[op(rename(cil = "libSystem.Native!SystemNative_AlignedFree"))]
    pub fn aligned_free(p: Addr) {
        mem::free(p.0);
    }

    #[op(rename(cil = "libSystem.Native!SystemNative_Dup"))]
    pub fn dup(fd: isize) -> isize {
        let t = target(fd);
        if !(0..=2).contains(&t) {
            return match lumen_os::fs::dup(t as i32) {
                Ok(n) => n as isize,
                Err(e) => fail(e) as isize,
            };
        }
        let alias = NEXT_ALIAS.with(|n| n.replace(n.get() + 1));
        ALIASES.with(|a| a.borrow_mut().insert(alias, t));
        alias
    }

    #[op(rename(cil = "libSystem.Native!SystemNative_Close"))]
    pub fn close(fd: isize) -> i32 {
        if ALIASES.with(|a| a.borrow_mut().remove(&fd).is_some()) || (0..=2).contains(&fd) {
            return 0;
        }
        0
    }

    #[op(rename(cil = "libSystem.Native!SystemNative_Write"))]
    pub fn write(rt: &mut CilCtx, fd: isize, buf: Addr, count: i32) -> i32 {
        // SAFETY: the caller passes `count` readable bytes.
        let data = unsafe { mem::bytes(buf.0, count.max(0) as usize) };
        write_fd(rt, fd, data)
    }

    #[op(rename(cil = "libSystem.Native!SystemNative_Read"))]
    pub fn read(fd: isize, buf: Addr, count: i32) -> i32 {
        // SAFETY: the caller passes `count` writable bytes.
        let out = unsafe { mem::bytes_mut(buf.0, count.max(0) as usize) };
        match lumen_os::fs::read(target(fd) as i32, out, None) {
            Ok(n) => n as i32,
            Err(e) => fail(e),
        }
    }

    #[op(rename(cil = "libSystem.Native!SystemNative_Log"))]
    pub fn log(rt: &mut CilCtx, buf: Addr, count: i32) {
        write_fd(rt, 2, unsafe { mem::bytes(buf.0, count.max(0) as usize) });
    }

    #[op(rename(cil = "libSystem.Native!SystemNative_LogError"))]
    pub fn log_error(rt: &mut CilCtx, buf: Addr, count: i32) {
        write_fd(rt, 2, unsafe { mem::bytes(buf.0, count.max(0) as usize) });
    }

    /// The runtime's streams are never a terminal, so `Console` takes its redirected paths and
    /// never reads terminfo or changes terminal settings.
    #[op(rename(cil = "libSystem.Native!SystemNative_IsATty"))]
    pub fn is_a_tty(_fd: isize) -> i32 {
        0
    }

    #[op(rename(cil = "libSystem.Native!SystemNative_InitializeTerminalAndSignalHandling"))]
    pub fn initialize_terminal() -> i32 {
        1
    }

    #[op(rename(cil = "libSystem.Native!SystemNative_UninitializeTerminal"))]
    pub fn uninitialize_terminal() {}

    #[op(rename(cil = "libSystem.Native!SystemNative_SetKeypadXmit"))]
    pub fn set_keypad_xmit(_fd: isize, _terminfo: Addr) {}

    #[op(rename(cil = "libSystem.Native!SystemNative_SetTerminalInvalidationHandler"))]
    pub fn set_terminal_invalidation_handler(_handler: Addr) {}

    #[op(rename(cil = "libSystem.Native!SystemNative_GetWindowSize"))]
    pub fn get_window_size(_fd: isize, _size: Addr) -> i32 {
        set_errno(lumen_os::errno::errno_of_code("ENOTTY").unwrap_or(25));
        -1
    }

    #[op(rename(cil = "libSystem.Native!SystemNative_SchedGetCpu"))]
    pub fn sched_get_cpu() -> i32 {
        0
    }
}

pub fn install(table: &mut crate::bind::Table) {
    crate::bind::install::<sys::Module>(table);
}

pub(super) fn write_fd(rt: &mut CilCtx, fd: isize, data: &[u8]) -> i32 {
    match target(fd) {
        1 => {
            rt.write_out_bytes(data);
            data.len() as i32
        }
        2 => {
            (rt.err_output)(&String::from_utf8_lossy(data));
            data.len() as i32
        }
        t => match lumen_os::fs::write(t as i32, data, None) {
            Ok(n) => n as i32,
            Err(e) => fail(e),
        },
    }
}
