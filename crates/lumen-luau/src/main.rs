//! `lumen-luau`: run a Luau script, as upstream's `luau` CLI does.
//!
//! `lumen-luau script.luau [args...]`: the script's `...` are the arguments (strings); an error
//! prints the message and the stack trace to stderr and exits with status 1.
//!
//! `lumen-luau --disasm script.luau` prints the compiled bytecode.
//!
//! `lumen-luau --conformance script.luau` runs a conformance script with the host functions of
//! upstream's runner and prints `OK` when it returns `"OK"` (`tests/conformance.rs`), or `SKIP` for a
//! script upstream's runner skips in this configuration (native-only scripts with the JIT off).

mod host;

use lumen_luau::{Runtime, Value};

/// Deep recursion in Luau nests native frames (metamethods, natives calling functions, coroutine
/// resumes, the parser), up to the counted limits; a debug build's frames need more than the
/// default main-thread stack for them.
fn main() {
    let worker = std::thread::Builder::new()
        .name("lumen-luau".to_string())
        .stack_size(lumen_common::stack::MAIN_THREAD_STACK_SIZE)
        .spawn(real_main)
        .expect("spawn main thread");
    if worker.join().is_err() {
        std::process::exit(101);
    }
}

fn real_main() {
    let mut args = std::env::args().skip(1).peekable();
    let conformance = args.peek().is_some_and(|a| a == "--conformance");
    if conformance {
        args.next();
    }
    let disasm = args.peek().is_some_and(|a| a == "--disasm");
    if disasm {
        args.next();
    }
    let Some(path) = args.next() else {
        eprintln!("usage: lumen-luau [--conformance | --disasm] script.luau [args...]");
        std::process::exit(2);
    };
    let src = match std::fs::read(&path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{path}: {e}");
            std::process::exit(1);
        }
    };
    let file = std::path::Path::new(&path);
    let mut rt = Runtime::new();
    rt.script_dir = file.parent().map(|p| p.to_path_buf());
    let chunk = if conformance {
        let name = file.file_name().map_or(path.clone(), |n| n.to_string_lossy().into_owned());
        if !host::setup(&mut rt, &name) {
            println!("SKIP");
            return;
        }
        rt.sandbox();
        format!("={name}")
    } else {
        format!("@{path}")
    };
    if disasm {
        match lumen_luau::parser::parse(&src, &chunk) {
            Ok(body) => match lumen_luau::compile::compile_with::<Runtime>(&body, &chunk, &rt.compile_opts) {
                Ok(p) => print_protos(&p),
                Err(e) => eprintln!("{}: {}", e.line, e.msg),
            },
            Err(e) => eprintln!("{}: {}", e.line, e.msg),
        }
        return;
    }
    let script_args: Vec<Value> = args.map(Value::str).collect();
    let r = rt.load(&src, &chunk).and_then(|f| match host_yield(conformance, &chunk) {
        Some(cb) => rt.run_main_with(f, &script_args, cb),
        None => rt.run_main(f, &script_args),
    });
    match r {
        Ok(vals) if conformance => match vals.first() {
            Some(Value::Str(s)) if s.as_bytes() == b"OK" => println!("OK"),
            v => {
                eprintln!("returned {:?} instead of \"OK\"", v.cloned().unwrap_or_default());
                std::process::exit(1);
            }
        },
        Ok(_) => {}
        Err(e) => {
            let mut msg = e.message();
            msg += "\nstacktrace:\n";
            for line in &rt.trace {
                msg += line;
                msg.push('\n');
            }
            eprint!("{msg}");
            std::process::exit(1);
        }
    }
}

/// `--disasm`: the bytecode of `p` and its nested functions.
fn print_protos(p: &lumen_vm::bytecode::Proto<Runtime>) {
    println!("function {} ({}:{})", p.name, p.data.src, p.data.line);
    print!("{}", p.disassemble());
    for c in p.protos.iter() {
        print_protos(c);
    }
}

/// The yield callback upstream's runner passes for a conformance script, if any.
fn host_yield(conformance: bool, chunk: &str) -> Option<fn(&mut Runtime) -> lumen_luau::LResult<()>> {
    if !conformance {
        return None;
    }
    match chunk {
        "=ndebug_upvalues.luau" => Some(host::ndebug_upvalues_yield),
        _ => None,
    }
}
