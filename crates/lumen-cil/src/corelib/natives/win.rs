//! The Windows PAL entry points of the Windows build of CoreLib and `System.Console`: the
//! `kernel32`, `ucrtbase` and `bcrypt` imports a game script reaches (console output, clocks,
//! process and thread ids, system info, the C heap and the environment).
//!
//! The installed shared framework on Windows is the Windows flavour of CoreLib; it shares every
//! FCall and QCall with the Unix flavour and differs in these P/Invokes. The standard handles are
//! pseudo handles over the runtime's own streams, reported as pipes so `Console` takes the
//! redirected, stream-based path and writes UTF-8 through `WriteFile`.

use std::cell::RefCell;
use std::collections::HashMap;

use super::super::mem;
use super::super::sysnative as sn;
use super::sys::{last_error, set_last_error, write_fd};
use crate::bind::{Addr, CilCtx};
use crate::value::Value;

type R<T> = Result<T, Value>;

const STD_INPUT: i32 = -10;
const STD_OUTPUT: i32 = -11;
const STD_ERROR: i32 = -12;
const HANDLE_IN: isize = 3;
const HANDLE_OUT: isize = 7;
const HANDLE_ERR: isize = 11;
const FILE_TYPE_PIPE: u32 = 3;
const CP_UTF8: u32 = 65001;
const QPC_FREQUENCY: i64 = 10_000_000;

thread_local! {
    static ENV_OVERLAY: RefCell<HashMap<String, Option<String>>> = RefCell::new(HashMap::new());
}

fn fd_of(handle: isize) -> Option<isize> {
    match handle {
        HANDLE_IN => Some(0),
        HANDLE_OUT => Some(1),
        HANDLE_ERR => Some(2),
        _ => None,
    }
}

/// # Safety
/// `p` points at a NUL-terminated UTF-16 string.
pub(super) unsafe fn wide_string(p: usize) -> String {
    let mut units = Vec::new();
    if p == 0 {
        return String::new();
    }
    loop {
        let u = mem::read::<u16>(p + units.len() * 2);
        if u == 0 {
            break;
        }
        units.push(u);
    }
    String::from_utf16_lossy(&units)
}

/// Windows matches names case-insensitively; the Unix PAL behind the `QCall!` imports does not.
fn env_lookup(name: &str, ignore_case: bool) -> Option<String> {
    if let Some(v) = ENV_OVERLAY.with(|o| o.borrow().get(name).cloned()) {
        return v;
    }
    lumen_os::proc::environ()
        .into_iter()
        .find(|(k, _)| if ignore_case { k.eq_ignore_ascii_case(name.as_bytes()) } else { k == name.as_bytes() })
        .map(|(_, v)| String::from_utf8_lossy(&v).into_owned())
}

fn get_env_w(name: Addr, buf: Addr, size: u32, ignore_case: bool) -> u32 {
    // SAFETY: `name` is a NUL-terminated UTF-16 string.
    let name = unsafe { wide_string(name.0) };
    let Some(value) = env_lookup(&name, ignore_case) else {
        set_last_error(203);
        return 0;
    };
    let units: Vec<u16> = value.encode_utf16().collect();
    if units.len() + 1 > size as usize {
        return units.len() as u32 + 1;
    }
    for (i, u) in units.iter().chain(std::iter::once(&0)).enumerate() {
        // SAFETY: `buf` has room for `size` UTF-16 units and `i < units.len() + 1 <= size`.
        unsafe { mem::write::<u16>(buf.0 + i * 2, *u) };
    }
    units.len() as u32
}

#[lumen_bind::module(name = "win")]
pub mod win {
    use super::*;

    #[op(rename(cil = "kernel32!GetStdHandle"))]
    pub fn get_std_handle(which: i32) -> isize {
        match which {
            STD_INPUT => HANDLE_IN,
            STD_OUTPUT => HANDLE_OUT,
            STD_ERROR => HANDLE_ERR,
            _ => -1,
        }
    }

    #[op(rename(cil = "kernel32!GetFileType"))]
    pub fn get_file_type(handle: isize) -> u32 {
        if fd_of(handle).is_some() {
            FILE_TYPE_PIPE
        } else {
            0
        }
    }

    #[op(rename(cil = "kernel32!GetConsoleMode"))]
    pub fn get_console_mode(_handle: isize, _mode: Addr) -> i32 {
        set_last_error(6);
        0
    }

    #[op(rename(cil = "kernel32!GetConsoleOutputCP"))]
    pub fn console_output_cp() -> u32 {
        CP_UTF8
    }

    #[op(rename(cil = "ntdll!RtlGetVersion"))]
    pub fn rtl_get_version(info: Addr) -> i32 {
        #[cfg(windows)]
        {
            use lumen_os::sysinfo::{windows_version, WindowsVersion};
            // CoreLib initializes dwOSVersionInfoSize before pinning the
            // inline array. Use the actual host, including its build number.
            if info.0 == 0 || unsafe { mem::read::<u32>(info.0) } as usize != std::mem::size_of::<WindowsVersion>() {
                return 0xc000000d_u32 as i32; // STATUS_INVALID_PARAMETER
            }
            match windows_version() {
                Ok(version) => {
                    // SAFETY: the caller provided a writable RTL_OSVERSIONINFOW.
                    unsafe { mem::write(info.0, version) };
                    0
                }
                Err(status) => status,
            }
        }
        #[cfg(not(windows))]
        {
            let _ = info;
            0xc0000002_u32 as i32 // STATUS_NOT_IMPLEMENTED
        }
    }

    #[op(rename(cil = "ntdll!NtQuerySystemInformation"))]
    pub fn nt_query_system_information(_class: i32, info: Addr, len: u32, returned: Addr) -> i32 {
        if info.0 != 0 {
            // SAFETY: the caller passes `len` writable bytes.
            unsafe { crate::corelib::mem::bytes_mut(info.0, len as usize).fill(0) };
        }
        if returned.0 != 0 {
            // SAFETY: the caller passes room for a `ULONG`.
            unsafe { crate::corelib::mem::write::<u32>(returned.0, len) };
        }
        0
    }
    #[op(rename(cil = "kernel32!GetCurrentProcessorNumberEx"))]
    pub fn get_current_processor_number_ex(number: Addr) {
        if number.0 != 0 {
            // SAFETY: the caller passes a `PROCESSOR_NUMBER` (4 bytes).
            unsafe { crate::corelib::mem::write::<u32>(number.0, 0) };
        }
    }

    #[op(rename(cil = "kernel32!GetCurrentProcessorNumber"))]
    pub fn get_current_processor_number() -> u32 {
        0
    }
    #[op(rename(cil = "kernel32!CloseHandle"))]
    pub fn close_handle(handle: isize) -> i32 {
        crate::corelib::natives::threading::close_wait_handle(handle);
        1
    }

    #[op(rename(cil = "kernel32!WriteFile"))]
    pub fn write_file(rt: &mut CilCtx, handle: isize, buf: Addr, count: i32, written: Addr, _overlapped: Addr) -> i32 {
        let Some(fd) = fd_of(handle) else {
            set_last_error(6);
            return 0;
        };
        // SAFETY: the caller passes `count` readable bytes.
        let data = unsafe { mem::bytes(buf.0, count.max(0) as usize) };
        let n = write_fd(rt, fd, data);
        if written.0 != 0 {
            // SAFETY: `written` is a writable `int`.
            unsafe { mem::write::<i32>(written.0, n.max(0)) };
        }
        (n >= 0) as i32
    }

    #[op(rename(cil = "kernel32!ReadFile"))]
    pub fn read_file(handle: isize, buf: Addr, count: i32, read: Addr, _overlapped: Addr) -> i32 {
        let Some(fd) = fd_of(handle) else {
            set_last_error(6);
            return 0;
        };
        // SAFETY: the caller passes `count` writable bytes.
        let out = unsafe { mem::bytes_mut(buf.0, count.max(0) as usize) };
        let n = lumen_os::fs::read(fd as i32, out, None).unwrap_or(0);
        if read.0 != 0 {
            // SAFETY: `read` is a writable `int`.
            unsafe { mem::write::<i32>(read.0, n as i32) };
        }
        1
    }

    #[op(rename(cil = "kernel32!GetLastError"))]
    pub fn get_last_error() -> u32 {
        last_error() as u32
    }

    #[op(rename(cil = "kernel32!SetLastError"))]
    pub fn set_last_error_op(code: u32) {
        set_last_error(code as i32);
    }

    #[op(rename(cil = "kernel32!QueryPerformanceFrequency"))]
    pub fn qpf(out: Addr) -> i32 {
        // SAFETY: `out` is a writable `long`.
        unsafe { mem::write::<i64>(out.0, QPC_FREQUENCY) };
        1
    }

    #[op(rename(cil = "kernel32!QueryPerformanceCounter"))]
    pub fn qpc(out: Addr) -> i32 {
        // SAFETY: `out` is a writable `long`.
        unsafe { mem::write::<i64>(out.0, sn::timestamp() / (sn::TIMESTAMP_FREQUENCY / QPC_FREQUENCY)) };
        1
    }

    #[op(rename(cil = "kernel32!QueryUnbiasedInterruptTime"))]
    pub fn unbiased_time(out: Addr) -> i32 {
        // SAFETY: `out` is a writable `ulong`.
        unsafe { mem::write::<u64>(out.0, (sn::timestamp() / 100) as u64) };
        1
    }

    #[op(rename(cil = "kernel32!GetCurrentProcessId"))]
    pub fn current_process_id() -> u32 {
        lumen_os::proc::getpid()
    }

    #[op(rename(cil = "kernel32!GetCurrentThreadId"))]
    pub fn current_thread_id() -> u32 {
        1
    }

    #[op(rename(cil = "kernel32!GetCurrentProcess"))]
    pub fn current_process() -> isize {
        -1
    }

    #[op(rename(cil = "kernel32!GetCurrentThread"))]
    pub fn current_thread() -> isize {
        -2
    }

    #[op(rename(cil = "kernel32!GetSystemInfo"))]
    pub fn system_info(info: Addr) {
        // SAFETY: `info` is a writable `SYSTEM_INFO` (48 bytes).
        unsafe {
            mem::fill(info.0, 0, 48);
            mem::write::<u16>(info.0, 9);
            mem::write::<u32>(info.0 + 4, lumen_os::sysinfo::page_size() as u32);
            mem::write::<u32>(info.0 + 32, lumen_os::sysinfo::cpu_count().max(1) as u32);
            mem::write::<u32>(info.0 + 40, 65536);
        }
    }

    #[op(rename(cil = "kernel32!GetNativeSystemInfo"))]
    pub fn native_system_info(info: Addr) {
        system_info(info);
    }

    #[op(rename(cil = "kernel32!Sleep"))]
    pub fn sleep(rt: &mut CilCtx, ms: u32) -> R<()> {
        rt.sleep_managed(ms)
    }

    #[op(rename(cil = "kernel32!SleepEx"))]
    pub fn sleep_ex(rt: &mut CilCtx, ms: u32, _alertable: i32) -> R<u32> {
        rt.sleep_managed(ms)?;
        Ok(0)
    }

    #[op(rename(cil = "kernel32!GetEnvironmentVariableW"))]
    pub fn get_env(name: Addr, buf: Addr, size: u32) -> u32 {
        get_env_w(name, buf, size, true)
    }

    /// The Unix build of CoreLib reaches the same Win32 environment API through the PAL.
    #[op(rename(cil = "QCall!GetEnvironmentVariableW"))]
    pub fn pal_get_env(name: Addr, buf: Addr, size: u32) -> u32 {
        get_env_w(name, buf, size, false)
    }

    #[op(rename(cil = "QCall!SetEnvironmentVariableW"))]
    pub fn pal_set_env(name: Addr, value: Addr) -> i32 {
        set_env(name, value)
    }

    #[op(rename(cil = "QCall!GetEnvironmentStringsW"))]
    pub fn pal_get_env_strings() -> Addr {
        get_env_strings()
    }

    #[op(rename(cil = "QCall!FreeEnvironmentStringsW"))]
    pub fn pal_free_env_strings(p: Addr) -> i32 {
        free_env_strings(p)
    }

    #[op(rename(cil = "kernel32!SetEnvironmentVariableW"))]
    pub fn set_env(name: Addr, value: Addr) -> i32 {
        // SAFETY: both are NUL-terminated UTF-16 strings (`value` may be null).
        let (name, value) = unsafe { (wide_string(name.0), (value.0 != 0).then(|| wide_string(value.0))) };
        ENV_OVERLAY.with(|o| o.borrow_mut().insert(name, value));
        1
    }

    #[op(rename(cil = "kernel32!GetEnvironmentStringsW"))]
    pub fn get_env_strings() -> Addr {
        let mut units: Vec<u16> = Vec::new();
        let mut vars: Vec<(String, String)> = lumen_os::proc::environ()
            .into_iter()
            .map(|(k, v)| (String::from_utf8_lossy(&k).into_owned(), String::from_utf8_lossy(&v).into_owned()))
            .filter(|(k, _)| ENV_OVERLAY.with(|o| !o.borrow().contains_key(k)))
            .collect();
        ENV_OVERLAY.with(|o| vars.extend(o.borrow().iter().filter_map(|(k, v)| v.clone().map(|v| (k.clone(), v)))));
        for (k, v) in vars {
            units.extend(format!("{k}={v}").encode_utf16());
            units.push(0);
        }
        units.push(0);
        let p = mem::malloc(units.len() * 2, 8, false);
        for (i, u) in units.iter().enumerate() {
            // SAFETY: the block holds `units.len()` units.
            unsafe { mem::write::<u16>(p + i * 2, *u) };
        }
        Addr(p)
    }

    #[op(rename(cil = "kernel32!FreeEnvironmentStringsW"))]
    pub fn free_env_strings(p: Addr) -> i32 {
        mem::free(p.0);
        1
    }

    #[op(rename(cil = "kernel32!LocalAlloc"))]
    pub fn local_alloc(flags: u32, size: usize) -> Addr {
        #[cfg(all(windows, feature = "interop"))]
        {
            // SAFETY: the OS validates flags and allocation size.
            Addr(unsafe { lumen_os::native_heap::local_alloc(flags, size) } as usize)
        }
        #[cfg(not(all(windows, feature = "interop")))]
        {
            Addr(mem::malloc(size, 16, flags & 0x40 != 0))
        }
    }

    #[op(rename(cil = "kernel32!LocalFree"))]
    pub fn local_free(p: Addr) -> Addr {
        #[cfg(all(windows, feature = "interop"))]
        {
            // SAFETY: Marshal.FreeHGlobal transfers a LocalAlloc block.
            Addr(unsafe { lumen_os::native_heap::local_free(p.0 as *mut _) } as usize)
        }
        #[cfg(not(all(windows, feature = "interop")))]
        {
            mem::free(p.0);
            Addr(0)
        }
    }

    #[op(rename(cil = "kernel32!LocalReAlloc"))]
    pub fn local_realloc(p: Addr, size: usize, _flags: u32) -> Addr {
        #[cfg(all(windows, feature = "interop"))]
        {
            // SAFETY: Marshal.ReAllocHGlobal passes a live LocalAlloc block.
            Addr(unsafe { lumen_os::native_heap::local_realloc(p.0 as *mut _, size, _flags) } as usize)
        }
        #[cfg(not(all(windows, feature = "interop")))]
        {
            Addr(mem::realloc_block(p.0, size, 16))
        }
    }

    #[op(rename(cil = "ole32!CoTaskMemAlloc"))]
    pub fn task_alloc(size: usize) -> Addr {
        Addr(mem::task::alloc(size))
    }

    #[op(rename(cil = "ole32!CoTaskMemRealloc"))]
    pub fn task_realloc(p: Addr, size: usize) -> Addr {
        Addr(mem::task::realloc(p.0, size))
    }

    #[op(rename(cil = "ole32!CoTaskMemFree"))]
    pub fn task_free(p: Addr) {
        mem::task::free(p.0);
    }

    #[op(rename(cil = "ucrtbase!_aligned_malloc"))]
    pub fn aligned_malloc(size: usize, align: usize) -> Addr {
        super::super::sys::sys::aligned_alloc(align, size)
    }

    #[op(rename(cil = "ucrtbase!_aligned_realloc"))]
    pub fn aligned_realloc(p: Addr, size: usize, align: usize) -> Addr {
        super::super::sys::sys::aligned_realloc(p, align, size)
    }

    #[op(rename(cil = "bcrypt!BCryptGenRandom"))]
    pub fn bcrypt_gen_random(_algorithm: isize, buf: Addr, len: u32, _flags: u32) -> i32 {
        // SAFETY: the caller passes `len` writable bytes.
        let out = unsafe { mem::bytes_mut(buf.0, len as usize) };
        match lumen_os::proc::entropy(out) {
            Ok(()) => 0,
            Err(_) => -1073741823,
        }
    }

    #[op(rename(cil = "ole32!CoCreateGuid"))]
    pub fn create_guid(guid: Addr) -> i32 {
        const E_POINTER: i32 = 0x8000_4003u32 as i32;
        const E_FAIL: i32 = 0x8000_4005u32 as i32;
        if guid.0 == 0 {
            return E_POINTER;
        }
        let mut bytes = [0u8; 16];
        if lumen_os::proc::entropy(&mut bytes).is_err() {
            return E_FAIL;
        }
        // GUID Data3 is a little-endian u16, Data4 is an array of bytes.
        // Set only the UUID v4 version and RFC variant bits.
        bytes[7] = (bytes[7] & 0x0f) | 0x40;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        // SAFETY: CoCreateGuid takes one writable GUID.
        unsafe { mem::write(guid.0, bytes) };
        0
    }
}

pub fn install(table: &mut crate::bind::Table) {
    crate::bind::install::<win::Module>(table);
    // The CRT and System.Native use the same ABI here. Only the aligned
    // allocation calls above need their size and alignment reordered.
    for (name, shared) in [
        ("ucrtbase!malloc", "libSystem.Native!SystemNative_Malloc"),
        ("ucrtbase!calloc", "libSystem.Native!SystemNative_Calloc"),
        ("ucrtbase!realloc", "libSystem.Native!SystemNative_Realloc"),
        ("ucrtbase!free", "libSystem.Native!SystemNative_Free"),
        ("ucrtbase!_aligned_free", "libSystem.Native!SystemNative_AlignedFree"),
    ] {
        table.insert(name, table[shared]);
    }
}
