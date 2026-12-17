//! Static runtime entry for linker-produced standalone apps. The data object
//! supplies immutable blob boundary symbols around a precompiled bytecode bundle.

use std::ffi::c_char;
#[cfg(feature = "node")]
use std::ffi::CStr;

unsafe extern "C" {
    static lumen_aot_blob_start: u8;
    static lumen_aot_blob_end: u8;
}

/// C runtime startup owns the argument buffers until this function returns.
///
/// # Safety
/// `argv` must contain `argc` valid NUL-terminated C strings. The linked object
/// must supply a contiguous immutable blob between its start/end symbols.
#[no_mangle]
pub unsafe extern "C" fn main(argc: i32, argv: *const *const c_char) -> i32 {
    if argc < 0 || (argc > 0 && argv.is_null()) {
        eprintln!("invalid standalone process arguments");
        return 1;
    }
    #[cfg(feature = "node")]
    let mut args = Vec::with_capacity(argc as usize);
    for index in 0..argc as usize {
        // SAFETY: argc/argv are checked above and supplied by the C runtime.
        let pointer = unsafe { *argv.add(index) };
        if pointer.is_null() {
            eprintln!("invalid standalone process argument");
            return 1;
        }
        #[cfg(feature = "node")]
        args.push(
            unsafe { CStr::from_ptr(pointer) }
                .to_string_lossy()
                .into_owned(),
        );
    }
    let worker = std::thread::Builder::new()
        .name("lumen-main".into())
        .stack_size(256 * 1024 * 1024)
        .spawn(move || {
            run(
                #[cfg(feature = "node")]
                args,
            )
        });
    match worker.and_then(|worker| {
        worker
            .join()
            .map_err(|_| std::io::Error::other("standalone runtime panicked"))
    }) {
        Ok(Ok(status)) => status,
        Ok(Err(message)) => {
            eprintln!("{message}");
            1
        }
        Err(error) => {
            eprintln!("{error}");
            1
        }
    }
}

fn run(#[cfg(feature = "node")] args: Vec<String>) -> Result<i32, String> {
    let start = std::ptr::addr_of!(lumen_aot_blob_start);
    let end = std::ptr::addr_of!(lumen_aot_blob_end);
    let length = (end as usize)
        .checked_sub(start as usize)
        .filter(|length| *length > 0)
        .ok_or("invalid standalone blob boundaries")?;
    // SAFETY: the linked data object's named section is immutable for process lifetime.
    let blob = unsafe { std::slice::from_raw_parts(start, length) };
    let mut runtime = lumen_runtime::Runtime::new();
    runtime.install_embedded_assets(blob)?;
    #[cfg(feature = "node")]
    runtime.set_process_args(
        args.first().map_or("<embedded>", String::as_str),
        &[],
        &args,
    );
    runtime.run_precompiled(&lumen_js::Precompiled::from_static(blob))?;
    runtime.run_to_completion();
    Ok(runtime.finish_process())
}
