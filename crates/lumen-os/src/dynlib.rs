//! Runtime loading of shared libraries through the OS dynamic linker (unix `dlopen`, Windows
//! `LoadLibraryExW`), and the process-wide handle on the system OpenSSL that every Lumen crate
//! shares (`lumen-tls` for TLS, `lumen-crypto` for the asymmetric and bignum operations). Nothing
//! here links against OpenSSL; when it cannot be loaded the callers fall back to their pure-Rust
//! implementations.
//!
//! [`DynLib`] is the raw handle (Node addons, bun:ffi, C# P/Invoke); [`Library`] adds typed symbol
//! lookup and candidate lists on top of it. Targets without a dynamic linker (wasm) fail every
//! `open`.

use std::os::raw::{c_int, c_void};
use std::sync::OnceLock;

pub use imp::DynLib;

/// The platform's file name for library `name` (`libfoo.so`, `libfoo.dylib`, `foo.dll`).
pub fn platform_file_name(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.dll")
    } else if cfg!(any(target_os = "macos", target_os = "ios")) {
        format!("lib{name}.dylib")
    } else {
        format!("lib{name}.so")
    }
}

#[cfg(unix)]
mod imp {
    use std::ffi::{CStr, CString};
    use std::os::raw::{c_char, c_int, c_void};

    extern "C" {
        fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
        fn dlclose(handle: *mut c_void) -> c_int;
        fn dlerror() -> *mut c_char;
    }

    /// `RTLD_NOW` (2 on macOS and Linux): resolve every undefined symbol before `dlopen` returns,
    /// so a library referencing a missing symbol fails at load instead of deep inside a call.
    const RTLD_NOW: c_int = 2;

    /// An open handle to a dynamic library; `dlclose`s on drop.
    pub struct DynLib {
        handle: *mut c_void,
    }

    impl DynLib {
        /// `dlopen` a library by path or bare file name (searched on the system library path).
        pub fn open(path: &str) -> Result<DynLib, String> {
            let c = CString::new(path).map_err(|_| "library path contains a NUL byte".to_string())?;
            // Clear stale error state so the `dlerror()` below reflects only this call.
            unsafe { dlerror() };
            let handle = unsafe { dlopen(c.as_ptr(), RTLD_NOW) };
            if handle.is_null() {
                return Err(last_error().unwrap_or_else(|| format!("dlopen failed for '{path}'")));
            }
            Ok(DynLib { handle })
        }

        /// The address of symbol `name`, `None` when absent. A symbol may resolve to a null
        /// address, so a null result is told apart from "not found" through `dlerror()`.
        pub fn symbol(&self, name: &str) -> Option<*mut c_void> {
            let c = CString::new(name).ok()?;
            unsafe { dlerror() };
            let sym = unsafe { dlsym(self.handle, c.as_ptr()) };
            if sym.is_null() && last_error().is_some() {
                return None;
            }
            Some(sym)
        }
    }

    impl Drop for DynLib {
        fn drop(&mut self) {
            unsafe { dlclose(self.handle) };
        }
    }

    fn last_error() -> Option<String> {
        let e = unsafe { dlerror() };
        if e.is_null() {
            return None;
        }
        Some(unsafe { CStr::from_ptr(e) }.to_string_lossy().into_owned())
    }
}

#[cfg(windows)]
mod imp {
    use std::ffi::CString;
    use std::os::raw::{c_char, c_void};

    #[link(name = "kernel32")]
    extern "system" {
        fn LoadLibraryExW(lp_lib_file_name: *const u16, h_file: *mut c_void, flags: u32) -> *mut c_void;
        fn GetProcAddress(h_module: *mut c_void, lp_proc_name: *const c_char) -> *mut c_void;
        fn FreeLibrary(h_module: *mut c_void) -> i32;
        fn GetLastError() -> u32;
    }

    /// Dependencies of a library opened by full path are searched next to it first.
    const LOAD_WITH_ALTERED_SEARCH_PATH: u32 = 0x8;

    /// An open handle (`HMODULE`) to a dynamic library; `FreeLibrary`s on drop.
    pub struct DynLib {
        handle: *mut c_void,
    }

    impl DynLib {
        /// Load a DLL by path or bare file name (searched on the standard DLL search path).
        pub fn open(path: &str) -> Result<DynLib, String> {
            if path.contains('\0') {
                return Err("library path contains a NUL byte".to_string());
            }
            let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
            let flags = if std::path::Path::new(path).is_absolute() { LOAD_WITH_ALTERED_SEARCH_PATH } else { 0 };
            let handle = unsafe { LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), flags) };
            if handle.is_null() {
                let code = unsafe { GetLastError() };
                return Err(format!("LoadLibrary failed for '{path}' (error {code})"));
            }
            Ok(DynLib { handle })
        }

        /// The address of export `name`; Windows never resolves an export to null, so null means
        /// "not found".
        pub fn symbol(&self, name: &str) -> Option<*mut c_void> {
            let c = CString::new(name).ok()?;
            let sym = unsafe { GetProcAddress(self.handle, c.as_ptr()) };
            if sym.is_null() {
                return None;
            }
            Some(sym)
        }
    }

    impl Drop for DynLib {
        fn drop(&mut self) {
            unsafe { FreeLibrary(self.handle) };
        }
    }
}

#[cfg(not(any(unix, windows)))]
mod imp {
    use std::os::raw::c_void;

    /// No dynamic linker on this target: every `open` fails.
    pub struct DynLib {
        _private: (),
    }

    impl DynLib {
        pub fn open(path: &str) -> Result<DynLib, String> {
            Err(format!("cannot load '{path}': dynamic libraries are not supported on this target"))
        }

        pub fn symbol(&self, _name: &str) -> Option<*mut c_void> {
            None
        }
    }
}

/// A library with typed symbol lookup. Handles obtained from [`openssl_crypto`] /
/// [`openssl_ssl`] live for the whole process; a `Library` opened directly closes itself on drop.
pub struct Library {
    lib: DynLib,
}

unsafe impl Send for Library {}
unsafe impl Sync for Library {}

impl Library {
    /// Opens the first of `paths` that loads; `what` names the library in the error.
    pub fn open_candidates(what: &str, paths: &[&str]) -> Result<Self, String> {
        let mut errors = Vec::new();
        for path in paths {
            match Self::open(path) {
                Ok(lib) => return Ok(lib),
                Err(error) => errors.push(error),
            }
        }
        Err(format!("no compatible {what} library found: {}", errors.join("; ")))
    }

    pub fn open(path: &str) -> Result<Self, String> {
        DynLib::open(path).map(|lib| Self { lib })
    }

    /// The raw handle.
    pub fn raw(&self) -> &DynLib {
        &self.lib
    }

    /// The symbol `name` as a function pointer (or other `Copy` pointer-sized value) of type `T`.
    ///
    /// # Safety
    /// `T` must be the symbol's real type.
    pub unsafe fn function<T: Copy>(&self, name: &str) -> Result<T, String> {
        match self.lib.symbol(name) {
            Some(symbol) if !symbol.is_null() => Ok(std::mem::transmute_copy(&symbol)),
            _ => Err(format!("missing symbol {name}")),
        }
    }
}

fn ssl_candidates() -> &'static [&'static str] {
    #[cfg(target_os = "macos")]
    {
        &["/opt/homebrew/lib/libssl.3.dylib", "/usr/local/lib/libssl.3.dylib", "libssl.3.dylib"]
    }
    #[cfg(target_os = "linux")]
    {
        &["libssl.so.3", "libssl.so"]
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        &[]
    }
}

fn crypto_candidates() -> &'static [&'static str] {
    #[cfg(target_os = "macos")]
    {
        &["/opt/homebrew/lib/libcrypto.3.dylib", "/usr/local/lib/libcrypto.3.dylib", "libcrypto.3.dylib"]
    }
    #[cfg(target_os = "linux")]
    {
        &["libcrypto.so.3", "libcrypto.so"]
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        &[]
    }
}

/// The system `libcrypto` (OpenSSL 3), loaded once for the process.
pub fn openssl_crypto() -> Result<&'static Library, &'static str> {
    static CRYPTO: OnceLock<Result<Library, String>> = OnceLock::new();
    CRYPTO.get_or_init(|| Library::open_candidates("OpenSSL", crypto_candidates())).as_ref().map_err(String::as_str)
}

/// The system `libssl` (OpenSSL 3), loaded and initialised once for the process; its `libcrypto`
/// is the one [`openssl_crypto`] returns.
pub fn openssl_ssl() -> Result<&'static Library, &'static str> {
    static SSL: OnceLock<Result<Library, String>> = OnceLock::new();
    SSL.get_or_init(|| {
        openssl_crypto().map_err(str::to_string)?;
        let ssl = Library::open_candidates("OpenSSL", ssl_candidates())?;
        unsafe {
            let init: unsafe extern "C" fn(u64, *const c_void) -> c_int = ssl.function("OPENSSL_init_ssl")?;
            if init(0, std::ptr::null()) != 1 {
                return Err("OPENSSL_init_ssl failed".into());
            }
        }
        Ok(ssl)
    })
    .as_ref()
    .map_err(String::as_str)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(any(unix, windows))]
    fn system_library() -> (&'static str, &'static str) {
        #[cfg(target_os = "macos")]
        return ("/usr/lib/libSystem.B.dylib", "malloc");
        #[cfg(all(unix, not(target_os = "macos")))]
        return ("libc.so.6", "malloc");
        #[cfg(windows)]
        return ("kernel32.dll", "GetProcAddress");
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn opens_system_lib_and_resolves_symbols() {
        let (path, sym) = system_library();
        let lib = DynLib::open(path).expect("open system library");
        assert!(lib.symbol(sym).is_some(), "{sym} should resolve");
        assert!(lib.symbol("__lumen_no_such_symbol__").is_none(), "bogus symbol must miss");
        let typed = Library::open(path).expect("open system library");
        assert!(unsafe { typed.function::<*const c_void>(sym) }.is_ok());
        assert!(unsafe { typed.function::<*const c_void>("__lumen_no_such_symbol__") }.is_err());
    }

    #[test]
    fn missing_library_errors() {
        assert!(DynLib::open("/no/such/library.that-does-not-exist").is_err());
    }

    #[test]
    fn platform_names() {
        let n = platform_file_name("steam_api64");
        assert!(n.contains("steam_api64"));
        if cfg!(windows) {
            assert_eq!(n, "steam_api64.dll");
        }
    }
}
