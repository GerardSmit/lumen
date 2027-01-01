//! Native macOS relocatable linking. LLVM handles cross compilation and
//! remains the fallback if the host has no compatible command-line tools.
use std::fs;
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::process::Command;

#[cfg(feature = "llvm-stream-macho")]
const ALLOCATOR: [(&str, &str); 3] = [
    ("MallocSpaceEfficient", "1"), ("MallocMediumZone", "0"), ("MallocMaxMagazines", "6"),
];

#[cfg(feature = "llvm-stream-macho")]
fn has_allocator_policy(mut set: impl FnMut(&str) -> bool) -> bool {
    ALLOCATOR.iter().any(|&(key, _)| set(key))
}

/// LLVM allocates in the system heap. libmalloc reads its settings at
/// process startup, so replace the CLI once before opening the input.
/// An explicit setting wins and also prevents a second restart.
#[cfg(feature = "llvm-stream-macho")]
pub(super) fn configure_allocator() -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    if has_allocator_policy(|key| std::env::var_os(key).is_some()) { return Ok(()); }
    let executable = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut args = std::env::args_os();
    let mut cmd = Command::new(executable);
    if let Some(name) = args.next() { cmd.arg0(name); }
    let err = cmd.args(args).envs(ALLOCATOR).exec();
    Err(format!("cannot restart the native compiler: {err}"))
}

struct Workspace {
    dir: PathBuf,
    parts: usize,
}

impl Drop for Workspace {
    fn drop(&mut self) {
        // Only the numbered inputs and the single output belong to this job.
        for n in 0..self.parts {
            let _ = fs::remove_file(self.dir.join(format!("{n}.o")));
        }
        let _ = fs::remove_file(self.dir.join("joined.o"));
        let _ = fs::remove_dir(&self.dir);
    }
}

fn join(parts: &[Vec<u8>]) -> io::Result<Vec<u8>> {
    let dir = std::env::temp_dir().join(format!("lumen-{}", lumen_os::fs::unique_name()));
    fs::DirBuilder::new().mode(0o700).create(&dir)?;
    let job = Workspace { dir, parts: parts.len() };
    let mut ld = Command::new("/usr/bin/ld");
    // Omit -keep_private_externs so symbols shared between parts become local.
    ld.current_dir(&job.dir).args(["-r", "-o", "joined.o"]);
    for (n, bytes) in parts.iter().enumerate() {
        let name = format!("{n}.o");
        fs::write(job.dir.join(&name), bytes)?;
        ld.arg(name);
    }
    let output = ld.output()?;
    if !output.status.success() {
        return Err(io::Error::other(String::from_utf8_lossy(&output.stderr).into_owned()));
    }
    fs::read(job.dir.join("joined.o"))
}

pub(super) fn link(parts: &[Vec<u8>]) -> Result<Vec<u8>, String> {
    let result = join(parts);
    if std::env::var_os("LUMEN_OPT_STATS").is_some() {
        match &result {
            Ok(_) => eprintln!("[native] linked {} object parts", parts.len()),
            Err(e) => eprintln!("[native] native partial link unavailable ({e}), joining bitcode"),
        }
    }
    result.map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    #[cfg(feature = "llvm-stream-macho")]
    #[test]
    fn one_explicit_allocator_setting_prevents_restart() {
        assert!(!super::has_allocator_policy(|_| false));
        for (key, _) in super::ALLOCATOR {
            assert!(super::has_allocator_policy(|candidate| key == candidate));
        }
    }

    #[test]
    fn invalid_part_is_not_a_successful_link() {
        assert!(super::link(&[b"invalid object".to_vec()]).is_err());
    }
}
