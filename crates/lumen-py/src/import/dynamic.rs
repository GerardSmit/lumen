//! Python's module tables for the native tier: the prelude (`prelude.py` and one file per importable
//! module) that is compiled ahead of the program, which defines what is easier written in Python
//! than as an intrinsic, and the library modules a program imports, loaded from the sources of
//! the frozen and installed library. Their syntax trees become Lumen IR in `crate::ir`.
// Only the native tier uses all of it; the bytecode frontend shares its names.
#![cfg_attr(not(feature = "aot-dynamic"), allow(dead_code))]
use std::collections::{BTreeMap, BTreeSet};

use crate::ir::{self, reach::Reach, reach::Request};
use crate::platform::{parent_dir, FoundModule};
use crate::vm::Interp;

pub(crate) mod regex;

pub(crate) const PRELUDE: &str = concat!(
    include_str!("dynamic/prelude.py"),
    "\n",
    include_str!("dynamic/support.py"),
    "\n",
    include_str!("dynamic/bytes.py")
);

/// Importable modules and the prelude source that builds each.
pub(crate) const MODULES: &[&str] = &["math", "sys", "asyncio", "json", "itertools", "_collections", "_weakref", "abc", "gc", "builtins", "atexit", "_contextvars", "re", "_struct", "_io", "_codecs", "array", "time", "zlib", "binascii", "_types", "_thread", "_random", "posix", "_string", "_md5", "_sha1", "_sha2", "_sha3", "_blake2", "_hmac", "_operator", "decimal", "_decimal", "annotationlib", "inspect"];

/// Tier source appended to the body of a library module that is loaded unmodified. It replaces
/// the parts that need run-time compilation with closures.
fn overlay(name: &str) -> Option<&'static str> {
    match name {
        "dataclasses" => Some(include_str!("dynamic/overlays/dataclasses.py")),
        _ => None,
    }
}

pub(crate) fn module_source(name: &str) -> &'static str {
    match name {
        "math" => include_str!("dynamic/math.py"),
        "sys" => include_str!("dynamic/sys.py"),
        "json" => include_str!("dynamic/json.py"),
        "itertools" => include_str!("dynamic/itertools.py"),
        "_collections" => include_str!("dynamic/_collections.py"),
        "_weakref" => include_str!("dynamic/_weakref.py"),
        "abc" => include_str!("dynamic/abc.py"),
        "gc" => include_str!("dynamic/gc.py"),
        "builtins" => include_str!("dynamic/builtins.py"),
        "atexit" => include_str!("dynamic/atexit.py"),
        "_contextvars" => include_str!("dynamic/_contextvars.py"),
        "re" => include_str!("dynamic/re.py"),
        "_struct" => include_str!("dynamic/_struct.py"),
        "_io" => include_str!("dynamic/_io.py"),
        "_codecs" => include_str!("dynamic/_codecs.py"),
        "time" => include_str!("dynamic/time.py"),
        "_types" => include_str!("dynamic/_types.py"),
        "_thread" => include_str!("dynamic/_thread.py"),
        "_random" => include_str!("dynamic/_random.py"),
        "posix" => include_str!("dynamic/posix.py"),
        "_string" => include_str!("dynamic/_string.py"),
        "_md5" | "_sha1" | "_sha2" | "_sha3" | "_blake2" | "_hmac" => include_str!("dynamic/digest.py"),
        "_operator" => include_str!("dynamic/_operator.py"),
        "decimal" | "_decimal" => include_str!("dynamic/decimal.py"),
        "annotationlib" => include_str!("dynamic/annotationlib.py"),
        "inspect" => include_str!("dynamic/inspect.py"),
        "array" => include_str!("dynamic/array.py"),
        "zlib" => include_str!("dynamic/zlib.py"),
        "binascii" => include_str!("dynamic/binascii.py"),
        _ => include_str!("dynamic/asyncio.py"),
    }
}

/// Names whose values programs compute at run time.
pub(crate) const REFLECTIVE: &[&str] = &["getattr", "hasattr", "setattr", "delattr", "globals", "locals", "vars", "dir", "eval", "exec"];

pub(crate) const COMPLEX: &str = include_str!("dynamic/complex.py");

const BUILTINS: &str = include_str!("dynamic/builtin_extras.py");

/// The parts of `builtins.py` a program names. A part starts at a `#@` line that lists the
/// names which need it.
pub(crate) fn builtin_parts(names: &BTreeSet<String>) -> String {
    let mut out = String::new();
    for part in BUILTINS.split("\n#@ ").skip(1) {
        let (head, body) = part.split_once('\n').unwrap_or((part, ""));
        if head.split_whitespace().any(|n| names.contains(n)) {
            out.push_str(body);
            out.push('\n');
        }
    }
    out
}

/// Name of the program global holding a module's attribute table.
pub(crate) fn table_global(module: &str) -> String {
    format!("__mt_{}", ident(module))
}

pub(crate) fn load_global(module: &str) -> String {
    format!("__load_{}", ident(module))
}

pub(crate) fn ident(module: &str) -> String {
    module.replace('_', "_u").replace('.', "_d")
}

/// The absolute name an import refers to from a module of `package`.
pub(crate) fn resolve(package: Option<&str>, name: &str, level: u32) -> Result<String, String> {
    if level == 0 {
        return Ok(name.to_owned());
    }
    let package = package.filter(|p| !p.is_empty()).ok_or("attempted relative import with no known parent package")?;
    let mut parts: Vec<&str> = package.split('.').collect();
    let drop = level as usize - 1;
    if drop >= parts.len() {
        return Err("attempted relative import beyond top-level package".into());
    }
    parts.truncate(parts.len() - drop);
    let base = parts.join(".");
    Ok(if name.is_empty() { base } else { format!("{base}.{name}") })
}

/// `a.b.c` and its parents, outermost first.
pub(crate) fn chain(name: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (i, c) in name.char_indices() {
        if c == '.' {
            out.push(name[..i].to_owned());
        }
    }
    out.push(name.to_owned());
    out
}

/// A library module the program imports: its package and its syntax tree with the scopes.
pub(crate) struct Loaded {
    pub package: String,
    pub is_package: bool,
    pub source: ir::Source,
}

#[derive(Default)]
pub(crate) struct Library {
    pub(crate) sources: BTreeMap<String, Loaded>,
    pub(crate) natives: BTreeSet<String>,
    pub(crate) unavailable: BTreeMap<String, String>,
    /// The program uses the submodules of `json`, so the package comes from its source.
    pure_json: bool,
}

fn locate(it: &Interp, entries: &[String], name: &str) -> Option<FoundModule> {
    let mut dirs = entries.to_vec();
    let mut parts = name.split('.').peekable();
    let mut found = None;
    while let Some(part) = parts.next() {
        let module = it.platform.borrow_mut().find_module(&dirs, part)?;
        if parts.peek().is_some() {
            if !module.is_package {
                return None;
            }
            dirs = vec![parent_dir(&module.filename)];
        }
        found = Some(module);
    }
    found
}

impl Library {
    fn load(&mut self, it: &mut Interp, entries: &[String], name: &str, reach: &mut Reach) {
        if self.sources.contains_key(name) || self.unavailable.contains_key(name) {
            return;
        }
        let Some(found) = locate(it, entries, name) else { return };
        let parsed = it
            .decode_source(&found.source, &found.filename)
            .map_err(|e| it.format_exception(&e))
            .and_then(|text| {
                let text = match overlay(name) {
                    Some(extra) => text + extra,
                    None => text,
                };
                ir::parse(it, &text, &found.filename)
            })
            .and_then(|tree| ir::Source::new(tree, Some(name.to_owned()), &found.filename).map_err(|f| ir::report(&found.filename, f)));
        let source = match parsed {
            Ok(source) => source,
            Err(why) => {
                self.unavailable.insert(name.to_owned(), format!("{name} cannot be compiled: {why}"));
                return;
            }
        };
        let package = if found.is_package { name.to_owned() } else { name.rsplit_once('.').map(|p| p.0.to_owned()).unwrap_or_default() };
        reach.library(&source.tree, name, &package);
        self.sources.insert(name.to_owned(), Loaded { package, is_package: found.is_package, source });
    }

    /// Collects every module the program can reach, and what it reaches in them.
    pub(crate) fn discover(&mut self, it: &mut Interp, entries: &[String], reach: &mut Reach) {
        // A dotted `json` import needs the package, not the native module.
        self.pure_json = reach.requests.iter().any(|r| {
            r.name.starts_with("json.") || (r.name == "json" && r.from.iter().any(|f| matches!(f.as_str(), "decoder" | "encoder" | "scanner" | "tool")))
        });
        let pure_json = self.pure_json;
        loop {
            while let Some(Request { package, name, level, from }) = reach.requests.pop() {
                let Ok(resolved) = resolve(Some(package.as_str()), &name, level) else { continue };
                reach.import(&resolved);
                let native = |name: &str| MODULES.contains(&name) && !(pure_json && name == "json");
                if native(resolved.as_str()) {
                    reach.mention_attributes(module_source(&resolved));
                    self.natives.insert(resolved);
                    continue;
                }
                if chain(&resolved).first().is_some_and(|top| native(top.as_str())) {
                    continue;
                }
                let mut names = chain(&resolved);
                names.extend(from.iter().map(|x| format!("{resolved}.{x}")));
                for name in names {
                    self.load(it, entries, &name, reach);
                }
            }
            let Library { sources, natives, .. } = &*self;
            if !reach.settle(|m| sources.contains_key(m) || natives.contains(m)) { break; }
        }
    }

    /// Python source creating the attribute table of a module, its loader and a placeholder
    /// function whose body is replaced by the module's code.
    pub(crate) fn declare(&self, name: &str, source: &Loaded) -> String {
        let i = ident(name);
        let mut s = format!(
            "__mt_{i} = __Module()\n__mt_{i}.__started = False\n__mt_{i}.__name__ = {name:?}\n__mt_{i}.__package__ = {:?}\n__mt_{i}.__file__ = {:?}\n__mt_{i}.__spec__ = None\n__mt_{i}.__doc__ = None\n",
            source.package, source.source.file
        );
        if source.is_package {
            s.push_str(&format!("__mt_{i}.__path__ = []\n"));
        }
        s.push_str(&format!("def __body_{i}():\n    pass\n\ndef __load_{i}():\n    if __mt_{i}.__started:\n        return\n    __mt_{i}.__started = True\n"));
        if let Some((parent, leaf)) = name.rsplit_once('.') {
            if self.sources.contains_key(parent) {
                s.push_str(&format!("    __mt_{}.{leaf} = __mt_{i}\n", ident(parent)));
            }
        }
        s.push_str(&format!("    __register_module({name:?}, __mt_{i})\n    __body_{i}()\n\n"));
        s
    }
}
