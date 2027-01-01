//! Lumen IR from JavaScript syntax: the modules of a program, the native compilation entry point and the
//! bytecode entry point (`bytecode`).
//!
//! Every construct of the syntax tree is written once, as Lumen IR operations.

#[cfg_attr(not(feature = "aot-dynamic"), allow(dead_code))]
mod annotations;
mod bytecode;
mod class;
mod expr;
mod function;
mod library;
pub(crate) mod runtime;
mod scope;
mod stmt;
pub(crate) mod suspend;

pub(crate) use bytecode::{compilations, compile_function, run_module, run_script, skip_compilations, suspend_module, write, write_code, Later};
pub(crate) use bytecode::write_function;

use std::collections::HashMap;

#[cfg(feature = "aot-dynamic")]
use lumen_vm::aot_abi::dynamic as abi;
#[cfg(feature = "aot-dynamic")]
use lumen_vm::aot_abi::{BOUNDS, ENCODING, MISSING, TYPE};
use lumen_vm::aot_abi::{UTF16, ZERO_BASED};
#[cfg(feature = "aot-dynamic")]
use lumen_vm::bytecode::jit::llvm::Compiler as Backend;
#[cfg(feature = "aot-dynamic")]
use lumen_vm::ir::{Args, Builder, Module, Op};
#[cfg(feature = "aot-dynamic")]
use lumen_vm::ir::Library;
use lumen_vm::ir::{NumberFormat, Rules};

#[cfg(feature = "aot-dynamic")]
use crate::ast::{DeclKind, Expr, ImportSpec, Pattern};
use crate::ast::Stmt;
#[cfg(feature = "aot-dynamic")]
use self::annotations::Annotations;
#[cfg(feature = "aot-dynamic")]
use self::function::Compiler;
use self::function::Place;
use self::scope::{Facts, Scan};

/// The rules of the code of a module, or of a function whose strictness differs from it.
pub(crate) fn rules(strict: bool) -> Rules {
    let rules = Rules::new(ZERO_BASED, UTF16, NumberFormat::Shortest).with(Rules::SPELLED_LITERALS);
    let rules = if strict { rules } else { rules.with(Rules::IGNORED_WRITES) };
    rules
        .with(Rules::FALSY_ZERO).with(Rules::FALSY_NAN).with(Rules::FALSY_EMPTY_TEXT)
        .with(Rules::SPARSE_LISTS).with(Rules::FIELDS_ARE_KEYS).with(Rules::TEXT_KEYS).with(Rules::NUMERIC_KEYS_UNIFY)
        .with(Rules::ADD_TEXT).with(Rules::ADD_FORMATS).with(Rules::SYMBOLS_DO_NOT_CONVERT).with(Rules::TRUE_DIVISION)
        .with(Rules::TEXT_TO_NUMBER).with(Rules::LOOSE_EQUALITY).with(Rules::COERCES_TO_NUMBER)
        .with(Rules::OBJECT_PRIMITIVES)
        // ECMAScript Number includes integer view reads, lengths and Math
        // results. Subsequent arithmetic must retain signed zero and NaN.
        .with(Rules::DOUBLE_NUMBERS)
        .with(Rules::SINGLE_TEXT_UNIT).with(Rules::LIVE_CALLBACK_ITEMS)
        .with(Rules::RESIZABLE_BUFFERS).with(Rules::ARRAY_LIKE_INPUTS).with(Rules::CONVERTS_ARGUMENTS)
        .with(Rules::DISTINCT_NULL).with(Rules::ORDERS_BY_TEXT).with(Rules::INSPECTS_VALUES).with(Rules::PARSES_PREFIXES)
        .with(Rules::INDEFINITE_POWER).with(Rules::SCALED_HYPOT).with(Rules::EMPTY_NAMES)
        .with(Rules::PROTOTYPE_FIELD).with(Rules::UNBOUND_NAMES_THROW).with(Rules::RANGES_FROM_END).with(Rules::CONSTRUCTOR_RESULT)
        .with(Rules::CLASS_NEEDS_NEW).with(Rules::DISTINCT_BIGINTS).with(Rules::NAMES_CALLEES).with(Rules::ITERATOR_RECORDS)
        .with(Rules::ITERABLES_ONLY).with(Rules::PRIMITIVE_KEYS).with(Rules::IMPOSSIBLE_SIZES_THROW).with(Rules::BASES_CONSTRUCT)
        .with(Rules::COLLECTION_FIELDS).with(Rules::DELETE_RESULT).with(Rules::MARK_IS_SPACE)
        .with(Rules::TRIMS_SPACE_ONLY)
}

/// The text of a number, as JavaScript writes it.
pub(super) fn number_text(n: f64) -> String {
    lumen_common::float::text::format_number(n, lumen_common::float::text::NumberStyle::Ecma)
}

/// One module of the program, as the code of other modules sees it.
pub(super) struct ModuleInfo {
    pub path: String,
    /// A classic script rather than an ES module: its `this` is the global object.
    pub script: bool,
    pub strict: bool,
    /// What the names of its variables that other modules read start with.
    prefix: String,
    /// Imported names: the module and the name it has there (`*` for a namespace).
    imports: HashMap<String, (usize, String)>,
    /// Names imported from native modules: the global that holds them.
    natives: HashMap<String, String>,
    /// Exported names: the module that declares the binding and the local name there (`*` for a namespace).
    exports: HashMap<String, (usize, String)>,
    /// Where each line starts, in bytes. Bytecode packs offsets directly.
    lines: Option<Vec<u32>>,
    len: u32,
    /// Its top-level variables exist before it runs: undefined, or in their temporal dead zone.
    pub declared: bool,
    /// It holds the definitions of library functions, which can write operations as calls of members of `__host`.
    pub defines: bool,
}

/// The global that holds the function behind `import()`, called with the name of the module, the
/// options and the number of the phase, where modules are found while the program runs.
pub(super) const IMPORT: &str = "%import";

/// The modules of a program, in the order they initialize.
pub(super) struct Program {
    pub modules: Vec<ModuleInfo>,
    /// Some code can make integers of any size without writing one.
    pub big: bool,
    /// The path of every module, in the same order.
    paths: Vec<String>,
}

impl Program {
    /// The name of a variable of a module that others can read.
    pub fn key(&self, module: usize, name: &str) -> String { format!("{}{name}", self.modules[module].prefix) }

    fn imported(&self, module: usize, name: &str) -> Option<Place> {
        if let Some(global) = self.modules[module].natives.get(name) { return Some(Place::Global(global.clone())); }
        let (target, imported) = self.modules[module].imports.get(name)?;
        if imported == "*" { return Some(Place::Namespace(*target)); }
        self.exported(*target, imported)
    }

    pub fn exports(&self, module: usize) -> Vec<String> {
        let mut names: Vec<String> = self.modules[module].exports.keys().cloned().collect();
        names.sort();
        names
    }

    fn exported(&self, module: usize, name: &str) -> Option<Place> {
        let (target, local) = self.modules[module].exports.get(name)?;
        Some(if local == "*" { Place::Namespace(*target) } else { Place::Global(self.key(*target, local)) })
    }

    /// The module that `spec` names when `module` imports it.
    pub fn find(&self, module: usize, spec: &str) -> Option<usize> {
        resolve_spec(&self.paths, &self.modules[module].path, spec)
    }

    /// The line and column of a byte offset of a module's text.
    pub fn position(&self, module: usize, pos: u32) -> Option<(u32, u16)> {
        let info = &self.modules[module];
        if pos == crate::ast::NO_POS || pos > info.len { return None; }
        let Some(lines) = &info.lines else { return Some(bytecode::position(pos)) };
        let line = lines.partition_point(|&start| start <= pos);
        let start = *lines.get(line.checked_sub(1)?)?;
        Some((line as u32, (pos - start).min(u32::from(u16::MAX)) as u16))
    }
}

#[cfg(feature = "aot-dynamic")]
/// A source file, parsed.
struct Source {
    path: String,
    body: Vec<Stmt>,
    /// `(specifier, specifiers)` of every import and re-export.
    imports: Vec<(String, Vec<ImportSpec>)>,
    lines: Vec<u32>,
    len: u32,
    bigint: bool,
    annotations: Option<Annotations>,
    /// The text with its type annotations blank, when it can have them.
    plain: Option<std::rc::Rc<str>>,
}

#[cfg(feature = "aot-dynamic")]
fn parse(path: &str, src: &str, module: bool) -> Result<Source, String> {
    let annotated = crate::typescript::is_ts_path(path);
    let parsed = crate::parser::with_eager_bodies(|| match (module, annotated) {
        (true, true) => crate::parser::parse_module_ts(src),
        (true, false) => crate::parser::parse_module(src),
        (false, true) => crate::parser::parse_script_ts(src),
        (false, false) => crate::parser::parse_script(src, false),
    });
    let body = parsed.map_err(|e| format!("{path}: SyntaxError: {} (line {})", e.message, e.line))?;
    let left = if annotated { crate::interpreter::stack_trace::take_parsed_source() } else { None };
    let plain = left.map(|(text, _)| text.flat().clone());
    let src = plain.as_deref().unwrap_or(src);
    let mut imports = Vec::new();
    for stmt in &body {
        match stmt {
            Stmt::Import(d) => {
                if d.attr_type.is_some() {
                    return Err(format!("{path}: import attributes are not supported"));
                }
                imports.push((d.source.to_string(), d.specs.clone()));
            }
            Stmt::ExportNamed { source: Some(from), .. } | Stmt::ExportAll { source: from, .. } => {
                imports.push((from.to_string(), Vec::new()));
            }
            _ => {}
        }
    }
    let lines = std::iter::once(0).chain(src.bytes().enumerate().filter(|(_, b)| *b == b'\n').map(|(i, _)| i as u32 + 1)).collect();
    let bigint = src.contains("BigInt");
    let len = src.len() as u32;
    let annotations = plain.as_ref().and_then(Annotations::of);
    Ok(Source { path: path.replace('\\', "/"), body, imports, lines, len, bigint, annotations, plain })
}

/// The global holding the native module `spec`, or its member `name`.
#[cfg(feature = "aot-dynamic")]
fn native_global(spec: &str, name: Option<&str>) -> String {
    match name {
        Some(n) => format!("native:{spec}:{n}"),
        None => format!("native:{spec}"),
    }
}

/// How JS names and builds what native modules declare.
pub(crate) const BINDING: lumen_vm::ir::Binding = lumen_vm::ir::Binding { host: "js", records: lumen_vm::aot_abi::dynamic::OBJECT, camel: true, exact_doubles: true };

/// A function that puts every native module the program imports, and each member it imports by
/// name, into its global. A module the embedder lacks throws.
#[cfg(feature = "aot-dynamic")]
fn native_modules(natives: &[(String, Vec<String>)]) -> Result<lumen_vm::ir::Function, String> {
    let mut b = Builder::new("<native modules>", 0);
    for (spec, names) in natives {
        let module = b.reg();
        b.bound_module(module, spec, BINDING);
        let found = b.label();
        b.branch_nil(module, false, found);
        let (class, error) = (b.reg(), b.reg());
        b.get_global(class, "Error");
        b.constant(error, lumen_vm::ir::Const::text(&format!("Cannot find module '{spec}'")));
        b.emit(Op::Construct { dst: error, class, args: vec![error] });
        b.emit(Op::Throw { value: error, keeps_frames: false });
        b.bind(found);
        b.set_global(native_global(spec, None).as_str(), module);
        for name in names {
            let member = b.reg();
            b.get_field(member, module, name.as_str());
            b.set_global(native_global(spec, Some(name)).as_str(), member);
        }
    }
    b.ret(Args::none());
    b.finish()
}

/// The index of the source `spec` names when imported by `from`.
fn resolve_spec(paths: &[String], from: &str, spec: &str) -> Option<usize> {
    if !spec.starts_with('.') {
        return None;
    }
    let mut parts: Vec<&str> = from.split('/').collect();
    parts.pop();
    for seg in spec.split('/') {
        match seg {
            "." | "" => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    let joined = parts.join("/");
    let norm = |p: &str| p.trim_start_matches("./").to_string();
    let exts = ["", ".js", ".mjs", ".cjs", ".ts", ".mts", ".cts", "/index.js", "/index.ts"];
    exts.iter().find_map(|e| {
        let want = format!("{joined}{e}");
        paths.iter().position(|p| norm(p) == norm(&want))
    })
}

#[cfg(feature = "aot-dynamic")]
fn visit(n: usize, deps: &[Vec<usize>], state: &mut [u8], order: &mut Vec<usize>) {
    if state[n] != 0 {
        return;
    }
    state[n] = 1;
    for &d in &deps[n] {
        visit(d, deps, state, order);
    }
    state[n] = 2;
    order.push(n);
}

#[cfg(feature = "aot-dynamic")]
fn declared(stmt: &Stmt, out: &mut Vec<String>) {
    match stmt {
        Stmt::FuncDecl(f) => out.extend(f.name.clone()),
        Stmt::ClassDecl(c) => out.extend(c.name.clone()),
        Stmt::VarDecl { decls, .. } => {
            for (pattern, _) in decls {
                if let Pattern::Ident(n) = pattern {
                    out.push(n.clone());
                }
            }
        }
        _ => {}
    }
}

/// A module with its exports and imports taken out of the statements.
#[cfg_attr(not(feature = "aot-dynamic"), allow(dead_code))]
struct Lowered<'a> {
    body: std::borrow::Cow<'a, [Stmt]>,
    exports: HashMap<String, String>,
    /// `(exported, specifier, imported)` of `export { imported as exported } from specifier`.
    reexports: Vec<(String, String, String)>,
    /// Specifiers of `export * from`.
    stars: Vec<String>,
    /// The top-level names others may read: those it exports, and its `var`s and functions.
    top: Vec<String>,
}

#[cfg(feature = "aot-dynamic")]
fn lower(source: &Source) -> Result<Lowered<'static>, String> {
    let mut out = Lowered {
        body: Vec::new().into(), exports: HashMap::new(), reexports: Vec::new(), stars: Vec::new(), top: Vec::new(),
    };
    let unsupported = |what: &str| format!("{}: {what} is not supported", source.path);
    for stmt in &source.body {
        match stmt {
            Stmt::Import(_) => {}
            Stmt::ExportDecl(inner) => {
                let mut names = Vec::new();
                declared(inner, &mut names);
                for n in names {
                    out.exports.insert(n.clone(), n.clone());
                    out.top.push(n);
                }
                out.body.to_mut().push((**inner).clone());
            }
            Stmt::ExportNamed { specs, source: None } => {
                for s in specs {
                    out.exports.insert(s.exported.clone(), s.local.clone());
                }
            }
            Stmt::ExportNamed { specs, source: Some(from) } => {
                for s in specs {
                    out.reexports.push((s.exported.clone(), from.to_string(), s.local.clone()));
                }
            }
            Stmt::ExportAll { source: from, exported: None } => out.stars.push(from.to_string()),
            Stmt::ExportAll { source: from, exported: Some(name) } => {
                out.reexports.push((name.to_string(), from.to_string(), "*".to_string()));
            }
            Stmt::ExportDefault(inner) => match &**inner {
                Stmt::Expr(e) => {
                    out.body.to_mut().push(Stmt::VarDecl {
                        kind: DeclKind::Const,
                        decls: vec![(Pattern::Ident("*default*".into()), Some(e.clone()))],
                    });
                    out.exports.insert("default".into(), "*default*".into());
                    out.top.push("*default*".into());
                }
                decl @ (Stmt::FuncDecl(_) | Stmt::ClassDecl(_)) => {
                    let mut names = Vec::new();
                    declared(decl, &mut names);
                    let Some(n) = names.pop() else { return Err(unsupported("an anonymous default declaration")) };
                    out.exports.insert("default".into(), n.clone());
                    out.top.push(n);
                    out.body.to_mut().push(decl.clone());
                }
                _ => return Err(unsupported("this default export")),
            },
            other => {
                // Lexical names are the module's own; `var` and functions are those of the global
                // object in a script.
                let lexical = matches!(other, Stmt::ClassDecl(_)) || matches!(other, Stmt::VarDecl { kind, .. } if *kind != DeclKind::Var);
                if !lexical { declared(other, &mut out.top); }
                out.body.to_mut().push(other.clone());
            }
        }
    }
    for local in out.exports.values() {
        if !out.top.contains(local) { out.top.push(local.clone()); }
    }
    Ok(out)
}

#[cfg(feature = "aot-dynamic")]
fn owned_names<K>(entries: Vec<(K, &'static str)>) -> Vec<(K, String)> {
    entries.into_iter().map(|(k, n)| (k, n.to_string())).collect()
}

#[cfg(feature = "aot-dynamic")]
fn module_library() -> Library {
    Library {
        globals: library::globals(),
        methods: library::methods().into_iter().map(|(k, n, i)| (k, n.to_string(), i)).collect(),
        properties: library::properties().into_iter().map(|(k, n, i)| (k, n.to_string(), i)).collect(),
        hooks: owned_names(library::hooks()),
        kinds: owned_names(library::kind_names()),
        errors: owned_names(vec![
            (MISSING, "ReferenceError"), (TYPE, "TypeError"), (BOUNDS, "RangeError"), (abi::MALFORMED, "SyntaxError"),
            (abi::NOT_CALLABLE, "TypeError"), (abi::NOT_ITERABLE, "TypeError"), (abi::STACK_LIMIT, "RangeError"),
            (abi::DOMAIN, "RangeError"), (abi::OVERFLOW, "RangeError"), (abi::ZERO_DIVISION, "RangeError"), (ENCODING, "URIError"),
        ]),
        views: owned_names(library::views()),
        messages: owned_names(library::messages()),
        ..Library::default()
    }
}

/// Scan every module, and again when the first scan found what it had to know from the start. Returns the
/// facts and the errors, with the index of their module and their position.
///
/// Text that the program makes a function of is part of the program, unless the program `compiles` it
/// when it runs.
fn scan(lowered: &[Lowered<'_>], strict: bool, compiles: bool) -> (Facts, Vec<(usize, u32, String)>) {
    let run = |mut scan: Scan| {
        let mut errors = Vec::new();
        for (o, module) in lowered.iter().enumerate() {
            let before = scan.facts.errors.len();
            scan.module(&module.body, strict, module.top.iter().cloned());
            errors.extend(scan.facts.errors[before..].iter().map(|(pos, msg)| (o, *pos, msg.clone())));
        }
        (scan, errors)
    };
    let (first, errors) = run(Scan::new(compiles));
    if !first.incomplete() {
        return (first.facts, errors);
    }
    let (second, errors) = run(Scan::again(first));
    (second.facts, errors)
}

/// Compile `sources` (path, text) as one program: modules initialize in dependency order, and the module
/// nobody imports last is the program's own.
#[cfg(feature = "aot-dynamic")]
pub(crate) fn compile(
    compiler: &mut Backend, sources: &[(String, String)], strict_module: bool, keep: &[bool],
) -> Result<(), String> {
    let module = build_with_source(sources, strict_module, &|spec| compiler.native(spec), keep)?;
    compiler.add_program(module)
}

#[cfg(all(test, feature = "aot-dynamic"))]
fn build(sources: &[(String, String)], strict_module: bool, native: &dyn Fn(&str) -> bool) -> Result<Module, String> {
    build_with_source(sources, strict_module, native, &[])
}

/// Retain the function ranges of just this input. The parser can also have
/// separate source buffers for functions parsed from constant text.
#[cfg(feature = "aot-dynamic")]
fn keep_functions(c: &mut Compiler<'_>, first: usize) {
    use crate::ast::FnSource;
    use crate::srctext::Src;
    use lumen_vm::ir::FunctionSource;
    use std::sync::Arc;

    let mut groups = HashMap::new();
    for (&id, f) in c.sources.range(first..) {
        if let FnSource::Range { src: Src::Flat(src), start, end } = &f.source {
            let (_, ranges) = groups.entry(src.as_ptr()).or_insert_with(|| (src.as_ref(), Vec::new()));
            ranges.push((id, *start, *end));
        }
    }
    for (src, functions) in groups.into_values() {
        let ranges: Vec<_> = functions.iter().map(|&(_, start, end)| (start, end)).collect();
        let (map, text) = crate::snapshot::KeepMap::build(src, &ranges, None);
        let text: Arc<str> = text.into();
        for (id, start, end) in functions {
            if let (Some(code), Some((start, end))) = (c.functions.get_mut(&id), map.map(start, end)) {
                code.source = Some(FunctionSource { text: text.clone(), start, end });
            }
        }
    }
}

/// The program of [`compile`]. `native` tells which modules the embedder provides.
#[cfg(feature = "aot-dynamic")]
fn build_with_source(
    sources: &[(String, String)], strict_module: bool, native: &dyn Fn(&str) -> bool, keep: &[bool],
) -> Result<Module, String> {
    let mut files = Vec::new();
    for (path, text) in sources {
        files.push(parse(path, text, strict_module)?);
    }
    let texts: Vec<&str> = sources.iter().zip(&files).map(|((_, text), file)| file.plain.as_deref().unwrap_or(text)).collect();
    let prelude = library::prelude(&texts);
    let mut parsed = Vec::new();
    parsed.push(parse("<definitions>", library::DEFINITIONS, strict_module)?);
    if !prelude.is_empty() {
        parsed.push(parse("<prelude>", &prelude, strict_module)?);
    }
    parsed.append(&mut files);
    let all_paths: Vec<String> = parsed.iter().map(|s| s.path.clone()).collect();
    let mut deps = vec![Vec::new(); parsed.len()];
    for (n, s) in parsed.iter().enumerate() {
        for (spec, _) in &s.imports {
            match resolve_spec(&all_paths, &s.path, spec) {
                Some(target) => deps[n].push(target),
                None if native(spec) => {}
                None => return Err(format!("{}: cannot resolve import {spec}", s.path)),
            }
        }
    }
    let mut state = vec![0u8; parsed.len()];
    let mut order = Vec::new();
    for n in 0..parsed.len() {
        visit(n, &deps, &mut state, &mut order);
    }
    let ordinal: HashMap<usize, usize> = order.iter().enumerate().map(|(o, &n)| (n, o)).collect();
    let paths: Vec<String> = order.iter().map(|&n| parsed[n].path.clone()).collect();
    let mut lowered = Vec::new();
    for &n in &order {
        lowered.push(lower(&parsed[n])?);
    }
    let last = order.len().saturating_sub(1);
    let mut modules = Vec::new();
    let mut natives: Vec<(String, Vec<String>)> = Vec::new();
    for (o, &n) in order.iter().enumerate() {
        let mut imports = HashMap::new();
        let mut bound = HashMap::new();
        for (spec, specs) in &parsed[n].imports {
            let Some(found) = resolve_spec(&all_paths, &parsed[n].path, spec) else {
                let at = match natives.iter().position(|(s, _)| s == spec) {
                    Some(at) => at,
                    None => { natives.push((spec.clone(), Vec::new())); natives.len() - 1 }
                };
                for s in specs {
                    let (local, member) = match s {
                        ImportSpec::Default(local) | ImportSpec::Namespace(local) => (local, None),
                        ImportSpec::Named { imported, local } => (local, Some(imported.as_str())),
                        _ => return Err(format!("{}: this import form is not supported", parsed[n].path)),
                    };
                    if let Some(m) = member {
                        if !natives[at].1.iter().any(|x| x == m) { natives[at].1.push(m.to_string()); }
                    }
                    bound.insert(local.clone(), native_global(spec, member));
                }
                continue;
            };
            let target = ordinal[&found];
            for s in specs {
                match s {
                    ImportSpec::Default(local) => imports.insert(local.clone(), (target, "default".to_string())),
                    ImportSpec::Named { imported, local } => imports.insert(local.clone(), (target, imported.clone())),
                    ImportSpec::Namespace(local) => imports.insert(local.clone(), (target, "*".to_string())),
                    _ => return Err(format!("{}: this import form is not supported", parsed[n].path)),
                };
            }
        }
        modules.push((o, n, imports, bound));
    }
    let big = parsed.iter().any(|s| s.bigint);
    let mut infos: Vec<ModuleInfo> = Vec::new();
    for (o, n, imports, bound) in modules {
        infos.push(ModuleInfo {
            path: parsed[n].path.clone(),
            script: !strict_module,
            strict: strict_module,
            prefix: if o == last { String::new() } else { format!("m{o}:") },
            imports,
            natives: bound,
            exports: HashMap::new(),
            lines: Some(parsed[n].lines.clone()),
            len: parsed[n].len,
            declared: false,
            defines: n == 0,
        });
    }
    for o in 0..infos.len() {
        let n = order[o];
        let mut exports: HashMap<String, (usize, String)> =
            lowered[o].exports.iter().map(|(e, l)| (e.clone(), (o, l.clone()))).collect();
        let from = |spec: &String| -> Result<usize, String> {
            let found = resolve_spec(&all_paths, &parsed[n].path, spec).ok_or("unresolved re-export")?;
            Ok(ordinal[&found])
        };
        for (exported, spec, imported) in &lowered[o].reexports {
            let t = from(spec)?;
            let found = infos.get(t).and_then(|m| m.exports.get(imported)).cloned();
            exports.insert(exported.clone(), found.unwrap_or((t, imported.clone())));
        }
        for spec in &lowered[o].stars {
            let t = from(spec)?;
            if let Some(m) = infos.get(t) {
                for (name, at) in &m.exports {
                    if name != "default" {
                        exports.entry(name.clone()).or_insert_with(|| at.clone());
                    }
                }
            }
        }
        infos[o].exports = exports;
    }
    let program = Program { modules: infos, big, paths: paths.clone() };
    let (facts, errors) = scan(&lowered, strict_module, false);
    if let Some((o, pos, msg)) = errors.first() {
        let (line, _) = program.position(*o, *pos).unwrap_or((0, 0));
        return Err(format!("{}:{line}: {msg}", paths[*o]));
    }
    let mut c = Compiler::new(&program, &facts);
    c.annotations = order.iter().map(|&n| parsed[n].annotations.take()).collect();
    let waits: Vec<bool> = lowered.iter().map(|l| strict_module && crate::ast::waits(&l.body)).collect();
    let (mut ids, mut definitions) = (Vec::new(), Vec::new());
    for (o, module) in lowered.iter().enumerate() {
        c.module = o;
        if program.modules[o].defines {
            definitions = c.definitions(&module.body)?;
            continue;
        }
        let name = format!("<module {}>", paths[o]);
        let first = c.serial + 1;
        ids.push(c.module(&name, &module.body, strict_module, waits[o])?);
        // The definitions and the synthetic prelude, when present, precede the inputs. The
        // compilation order can differ from their order in the bundle.
        let input = order[o].checked_sub(parsed.len() - sources.len());
        if input.and_then(|n| keep.get(n)) == Some(&true) { keep_functions(&mut c, first); }
    }
    let mut functions = std::mem::take(&mut c.functions);
    if !natives.is_empty() {
        let at = c.serial();
        functions.insert(at, native_modules(&natives)?);
        ids.insert(0, at);
    }
    let init = if waits.iter().any(|w| *w) {
        let at = c.serial();
        let mut b = Builder::new("<program>", 0);
        let traits = &mut b.function().traits;
        traits.asynchronous = true;
        traits.promise = true;
        for &id in &ids {
            let (callee, result) = (b.reg(), b.reg());
            b.emit(Op::Closure { dst: callee, function: id, captures: vec![] });
            b.call(result, callee, Args::none());
            b.emit(Op::Await { dst: result, src: result });
        }
        b.ret(Args::none());
        functions.insert(at, b.finish()?);
        vec![at]
    } else {
        ids
    };
    let mut module = Module {
        rules: rules(strict_module),
        usual: Default::default(),
        functions: Vec::new(),
        init,
        exports: Vec::new(),
        // Only a generator or asynchronous function suspends, in its own body. A call of one gives an object.
        suspends: false,
        library: Library { definitions, ..module_library() },
        layouts: Vec::new(),
        ..Module::default()
    };
    module.link(functions)?;
    Ok(module)
}

#[cfg(all(test, feature = "aot-dynamic"))]
#[test]
fn selected_functions_share_text_without_retaining_the_prelude_or_other_inputs() {
    let program = include_str!("../../../../examples/console-gc/programs/javascript/function_spelling.js");
    let sources = [
        ("hidden.js".to_string(), "function hidden() { return 1; }".to_string()),
        ("main.js".to_string(), program.to_string()),
    ];
    let plain = build(&sources, false, &|_| false).unwrap();
    assert!(plain.functions.iter().all(|f| f.source.is_none()));
    let module = build_with_source(&sources, false, &|_| false, &[false, true]).unwrap();
    let spans: Vec<_> = module.functions.iter().filter_map(|f| f.source.as_ref()).collect();
    assert_eq!(spans.len(), 2);
    assert!(std::sync::Arc::ptr_eq(&spans[0].text, &spans[1].text));
    assert!(!spans[0].text.contains("console.log"));
    let expected = include_str!("../../tests/fixtures/compiled/function_spelling.txt").lines().next().unwrap();
    assert!(spans.iter().any(|s| &s.text[s.start as usize..s.end as usize] == expected));
}

/// A well-known symbol, such as `Symbol.iterator`.
fn symbol(name: &str) -> lumen_vm::ir::Const { lumen_vm::ir::Const::Symbol(format!("Symbol.{name}").into_bytes()) }
