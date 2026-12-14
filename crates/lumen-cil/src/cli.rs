//! The command line, shared by the `lumen-cil` binary and the unified `lumen-cli` (`--lang cs`).
//!
//! `lumen-cil app.dll [args...]` runs the entry point (`static void Main()`, `Main(string[])`
//! or the `int`-returning forms) of an assembly built by the .NET SDK. The application directory
//! and the installed shared framework are the assembly search path. `--timeout=MS` (or
//! `LUMEN_TIMEOUT_MS`) stops the program after `MS` milliseconds, exiting with status 124.

use std::io::Write;
use std::path::Path;

use lumen_common::limits::InterruptHandle;
use lumen_os::sched::Watchdog;

use crate::corelib::framework::{self, FrameworkSource};
use crate::metadata::Universe;
use crate::runtime::Runtime;

pub const USAGE: &str = "usage: lumen-cil [--framework DIR | --trimmed] [--timeout=MS] app.dll [args...]\n       lumen-cil --icalls [FRAMEWORK_DIR]   (list the framework\x27s internal calls and which have natives)";

/// Run the command line `args` (after the executable name) and return the exit status. The
/// caller provides a large stack (`lumen_os::thread::run_on_main_stack`).
pub fn run(args: &[String]) -> i32 {
    run_with(args, None)
}

fn run_with(args: &[String], timeout_ms: Option<u64>) -> i32 {
    match args {
        [flag, dir, rest @ ..] if flag == "--framework" => {
            framework::select(FrameworkSource::Dir(dir.into()));
            run_with(rest, timeout_ms)
        }
        [flag, rest @ ..] if flag == "--trimmed" => {
            framework::select(FrameworkSource::Trimmed);
            run_with(rest, timeout_ms)
        }
        [flag, rest @ ..] if flag.starts_with("--timeout=") => match Watchdog::parse_option(flag).transpose() {
            Ok(ms) => run_with(rest, ms),
            Err(e) => {
                eprintln!("{e}\n{USAGE}");
                2
            }
        },
        [path, ..] if !path.starts_with('-') => {
            let mut rt = Runtime::new(Universe::new());
            rt.args = args[1..].to_vec();
            let watchdog = Watchdog::limit_ms(timeout_ms).map(|ms| {
                let handle = InterruptHandle::new();
                rt.set_interrupt(handle.clone());
                Watchdog::start(handle, ms)
            });
            let code = rt.run_assembly(Path::new(path));
            let _ = std::io::stdout().flush();
            watchdog.as_ref().and_then(|w| w.report("lumen-cil")).unwrap_or(code)
        }
        [flag, rest @ ..] if flag == "--icalls" => list_icalls(rest.first().map(Path::new)),
        _ => {
            eprintln!("{USAGE}");
            2
        }
    }
}

/// Print each internal call of `System.Private.CoreLib` (of `dir`, else the installed framework)
/// as `ok` or `MISSING`, then the totals.
fn list_icalls(dir: Option<&Path>) -> i32 {
    if let Some(d) = dir {
        framework::select(FrameworkSource::Dir(d.into()));
    }
    let mut universe = Universe::new();
    universe.configure_for(Path::new("app.dll"));
    let Some(asm) = universe.assembly_named(framework::CORELIB) else {
        eprintln!("lumen-cil: {} was not found in the framework search path", framework::CORELIB);
        return 1;
    };
    let mut rt = Runtime::new(universe);
    let list = crate::corelib::natives::report(&mut rt, asm);
    let done = list.iter().filter(|s| s.implemented).count();
    for s in &list {
        println!("{} {}", if s.implemented { "ok     " } else { "MISSING" }, s.key);
    }
    println!("{done} of {} internal calls have a native", list.len());
    0
}