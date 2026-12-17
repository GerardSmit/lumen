//! Python on the dynamic tier: every code object of a program translates to the shared register
//! bytecode (`shared::translate::translate_dynamic`), and this adapter says what Python's
//! extension opcodes, constants and library names mean to the shared lowering.
//!
//! A Python prelude (`prelude.py` and one file per importable module) is compiled ahead of the
//! program. It defines what is easier written in Python than as an intrinsic: `print`, `sorted`,
//! `min`, `max`, `isinstance`, the descriptor classes and the `math`, `sys` and `asyncio` modules.
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use crate::bytecode::{
    Code, Op as P, CO_ASYNC_GENERATOR, CO_CLASS_BODY, CO_COROUTINE, CO_GENERATOR, CO_VARARGS, CO_VARKEYWORDS, MF_DEFAULTS, MF_KWDEFAULTS,
};
use crate::object::{Kind, Value};
use crate::platform::{parent_dir, FoundModule};
use crate::shared::translate::{translate_dynamic, Site};
use crate::vm::Interp;
use lumen_vm::aot_abi::dynamic::{self as abi, DisplayStyle, Hook, Intrinsic, NumberFormat, Rules};
use lumen_vm::aot_abi::{CODE_POINTS, FROM_END};
use lumen_vm::bytecode::jit::llvm::dynamic::{Adapter, Const, FunctionFacts, Global, Program, Step};
use lumen_vm::bytecode::jit::llvm::Compiler;
use lumen_vm::bytecode::{Insn, Proto};

mod extension;
mod library;
mod reach;
mod regex;

use reach::{Reach, Request};

const PRELUDE: &str = concat!(
    include_str!("dynamic/prelude.py"),
    "\n",
    include_str!("dynamic/support.py"),
    "\n",
    include_str!("dynamic/bytes.py")
);

/// Importable modules and the prelude source that builds each.
const MODULES: &[&str] = &["math", "sys", "asyncio", "json", "itertools", "_collections", "_weakref", "abc", "gc", "builtins", "atexit", "_contextvars", "re", "_struct", "_io", "_codecs", "array", "time", "zlib", "binascii", "_types", "_thread", "_random", "posix", "_string", "_md5", "_sha1", "_sha2", "_sha3", "_blake2", "_hmac", "_operator", "decimal", "_decimal", "annotationlib", "inspect"];

/// Tier source appended to the body of a library module that is loaded unmodified. It replaces
/// the parts that need run-time compilation with closures.
fn overlay(name: &str) -> Option<&'static str> {
    match name {
        "dataclasses" => Some(include_str!("dynamic/overlays/dataclasses.py")),
        _ => None,
    }
}

fn module_source(name: &str) -> &'static str {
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
const REFLECTIVE: &[&str] = &["getattr", "hasattr", "setattr", "delattr", "globals", "locals", "vars", "dir", "eval", "exec"];

/// A constant of the module image, or None for a value with no standalone form.
pub(super) fn constant(v: &Value) -> Option<Const> {
    Some(match v {
        Value::Unbound | Value::None => Const::Nil,
        Value::Bool(b) => Const::Bool(*b),
        Value::Int(n) => Const::Int(*n),
        Value::Float(f) => Const::Num(*f),
        Value::Obj(o) => match &o.kind {
            Kind::Str(_) => Const::Text(v.as_str()?.as_bytes().to_vec()),
            Kind::Int(n) => {
                let (negative, words) = n.words();
                Const::Big { negative, magnitude: words.iter().flat_map(|w| w.to_le_bytes()).collect() }
            }
            Kind::Bytes(b) => Const::Bytes(b.clone()),
            Kind::Tuple(items) => Const::Tuple(items.iter().map(constant).collect::<Option<Vec<_>>>()?),
            Kind::FrozenSet(items) => Const::FrozenSet(items.borrow().iter().map(|e| constant(&e.key)).collect::<Option<_>>()?),
            _ => return None,
        },
        Value::NotImplemented | Value::Ellipsis => return None,
    })
}

fn name_of(code: &Code, n: u32) -> Option<String> {
    code.names.get(n as usize).and_then(|o| Value::Obj(o.clone()).as_str().map(str::to_owned))
}

/// Every code object of a program with the way its function is created and the module it
/// belongs to (None for the entry program and the prelude).
#[derive(Default)]
struct Table {
    codes: Vec<(Rc<Code>, Site)>,
    modules: Vec<Option<String>>,
    index: BTreeMap<*const Code, u64>,
    /// What stands in for a function that is left out.
    stubs: BTreeMap<*const Code, Rc<Code>>,
}

impl Table {
    fn add(&mut self, code: &Rc<Code>, site: Site, module: Option<&str>) -> u64 {
        let key = Rc::as_ptr(code);
        if let Some(&k) = self.index.get(&key) {
            return k;
        }
        let k = self.codes.len() as u64;
        self.index.insert(key, k);
        self.modules.push(module.map(str::to_owned));
        if let Some(stub) = self.stubs.get(&key).cloned() {
            self.index.insert(Rc::as_ptr(&stub), k);
            self.codes.push((stub, site));
            return k;
        }
        self.codes.push((code.clone(), site));
        self.children(code, module);
        k
    }

    /// Adds the functions created inside `code`, not `code` itself.
    fn children(&mut self, code: &Rc<Code>, module: Option<&str>) {
        for (j, op) in code.ops.iter().enumerate() {
            let P::MakeFunction(flags) = *op else { continue };
            let Some(P::LoadConst(k)) = j.checked_sub(1).map(|j| code.ops[j]) else { continue };
            let Some(Value::Obj(o)) = code.consts.get(k as usize) else { continue };
            if let Kind::Code(child) = &o.kind {
                let site = Site { defaults: flags & MF_DEFAULTS != 0, kwdefaults: flags & MF_KWDEFAULTS != 0 };
                self.add(child, site, module);
            }
        }
    }
}

const COMPLEX: &str = include_str!("dynamic/complex.py");

const BUILTINS: &str = include_str!("dynamic/builtin_extras.py");

/// The parts of `builtins.py` a program names. A part starts at a `#@` line that lists the
/// names which need it.
fn builtin_parts(names: &BTreeSet<String>) -> String {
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
pub(super) fn table_global(module: &str) -> String {
    format!("__mt_{}", ident(module))
}

pub(super) fn load_global(module: &str) -> String {
    format!("__load_{}", ident(module))
}

fn ident(module: &str) -> String {
    module.replace('_', "_u").replace('.', "_d")
}

/// The absolute name an import refers to from a module of `package`.
pub(super) fn resolve(package: Option<&str>, name: &str, level: u32) -> Result<String, String> {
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
pub(super) fn chain(name: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (i, c) in name.char_indices() {
        if c == '.' {
            out.push(name[..i].to_owned());
        }
    }
    out.push(name.to_owned());
    out
}

/// A module compiled into the program.
struct Source {
    package: String,
    file: String,
    is_package: bool,
    code: Rc<Code>,
}

#[derive(Default)]
struct Library {
    sources: BTreeMap<String, Source>,
    natives: BTreeSet<String>,
    unavailable: BTreeMap<String, String>,
    /// The program uses the submodules of `json`, so the package comes from its source.
    pure_json: bool,
}

fn build(code: &Rc<Code>, site: Site) -> Result<Rc<Proto<Interp>>, String> {
    let mut p = translate_dynamic(code, site).map_err(|e| format!("{}: {e}", code.qualname))?;
    p.nupvals = (code.freevars.len() + usize::from(site.defaults) + usize::from(site.kwdefaults)) as u8;
    Ok(Rc::new(p))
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
        let compiled = it
            .decode_source(&found.source, &found.filename)
            .map(|text| match overlay(name) {
                Some(extra) => text + extra,
                None => text,
            })
            .and_then(|text| it.compile_source(&text, &found.filename))
            .map_err(|e| it.format_exception(&e))
            .and_then(|code| build(&code, Site::default()).map(|_| code));
        let code = match compiled {
            Ok(code) => code,
            Err(why) => {
                self.unavailable.insert(name.to_owned(), format!("{name} cannot be compiled: {why}"));
                return;
            }
        };
        let package = if found.is_package { name.to_owned() } else { name.rsplit_once('.').map(|p| p.0.to_owned()).unwrap_or_default() };
        reach.library(&code, name, &package);
        self.sources.insert(name.to_owned(), Source { package, file: found.filename, is_package: found.is_package, code });
    }

    /// Collects every module the program can reach, and what it reaches in them.
    fn discover(&mut self, it: &mut Interp, entries: &[String], reach: &mut Reach) {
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
    fn declare(&self, name: &str, source: &Source) -> String {
        let i = ident(name);
        let mut s = format!(
            "__mt_{i} = __Module()\n__mt_{i}.__started = False\n__mt_{i}.__name__ = {name:?}\n__mt_{i}.__package__ = {:?}\n__mt_{i}.__file__ = {:?}\n__mt_{i}.__spec__ = None\n__mt_{i}.__doc__ = None\n",
            source.package, source.file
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

pub(super) struct PyAdapter {
    protos: Vec<Rc<Proto<Interp>>>,
    index: BTreeMap<*const Code, u64>,
    sites: Vec<Site>,
    code_module: Vec<Option<String>>,
    packages: BTreeMap<String, String>,
    unavailable: BTreeMap<String, String>,
    suspending: bool,
    reflecting: bool,
    docs: bool,
    qualnames: bool,
    formats: bool,
}


impl PyAdapter {
    fn key_of(&self, code: &Rc<Code>) -> Result<u64, String> {
        self.index.get(&Rc::as_ptr(code)).copied().ok_or_else(|| format!("{} was not collected", code.qualname))
    }

    fn in_library(&self, p: &Proto<Interp>) -> bool {
        p.data.code.upgrade().is_some_and(|c| self.module_name(&c).is_some())
    }

    fn site_of(&self, code: &Rc<Code>) -> Site {
        self.index.get(&Rc::as_ptr(code)).and_then(|&k| self.sites.get(k as usize)).copied().unwrap_or_default()
    }
}

impl Adapter<Interp> for PyAdapter {
    fn rules(&self) -> Rules {
        [
            Rules::FALSY_ZERO,
            Rules::FALSY_EMPTY_TEXT,
            Rules::FALSY_EMPTY_TABLE,
            Rules::MISSING_THROWS,
            Rules::NUMERIC_KEYS_UNIFY,
            Rules::ADD_TEXT,
            Rules::ADD_LISTS,
            Rules::MUL_REPEATS,
            Rules::TRUE_DIVISION,
            Rules::ZERO_DIVISION_THROWS,
            Rules::FLOOR_MOD,
            Rules::CHECKED_INTEGERS,
            Rules::PROMOTE_INTEGERS,
            Rules::NIL_MUTATORS,
            Rules::MUTATION_CHECK,
            Rules::CHECKED_ARITY,
            Rules::STRUCTURAL_EQUALITY,
            Rules::ITERATES_KEYS,
            Rules::BOOL_IS_INT,
            Rules::INTEGER_POWER,
            Rules::MATH_DOMAIN_ERRORS,
            Rules::LAZY_ASYNC,
            Rules::TITLE_BOOLEANS,
            Rules::BINDS_METHODS,
            Rules::PERCENT_FORMATS,
            Rules::SPLIT_WHITESPACE,
            Rules::FIELD_ROLES,
            Rules::COMPENSATED_SUM,
            Rules::HOLE_PARAMETERS,
            Rules::STRUCTURAL_KEYS,
            Rules::FROZEN_KEYS,
        ]
        .into_iter()
        .fold(Rules::new(FROM_END, CODE_POINTS, NumberFormat::Repr).with_display(DisplayStyle::Literal), Rules::with)
    }

    fn constant(&self, value: &Value) -> Option<Const> {
        constant(value)
    }

    fn facts(&self, p: &Proto<Interp>) -> FunctionFacts {
        let Some(code) = p.data.code.upgrade() else {
            return FunctionFacts { required: usize::from(p.nparams), ..Default::default() };
        };
        let positional = code.argcount as usize + usize::from(code.has(CO_CLASS_BODY));
        let mut flags = 0;
        if code.has(CO_VARARGS) {
            flags |= abi::VARARG;
        }
        if code.has(CO_GENERATOR) || code.has(CO_ASYNC_GENERATOR) {
            flags |= abi::GENERATOR_BODY;
        }
        if code.has(CO_COROUTINE) || code.has(CO_ASYNC_GENERATOR) {
            flags |= abi::ASYNC_BODY;
        }
        if code.kwonly != 0 || code.has(CO_VARKEYWORDS) {
            flags |= abi::COLLECT_NAMED;
        }
        let site = self.site_of(&code);
        if site.defaults {
            flags |= abi::DEFAULTS_UPVALUE;
        }
        if site.kwdefaults {
            flags |= abi::NAMED_DEFAULTS_UPVALUE;
        }
        let slots = p.consts.iter().map(extension::tuple_slots).max().unwrap_or(0);
        FunctionFacts {
            flags,
            parameters: Some(positional),
            required: if self.site_of(&code).defaults { 0 } else { positional },
            names: code.varnames.iter().take(code.argcount as usize).map(|n| n.to_string()).collect(),
            temporaries: 24 + 3 * slots,
        }
    }

    fn in_place(&self, p: &Proto<Interp>, pc: usize) -> bool { p.data.is_inplace(pc) }

    fn extension(&self, p: &Proto<Interp>, pc: usize, i: &Insn) -> Result<Vec<Step>, String> {
        match self.extension_steps(p, pc, i) {
            Err(why) if self.in_library(p) => Ok(extension::raise_unsupported(&why, usize::from(p.max_stack), pc)),
            steps => steps,
        }
    }

    fn core(&self, p: &Proto<Interp>, pc: usize, i: &Insn) -> Result<Option<Vec<Step>>, String> {
        match self.core_steps(p, pc, i) {
            Err(why) if self.in_library(p) => Ok(Some(extension::raise_unsupported(&why, usize::from(p.max_stack), pc))),
            steps => steps,
        }
    }

    fn function(&self, key: u64) -> Result<Rc<Proto<Interp>>, String> {
        self.protos.get(key as usize).cloned().ok_or_else(|| format!("unresolved function {key:#x}"))
    }

    fn globals(&self) -> Vec<(String, Global)> {
        library::globals()
    }

    fn methods(&self) -> Vec<(u8, &'static str, Intrinsic)> {
        library::methods()
    }

    fn properties(&self) -> Vec<(u8, &'static str, Intrinsic)> {
        library::properties()
    }

    fn hooks(&self) -> Vec<(Hook, &'static str)> {
        library::hooks()
    }

    fn kind_names(&self) -> Vec<(u8, &'static str)> {
        library::kind_names()
    }

    fn errors(&self) -> Vec<(u32, &'static str)> {
        library::errors()
    }

    fn messages(&self) -> Vec<(u32, &'static str)> {
        library::messages()
    }

    fn suspends(&self) -> bool {
        self.suspending
    }

    fn reflects(&self) -> bool {
        self.reflecting
    }
}

/// Translate a Python program for the dynamic tier and add it to `compiler`.
pub(super) fn compile(compiler: &mut Compiler, source: &str, path: &str) -> Result<(), String> {
    let mut it = Interp::new();
    let user = it.compile_source(source, path).map_err(|e| it.format_exception(&e))?;
    let mut reach = Reach::default();
    reach.mention_attributes(PRELUDE);
    let named = library::hooks().into_iter().map(|h| h.1).chain(library::kind_names().into_iter().map(|k| k.1));
    reach.protocols(named.map(str::to_owned));
    reach.program(&user);

    let entries = vec![parent_dir(path), crate::frozen::FROZEN_DIR.to_owned()];
    let mut library = Library::default();
    library.discover(&mut it, &entries, &mut reach);
    let mut stubs = BTreeMap::new();
    for code in reach.left_out() {
        let why = format!("{} was left out of the program because no reachable code names it", code.qualname);
        stubs.insert(Rc::as_ptr(code), reach::stub(&mut it, code, &why)?);
    }
    let needs = reach.needs;
    let reflecting = needs.reflecting;

    let mut prelude = String::from(PRELUDE);
    if needs.complex {
        prelude.push_str(COMPLEX);
    }
    prelude.push('\n');
    prelude.push_str(&builtin_parts(&needs.names));
    let mut shared = BTreeSet::new();
    for module in &library.natives {
        prelude.push('\n');
        let source = module_source(module);
        if !shared.insert(source.as_ptr()) {
            continue;
        }
        prelude.push_str(source);
        if module == "re" {
            prelude.push_str(&regex::table_source(&mut it, &needs.patterns, &needs.pattern_flags));
        }
    }
    prelude.push('\n');
    for (name, source) in &library.sources {
        prelude.push_str(&library.declare(name, source));
    }
    let atexit = library.natives.contains("atexit");
    if atexit {
        prelude.push_str("def __body_main():\n    pass\n");
    }
    let prelude = it.compile_source(&prelude, "<prelude>").map_err(|e| it.format_exception(&e))?;

    let mut table = Table { stubs, ..Table::default() };
    let prelude_key = table.add(&prelude, Site::default(), None);
    let mut bodies: BTreeMap<usize, Rc<Code>> = BTreeMap::new();
    let user_key = if atexit {
        let wrapper = it
            .compile_source("try:\n    __body_main()\nfinally:\n    _atexit_run()\n", "<main>")
            .map_err(|e| it.format_exception(&e))?;
        let key = table.add(&wrapper, Site::default(), None);
        let body = table
            .codes
            .iter()
            .position(|(c, _)| c.qualname.to_string() == "__body_main")
            .ok_or("the program body was not collected")?;
        table.index.insert(Rc::as_ptr(&user), body as u64);
        table.children(&user, None);
        bodies.insert(body, user.clone());
        key
    } else {
        table.add(&user, Site::default(), None)
    };
    for (name, source) in &library.sources {
        let stub = format!("__body_{}", ident(name));
        let key = table
            .codes
            .iter()
            .position(|(c, _)| c.qualname.to_string() == stub)
            .ok_or_else(|| format!("the placeholder of module {name} was not collected"))?;
        table.index.insert(Rc::as_ptr(&source.code), key as u64);
        table.modules[key] = Some(name.clone());
        table.children(&source.code, Some(name));
        bodies.insert(key, source.code.clone());
    }

    let mut protos = Vec::with_capacity(table.codes.len());
    let mut suspending = false;
    for i in 0..table.codes.len() {
        let (code, site) = (bodies.get(&i).unwrap_or(&table.codes[i].0).clone(), table.codes[i].1);
        let built = match build(&code, site) {
            // One function the translation cannot handle does not cost the program its module.
            Err(why) if table.modules[i].is_some() => {
                let stub = reach::stub(&mut it, &code, &why)?;
                let built = build(&stub, site)?;
                table.index.insert(Rc::as_ptr(&stub), i as u64);
                table.codes[i].0 = stub;
                built
            }
            built => built?,
        };
        suspending |= code.has(CO_GENERATOR) || code.has(CO_COROUTINE) || code.has(CO_ASYNC_GENERATOR);
        protos.push(built);
    }
    let roots = vec![protos[prelude_key as usize].clone(), protos[user_key as usize].clone()];
    let adapter = PyAdapter {
        protos,
        index: std::mem::take(&mut table.index),
        sites: table.codes.iter().map(|c| c.1).collect(),
        code_module: std::mem::take(&mut table.modules),
        packages: library.sources.iter().map(|(n, s)| (n.clone(), s.package.clone())).collect(),
        unavailable: library.unavailable,
        suspending,
        reflecting,
        docs: needs.names.contains(".__doc__") || reflecting,
        qualnames: needs.names.contains(".__qualname__") || reflecting,
        formats: table.codes.iter().any(|(c, _)| c.qualname.to_string().ends_with("__format__")),
    };
    compiler.add_dynamic(Program { lang: &it, adapter: &adapter, roots, entries: vec![] })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constants_keep_their_kind() {
        assert_eq!(constant(&Value::None), Some(Const::Nil));
        assert_eq!(constant(&Value::Int(7)), Some(Const::Int(7)));
        assert_eq!(constant(&Value::Bool(true)), Some(Const::Bool(true)));
        assert_eq!(constant(&Value::str("é")), Some(Const::Text("é".as_bytes().to_vec())));
        assert_eq!(constant(&Value::Ellipsis), None);
        assert_eq!(constant(&Value::tuple(vec![Value::Int(1)])), Some(Const::Tuple(vec![Const::Int(1)])));
        assert_eq!(constant(&Value::tuple(vec![Value::Ellipsis])), None);
    }

    #[test]
    fn tuple_slots_count_nested_items() {
        let inner = Value::tuple(vec![Value::Int(1), Value::Int(2)]);
        let outer = Value::tuple(vec![inner, Value::None]);
        assert_eq!(extension::tuple_slots(&outer), 5);
        assert_eq!(extension::tuple_slots(&Value::Int(1)), 0);
    }

    #[test]
    fn rules_use_python_policies() {
        let adapter = PyAdapter {
            protos: vec![],
            index: BTreeMap::new(),
            sites: vec![],
            code_module: vec![],
            packages: BTreeMap::new(),
            unavailable: BTreeMap::new(),
            suspending: false,
            reflecting: false,
            docs: false,
            qualnames: false,
            formats: false,
        };
        let rules = adapter.rules();
        assert_eq!(rules.index(), FROM_END);
        assert_eq!(rules.units(), CODE_POINTS);
        assert_eq!(rules.format(), NumberFormat::Repr);
        assert!(rules.has(Rules::FLOOR_MOD) && rules.has(Rules::BOOL_IS_INT));
        assert!(!rules.has(Rules::FALSY_NAN));
    }
}
