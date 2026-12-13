//! `lumen-cil`: run a .NET assembly (see `lumen_cil::cli`).

fn main() {
    lumen_cil::crash::install();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = lumen_os::thread::run_on_main_stack("lumen-cil", move || lumen_cil::cli::run(&args));
    std::process::exit(code.unwrap_or(101));
}
