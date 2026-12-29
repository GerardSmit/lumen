//! `lumen-pascal`: run a Pascal Script file (see `lumen_pascal::cli`).

#[global_allocator]
static ALLOC: lumen_common::fastalloc::ClassAlloc = lumen_common::fastalloc::ClassAlloc;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = lumen_os::thread::run_on_main_stack("lumen-pascal", move || lumen_pascal::cli::run(&args));
    std::process::exit(code.unwrap_or(101));
}
