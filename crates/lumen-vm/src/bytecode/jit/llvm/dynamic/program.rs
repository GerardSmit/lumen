//! Compile every function of a program, then emit its image and the host entry points.
use super::{body, image, twin};
use crate::aot_abi::dynamic::{self as abi, Rules, Service};
use crate::bytecode::jit::llvm::Compiler;
use crate::ir::{self, Global};
use lumen_llvm::{Import, Module, Unwind};
use lumen_codegen::{FuncRef, Function, FunctionBuilder, IntCC, MemKind, Signature, Type, Value};
use std::collections::{BTreeMap, BTreeSet};

const SERVICE: u32 = (1 << 25) + 0x1000;
const HOST: u32 = (1 << 25) + 0x2000;
const BODY: u32 = (1 << 27) + 0x10_0000;
const IMAGE: u32 = (1 << 24) + 0xff_ffff;

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub(super) enum Host { Open, Code, Run, Call, ContinueAt }

/// Prints how long the steps of a compilation take when `LUMEN_OPT_STATS` is set.
struct Phases(Option<std::time::Instant>);

impl Phases {
    fn new() -> Self { Self(std::env::var_os("LUMEN_OPT_STATS").map(|_| std::time::Instant::now())) }

    fn end(&mut self, name: &str) {
        if let Some(start) = &mut self.0 {
            eprintln!("[native] {name}: {} ms", start.elapsed().as_millis());
            *start = std::time::Instant::now();
        }
    }
}

impl Host {
    fn contract(self) -> (&'static str, Vec<Type>, &'static [(usize, u32)]) {
        use Type::{I32, I64};
        match self {
            Self::Open => ("lumen_v1_module_open", vec![I64, I64, I32], &[(0, 1), (1, 1)]),
            Self::Code => ("lumen_v1_module_code", vec![I64, I32, I64], &[(0, 1), (2, 1)]),
            Self::Run => ("lumen_v1_module_run", vec![I64, I32], &[(0, 1)]),
            Self::Call => ("lumen_v1_module_call", vec![I64, I32, I64, I32, I64], &[(0, 1), (2, 1), (4, 1)]),
            Self::ContinueAt => ("lumen_v1_continue_at", vec![I64, I32], &[(0, 1)]),
        }
    }
}

pub(super) struct Build<'p> {
    pub ir: &'p ir::Module,
    pub module: &'p mut Module,
    pub pool: image::Pool,
    declared: BTreeSet<u32>,
    callees: Vec<u32>,
    callee_sites: BTreeMap<String, u32>,
    /// The rule sets of the program, the module's first. See `ir::Module::rule_sets`.
    pub sets: Vec<Rules>,
    /// What is known about the registers of every function, see `ir::infer`.
    pub types: Vec<ir::infer::Types>,
    /// Field sites given a cache so far.
    pub caches: u32,
    /// Method call sites given a cache so far.
    pub methods: u32,
    /// Call sites that keep their callee so far, numbered from 1.
    pub calls: u32,
    /// The argument counts whose direct call helper is defined, one bit each.
    pub direct: u128,
}

/// The flags of a function in the image.
pub(super) fn flags(t: &ir::Traits) -> u32 {
    [
        (t.variadic, abi::VARARG), (t.generator, abi::GENERATOR_BODY), (t.asynchronous, abi::ASYNC_BODY), (t.promise, abi::PROMISE_BODY),
        (t.method, abi::METHOD_BODY), (t.collects_named, abi::COLLECT_NAMED), (t.defaults_captured, abi::DEFAULTS_UPVALUE),
        (t.named_defaults_captured, abi::NAMED_DEFAULTS_UPVALUE), (t.traced, abi::TRACED), (t.marks_missing, abi::MARKS_MISSING),
        (t.primed, abi::PRIMED_BODY),
    ].into_iter().fold(0, |flags, (on, bit)| flags | if on { bit } else { 0 })
}

/// The flags of a function: its traits, and whether it reads the class that constructs it.
pub(super) fn function_flags(f: &ir::Function) -> u32 {
    let reads_target = f.code.iter().any(|i| matches!(i.op, ir::Op::NewTarget { .. }));
    flags(&f.traits) | if reads_target { abi::READS_NEW_TARGET } else { 0 }
}

pub(super) type Refs = BTreeMap<u32, FuncRef>;

pub(super) fn body_signature() -> Signature {
    Signature::new(vec![Type::I64, Type::I64, Type::I32], vec![Type::I32])
}

impl Build<'_> {
    /// The index of a set of rules in the image, which services find in the frame of the caller.
    /// None when the program has one set: services then read the module's.
    pub(super) fn rule_index(&self, rules: Rules) -> Result<Option<u32>, String> {
        if self.sets.len() < 2 { return Ok(None); }
        match self.sets.iter().position(|set| *set == rules) {
            Some(n) => Ok(Some(n as u32)),
            None => Err("an operation follows rules the program does not list".into()),
        }
    }

    /// The call site number (one based) of a callee spelling.
    pub(super) fn callee(&mut self, spelling: &str) -> u32 {
        if let Some(&site) = self.callee_sites.get(spelling) { return site; }
        let site = self.callees.len() as u32 + 1;
        let text = self.pool.text(spelling);
        self.callees.push(text);
        self.callee_sites.insert(spelling.to_string(), site);
        site
    }

    pub(super) fn service(&mut self, b: &mut FunctionBuilder<'_>, refs: &mut Refs, service: Service) -> Result<FuncRef, String> {
        use Type::{I32, I64};
        let sig = Signature::new(vec![I64, I64, I32, I32, I32, I32], vec![I32]);
        self.import(b, refs, SERVICE + service as u32, service.symbol(), sig, &[(0, 1), (1, 8)])
    }

    pub(super) fn host(&mut self, b: &mut FunctionBuilder<'_>, refs: &mut Refs, host: Host) -> Result<FuncRef, String> {
        let (name, params, pointers) = host.contract();
        self.import(b, refs, HOST + host as u32, name, Signature::new(params, vec![Type::I32]), pointers)
    }

    fn import(
        &mut self, b: &mut FunctionBuilder<'_>, refs: &mut Refs, id: u32, name: &str,
        sig: Signature, pointers: &[(usize, u32)],
    ) -> Result<FuncRef, String> {
        if let Some(&f) = refs.get(&id) { return Ok(f); }
        if self.declared.insert(id) {
            self.module.import(id, name, sig.clone(), Import { pointers, pointer_result: None, unwind: Unwind::May })?;
        }
        let f = b.func.import_function(sig, id);
        refs.insert(id, f);
        Ok(f)
    }
}

/// Library entries a program cannot name are left out of its image.
fn used(value: &Global, texts: &BTreeSet<Vec<u8>>) -> Global {
    match value {
        Global::Library(fields) => Global::Library(fields.iter()
            .filter(|(name, _)| texts.contains(name.as_bytes()))
            .map(|(name, v)| (name.clone(), used(v, texts))).collect()),
        Global::Callable { call, construct, fields } => Global::Callable {
            call: *call,
            construct: *construct,
            fields: fields.iter()
                .filter(|(name, _)| texts.contains(name.as_bytes()))
                .map(|(name, v)| (name.clone(), used(v, texts))).collect(),
        },
        other => other.clone(),
    }
}

impl Compiler {
    /// Add a whole program. Exports `lumen_program_open` and
    /// `lumen_program_main`, and one wrapper per requested numeric export
    /// with the managed C ABI: context, doubles, pointer to the result.
    pub fn add_program(&mut self, mut program: ir::Module) -> Result<(), String> {
        if !self.standalone() || self.compiled != 0 {
            return Err("a dynamic program needs its own standalone module".into());
        }
        let mut phases = Phases::new();
        program.spell();
        program.prepare()?;
        program.declare();
        program.fit();
        phases.end("prepare");
        if std::env::var_os("LUMEN_VM_JIT_LOG").is_some() { eprintln!("[llvm] program\n{program}"); }
        let requested = std::mem::take(&mut self.dynamic_exports);
        let mut build = Build {
            ir: &program, module: &mut self.module, pool: image::Pool::default(), declared: BTreeSet::new(),
            callees: Vec::new(), callee_sites: BTreeMap::new(), sets: program.rule_sets(), types: ir::infer::module(&program),
            caches: 0, methods: 0, calls: 0, direct: 0,
        };
        phases.end("types");
        let mut functions = Vec::new();
        let (sites, plans) = twin::define(&mut build)?;
        phases.end("twins");
        for (n, plan) in plans.into_iter().enumerate() {
            let info = &program.functions[n];
            let (f, registers) = body::lower(&mut build, &sites, plan, n as u32).map_err(|why| format!("cannot compile {}: {why}", info.name))?;
            let id = BODY + n as u32;
            build.module.define_local(id, &f, &[0, 1], &[], 0, true)?;
            build.module.callback(id, id, &body_signature(), &[0, 1])?;
            let small = |n: usize, what: &str| u16::try_from(n).map_err(|_| format!("cannot compile {}: too many {what}", info.name));
            functions.push(image::FunctionRecord {
                name: build.pool.text(&info.name),
                flags: function_flags(info),
                registers: small(registers, "registers")?,
                params: small(info.params, "parameters")?,
                required: small(info.required, "parameters")?,
                upvalues: small(info.captures, "captures")?,
                names: info.names.iter().map(|s| build.pool.text(s)).collect(),
                only_positional: small(info.only_positional, "parameters")?,
                only_named: small(info.only_named, "parameters")?,
                defaults: {
                    let last = info.defaults.iter().rposition(Option::is_some).map_or(0, |at| at + 1);
                    info.defaults[..last].iter().map(|d| d.as_ref().map_or(abi::NONE, |value| build.pool.add(value))).collect()
                },
            });
        }

        phases.end("functions");

        let callees = std::mem::take(&mut build.callees);
        let mut img = image::Image {
            pool: std::mem::take(&mut build.pool), functions, globals: Default::default(), methods: Default::default(),
            hooks: Default::default(), kinds: Default::default(), errors: Default::default(), callees: Default::default(), exports: Default::default(),
        };
        for &text in &callees { img.callees.add(None, &[text]); }
        let library = &program.library;
        for (code, name) in &library.errors {
            let name = img.pool.text(name);
            img.errors.add(None, &[*code, name]);
        }
        for (variant, template) in &library.messages {
            let name = img.pool.text(template);
            img.errors.add(None, &[abi::MESSAGE | variant, name]);
        }
        for (hook, name) in &library.hooks {
            let name = img.pool.text(name);
            img.hooks.add(Some(*hook as u8), &[name]);
        }
        for (kind, name) in &library.kinds {
            let name = img.pool.text(name);
            img.kinds.add(Some(*kind), &[name]);
        }
        for (name, f) in &program.exports {
            let name = img.pool.text(name);
            img.globals.add(None, &[name, abi::FUNCTION_GLOBAL | *f as u32]);
        }
        let named = img.pool.texts.clone();
        let keep = |name: &str| library.reflects || named.contains(name.as_bytes());
        let mut globals = library.globals.clone();
        // The loader creates classes in order, so a base goes before what derives from it.
        let bases: BTreeMap<String, String> = globals.iter().filter_map(|(name, g)| match g {
            Global::ErrorClass { base: Some(base) } => Some((name.clone(), base.to_string())),
            _ => None,
        }).collect();
        globals.sort_by_cached_key(|(name, _)| {
            std::iter::successors(bases.get(name), |b| bases.get(*b)).take(bases.len()).count()
        });
        for (name, value) in globals {
            if matches!(value, Global::ErrorClass { .. }) || keep(&name) {
                let value = if library.reflects { value } else { used(&value, &named) };
                image::add_global(&mut img.pool, &mut img.globals, &name, &value);
            }
        }
        let methods = library.methods.iter().map(|(k, n, id)| (*k, n, *id as u32))
            .chain(library.properties.iter().map(|(k, n, id)| (*k, n, *id as u32 | abi::PROPERTY)));
        for (kind, name, id) in methods {
            if keep(name) {
                img.pool.natives.insert(id & !abi::PROPERTY);
                let name = img.pool.text(name);
                img.methods.add(Some(kind), &[name, id]);
            }
        }
        for (name, _) in &requested {
            let name = img.pool.text(name);
            img.exports.add(None, &[name]);
        }
        let features: Vec<&'static str> = img.pool.natives.iter()
            .filter_map(|&id| abi::Intrinsic::from_id(id).and_then(abi::Intrinsic::runtime_feature)).collect();
        let bytes = img.encode(&build.sets);
        let length = build.module.byte_literal(IMAGE, &bytes)?;

        let count = program.functions.len() as u32;
        entry(&mut build, "lumen_program_open", |build, b, refs, ctx| {
            let open = build.host(b, refs, Host::Open)?;
            let (ptr, len) = (b.symbol_addr(IMAGE), b.iconst(Type::I32, i64::from(length)));
            let status = b.call_fn(open, &[ctx, ptr, len])[0];
            check(b, status);
            let code = build.host(b, refs, Host::Code)?;
            for n in 0..count {
                let (index, f) = (b.iconst(Type::I32, i64::from(n)), b.symbol_addr(BODY + n));
                let status = b.call_fn(code, &[ctx, index, f])[0];
                check(b, status);
            }
            Ok(())
        })?;
        entry(&mut build, "lumen_program_main", |build, b, refs, ctx| {
            let host = build.host(b, refs, Host::Run)?;
            for &n in &program.init {
                let index = b.iconst(Type::I32, n as i64);
                let status = b.call_fn(host, &[ctx, index])[0];
                check(b, status);
            }
            Ok(())
        })?;
        for (index, (name, arity)) in requested.iter().enumerate() {
            wrapper(&mut build, index as u32, name, *arity)?;
        }
        self.runtime_features.extend(features);
        self.compiled = count as usize;
        Ok(())
    }

    /// The optional runtime features (`lumen-vm` Cargo features) the compiled dynamic program needs.
    pub fn runtime_features(&self) -> Vec<&'static str> {
        self.runtime_features.iter().copied().collect()
    }

    /// Request a C wrapper for a program global taking `arity` doubles.
    pub fn export_dynamic(&mut self, name: &str, arity: usize) -> Result<(), String> {
        let valid = name.bytes().enumerate()
            .all(|(i, c)| c == b'_' || c.is_ascii_alphabetic() || i > 0 && c.is_ascii_digit());
        if name.is_empty() || !valid || arity > 16 || name.starts_with("lumen_")
            || self.dynamic_exports.iter().any(|(n, _)| n == name)
        {
            return Err(format!("invalid dynamic export {name:?}/{arity}"));
        }
        self.dynamic_exports.push((name.to_owned(), arity));
        Ok(())
    }
}

/// Return a nonzero status to the host.
fn check(b: &mut FunctionBuilder<'_>, status: Value) {
    let zero = b.iconst(Type::I32, 0);
    let ok = b.icmp(IntCC::Eq, status, zero);
    let (next, fail) = (b.create_block(), b.create_block());
    b.brif(ok, next, &[], fail, &[]);
    b.switch_to_block(fail);
    b.ret(&[status]);
    b.switch_to_block(next);
}

fn entry<'p>(
    build: &mut Build<'p>, name: &str,
    emit: impl FnOnce(&mut Build<'p>, &mut FunctionBuilder<'_>, &mut Refs, Value) -> Result<(), String>,
) -> Result<(), String> {
    let mut f = Function::new(name, Signature::new(vec![Type::I64], vec![Type::I32]));
    let mut b = FunctionBuilder::new(&mut f);
    let start = b.create_entry_block();
    let ctx = b.block_params(start)[0];
    emit(build, &mut b, &mut Refs::new(), ctx)?;
    let ok = b.iconst(Type::I32, 0);
    b.ret(&[ok]);
    b.finish();
    build.module.define_aligned(name, &f, &[(0, 1)], 0)
}

fn wrapper(build: &mut Build<'_>, index: u32, name: &str, arity: usize) -> Result<(), String> {
    let mut params = vec![Type::I64];
    params.extend(std::iter::repeat_n(Type::F64, arity));
    params.extend([Type::I64, Type::I64]);
    let mut f = Function::new(name, Signature::new(params, vec![Type::I32]));
    let mut b = FunctionBuilder::new(&mut f);
    let start = b.create_entry_block();
    let args = b.block_params(start).to_vec();
    let frame = args[arity + 2];
    for (i, &v) in args[1..=arity].iter().enumerate() {
        b.store(MemKind::F64, frame, v, 8 * i as i32);
    }
    let call = build.host(&mut b, &mut Refs::new(), Host::Call)?;
    let (index, count) = (b.iconst(Type::I32, i64::from(index)), b.iconst(Type::I32, arity as i64));
    let status = b.call_fn(call, &[args[0], index, frame, count, args[arity + 1]])[0];
    b.ret(&[status]);
    b.finish();
    build.module.define_aligned(name, &f, &[(0, 1), (arity + 1, 1)], 8 * arity.max(1) as u32)
}
