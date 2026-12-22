//! `examples/native-addon` compiled with the C compiler of this machine and loaded by the CLI.
#![cfg(feature = "napi")]

use std::path::{Path, PathBuf};
use std::process::Command;

const EXPECTED: &str = "addon.version   => 1.0.0
addon.hello()   => world from native code
addon.add(2, 3) => 5
typeof add      => function
addon.add(1)    => threw: add(a, b) expects two numbers
";

fn example() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/native-addon")
}

/// Git Bash on Windows: the `bash` that Windows itself has starts WSL.
fn bash() -> Option<PathBuf> {
    if !cfg!(windows) {
        return Some("bash".into());
    }
    let git = std::env::split_paths(&std::env::var_os("PATH")?).find(|p| p.join("git.exe").is_file())?;
    git.ancestors().map(|p| p.join("bin/bash.exe")).find(|p| p.is_file())
}

/// Build the example's source, changed by `edit`, in a directory of its own. `None` without a compiler.
fn build(name: &str, edit: impl Fn(String) -> String) -> Option<PathBuf> {
    let tools: &[&str] = if cfg!(windows) { &["clang", "llvm-lib"] } else { &["cc"] };
    for tool in tools {
        let probe = if *tool == "llvm-lib" { "/?" } else { "--version" };
        if Command::new(tool).arg(probe).output().is_err() {
            eprintln!("skipped: {tool} is not on PATH");
            return None;
        }
    }
    let dir = std::env::temp_dir().join(format!("lumen-native-addon-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for file in ["build.sh", "main.js"] {
        std::fs::copy(example().join(file), dir.join(file)).unwrap();
    }
    let source = std::fs::read_to_string(example().join("addon.c")).unwrap().replace("\r\n", "\n");
    std::fs::write(dir.join("addon.c"), edit(source)).unwrap();
    let built = Command::new(bash()?).arg("build.sh").current_dir(&dir).output().expect("run build.sh");
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    Some(dir)
}

fn load(dir: &Path) -> (bool, String, String) {
    let child = Command::new(env!("CARGO_BIN_EXE_lumen-cli"))
        .arg(dir.join("main.js"))
        .env_remove("NODE_OPTIONS")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let run = lumen_os::child::output_timeout(child, std::time::Duration::from_secs(60)).unwrap();
    let text = |b: &[u8]| String::from_utf8_lossy(b).replace("\r\n", "\n");
    (run.status.success(), text(&run.stdout), text(&run.stderr))
}

#[test]
fn an_addon_finds_the_functions_of_the_executable() {
    let Some(dir) = build("works", |s| s) else { return };
    let (ok, out, err) = load(&dir);
    assert!(ok, "{err}");
    assert_eq!(out, EXPECTED, "{err}");
}

#[test]
fn an_addon_that_needs_an_unknown_function_is_refused_by_name() {
    let Some(dir) = build("missing", |s| {
        s.replace(
            "extern napi_status napi_throw_error(napi_env, const char *, const char *);",
            "extern napi_status napi_throw_error(napi_env, const char *, const char *);\nextern napi_status napi_from_the_future(napi_env);",
        )
        .replace("  napi_value fn, version;\n", "  napi_value fn, version;\n  napi_from_the_future(env);\n")
    }) else {
        return;
    };
    let (ok, out, err) = load(&dir);
    assert!(!ok && out.is_empty(), "{out}");
    assert!(err.contains("napi_from_the_future"), "{err}");
}
