//! `require` reads only what `Runtime::access` allows.

use std::sync::Arc;

use lumen_luau::{Runtime, Value};
use lumen_os::access::Access;
use lumen_os::vfs::{FileSystem, MemFs, OsFs, Restricted};

fn run(rt: &mut Runtime, src: &str) -> Result<String, String> {
    let f = rt
        .load(src.as_bytes(), "=access")
        .map_err(|e| e.message())?;
    let out = rt.run_main(f, &[]).map_err(|e| e.message())?;
    match out.first() {
        Some(Value::Str(s)) => Ok(String::from_utf8_lossy(s.as_bytes()).into_owned()),
        v => Err(format!("{v:?}")),
    }
}

#[test]
fn require_reads_the_runtimes_files() {
    let mut rt = Runtime::new();
    rt.script_dir = Some("/app".into());
    assert!(run(&mut rt, "return require('m')").is_err());

    let mem = MemFs::new();
    let module = b"return 'from memory'".to_vec();
    mem.insert("/app/m.luau", module, 0o644, 0o755);
    rt.access = Access::none().with_files(Arc::new(mem));
    assert_eq!(run(&mut rt, "return require('m')").unwrap(), "from memory");
}

#[test]
fn require_stays_in_the_folder() {
    let dir = OsFs
        .mkdtemp(&std::env::temp_dir().join("lumen-luau-").to_string_lossy())
        .unwrap();
    let root = std::path::Path::new(&dir);
    std::fs::create_dir(root.join("app")).unwrap();
    std::fs::write(root.join("app/m.luau"), "return 'inside'").unwrap();
    std::fs::write(root.join("secret.luau"), "return 'outside'").unwrap();
    let app = root.join("app").to_string_lossy().into_owned();
    let mut rt = Runtime::new();
    rt.script_dir = Some(root.join("app"));
    rt.access =
        Access::none().with_files(Arc::new(Restricted::folder(Arc::new(OsFs), &app).unwrap()));
    let inside = run(&mut rt, "return require('m')");
    let outside = run(&mut rt, "return require('../secret')");
    rt.access = Access::full();
    let full = run(&mut rt, "return require('../secret')");
    for f in ["app/m.luau", "secret.luau"] {
        std::fs::remove_file(root.join(f)).unwrap();
    }
    std::fs::remove_dir(root.join("app")).unwrap();
    std::fs::remove_dir(root).unwrap();
    assert_eq!(inside.unwrap(), "inside");
    assert!(outside.is_err(), "{outside:?}");
    assert_eq!(full.unwrap(), "outside");
}

#[test]
fn globals_are_removed_before_the_sandbox() {
    const SEEN: &str = "return type(loadstring) .. ' ' .. type(print)";

    let mut rt = Runtime::new();
    rt.set_global("loadstring", Value::Nil);
    rt.sandbox();
    assert_eq!(run(&mut rt, SEEN).unwrap(), "nil function");
    assert!(matches!(rt.get_global("loadstring"), Value::Nil));
    assert!(matches!(rt.get_global("print"), Value::Function(_)));

    let mut late = Runtime::new();
    late.sandbox();
    late.set_global("loadstring", Value::Nil);
    assert_eq!(run(&mut late, SEEN).unwrap(), "function function");
}
