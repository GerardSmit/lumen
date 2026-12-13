//! The command line, shared by the `lumen-cil` binary and the unified `lumen-cli` (`--lang cs`).
//!
//! `lumen-cil app.dll [args...]` runs the entry point (`static void Main()`, `Main(string[])`
//! or the `int`-returning forms) of an assembly built by the .NET SDK. The application directory
//! and the installed shared framework are the assembly search path.

use std::io::Write;
use std::path::Path;

use crate::metadata::Universe;
use crate::runtime::Runtime;

pub const USAGE: &str = "usage: lumen-cil app.dll [args...]";

/// Run the command line `args` (after the executable name) and return the exit status. The
/// caller provides a large stack (`lumen_os::thread::run_on_main_stack`).
pub fn run(args: &[String]) -> i32 {
    match args {
        [path, ..] if !path.starts_with('-') => {
            let mut rt = Runtime::new(Universe::new());
            let code = rt.run_assembly(Path::new(path));
            let _ = std::io::stdout().flush();
            code
        }
        _ => {
            eprintln!("{USAGE}");
            2
        }
    }
}
