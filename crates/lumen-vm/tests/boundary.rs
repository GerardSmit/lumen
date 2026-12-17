//! Keeps languages out of the shared compiler, and the shared compiler's internals out of languages.
//! The rules are in `docs/lumen-ir.md`.
use std::path::{Path, PathBuf};

/// Everything that handles a compiled program after its frontend.
const SHARED: &[&str] = &[
    "lumen-vm/src/ir",
    "lumen-vm/src/bytecode/jit/llvm/dynamic",
    "lumen-vm/src/bytecode/jit/llvm/dynamic.rs",
    "lumen-vm/src/managed/dynamic",
    "lumen-vm/src/aot_abi/dynamic.rs",
];

/// The part of each frontend that writes Lumen IR.
const FRONTENDS: &[&str] = &[
    "lumen-cil/src/llvm/dynamic",
    "lumen-cil/src/llvm/dynamic.rs",
    "lumen-gdscript/src/dynamic",
    "lumen-js/src/bytecode/shared/dynamic",
    "lumen-js/src/bytecode/shared/dynamic.rs",
    "lumen-luau/src/lang/dynamic.rs",
    "lumen-pascal/src/dynamic.rs",
    "lumen-py/src/import/dynamic",
    "lumen-py/src/import/dynamic.rs",
];

const LANGUAGES: &[&str] = &[
    "js", "javascript", "ecma", "ecmascript", "typescript", "python", "cpython", "luau", "lua", "gdscript", "godot", "pascal",
    "delphi", "csharp", "cil", "clr", "dotnet",
];

/// Frontends of the older compiler for closed numeric exports, which matches instruction sequences of
/// one language. This list may only get shorter: new work goes through Lumen IR.
const OLDER: &[&str] = &[
    "lumen-cil/src/llvm.rs", "lumen-cil/src/llvm/collection.rs", "lumen-cil/src/llvm/control.rs", "lumen-cil/src/llvm/list.rs",
    "lumen-cil/src/llvm/number_map.rs", "lumen-gdscript/src/image.rs", "lumen-js/src/bytecode/shared.rs",
    "lumen-js/src/bytecode/shared/class.rs", "lumen-js/src/bytecode/shared/managed.rs",
    "lumen-js/src/bytecode/shared/number_map.rs", "lumen-js/src/precompiled.rs", "lumen-luau/src/lang.rs",
    "lumen-luau/src/lang/control.rs", "lumen-pascal/src/cli.rs", "lumen-py/src/import.rs", "lumen-py/src/import/control.rs",
];

/// Formats of `lumen-common` that are named after who specified them, and the spelling of names.
const SPECIFICATIONS: &[&str] = &[
    "ecma_math", "NumberStyle::Ecma", "Dialect::Python", "js::", "{js, sre,", "delphi_format", "PascalCase", "pascal_case",
];

/// What only lowering may use: the runtime services, the code generator and the bytecode of it.
const INTERNALS: &[&str] = &["Service", "lumen_codegen", "lumen_d1_", "lumen_v1_", "FunctionBuilder", "set_managed"];

fn crates() -> PathBuf { Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf() }

fn files(at: &Path, out: &mut Vec<PathBuf>) {
    if at.is_file() { return out.push(at.to_path_buf()); }
    for entry in std::fs::read_dir(at).unwrap_or_else(|e| panic!("{}: {e}", at.display())) {
        let path = entry.unwrap().path();
        if path.is_dir() || path.extension().is_some_and(|e| e == "rs") { files(&path, out); }
    }
}

/// Every line of `roots` that `wrong` finds a word in.
fn lines(roots: &[&str], wrong: impl Fn(&str) -> Option<String>) -> Vec<String> {
    let mut paths = Vec::new();
    for root in roots { files(&crates().join(root), &mut paths); }
    let mut found = Vec::new();
    for path in paths {
        let text = std::fs::read_to_string(&path).unwrap();
        for (n, line) in text.lines().enumerate() {
            if let Some(word) = wrong(line) { found.push(format!("{}:{}: {word}: {}", path.display(), n + 1, line.trim())); }
        }
    }
    found
}

/// The words of a line, also those inside `camelCase` and `SNAKE_CASE` names.
fn words(line: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut lower = false;
    for c in line.chars() {
        if !c.is_ascii_alphabetic() || (c.is_ascii_uppercase() && lower) { out.push(String::new()); }
        if c.is_ascii_alphabetic() { out.last_mut().unwrap().push(c.to_ascii_lowercase()); }
        lower = c.is_ascii_lowercase();
    }
    out
}

#[test]
fn the_shared_compiler_names_no_language() {
    let found = lines(SHARED, |line| {
        if line.contains("C#") { return Some("C#".into()); }
        let line = SPECIFICATIONS.iter().fold(line.to_string(), |line, name| line.replace(name, ""));
        let words = words(&line);
        // `JavaScript`, `TypeScript` and the like are one word in prose.
        let pairs = words.windows(2).map(|w| w.concat());
        words.iter().cloned().chain(pairs).find(|w| LANGUAGES.contains(&w.as_str()))
    });
    assert!(found.is_empty(), "describe the behavior instead of the language that has it:\n{}", found.join("\n"));
}

#[test]
fn frontends_end_at_the_ir() {
    let found = lines(FRONTENDS, |line| {
        let name = |c: char| c.is_ascii_alphanumeric() || c == '_';
        INTERNALS.iter().find(|word| line.match_indices(**word).any(|(at, _)| {
            let open = word.ends_with('_');
            !line[..at].ends_with(name) && (open || !line[at + word.len()..].starts_with(name))
        })).map(|w| w.to_string())
    });
    assert!(found.is_empty(), "write Lumen IR, and add the operation there when it is missing:\n{}", found.join("\n"));
}

/// The Rust files of every crate but this one.
fn languages() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    for entry in std::fs::read_dir(crates()).unwrap() {
        let krate = entry.unwrap().path();
        if krate.join("src").is_dir() && !krate.ends_with("lumen-vm") { files(&krate.join("src"), &mut paths); }
    }
    paths
}

/// Files that contain one of `words` and are not in `known`.
fn unknown(known: &[&str], words: &[&str]) -> Vec<String> {
    languages().into_iter()
        .filter(|path| !known.iter().any(|k| path.starts_with(crates().join(k))))
        .filter(|path| { let text = std::fs::read_to_string(path).unwrap(); words.iter().any(|w| text.contains(w)) })
        .map(|path| path.display().to_string()).collect()
}

/// A new language has to be listed in [`FRONTENDS`].
#[test]
fn every_frontend_is_checked() {
    let hidden = unknown(FRONTENDS, &[".add_program("]);
    assert!(hidden.is_empty(), "list these frontends in this test:\n{}", hidden.join("\n"));
}

#[test]
fn nothing_new_matches_instruction_sequences() {
    let added = unknown(OLDER, &["ManagedOp", "KernelOp", "ControlOp"]);
    assert!(added.is_empty(), "write Lumen IR instead:\n{}", added.join("\n"));
}
