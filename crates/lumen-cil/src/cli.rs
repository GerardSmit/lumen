//! The command line, shared by the `lumen-cil` binary and the unified `lumen-cli` (`--lang cs`).
//!
//! `lumen-cil app.dll [args...]` runs the entry point (`static void Main()`, `Main(string[])`
//! or the `int`-returning forms) of an assembly built by the .NET SDK. The application directory
//! and the installed shared framework are the assembly search path.

use std::io::Write;
use std::path::Path;

use crate::corelib::framework::{self, FrameworkSource};
use crate::metadata::Universe;
use crate::runtime::Runtime;

pub const USAGE: &str = "usage: lumen-cil [--framework DIR | --trimmed] app.dll [args...]\n       lumen-cil --icalls [FRAMEWORK_DIR]   (list the framework\x27s internal calls and which have natives)";

/// Run the command line `args` (after the executable name) and return the exit status. The
/// caller provides a large stack (`lumen_os::thread::run_on_main_stack`).
pub fn run(args: &[String]) -> i32 {
    match args {
        [flag, dir, rest @ ..] if flag == "--framework" => {
            framework::select(FrameworkSource::Dir(dir.into()));
            run(rest)
        }
        [flag, rest @ ..] if flag == "--trimmed" => {
            framework::select(FrameworkSource::Trimmed);
            run(rest)
        }
        [path, ..] if !path.starts_with('-') => {
            let mut rt = Runtime::new(Universe::new());
            let code = rt.run_assembly(Path::new(path));
            let _ = std::io::stdout().flush();
            code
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