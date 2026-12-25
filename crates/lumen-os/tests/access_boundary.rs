//! Natives reach the machine through the `Access` of their runtime: files through a `Files`
//! parameter, everything else behind `needs(..)` (`docs/security.md`). Code that goes to the
//! operating system directly is listed here with what makes that safe.

use std::path::{Path, PathBuf};

const LANGUAGE_CRATES: &[&str] = &[
    "lumen-gdscript",
    "lumen-host",
    "lumen-js",
    "lumen-luau",
    "lumen-node",
    "lumen-pascal",
    "lumen-py",
    "lumen-runtime",
    "lumen-web",
];

/// Ways around an `Access`.
const DIRECT: &[&str] = &[
    "std::fs",
    "lumen_os::fs::follow_links",
    "File::open",
    "File::create",
    "OpenOptions::",
    "vfs::host",
    "OsFs",
    "Command::new",
    "TcpStream::connect",
    "TcpListener::bind",
    "UdpSocket::bind",
    "env::var",
    "env::set_var",
    "env::vars",
    "env::current_dir",
    "env::set_current_dir",
];

/// Files that may, and why.
const ALLOWED: &[(&str, &str)] = &[
    // What the command lines read themselves: the script and the modules next to it.
    ("lumen-gdscript/src/cli.rs", "command line"),
    ("lumen-js/src/bin/lumen.rs", "command line"),
    ("lumen-luau/src/cli.rs", "command line"),
    ("lumen-luau/src/main.rs", "command line"),
    ("lumen-pascal/src/cli.rs", "command line"),
    ("lumen-py/src/cli.rs", "command line"),
    // The host chooses the path, not the script.
    (
        "lumen-js/src/cpuprof.rs",
        "the profile the environment asks for",
    ),
    ("lumen-js/src/memstats.rs", "the process's own memory"),
    ("lumen-js/src/srctext.rs", "a source the embedder maps"),
    (
        "lumen-node/src/glue_dev.rs",
        "the glue of a development build",
    ),
    ("lumen-runtime/src/process_env.rs", "the time zone"),
    (
        "lumen-web/src/http_cache.rs",
        "the cache folder of the embedder",
    ),
    (
        "lumen-web/src/wasm/native.rs",
        "a dump the environment asks for",
    ),
    // Asks for the capability first.
    ("lumen-host/src/lib.rs", "`with_files` first"),
    ("lumen-host/src/sysfs.rs", "`with_files` first"),
    ("lumen-node/src/child.rs", "module needs(process)"),
    ("lumen-node/src/dns.rs", "module needs(net)"),
    ("lumen-node/src/ffi.rs", "module needs(native)"),
    ("lumen-node/src/lib.rs", "needs(system)"),
    ("lumen-node/src/net.rs", "needs(net)"),
    ("lumen-node/src/win_spawn.rs", "only called by child.rs"),
    (
        "lumen-py/src/builtins/testcapi/internal.rs",
        "module needs(native)",
    ),
    (
        "lumen-py/src/builtins/testcapi/memm.rs",
        "module needs(native)",
    ),
    (
        "lumen-py/src/frozen.rs",
        "the standard library of a development build",
    ),
    ("lumen-py/src/platform.rs", "`Platform::caps`"),
    ("lumen-runtime/src/process.rs", "`Caps::SYSTEM` first"),
    ("lumen-web/src/server.rs", "needs(net)"),
    ("lumen-web/src/sse.rs", "constructor needs(net)"),
    ("lumen-web/src/websocket.rs", "constructor needs(net)"),
];

fn crates() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf()
}

fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if name == "tests" || name.ends_with("tests.rs") || name.ends_with("_test.rs") {
            continue;
        }
        if path.is_dir() {
            sources(&path, out);
        } else if name.ends_with(".rs") {
            out.push(path);
        }
    }
}

/// The direct uses in the code of `text`, without comments and the test module at its end.
fn direct_uses(text: &str) -> Vec<(usize, String)> {
    let mut found = Vec::new();
    let mut lines = text.lines().enumerate().peekable();
    while let Some((n, line)) = lines.next() {
        let line = line.trim();
        if line.starts_with("#[cfg(test)]") || line.starts_with("#[cfg(all(test") {
            if lines.peek().is_some_and(|(_, next)| {
                next.trim().starts_with("mod ") && next.trim().ends_with('{')
            }) {
                break;
            }
        }
        // `LUMEN_*` variables configure the engine itself.
        if line.starts_with("//") || line.contains("\"LUMEN_") {
            continue;
        }
        if DIRECT.iter().any(|word| line.contains(word)) {
            found.push((n + 1, line.to_string()));
        }
    }
    found
}

#[test]
fn natives_reach_the_machine_through_their_access() {
    let root = crates();
    let mut wrong = Vec::new();
    let mut used = Vec::new();
    for name in LANGUAGE_CRATES {
        let mut files = Vec::new();
        sources(&root.join(name).join("src"), &mut files);
        files.sort();
        for file in files {
            let path = file
                .strip_prefix(&root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            let found = direct_uses(&std::fs::read_to_string(&file).unwrap());
            match ALLOWED.iter().find(|(allowed, _)| *allowed == path) {
                Some(_) if !found.is_empty() => used.push(path),
                Some(_) => wrong.push(format!("{path} no longer needs to be listed")),
                None => wrong.extend(found.iter().map(|(n, line)| format!("{path}:{n}: {line}"))),
            }
        }
    }
    for (allowed, _) in ALLOWED {
        if !used.iter().any(|path| path == allowed) && !root.join(allowed).exists() {
            wrong.push(format!("{allowed} does not exist"));
        }
    }
    assert!(
        wrong.is_empty(),
        "take a `Files` parameter or declare `needs(..)`, see docs/security.md:\n{}",
        wrong.join("\n")
    );
}
