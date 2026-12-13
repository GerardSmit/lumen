//! Which framework the runtime loads: the installed shared framework, a pinned framework
//! directory, or the ILLink-trimmed one built for the web.
//!
//! CoreLib is loaded unmodified in every case; only the directory differs. The trimmed framework is
//! the subset of the shared framework that Ember's scripts and the fixed allowed-API profile
//! (collections, LINQ, text, numerics, `Math`, `Span`, `Task`) reach, produced by
//! `scripts/cil-trim-framework.ps1`. A method outside that profile is absent from it and a call to
//! it fails with a missing-method error naming the method.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const CORELIB: &str = "System.Private.CoreLib";

/// Environment variable naming a framework directory (the pinned Unix image, a trimmed build, ...).
pub const ENV_DIR: &str = "LUMEN_CIL_FRAMEWORK";
/// Environment variable naming the trimmed framework directory for `--trimmed`.
pub const ENV_TRIMMED: &str = "LUMEN_CIL_TRIMMED_FRAMEWORK";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FrameworkSource {
    /// `<dotnet root>/shared/Microsoft.NETCore.App/<version>`, the version following the app's
    /// `runtimeconfig.json`.
    Installed,
    /// This directory, holding `System.Private.CoreLib.dll` and its siblings.
    Dir(PathBuf),
    /// The trimmed framework (see the module docs).
    Trimmed,
}

static SELECTED: Mutex<Option<FrameworkSource>> = Mutex::new(None);

/// Choose the framework for the next assembly this process runs.
pub fn select(source: FrameworkSource) {
    *SELECTED.lock().unwrap() = Some(source);
}

pub fn selected() -> FrameworkSource {
    SELECTED.lock().unwrap().clone().unwrap_or(FrameworkSource::Installed)
}

/// Where the trimmed framework is built to by default: `target/cil-framework-trimmed` of the
/// workspace, unless `LUMEN_CIL_TRIMMED_FRAMEWORK` says otherwise.
pub fn default_trimmed_dir() -> PathBuf {
    if let Some(d) = std::env::var_os(ENV_TRIMMED) {
        return PathBuf::from(d);
    }
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/cil-framework-trimmed")
}

/// The directory to search for framework assemblies when running `main`, if any.
pub fn locate(main: &Path) -> Option<PathBuf> {
    let dir = match selected() {
        FrameworkSource::Dir(d) => Some(d),
        FrameworkSource::Trimmed => Some(default_trimmed_dir()),
        FrameworkSource::Installed => std::env::var_os(ENV_DIR).map(PathBuf::from).or_else(|| crate::metadata::installed_framework_dir(main)),
    };
    dir.filter(|d| has_corelib(d))
}

/// Whether `dir` holds a loadable CoreLib.
pub fn has_corelib(dir: &Path) -> bool {
    dir.join(format!("{CORELIB}.dll")).is_file()
}

/// The assemblies the trimmed framework keeps: the closure the allowed-API profile reaches.
pub const TRIMMED_ASSEMBLIES: &[&str] = &[
    "System.Private.CoreLib",
    "System.Runtime",
    "System.Collections",
    "System.Linq",
    "System.Memory",
    "System.Runtime.InteropServices",
    "System.Console",
    "System.Text.Encoding.Extensions",
    "System.Threading",
    "System.Numerics.Vectors",
    "System.Runtime.Numerics",
    "System.Diagnostics.StackTrace",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_directory_needs_a_corelib() {
        select(FrameworkSource::Dir(std::env::temp_dir().join("lumen-no-such-framework")));
        assert_eq!(locate(Path::new("app.dll")), None);
        select(FrameworkSource::Installed);
    }
}
