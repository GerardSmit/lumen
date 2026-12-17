//! Resolve one closed set of synchronous ES modules, using the existing
//! bundler's resolved edges. Bindings are live slots, not copied imports.
//! All lexical reads at startup are known, so a temporal-dead-zone read
//! becomes a sticky failed initializer in the exact evaluation order.
use super::{CompileOptions, CompiledUnit, SourceKind};
use crate::ast::{ArrayElem, DeclKind, Expr, Function, ImportSpec, Pattern, Stmt};
use crate::bytecode::{shared, Chunk, JsLang};
use lumen_vm::bytecode::jit::llvm::{Compiler, NumericInit, NumericOp, NumericTarget};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

type Chunks = Vec<(Rc<Chunk>, usize)>;
type Slots = BTreeMap<String, (u32, bool)>;

#[derive(Clone, Default)]
pub struct NumericModules {
    units: Vec<Unit>,
    next: u32,
}

#[derive(Clone)]
struct Unit {
    path: PathBuf,
    chunks: Chunks,
    slots: Slots,
    functions: BTreeMap<String, String>,
    exports: BTreeMap<String, String>,
    imports: Vec<(String, Vec<(String, String)>)>,
    declarations: Vec<(u32, Initial)>,
}

#[derive(Clone)]
enum Initial {
    Constant(f64),
    Copy(String),
    Dynamic(NumericInit),
}

impl NumericModules {
    /// Capture lexical evidence before the bundler strips source offsets.
    /// Hosted and ordinary scalar compilation still consume a unit directly.
    #[allow(clippy::too_many_arguments)]
    pub fn compile(
        &mut self, path: &Path, src: &str, kind: SourceKind, opts: CompileOptions,
        jsx: Option<(bool, &crate::JsxOptions)>, original_ts: Option<&str>, compiler: &mut Compiler,
    ) -> Result<CompiledUnit, String> {
        CompiledUnit::compile_into(path, src, kind, opts, jsx, original_ts, compiler, self)
    }

    pub(super) fn push(
        &mut self, path: &Path, body: &[Stmt], functions: &[Rc<Function>], chunks: Chunks,
        compiler: &Compiler, line: impl Fn(u32) -> u32,
    ) -> Result<(), String> {
        let mut unit = Unit {
            path: path.into(), chunks, slots: BTreeMap::new(), functions: BTreeMap::new(),
            exports: BTreeMap::new(), imports: vec![], declarations: vec![],
        };
        let mut seen = BTreeSet::new();
        let mut declare = |name: &str| {
            if compiler.native_binding(name).is_some() || !seen.insert(name.to_owned()) {
                return Err(format!("ambiguous JS binding {name}"));
            }
            Ok(())
        };
        let mut export = |name: &str, local: &str| {
            if unit.exports.insert(name.to_owned(), local.to_owned()).is_some() {
                return Err(format!("duplicate JS export {name}"));
            }
            Ok(())
        };
        for stmt in body {
            let (decl, public) = match stmt {
                Stmt::ExportDecl(inner) => (&**inner, true),
                other => (other, false),
            };
            match decl {
                Stmt::Import(import) if import.attr_type.is_none() => {
                    let mut names = Vec::new();
                    for spec in &import.specs {
                        let ImportSpec::Named { imported, local } = spec else {
                            return Err("closed JS imports require named bindings".into());
                        };
                        declare(local)?;
                        names.push((imported.clone(), local.clone()));
                    }
                    unit.imports.push((import.source.to_string(), names));
                }
                Stmt::ExportNamed { specs, source: None } => {
                    for binding in specs { export(&binding.exported, &binding.local)?; }
                }
                Stmt::FuncDecl(f) => {
                    let name = f.name.as_deref().ok_or("unnamed closed JS function")?;
                    declare(name)?;
                    unit.functions.insert(name.to_owned(), format!("{}::{name}", self.units.len()));
                    if public { export(name, name)?; }
                }
                Stmt::VarDecl { kind: kind @ (DeclKind::Let | DeclKind::Const), decls } => {
                    for (pattern, init) in decls {
                        let (Pattern::Ident(name), Some(expr)) = (pattern, init) else {
                            return Err("closed JS state requires numeric initializers".into());
                        };
                        declare(name)?;
                        if public { export(name, name)?; }
                        let slot = self.next;
                        self.next = slot.checked_add(1).ok_or("too many JS bindings")?;
                        unit.slots.insert(name.clone(), (slot, matches!(kind, DeclKind::Let)));
                        let init = match expr {
                            Expr::Num(n) => Initial::Constant(*n),
                            Expr::Ident(name) => Initial::Copy(name.clone()),
                            Expr::Call { callee, args, optional: false, pos } => {
                                let Expr::Ident(name) = &**callee else {
                                    return Err("dynamic initializer requires the runtime".into());
                                };
                                let line = line(*pos);
                                if let [ArrayElem::Item(Expr::Str(s))] = &args[..] {
                                    Initial::Dynamic(NumericInit::Bytes {
                                        slot, name: name.clone(), data: s.as_bytes().to_vec(), line,
                                    })
                                } else {
                                    let args = args.iter().map(|arg| match arg {
                                        ArrayElem::Item(Expr::Num(n)) => Ok(*n),
                                        _ => Err("a numeric initializer requires literal arguments"),
                                    }).collect::<Result<Vec<_>, _>>()?;
                                    Initial::Dynamic(NumericInit::Native { slot, name: name.clone(), args, line })
                                }
                            }
                            _ => return Err("unsupported numeric JS initializer".into()),
                        };
                        unit.declarations.push((slot, init));
                    }
                }
                _ => return Err("closed JS exports require plain declarations".into()),
            }
        }
        if unit.functions.len() != functions.len()
            || functions.iter().any(|f| !unit.functions.contains_key(f.name.as_deref().unwrap_or_default()))
        {
            return Err("shadowed or nested JS bindings require the runtime".into());
        }
        self.units.push(unit);
        Ok(())
    }

    /// Evaluate dependencies depth first and at most once. Re-entering an
    /// active synchronous module exposes its already initialized bindings.
    pub fn finish(
        mut self, compiler: &mut Compiler, links: Vec<(PathBuf, String, PathBuf)>,
        mut register: impl FnMut(&Path) -> Result<(u32, bool), String>,
    ) -> Result<(), String> {
        if self.units.is_empty() { return Err("missing closed JS entry".into()); }
        let paths: BTreeMap<_, _> = self.units.iter().enumerate()
            .map(|(i, m)| (m.path.clone(), i)).collect();
        if paths.len() != self.units.len() { return Err("ambiguous JS module identity".into()); }
        let mut edges = BTreeMap::new();
        for (from, spec, to) in links {
            let Some(&target) = paths.get(&to) else { continue };
            if edges.insert((from, spec), target).is_some_and(|id| id != target) {
                return Err("inconsistent JS import resolution".into());
            }
        }
        let mut deps = vec![vec![]; self.units.len()];
        for (i, unit) in self.units.iter().enumerate() {
            for (spec, _) in &unit.imports {
                let key = (unit.path.clone(), spec.clone());
                let Some(&target) = edges.get(&key) else {
                    return Err(format!("{}: unresolved closed JS import {spec:?}", unit.path.display()));
                };
                deps[i].push(target);
            }
        }
        resolve_imports(&mut self.units, &deps)?;

        let order = evaluation_order(&deps);
        if order.len() != self.units.len() {
            return Err("closed JS exports require one reachable static dependency graph".into());
        }
        let mut ready = BTreeSet::new();
        let mut modules = vec![];
        for unit in &self.units {
            let (module, first) = register(&unit.path)?;
            modules.push((module, first));
            for (n, &(id, ref init)) in unit.declarations.iter().enumerate() {
                let initial = if let Initial::Constant(n) = init { *n } else { 0.0 };
                compiler.numeric_binding(module, n as u32, id, initial)?;
                if !first { ready.insert(id); }
            }
        }
        for i in order {
            let (module, first) = modules[i];
            if !first { continue; }
            let unit = &mut self.units[i];
            let mut plan = vec![];
            for (slot, init) in std::mem::take(&mut unit.declarations) {
                match init {
                    Initial::Constant(_) => {}
                    Initial::Copy(name) => {
                        let &(from, _) = unit.slots.get(&name)
                            .ok_or_else(|| format!("unresolved JS initializer {name}"))?;
                        if !ready.contains(&from) {
                            plan.push(NumericInit::Fail(lumen_vm::init::UNINITIALIZED));
                        } else {
                            plan.push(NumericInit::Copy { slot, from });
                        }
                    }
                    Initial::Dynamic(op) => plan.push(op),
                }
                ready.insert(slot);
            }
            compiler.initialize_module(module, &plan, unit.path.to_str().filter(|s| !s.is_empty()))?;
        }

        let mut engine = crate::Engine::new();
        let lang = JsLang::of(&mut engine.interp);
        let mut bodies = Vec::new();
        for (i, unit) in self.units.iter().enumerate() {
            let math = !unit.slots.contains_key("Math") && compiler.native_binding("Math").is_none()
                && !unit.functions.contains_key("Math");
            for (chunk, arity) in &unit.chunks {
                let mut body = shared::numeric_body(chunk, *arity, math, &unit.slots, compiler)?;
                body.private = i != 0;
                body.source = unit.path.to_str().filter(|s| !s.is_empty()).map(str::to_owned);
                body.binding = Some(unit.functions.get(&body.proto.name.to_string())
                    .ok_or("lost JS function identity")?.clone());
                for op in body.ops.values_mut() {
                    if let NumericOp::Bind { target: NumericTarget::Function(name), .. } = op {
                        *name = unit.functions.get(name).cloned().unwrap_or_else(|| format!("{i}::{name}"));
                    }
                }
                bodies.push(body);
            }
        }
        compiler.add_numeric(lang, &bodies)?;
        Ok(())
    }
}

/// Resolve indirect named exports to their original lexical declaration.
/// Collect requests first so traversal order cannot change what is accepted.
/// An alias cycle with no base declaration is an unresolved export.
fn resolve_imports(units: &mut [Unit], deps: &[Vec<usize>]) -> Result<(), String> {
    let mut aliases = BTreeMap::new();
    for (i, unit) in units.iter().enumerate() {
        for ((_, names), &target) in unit.imports.iter().zip(&deps[i]) {
            for (imported, local) in names {
                aliases.insert((i, local.clone()), (target, imported.clone()));
            }
        }
    }
    for ((i, local), (target, name)) in &aliases {
        let mut seen = BTreeSet::new();
        let (mut owner, mut export) = (*target, name);
        loop {
            let provider = &units[owner];
            let source = provider.exports.get(export)
                .ok_or_else(|| format!("missing JS export {export} from {}", provider.path.display()))?;
            if !seen.insert((owner, export)) {
                return Err(format!("cyclic JS export alias {export} in {}", provider.path.display()));
            }
            if let Some((next, imported)) = aliases.get(&(owner, source.clone())) {
                owner = *next;
                export = imported;
            } else if let Some(&(slot, _)) = provider.slots.get(source) {
                units[*i].slots.insert(local.clone(), (slot, false));
                break;
            } else if let Some(function) = provider.functions.get(source).cloned() {
                units[*i].functions.insert(local.clone(), function);
                break;
            } else {
                return Err(format!("unresolved JS re-export {export}"));
            }
        }
    }
    Ok(())
}

/// Iterative DFS avoids consuming the compiler's stack for a long chain.
/// Record edges in declaration order. Repeated dependencies and cycles
/// both see the first visit and never enqueue a second evaluation.
fn evaluation_order(deps: &[Vec<usize>]) -> Vec<usize> {
    let mut order = Vec::new();
    let mut seen = vec![false; deps.len()];
    let mut work = vec![(0, false)];
    while let Some((at, done)) = work.pop() {
        if done {
            order.push(at);
        } else if !std::mem::replace(&mut seen[at], true) {
            work.push((at, true));
            work.extend(deps[at].iter().rev().map(|&id| (id, false)));
        }
    }
    order
}

#[cfg(test)]
mod tests {
    use super::*;

    fn forward(local: &str, imported: &str) -> Unit {
        Unit {
            path: local.into(), chunks: vec![], slots: Slots::new(), functions: BTreeMap::new(),
            exports: BTreeMap::from([(local.into(), local.into())]),
            imports: vec![("next".into(), vec![(imported.into(), local.into())])],
            declarations: vec![],
        }
    }

    #[test]
    fn indirect_live_bindings_resolve_by_identity_and_stay_read_only() {
        let mut units = [forward("a", "b"), forward("b", "c"), forward("c", "a")];
        let deps = [vec![1], vec![2], vec![0]];
        let error = resolve_imports(&mut units, &deps).unwrap_err();
        assert!(error.contains("cyclic JS export alias"));
        units[2].imports.clear();
        units[2].slots.insert("c".into(), (17, true));
        resolve_imports(&mut units, &deps).unwrap();
        assert_eq!(units[0].slots["a"], (17, false));
        assert_eq!(units[1].slots["b"], (17, false));
        assert_eq!(units[2].slots["c"], (17, true));
        units[2].exports.clear();
        assert!(resolve_imports(&mut units, &deps).unwrap_err().contains("missing JS export c"));
    }

    #[test]
    fn dependencies_before_body_including_cycles_and_diamonds() {
        assert_eq!(super::evaluation_order(&[vec![1, 2], vec![3], vec![3], vec![0]]), [3, 1, 2, 0]);
        assert_eq!(super::evaluation_order(&[vec![2, 1, 2], vec![0], vec![]]), [2, 1, 0]);
    }
}
