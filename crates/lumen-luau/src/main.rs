//! `lumen-luau`: run a Luau script, as upstream's `luau` CLI does (see `lumen_luau::cli`).
//!
//! `lumen-luau --conformance script.luau` runs a conformance script with the host functions of
//! upstream's runner and prints `OK` when it returns `"OK"` (`tests/conformance.rs`), or `SKIP` for a
//! script upstream's runner skips in this configuration (native-only scripts with the JIT off).

mod host;

use lumen_luau::cli::{Command, Source};
use lumen_luau::{Runtime, Value};

#[global_allocator]
static ALLOC: lumen_common::fastalloc::ClassAlloc = lumen_common::fastalloc::ClassAlloc;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = lumen_os::thread::run_on_main_stack("lumen-luau", move || {
        match args.split_first() {
            Some((flag, rest)) if flag == "--conformance" => conformance(rest),
            _ => lumen_luau::cli::run(&args),
        }
    });
    std::process::exit(code.unwrap_or(101));
}

fn conformance(args: &[String]) -> i32 {
    let cmd = match lumen_luau::cli::parse_args(args) {
        Ok(c) => c,
        Err(msg) => {
            eprintln!("{msg}");
            return 2;
        }
    };
    let Command { source: Source::File(path), disasm, args, .. } = cmd else {
        eprintln!("--conformance needs a script\n{}", lumen_luau::cli::USAGE);
        return 2;
    };
    let src = match std::fs::read(&path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{path}: {e}");
            return 1;
        }
    };
    let file = std::path::Path::new(&path);
    let mut rt = Runtime::new();
    rt.access = lumen_os::access::Access::full();
    rt.script_dir = file.parent().map(|p| p.to_path_buf());
    let name = file.file_name().map_or(path.clone(), |n| n.to_string_lossy().into_owned());
    if !host::setup(&mut rt, &name) {
        println!("SKIP");
        return 0;
    }
    rt.sandbox();
    let chunk = format!("={name}");
    if disasm {
        return lumen_luau::cli::disasm(&rt, &src, &chunk);
    }
    let script_args: Vec<Value> = args.iter().map(Value::str).collect();
    let r = rt.load(&src, &chunk).and_then(|f| match chunk.as_str() {
        "=ndebug_upvalues.luau" => rt.run_main_with(f, &script_args, host::ndebug_upvalues_yield),
        "=debugger.luau" => rt.run_main_with(f, &script_args, host::dbg::on_break).and_then(|v| {
            host::dbg::done().map_err(|m| lumen_luau::error::LuauError::thrown(Value::str(m)))?;
            Ok(v)
        }),
        _ => rt.run_main(f, &script_args),
    });
    match r {
        Ok(vals) => match vals.first() {
            Some(Value::Str(s)) if s.as_bytes() == b"OK" => {
                println!("OK");
                0
            }
            v => {
                eprintln!("returned {:?} instead of \"OK\"", v.cloned().unwrap_or_default());
                1
            }
        },
        Err(e) => lumen_luau::cli::finish(&rt, Err(e)),
    }
}
