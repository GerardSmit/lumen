//! Compile every function reachable from a closed program, then emit its
//! image and the host entry points.
use super::{body, image, twin, Adapter, Const, Global, Imm, Program, Step};
use crate::aot_abi::dynamic::{self as abi, Service};
use crate::bytecode::jit::llvm::Compiler;
use crate::bytecode::{Lang, Proto};
use lumen_codegen::llvm::{Import, Module, Unwind};
use lumen_codegen::{FuncRef, Function, FunctionBuilder, IntCC, MemKind, Signature, Type, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

const SERVICE: u32 = (1 << 25) + 0x1000;
const HOST: u32 = (1 << 25) + 0x2000;
const BODY: u32 = (1 << 27) + 0x10_0000;
const IMAGE: u32 = (1 << 24) + 0xff_ffff;

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub(super) enum Host { Open, Code, Run, Call, ContinueAt }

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

/// One function of the program. Children keep their own identity.
pub(super) struct Unit<L: Lang> {
    pub proto: Rc<Proto<L>>,
    pub children: Vec<u32>,
}

pub(super) struct Build<'p, L: Lang> {
    pub adapter: &'p dyn Adapter<L>,
    pub module: &'p mut Module,
    pub units: Vec<Unit<L>>,
    pub by_key: BTreeMap<u64, u32>,
    by_proto: BTreeMap<*const Proto<L>, u32>,
    pub pool: image::Pool,
    declared: BTreeSet<u32>,
    /// Some activation can park, so every call site needs a continuation.
    pub suspends: bool,
    callees: Vec<u32>,
    callee_sites: BTreeMap<String, u32>,
}

pub(super) type Refs = BTreeMap<u32, FuncRef>;

pub(super) fn body_signature() -> Signature {
    Signature::new(vec![Type::I64, Type::I64, Type::I32], vec![Type::I32])
}

impl<L: Lang> Build<'_, L> {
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

    fn unit(&mut self, proto: Rc<Proto<L>>) -> u32 {
        if let Some(&n) = self.by_proto.get(&Rc::as_ptr(&proto)) { return n; }
        let n = self.units.len() as u32;
        self.by_proto.insert(Rc::as_ptr(&proto), n);
        self.units.push(Unit { proto, children: vec![] });
        n
    }

    pub(super) fn immediate(&mut self, parent: u32, imm: &Imm) -> Result<u32, String> {
        Ok(match imm {
            Imm::Raw(n) => *n,
            Imm::Const(c) => self.pool.add(c),
            Imm::Child(n) => *self.units[parent as usize].children.get(*n).ok_or("missing child function")?,
            Imm::Function(key) => self.keyed(*key)?,
        })
    }

    fn keyed(&mut self, key: u64) -> Result<u32, String> {
        if let Some(&n) = self.by_key.get(&key) { return Ok(n); }
        let proto = self.adapter.function(key)?;
        let n = self.unit(proto);
        self.by_key.insert(key, n);
        Ok(n)
    }

    pub(super) fn constant(&self, p: &Proto<L>, k: usize) -> Result<Const, String> {
        let value = p.consts.get(k).ok_or("constant out of range")?;
        self.adapter.constant(value).ok_or_else(|| format!("constant {k} has no standalone representation"))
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
    pub fn add_dynamic<L: Lang>(&mut self, program: Program<'_, L>) -> Result<(), String> {
        if !self.standalone() || self.compiled != 0 {
            return Err("a dynamic program needs its own standalone module".into());
        }
        let Program { adapter, roots, entries, .. } = program;
        let requested = std::mem::take(&mut self.dynamic_exports);
        let log = std::env::var_os("LUMEN_VM_JIT_LOG").is_some();
        let mut build = Build {
            adapter, module: &mut self.module, units: vec![], by_key: BTreeMap::new(), by_proto: BTreeMap::new(),
            pool: image::Pool::default(), declared: BTreeSet::new(), suspends: adapter.suspends(),
            callees: Vec::new(), callee_sites: BTreeMap::new(),
        };
        let mut run: Vec<u32> = roots.into_iter().map(|p| build.unit(p)).collect();
        let mut functions = Vec::new();
        let mut published = Vec::new();
        for (name, key) in entries {
            let n = build.keyed(key)?;
            if name.is_empty() { run.push(n); } else { published.push((name, n)); }
        }
        let mut plans = Vec::new();
        while plans.len() < build.units.len() {
            let n = plans.len();
            let proto = build.units[n].proto.clone();
            if log { eprintln!("[llvm] {} dynamic bytecode\n{}", proto.name, proto.disassemble()); }
            let children = proto.protos.iter().map(|p| build.unit(p.clone())).collect();
            build.units[n].children = children;
            let plan = body::plan(&build, &proto).map_err(|why| format!("cannot compile {}: {why}", proto.name))?;
            for step in plan.steps.values().flatten() {
                if let Step::Service { imm: Imm::Function(key), .. } = step {
                    build.keyed(*key).map_err(|why| format!("cannot compile {}: {why}", proto.name))?;
                }
            }
            plans.push(plan);
        }
        let twin::Found { sites, typed, iterators, callees } = twin::define(&mut build, &plans, &run)?;
        for (n, ((plan, typed), (iterators, callees))) in plans.into_iter().zip(typed).zip(iterators.into_iter().zip(callees)).enumerate() {
            let proto = build.units[n].proto.clone();
            let facts = adapter.facts(&proto);
            let params = facts.parameters.unwrap_or(usize::from(proto.nparams));
            let registers = usize::from(proto.max_stack).max(params) + facts.temporaries;
            let distinct: BTreeSet<u32> = iterators.values().copied().collect();
            let ranges: BTreeMap<u32, u32> = distinct.into_iter().zip((registers as u32..).step_by(3)).collect();
            let registers = registers + 3 * ranges.len();
            let distinct: BTreeSet<u32> = callees.values().copied().collect();
            let receivers: BTreeMap<u32, u32> = distinct.into_iter().zip(registers as u32..).collect();
            let registers = registers + receivers.len();
            if facts.required > params || facts.names.len() > params {
                return Err(format!("{}: {} required and {} named of {params} parameters",
                    proto.name, facts.required, facts.names.len()));
            }
            let f = body::lower(&mut build, &sites, plan, typed, (iterators, ranges), (callees, receivers), n as u32, &proto, registers as u32)
                .map_err(|why| format!("cannot compile {}: {why}", proto.name))?;
            let id = BODY + n as u32;
            build.module.define_local(id, &f, &[0, 1], &[], 0, true)?;
            build.module.callback(id, id, &body_signature(), &[0, 1])?;
            functions.push(image::FunctionRecord {
                name: build.pool.text(&proto.name),
                flags: facts.flags | if proto.vararg { abi::VARARG } else { 0 },
                registers: u16::try_from(registers).map_err(|_| "too many registers")?,
                params: params as u16,
                required: facts.required as u16,
                upvalues: u16::from(proto.nupvals),
                names: facts.names.iter().map(|s| build.pool.text(s)).collect(),
            });
        }

        let callees = std::mem::take(&mut build.callees);
        let mut img = image::Image {
            pool: std::mem::take(&mut build.pool), functions, globals: Default::default(), methods: Default::default(),
            hooks: Default::default(), kinds: Default::default(), errors: Default::default(), callees: Default::default(), exports: Default::default(),
        };
        for &text in &callees { img.callees.add(None, &[text]); }
        for (code, name) in adapter.errors() {
            let name = img.pool.text(name);
            img.errors.add(None, &[code, name]);
        }
        for (variant, template) in adapter.messages() {
            let name = img.pool.text(template);
            img.errors.add(None, &[abi::MESSAGE | variant, name]);
        }
        for (hook, name) in adapter.hooks() {
            let name = img.pool.text(name);
            img.hooks.add(Some(hook as u8), &[name]);
        }
        for (kind, name) in adapter.kind_names() {
            let name = img.pool.text(name);
            img.kinds.add(Some(kind), &[name]);
        }
        for (name, f) in published {
            let name = img.pool.text(&name);
            img.globals.add(None, &[name, abi::FUNCTION_GLOBAL | f]);
        }
        let named = img.pool.texts.clone();
        let keep = |name: &str| adapter.reflects() || named.contains(name.as_bytes());
        let mut globals = adapter.globals();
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
                let value = if adapter.reflects() { value } else { used(&value, &named) };
                image::add_global(&mut img.pool, &mut img.globals, &name, &value);
            }
        }
        let methods = adapter.methods().into_iter().map(|(k, n, id)| (k, n, id as u32))
            .chain(adapter.properties().into_iter().map(|(k, n, id)| (k, n, id as u32 | abi::PROPERTY)));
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
        let bytes = img.encode(adapter.rules().0);
        let length = build.module.byte_literal(IMAGE, &bytes)?;

        let count = build.units.len() as u32;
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
            for &n in &run {
                let index = b.iconst(Type::I32, i64::from(n));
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

fn entry<'p, L: Lang>(
    build: &mut Build<'p, L>, name: &str,
    emit: impl FnOnce(&mut Build<'p, L>, &mut FunctionBuilder<'_>, &mut Refs, Value) -> Result<(), String>,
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

fn wrapper<L: Lang>(build: &mut Build<'_, L>, index: u32, name: &str, arity: usize) -> Result<(), String> {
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
