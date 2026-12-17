//! Dispatch a command or a source file to one of the selected frontends.
//! No default language or hosted environment is linked by the dispatcher.

#[cfg(feature = "compile")]
mod aot;
#[cfg(feature = "compile")]
mod aot_config;
#[cfg(all(feature = "aot", feature = "js"))]
mod aot_runtime_plan;
#[cfg(feature = "transport")]
mod aot_transport;
#[cfg(feature = "aot")]
mod aot_vm;
#[cfg(feature = "js")]
mod dotenv;
#[cfg(feature = "js")]
mod js;
mod lang;
#[cfg(feature = "llvm")]
mod llvm;
#[cfg(feature = "js")]
mod options;
#[cfg(feature = "render")]
mod render;
#[cfg(feature = "js")]
mod typed;

#[cfg(all(not(target_arch = "wasm32"), not(feature = "system-allocator")))]
#[global_allocator]
static GLOBAL_ALLOC: lumen_common::fastalloc::ClassAlloc = lumen_common::fastalloc::ClassAlloc;

/// The interpreters and recursive parsers run on a thread with the main stack size.
fn main() {
    let code = lumen_os::thread::run_on_main_stack("lumen-main", || {
        let code = real_main();
        report();
        code
    });
    std::process::exit(code.unwrap_or(1));
}

fn report() {
    #[cfg(feature = "llvm")]
    llvm::report();
}

fn real_main() -> i32 {
    let all_args: Vec<String> = std::env::args().collect();
    #[cfg(feature = "aot")]
    match lumen_os::embedded::blob() {
        Ok(Some(blob)) => {
            if let Some(code) = aot_vm::run_embedded(blob, &all_args) {
                return code;
            }
            #[cfg(feature = "js")]
            return js::run_embedded(blob, &all_args);
            #[cfg(not(feature = "js"))]
            die(1, "lumen-cli: built without JavaScript support");
        }
        Ok(None) => {}
        Err(message) => die(1, &message),
    }
    if matches!(all_args.get(1).map(String::as_str), Some("dap" | "--dap")) {
        #[cfg(all(feature = "dap", any(feature = "py", feature = "luau")))]
        return dap_main(&all_args[2..]);
        #[cfg(not(all(feature = "dap", any(feature = "py", feature = "luau"))))]
        die(2, "lumen-cli: dap requires the dap feature with py or luau");
    }
    #[cfg(feature = "llvm")]
    let all_args = {
        let mut args = all_args;
        if let Err(message) = llvm::runtime_options(&mut args) {
            die(1, &message);
        }
        args
    };
    #[cfg(not(feature = "llvm"))]
    if matches!(
        all_args.get(1).map(String::as_str),
        Some("--llvm" | "--llvm-bitcode" | "--llvm-stats" | "--llvm-library")
    ) {
        die(2, "lumen-cli: built without LLVM support (enable the llvm feature)");
    }

    match lang::select(&all_args[1..]) {
        Ok(lang::Selection::Help(l)) => print!("{}", lang::help_text(l)),
        Ok(lang::Selection::Version) => println!("{}", lang::version_text(&full_version())),
        Ok(lang::Selection::Command { run, args }) => {
            return run(&args).unwrap_or_else(|message| die(1, &message));
        }
        #[cfg(feature = "js")]
        Ok(lang::Selection::Run { lang: lang::Lang::Js, args }) => {
            js::run(&all_args[0], args);
        }
        Ok(lang::Selection::Run { lang, args }) => return run_other(lang, &args),
        Err(message) => die(2, &format!("lumen-cli: {message}")),
    }
    0
}

/// `lumen-cli dap [--lang luau] [--tcp host:port]`: a Debug Adapter Protocol server on stdio (or
/// for one TCP client); see docs/debugging.md.
#[cfg(all(feature = "dap", any(feature = "py", feature = "luau")))]
fn dap_main(args: &[String]) -> i32 {
    let mut lang = if cfg!(feature = "luau") { "luau" } else { "py" }.to_owned();
    let mut tcp = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--lang" => lang = it.next().cloned().unwrap_or_default(),
            "--tcp" => tcp = it.next().cloned(),
            s if s.starts_with("--lang=") => lang = s["--lang=".len()..].to_string(),
            s if s.starts_with("--tcp=") => tcp = Some(s["--tcp=".len()..].to_string()),
            other => die(2, &format!("lumen-cli dap: unknown option '{other}'")),
        }
    }
    let r: std::io::Result<()> = match lang::Lang::parse(&lang) {
        #[cfg(feature = "luau")]
        Some(lang::Lang::Luau) => {
            let adapter = lumen_dap::luau::Luau::new();
            match &tcp {
                Some(addr) => lumen_dap::serve_tcp(adapter, addr),
                None => lumen_dap::serve_stdio(adapter),
            }
        }
        #[cfg(feature = "py")]
        Some(lang::Lang::Py) => {
            let adapter = lumen_dap::python::Python::new();
            match &tcp {
                Some(addr) => lumen_dap::serve_tcp(adapter, addr),
                None => lumen_dap::serve_stdio(adapter),
            }
        }
        _ => die(2, &format!("lumen-cli dap: no debug adapter for '{lang}' (luau, py)")),
    };
    match r {
        Ok(()) => 0,
        Err(e) => die(1, &format!("lumen-cli dap: {e}")),
    }
}

/// Each selected language owns its arguments and exit status.
fn run_other(lang: lang::Lang, args: &[String]) -> i32 {
    if let Err(message) = lang.require_enabled() {
        die(2, &format!("lumen-cli: {message}"));
    }
    #[cfg(feature = "llvm")]
    if lang != lang::Lang::Cil && lumen_vm::bytecode::jit::llvm::on_demand() {
        use lumen_vm::bytecode::jit::JitMode;
        JitMode::set_process_default(Some(JitMode::Eager));
    }
    match lang {
        #[cfg(feature = "py")]
        lang::Lang::Py => lumen_py::run_main(args),
        #[cfg(feature = "luau")]
        lang::Lang::Luau => lumen_luau::cli::run(args),
        #[cfg(feature = "gdscript")]
        lang::Lang::Gd => lumen_gdscript::cli::run(args),
        #[cfg(feature = "pascal")]
        lang::Lang::Pascal => lumen_pascal::cli::run(args),
        #[cfg(feature = "cil")]
        lang::Lang::Cil => lumen_cil::cli::run(args),
        #[allow(unreachable_patterns)]
        _ => {
            let _ = args;
            unreachable!("enabled frontend missing its CLI handler")
        }
    }
}

fn die(code: i32, message: &str) -> ! {
    #[cfg(feature = "js")]
    js::exit_if_timed_out();
    report();
    eprintln!("{message}");
    std::process::exit(code);
}

/// `0.1.2`, or `0.1.2-nightly (abc1234)` when the build set LUMEN_VERSION_SUFFIX (the nightly
/// workflow passes `-nightly (<short sha>)`).
fn full_version() -> String {
    format!(
        "{}{}",
        env!("CARGO_PKG_VERSION"),
        option_env!("LUMEN_VERSION_SUFFIX").unwrap_or("")
    )
}
