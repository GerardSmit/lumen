//! Compile every function of a program, then emit its image and the host entry points.
use super::{body, image, twin};
use crate::aot_abi::dynamic::{self as abi, Rules, Service};
use crate::bytecode::jit::llvm::Compiler;
use crate::ir::{self, Global};
use lumen_llvm::{Import, Module, Optimization, Unwind};
use lumen_codegen::{FuncRef, Function, FunctionBuilder, IntCC, MemKind, Signature, Type, Value};
use std::collections::{BTreeMap, BTreeSet};

mod runtime;

/// Generated dynamic bodies contain many repeated guards and word
/// loads. Prune them before building LLVM values and their use lists.
/// Keep the first pass local and avoid loop cloning. Small functions
/// already receive LLVM's full optimization pipeline.
fn simplify_body(f: &mut Function, opt: Optimization) {
    super::regions::classify(f);
    if opt != Optimization::None && f.layout.len() >= 512 {
        f.resolve_aliases();
        lumen_codegen::opt::optimize_for_target(f, lumen_codegen::opt::OptLevel::Fast, false);
    }
}

const SERVICE: u32 = (1 << 25) + 0x1000;
const HOST: u32 = (1 << 25) + 0x2000;
const BODY: u32 = (1 << 27) + 0x10_0000;
const QUICK: u32 = (1 << 27) + 0x70_0000;
const IMAGE: u32 = (1 << 24) + 0xff_ffff;

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub(super) enum Host { Open, Code, Run, Call, ContinueAt, LookupIdentity, LookupName, EntryMethod, EntryGet, EntryEdit, EntryPutAt, EntryNext, ItemGet, ListGrow, Method, Search, ReadNumber, PatternGrow, PatternPoll }

impl Host {
    /// What it returns, and the alignment when that is the address of a word or null.
    fn result(self) -> (Type, Option<u32>) {
        match self {
            Self::LookupIdentity | Self::LookupName | Self::EntryGet | Self::ItemGet => (Type::I64, Some(8)),
            Self::ReadNumber => (Type::F64, None),
            _ => (Type::I32, None),
        }
    }
}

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
            Self::EntryMethod => ("lumen_v1_entry_method", vec![I64, I64, I32], &[(0, 1), (1, 8)]),
            Self::EntryGet => ("lumen_v1_entry_get", vec![I64, I64, I64], &[(0, 1), (1, 8), (2, 8)]),
            Self::EntryEdit => ("lumen_v1_entry_edit", vec![I64, I32, I32, I64, I64, I64], &[(0, 1), (3, 8), (4, 8), (5, 8)]),
            Self::EntryPutAt => ("lumen_v1_entry_put_at", vec![I64, I32, I64, I64, I64], &[(0, 1), (2, 8), (4, 8)]),
            Self::EntryNext => ("lumen_v1_entry_next", vec![I64; 5], &[(0, 1), (1, 8), (2, 8), (3, 8), (4, 8)]),
            Self::ItemGet => ("lumen_v1_item_get", vec![I64; 3], &[(0, 1), (1, 8)]),
            Self::ListGrow => ("lumen_v1_list_grow", vec![I64], &[(0, 8)]),
            Self::Method => ("lumen_v1_method", vec![I64, I32, I32, I64, I64, I64, I64], &[(0, 1), (3, 8), (4, 8), (5, 8), (6, 8)]),
            Self::Search => ("lumen_v1_search", vec![I64, I32, I32, I64, I64], &[(0, 1), (3, 8), (4, 8)]),
            Self::ReadNumber => ("lumen_v1_read_number", vec![I64, I32, I64, I64], &[(0, 1), (2, 8), (3, 8)]),
            Self::PatternGrow => ("lumen_v1_pattern_grow", vec![I64], &[(0, 8)]),
            Self::PatternPoll => ("lumen_v1_pattern_poll", vec![I64], &[(0, 8)]),
            Self::LookupIdentity | Self::LookupName => {
                let name = if matches!(self, Self::LookupName) { "lumen_v1_lookup_name" } else { "lumen_v1_lookup_identity" };
                (name, vec![I64, I64, I64], &[(0, 1), (1, 8), (2, 8)])
            }
        }
    }
}

pub(super) struct Build<'p> {
    pub ir: &'p ir::Module,
    pub uses: super::native::Uses<'p>,
    /// Whether the program can put methods in the place of those of the library, see [`abi::LIBRARY_METHODS`].
    pub methods_change: bool,
    pub module: &'p mut Module,
    pub pool: image::Pool,
    declared: BTreeSet<u32>,
    callees: Vec<u32>,
    callee_sites: BTreeMap<String, u32>,
    /// The rule sets of the program, the module's first. See `ir::Module::rule_sets`.
    pub sets: Vec<Rules>,
    /// What is known about the registers of every function, see `ir::infer`.
    pub types: Vec<ir::infer::Types>,
    /// The functions that captured variables are proven to hold.
    pub settled: ir::settled::Settled,
    /// Plain fields, kept properties and methods share the per-context
    /// record vector. An optimized caller can refer to a callee's original
    /// site before its body has been lowered.
    fields: Sites,
    keys: BTreeMap<u32, (usize, u32)>,
    /// Equivalent constant field reads can share their guarded layout history.
    repeated: BTreeMap<(u32, usize), usize>,
    /// Call sites that keep their callee so far, numbered from 1.
    calls: Sites,
    /// The program uses a typed view constructor. Ordinary bodies and
    /// typed spans share this emission hint. Every access still guards it.
    pub packed: bool,
    /// The program makes lists or tuples itself. What has elements mostly is one of them then, and otherwise a map that
    /// keeps its first positions as a list does.
    pub lists: bool,
    /// No call can tell that a function returns other than one value, see [`one_result`].
    pub one_result: bool,
    /// Controls how much native code to spend on specializations and inline service paths.
    pub opt: Optimization,
    /// The program defines setters.
    pub setters: bool,
    /// The helpers of calls that hand values over, see `direct`.
    pub valued: BTreeMap<super::direct::Valued, u32>,
    /// The numbers of the names of records, by the constants that they are. See [`abi::CallStack::literals`].
    literals: BTreeMap<Vec<u32>, u32>,
    /// The names under which the program defines getters.
    pub getters: BTreeSet<Vec<u8>>,
    /// The names of the fields that the literals of the program have.
    pub given: BTreeSet<Vec<u8>>,
    /// What the elements of containers of which nothing else is known are expected to be, see `typed::expected_kinds`.
    pub elements: u32,
    /// The numbers of what initializers add. See [`abi::Birth::proven`].
    proofs: BTreeMap<String, u64>,
}

impl Build<'_> {
    /// The number of what `text` tells apart, the same for the same text.
    pub fn proof(&mut self, text: String) -> u64 {
        let next = self.proofs.len() as u64 + 1;
        *self.proofs.entry(text).or_insert(next)
    }
}

/// The flags of a function in the image.
pub(super) fn flags(t: &ir::Traits) -> u32 {
    [
        (t.variadic, abi::VARARG), (t.generator, abi::GENERATOR_BODY), (t.asynchronous, abi::ASYNC_BODY), (t.promise, abi::PROMISE_BODY),
        (t.method, abi::METHOD_BODY), (t.collects_named, abi::COLLECT_NAMED), (t.defaults_captured, abi::DEFAULTS_UPVALUE),
        (t.named_defaults_captured, abi::NAMED_DEFAULTS_UPVALUE), (t.traced, abi::TRACED), (t.marks_missing, abi::MARKS_MISSING),
        (t.primed, abi::PRIMED_BODY), (t.only_called, abi::ONLY_CALLED),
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

/// The constants of the program so far. Names that one object gets have numbers next to each other, and with them
/// places of their own in the index of its shape, see [`abi::ShapeSlots`].
fn named(m: &ir::Module) -> image::Pool {
    let mut pool = image::Pool::new(m.rules);
    for f in &m.functions {
        let mut texts: BTreeMap<ir::Reg, &ir::Const> = BTreeMap::new();
        for i in &f.code {
            match &i.op {
                ir::Op::Const { dst, value: value @ ir::Const::Text(_) } => { texts.insert(*dst, value); }
                ir::Op::New { kind: abi::OBJECT, items, .. } => for key in items.iter().step_by(2) {
                    if let Some(name) = texts.get(key) { pool.add(name); }
                },
                ir::Op::SetField { name, .. } | ir::Op::DefineField { name, .. } => { pool.add(name); }
                ir::Op::Literal { value, .. } => { pool.add(value); }
                _ => {}
            }
        }
    }
    for i in m.functions.iter().flat_map(|f| &f.code) {
        if let ir::Op::GetField { name, .. } = &i.op { pool.add(name); }
    }
    pool
}

/// Reuse the lookup record for a series of reads of the same ordinary
/// field on one register. The record never holds an object field value.
/// Every read still checks the current layout, slot and tag, even after
/// an intervening call. Keep calls, role-based fields and writes separate.
fn repeated_fields(m: &ir::Module) -> BTreeMap<(u32, usize), usize> {
    let mut repeated = BTreeMap::new();
    for (unit, f) in m.functions.iter().enumerate() {
        let mut reads: BTreeMap<ir::Reg, BTreeMap<(&[u8], u128), usize>> = BTreeMap::new();
        for (pc, inst) in f.code.iter().enumerate() {
            if let ir::Op::GetField { on, name: ir::Const::Text(name), called: false, .. } = &inst.op {
                let rules = m.rules_at(f, pc);
                if !rules.has(Rules::FIELD_ROLES) {
                    let first = *reads.entry(*on).or_default().entry((name, rules.0)).or_insert(pc);
                    if first != pc { repeated.insert((unit as u32, pc), first); }
                }
            }
            if !reads.is_empty() {
                inst.op.visit(&mut |r, written| if written { reads.remove(&r); });
            }
        }
    }
    repeated
}

/// The text that a constant shortly before `pc` puts in `key`. This only decides which way to use a field is worth it.
fn name_before(f: &ir::Function, pc: usize, key: ir::Reg) -> Option<Vec<u8>> {
    const NEAR: usize = 64;
    f.code[..pc].iter().rev().take(NEAR).find_map(|i| match &i.op {
        ir::Op::Const { dst, value: ir::Const::Text(name) } if *dst == key => Some(name.clone()),
        _ => None,
    })
}

/// The names of the getters that the program defines, as far as [`name_before`] tells.
fn getters(m: &ir::Module) -> BTreeSet<Vec<u8>> {
    m.functions.iter().flat_map(|f| f.code.iter().enumerate().filter_map(move |(pc, i)| match i.op {
        ir::Op::Accessor { key, setter: false, .. } => name_before(f, pc, key),
        _ => None,
    })).collect()
}

/// The names of the fields that objects have from the beginning, as far as [`name_before`] tells.
fn given(m: &ir::Module) -> BTreeSet<Vec<u8>> {
    let mut names = BTreeSet::new();
    for f in &m.functions {
        for (pc, i) in f.code.iter().enumerate() {
            let (ir::Op::New { kind: abi::OBJECT, items, .. } | ir::Op::NewInstance { items, .. }) = &i.op else { continue };
            names.extend(items.iter().step_by(2).filter_map(|&key| name_before(f, pc, key)));
        }
    }
    names
}

/// One-based site numbers. A module only reserves the named-index
/// buckets on first use. Call sites have their own number space.
#[derive(Default)]
struct Sites {
    ids: BTreeMap<(u32, usize), u32>,
    names: u32,
}

/// Whether no function returns several values and nothing takes all that a call gives, or more than one:
/// `return f()` then is a call for one value.
fn one_result(program: &ir::Module) -> bool {
    program.functions.iter().flat_map(|f| &f.code).all(|i| match &i.op {
        ir::Op::Return { values } => !values.open && values.regs.len() < 2,
        ir::Op::Call { args, results, .. } => !args.open && matches!(results, ir::Results::To { count: 0 | 1, .. }),
        op => op.open() == (false, false),
    })
}

impl Sites {
    fn next(&self) -> Option<u32> {
        let n = u32::try_from(self.ids.len()).ok()?.checked_add(1)?;
        if self.names == 0 { Some(n) } else { n.checked_add(abi::INDEX_SLOTS) }
    }

    /// How many records there are, with those between the numbers.
    fn records(&self) -> Result<u32, String> { Ok(self.next().ok_or("too many reads of fields")? - 1) }

    fn reserve(&mut self, unit: u32, pc: usize) -> u32 {
        let next = self.next().unwrap_or(0);
        *self.ids.entry((unit, pc)).or_insert(next)
    }

    fn index_base(&mut self) -> u32 {
        if self.names == 0 {
            self.names = self.next().filter(|n| n.checked_add(abi::INDEX_SLOTS - 1).is_some()).unwrap_or(0);
        }
        self.names
    }
}

impl Build<'_> {
    pub(super) fn field_site(&mut self, unit: u32, pc: usize) -> u32 {
        let original = self.repeated.get(&(unit, pc)).copied().unwrap_or(pc);
        let site = self.fields.reserve(unit, original);
        let f = &self.ir.functions[unit as usize];
        if let ir::Op::GetField { name, .. } | ir::Op::SetField { name, .. } = &f.code[original].op {
            if let Ok(rules) = self.rule_index(self.ir.rules_at(f, original)) {
                let key = abi::ShapeSlots::key(self.pool.add(name), u64::from(rules.unwrap_or(0)));
                self.keys.extend(key.map(|key| (site, key)));
            }
        }
        site
    }

    /// Where the field of a site is in the index that a shape has, see [`abi::ShapeSlots`].
    pub(super) fn shape_key(&self, site: u32) -> Option<(usize, u32)> { self.keys.get(&site).copied() }

    pub(super) fn call_site(&mut self, unit: u32, pc: usize) -> u32 { self.calls.reserve(unit, pc) }

    pub(super) fn index_base(&mut self) -> u32 { self.fields.index_base() }

    /// The number of the names of a record, which are the constants `keys`. None when there are too many of them.
    pub(super) fn literal(&mut self, keys: &[u32]) -> Option<u32> {
        if let Some(&n) = self.literals.get(keys) { return Some(n); }
        let n = u32::try_from(self.literals.len()).ok().filter(|&n| n < abi::LITERALS)?;
        self.literals.insert(keys.to_vec(), n);
        Some(n)
    }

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

    /// A function that does what `service` does.
    pub(super) fn service(&mut self, b: &mut FunctionBuilder<'_>, refs: &mut Refs, service: Service) -> Result<FuncRef, String> {
        // One of the module does what most of the calls are for.
        if matches!(service, Service::Clear) { return body::released::release(self, b, refs); }
        let named = body::named::named(&self.sets);
        if let (Service::GetIndex, Some(rules)) = (service, super::native::text_unit_rules(&self.sets)) { return body::units::read(self, b, refs, rules, named); }
        if named && matches!(service, Service::SetIndex) { return body::named::write(self, b, refs); }
        self.runtime(b, refs, service)
    }

    /// [`Service::Clear`] of the runtime.
    pub(super) fn clear(&mut self, b: &mut FunctionBuilder<'_>, refs: &mut Refs) -> Result<FuncRef, String> {
        self.runtime(b, refs, Service::Clear)
    }

    /// `service` of the runtime.
    pub(super) fn runtime(&mut self, b: &mut FunctionBuilder<'_>, refs: &mut Refs, service: Service) -> Result<FuncRef, String> {
        use Type::{I32, I64};
        let sig = Signature::new(vec![I64, I64, I32, I32, I32, I32], vec![I32]);
        self.import(b, refs, SERVICE + service as u32, service.symbol(), sig, &[(0, 1), (1, 8)], None)
    }

    pub(super) fn host(&mut self, b: &mut FunctionBuilder<'_>, refs: &mut Refs, host: Host) -> Result<FuncRef, String> {
        let (name, params, pointers) = host.contract();
        let (ty, pointer) = host.result();
        self.import(b, refs, HOST + host as u32, name, Signature::new(params, vec![ty]), pointers, pointer)
    }

    /// Declare an entry point for code that is not built here. Returns the id of it.
    pub(super) fn declare_host(&mut self, host: Host) -> Result<u32, String> {
        let ((name, params, pointers), id) = (host.contract(), HOST + host as u32);
        if self.declared.insert(id) {
            let (ty, pointer_result) = host.result();
            let import = Import { pointers, pointer_result, unwind: Unwind::May };
            self.module.import(id, name, Signature::new(params, vec![ty]), import)?;
        }
        Ok(id)
    }

    /// The general body of a function, for a direct call.
    pub(super) fn body(&mut self, b: &mut FunctionBuilder<'_>, refs: &mut Refs, unit: u32) -> Result<FuncRef, String> {
        self.reference(b, refs, BODY + unit, body_signature(), |build, sig| build.module.expect_local(BODY + unit, sig, &[0, 1]))
    }

    /// The entry without an activation of a function that has one, see [`body::quick`].
    pub(super) fn quick(&mut self, b: &mut FunctionBuilder<'_>, refs: &mut Refs, unit: u32) -> Result<FuncRef, String> {
        self.reference(b, refs, QUICK + unit, body::quick_signature(), |build, sig| build.module.expect_local(QUICK + unit, sig, &[0, 1]))
    }

    fn import(
        &mut self, b: &mut FunctionBuilder<'_>, refs: &mut Refs, id: u32, name: &str,
        sig: Signature, pointers: &[(usize, u32)], pointer_result: Option<u32>,
    ) -> Result<FuncRef, String> {
        self.reference(b, refs, id, sig, |build, sig| {
            build.module.import(id, name, sig.clone(), Import { pointers, pointer_result, unwind: Unwind::May })
        })
    }

    /// Declare an import or define a private helper once in the module, then
    /// keep one reference in each calling function. IDs have disjoint ranges.
    pub(super) fn reference(
        &mut self, b: &mut FunctionBuilder<'_>, refs: &mut Refs, id: u32, sig: Signature,
        define: impl FnOnce(&mut Self, &Signature) -> Result<(), String>,
    ) -> Result<FuncRef, String> {
        if let Some(&f) = refs.get(&id) { return Ok(f); }
        if self.declared.insert(id) { define(self, &sig)?; }
        let f = b.func.import_function(sig, id);
        refs.insert(id, f);
        Ok(f)
    }
}

/// Keep name references separate from the constant pool. Type labels,
/// diagnostics and ordinary text literals can all spell library names.
#[derive(Default)]
struct LibraryUses<'a> {
    globals: BTreeSet<&'a [u8]>,
    members: BTreeSet<&'a [u8]>,
    reflects: bool,
    indexed: bool,
}

impl<'a> LibraryUses<'a> {
    fn of(m: &'a ir::Module, types: &[ir::infer::Types], natives: &BTreeSet<u32>,
        globals: Option<&'a BTreeSet<Vec<u8>>>) -> Self {
        use ir::{Const, Intrinsic as I, Op, Type};
        let uses = |ids: &[I]| ids.iter().any(|id| natives.contains(&(*id as u32)));
        let mut out = Self {
            reflects: m.library.reflects || uses(&[I::HasGlobal])
                || globals.is_none() && uses(&[I::Globals, I::NilToGlobals]),
            indexed: uses(&[I::GetAttribute, I::HasAttribute, I::GetFieldFor, I::CallMethod,
                I::FieldGet, I::GetOwn, I::RawGet, I::ObjectKeys, I::ObjectEntries, I::ObjectValues, I::ObjectAssign]),
            ..Self::default()
        };
        if uses(&[I::Globals, I::NilToGlobals]) {
            out.globals.extend(globals.into_iter().flatten().map(Vec::as_slice));
        }
        for (f, types) in m.functions.iter().zip(types) {
            for (pc, i) in f.code.iter().enumerate() {
                let name = match &i.op {
                    Op::GetGlobal { name: Const::Text(n), .. } | Op::SetGlobal { name: Const::Text(n), .. } => {
                        out.globals.insert(n);
                        continue;
                    }
                    Op::GetField { name, .. } | Op::GetHostField { name, .. } | Op::Method { name, .. }
                    | Op::SetField { name, .. } | Op::DefineField { name, .. } | Op::GetParent { name, .. }
                    | Op::GetInherited { name, .. } | Op::FindAccessor { name, .. } | Op::HasAccessor { name, .. }
                    | Op::Initialize { member: name, .. } | Op::InitializeList { member: name, .. }
                    | Op::FindInitializer { member: name, .. } => name,
                    Op::GetIndex { key, .. } => {
                        // Only proven primitive keys can rule out a computed library name.
                        out.indexed |= !matches!(types.get(pc, *key), Type::Int | Type::Int32 | Type::Num | Type::Float32);
                        continue;
                    }
                    _ => continue,
                };
                if let Const::Text(n) = name { out.members.insert(n); }
            }
        }
        for (space, name, _) in &m.relied {
            out.globals.insert(space.as_bytes());
            out.members.insert(name.as_bytes());
        }
        out
    }
}

/// Library entries a program cannot name are left out of its image.
fn used(value: &Global, texts: &BTreeSet<&[u8]>) -> Global {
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

/// Only code that can observe objects can reach global classes, hooks or
/// methods. In particular, names introduced while encoding a hook should
/// never be the reason to include object support in a primitive program.
fn register_library(
    program: &ir::Module, uses: &LibraryUses, img: &mut image::Image, sets: &[Rules],
    mut needs: runtime::Needs,
) -> runtime::Needs {
    if !needs.features.contains("aot-lib-objects") {
        if img.pool.byte_strings { needs.features.insert("aot-buffer"); }
        return needs;
    }
    let library = &program.library;
    // A hook record names the protocol, not an explicit member read.
    let symbols = std::mem::take(&mut img.pool.symbols);
    for (hook, name) in &library.hooks {
        let name = if library.has_symbol(name) { img.pool.add(&crate::ir::Const::Symbol(name.as_bytes().to_vec())) } else { img.pool.text(name) };
        img.hooks.add(Some(*hook as u8), &[name]);
    }
    img.pool.symbols = symbols;
    for (name, f) in &program.exports {
        let name = img.pool.text(name);
        img.globals.add(None, &[name, abi::FUNCTION_GLOBAL | *f as u32]);
    }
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
        if matches!(value, Global::ErrorClass { .. }) || uses.reflects || uses.globals.contains(name.as_bytes()) {
            let value = if uses.reflects || uses.indexed { value } else { used(&value, &uses.members) };
            image::add_global(&mut img.pool, &mut img.globals, &name, &value);
        }
    }
    let computes = program.rules.has(abi::Rules::FIELDS_ARE_KEYS);
    let methods = library.methods.iter().map(|(k, n, id)| (*k, n, *id as u32))
        .chain(library.properties.iter().map(|(k, n, id)| (*k, n, *id as u32 | abi::PROPERTY)));
    let symbols = std::mem::take(&mut img.pool.symbols);
    let mut receiver_hooks = Vec::new();
    for (kind, name, id) in methods {
        let symbol = library.has_symbol(name);
        let referenced = uses.reflects || uses.members.contains(name.as_bytes())
            || symbol && symbols.contains(name.as_bytes());
        let implicit = library.hooks.iter().any(|(_, hook)| hook == name);
        // An implicit hook on an optional receiver can only run once some
        // other operation has provided the receiver itself. Keep its record,
        // but do not bootstrap that same capability through its own hook.
        let native = id & !abi::PROPERTY;
        if referenced || uses.indexed {
            img.pool.natives.insert(native);
        } else if implicit {
            match (kind, abi::Intrinsic::from_id(native).and_then(abi::Intrinsic::runtime_feature)) {
                (abi::ON_BIGINT, Some(feature @ "aot-bigint")) | (abi::ON_REGEX, Some(feature @ "aot-regex"))
                | (abi::ON_PROMISE | abi::ON_FIBER, Some(feature @ "aot-fiber"))
                | (abi::ON_BUFFER | abi::ON_TYPED, Some(feature @ "aot-buffer")) => {
                    receiver_hooks.push((feature, native));
                }
                _ => { img.pool.natives.insert(native); }
            }
        }
        if referenced || uses.indexed && (!computes || symbol) || implicit {
            let name = if symbol { img.pool.add(&crate::ir::Const::Symbol(name.as_bytes().to_vec())) } else { img.pool.text(name) };
            img.methods.add(Some(kind), &[name, id]);
        } else if !symbol && computes {
            img.unnamed.push((kind, name.clone(), id));
        }
    }
    img.unnamed.sort();
    if img.pool.byte_strings { needs.features.insert("aot-buffer"); }
    needs = runtime::library(needs, uses, &img.pool.natives, sets, img.pool.big);
    if !symbols.is_empty() || !img.pool.symbols.is_empty() {
        needs.intrinsic(abi::Intrinsic::SymbolDescription);
    }
    for (feature, native) in receiver_hooks {
        if needs.features.contains(feature) {
            if let Some(id) = abi::Intrinsic::from_id(native) { needs.intrinsic(id); }
        }
    }
    needs
}

impl Compiler {
    /// Permit a context-free entry point for programs that need no managed services.
    pub fn enable_standalone_host(&mut self) { self.standalone_host = true; }

    /// The compiled entry takes no context and imports at most the host output sink.
    pub fn output_only(&self) -> bool { self.output_only }

    /// Add a whole program. Exports `lumen_program_open` and
    /// `lumen_program_main`, and one wrapper per requested numeric export
    /// with the managed C ABI: context, doubles, pointer to the result.
    pub fn add_program(&mut self, mut program: ir::Module) -> Result<(), String> {
        if !self.standalone() || self.compiled != 0 {
            return Err("a dynamic program needs its own standalone module".into());
        }
        let requested = std::mem::take(&mut self.dynamic_exports);
        if let Some((name, _)) = requested.iter().find(|(name, _)| !defines(&program, name)) {
            return Err(format!("no global function named {name} to export"));
        }
        let entries = requested.iter().map(|(name, arity)| program.export_numeric(name, *arity)).collect::<Result<Vec<_>, _>>()?;
        let mut phases = Phases::new();
        // The code of patterns works on addresses of eight bytes, and a small program has them interpreted.
        let patterns = if cfg!(target_pointer_width = "64") && self.module.address_bytes() == Some(8) && self.opt != Optimization::Size {
            super::patterns::constants(&program)
        } else {
            Default::default()
        };
        program.spell();
        program.unfold();
        if one_result(&program) { program.return_calls(); }
        program.check()?;
        program.separate()?;
        program.prepare()?;
        ir::names::module(&mut program)?;
        ir::bound::module(&mut program, &mut |name, host| self.native_bodies(name, host))?;
        ir::definitions::module(&mut program)?;
        ir::receivers::module(&mut program);
        ir::expand::in_place::module(&mut program);
        ir::expand::new_lists(&mut program);
        ir::classes::module(&mut program);
        ir::arguments::module(&mut program);
        ir::inline::program(&mut program)?;
        ir::cursors::module(&mut program);
        ir::handlers::module(&mut program);
        ir::expand::in_place::unpacked(&mut program);
        program.declare();
        ir::statics::module(&mut program)?;
        super::captures::promote(&mut program);
        program.resolve_library();
        ir::scalars::module(&mut program);
        ir::classes::shorten(&mut program);
        ir::natives::module(&mut program, true);
        ir::attempts::module(&mut program);
        ir::branches::module(&mut program);
        ir::copies::module(&mut program);
        // An inlined argument can now be free of tests for a missing value.
        // Leave making it to the paths that still call, before placing their arguments.
        ir::scalars::module(&mut program);
        program.fit_native();
        ir::copies::module(&mut program);
        ir::branches::module(&mut program);
        ir::scalars::regions::module(&mut program);
        phases.end("prepare");
        if std::env::var_os("LUMEN_VM_JIT_LOG").is_some() { eprintln!("[llvm] program\n{program}"); }
        if self.standalone_host && requested.is_empty() && self.natives.is_empty() {
            if let Some(writes) = super::output::plan(&program) {
                super::output::emit(&mut self.module, &writes)?;
                self.compiled = 1;
                self.output_only = true;
                return Ok(());
            }
        }
        let (mut types, globals) = ir::infer::module_with_globals(&program);
        ir::expect::module(&program, &mut types);
        let uses = super::native::Uses::of(&program);
        // Small programs benefit from optimizing the complete module.
        #[cfg(feature = "llvm-stream-macho")]
        let mut stream = self.stream.as_mut().filter(|_| program.functions.iter().map(|f| f.code.len()).sum::<usize>() >= 16_384);
        let mut define = |module: &mut Module, id, f| {
            #[cfg(feature = "llvm-stream-macho")]
            if let Some(parts) = stream.as_deref_mut() { return parts.define(module, id, f, &[0, 1]); }
            module.define_local_owned(id, f, &[0, 1], &[], 0, true)
        };
        let mut build = Build {
            ir: &program, methods_change: uses.has(ir::Intrinsic::WatchMethods), uses,
            module: &mut self.module, pool: named(&program), declared: BTreeSet::new(),
            callees: Vec::new(), callee_sites: BTreeMap::new(), sets: program.rule_sets(), types, settled: ir::settled::module(&program),
            fields: Sites::default(), keys: BTreeMap::new(), repeated: repeated_fields(&program), calls: Sites::default(), packed: false,
            lists: program.functions.iter().flat_map(|f| &f.code).any(|i| matches!(i.op,
                ir::Op::NewList { .. } | ir::Op::New { kind: abi::LIST | abi::TUPLE, .. } | ir::Op::NewSized { kind: abi::LIST | abi::TUPLE, .. })),
            one_result: one_result(&program), opt: self.opt,
            setters: program.functions.iter().flat_map(|f| &f.code).any(|i| matches!(i.op, ir::Op::Accessor { setter: true, .. })),
            valued: BTreeMap::new(),
            proofs: BTreeMap::new(), literals: BTreeMap::new(), getters: getters(&program), given: given(&program), elements: super::body::typed::expected_kinds(&program),
        };
        phases.end("types");
        if std::env::var_os("LUMEN_VM_JIT_LOG").is_some() {
            for (n, f) in program.functions.iter().enumerate() {
                let held: Vec<_> = (0..f.captures).map(|i| match (f.captured.get(i), build.settled.capture(n, i)) {
                    (Some(c), Some(g)) => format!("{}={g}", c.name),
                    (Some(c), None) => c.name.to_string(),
                    (None, g) => format!("{i}={g:?}"),
                }).collect();
                let known = f.code.iter().enumerate().filter(|(pc, i)| matches!(i.op, ir::Op::Call { .. }) && build.types[n].callee(*pc).is_some()).count();
                let calls = f.code.iter().filter(|i| matches!(i.op, ir::Op::Call { .. })).count();
                eprintln!("[llvm] settled {n} {}: {known}/{calls} calls known, captures {}", f.name, held.join(" "));
            }
        }
        build.module.aligned_memory();
        build.module.indirect(&body_signature(), &[0, 1])?;
        build.module.indirect(&body::quick_signature(), &[0, 1])?;
        let mut quick = Vec::new();
        let mut functions = Vec::new();
        let (sites, plans) = twin::define(&mut build)?;
        phases.end("twins");
        // All the source buffers live in the program throughout this pass. Hash
        // each shared text into the pool once, even for deeply nested functions.
        let mut sources = BTreeMap::new();
        for (n, plan) in plans.into_iter().enumerate() {
            let info = &program.functions[n];
            let (mut f, registers) = body::lower(&mut build, &sites, plan, n as u32).map_err(|why| format!("cannot compile {}: {why}", info.name))?;
            simplify_body(&mut f, build.opt);
            let id = BODY + n as u32;
            define(build.module, id, f)?;
            build.module.callback(id, id, &body_signature(), &[0, 1])?;
            if let Some(mut f) = body::quick(&mut build, &sites, n as u32)? {
                simplify_body(&mut f, build.opt);
                let id = QUICK + n as u32;
                define(build.module, id, f)?;
                build.module.callback(id, id, &body::quick_signature(), &[0, 1])?;
                quick.push(n as u32);
            }
            let small = |n: usize, what: &str| u16::try_from(n).map_err(|_| format!("cannot compile {}: too many {what}", info.name));
            functions.push(image::FunctionRecord {
                name: build.pool.text(&info.name),
                source: info.source.as_ref().map(|s| {
                    let text = sources.entry(s.text.as_ptr()).or_insert_with(|| build.pool.text(&s.text));
                    [*text, s.start, s.end]
                }),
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

        let (patterns, matchers) = super::patterns::define(&mut build, patterns)?;
        phases.end("functions");

        let callees = std::mem::take(&mut build.callees);
        let mut img = image::Image {
            pool: std::mem::take(&mut build.pool), functions, globals: Default::default(), methods: Default::default(),
            hooks: Default::default(), kinds: Default::default(), errors: Default::default(), callees: Default::default(), exports: Default::default(),
            statics: program.statics as u32, relied: Default::default(), sites: build.fields.records()?, patterns: Default::default(), unnamed: Vec::new(),
        };
        for constants in &patterns { img.patterns.add(None, constants); }
        for (space, name, value) in &program.relied {
            let member = [img.pool.text(space), img.pool.text(name), img.pool.add(value)];
            img.relied.add(None, &member);
        }
        for &text in &callees { img.callees.add(None, &[text]); }
        // Infer reachability before adding any library metadata.
        let uses = LibraryUses::of(&program, &build.types, &img.pool.natives, globals.as_ref());
        let services = Service::ALL.iter().copied().filter(|s| build.declared.contains(&(SERVICE + *s as u32)));
        let needs = runtime::features(
            &program, &build.types, &uses, &img.pool.natives, &build.sets, img.pool.big, services.clone(),
        );
        // Storage, register transfers and primitive output can report a
        // size limit. Other message variants require an argument check,
        // another service, or user code reached through a dynamic hook.
        // Keep class names and the generic diagnostics in either case.
        let storage_only = needs.features.iter().all(|&f| f == "aot-lib-output")
            && img.functions.iter().all(|f| f.required == 0)
            && services.into_iter().all(|s| matches!(s,
                Service::Copy | Service::Load | Service::Clear | Service::Return | Service::Intrinsic));
        let library = &program.library;
        for (code, name) in &library.errors {
            let name = img.pool.text(name);
            img.errors.add(None, &[*code, name]);
        }
        for (variant, template) in &library.messages {
            if storage_only && *variant != abi::MSG_OVERSIZE { continue; }
            let name = img.pool.text(template);
            img.errors.add(None, &[abi::MESSAGE | variant, name]);
        }
        for (kind, name) in &library.kinds {
            let name = img.pool.text(name);
            img.kinds.add(Some(*kind), &[name]);
        }
        for name in &entries {
            let name = img.pool.text(name);
            img.exports.add(None, &[name]);
        }
        let needs = register_library(&program, &uses, &mut img, &build.sets, needs);
        #[cfg(feature = "aot-runtime-manifest")]
        let image_requirements = img.requirements(&build.sets);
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
            for &n in &quick {
                let (index, f) = (b.iconst(Type::I32, i64::from((n | abi::QUICK_CODE) as i32)), b.symbol_addr(QUICK + n));
                let status = b.call_fn(code, &[ctx, index, f])[0];
                check(b, status);
            }
            for &n in &matchers {
                let (index, f) = (b.iconst(Type::I32, i64::from(n | abi::PATTERN_CODE)), b.symbol_addr(super::patterns::symbol(n)));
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
        self.runtime_features.extend(needs.features);
        #[cfg(feature = "aot-runtime-manifest")]
        {
            self.runtime_intrinsics.extend(needs.intrinsics);
            self.runtime_image |= image_requirements;
        }
        self.compiled = count as usize;
        Ok(())
    }

    /// The globals a C wrapper was requested for.
    pub fn requested_exports(&self) -> impl Iterator<Item = &str> { self.dynamic_exports.iter().map(|(name, _)| name.as_str()) }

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

/// Whether the program can have a global of this name.
fn defines(m: &ir::Module, name: &str) -> bool {
    m.exports.iter().any(|(n, _)| n == name) || ir::infer::exposes_globals(m)
        || m.functions.iter().any(|f| f.code.iter().any(|i| {
            matches!(&i.op, ir::Op::SetGlobal { name: ir::Const::Text(n), .. } if n[..] == *name.as_bytes())
        }))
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

#[cfg(test)]
mod field_tests {
    use super::*;
    use ir::{Builder, Const, Op};

    #[test]
    fn large_body_eliminates_dead_guard_arms_before_llvm() {
        let mut f = Function::new("guards", body_signature());
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let base = b.block_params(entry)[1];
        let yes = b.iconst(Type::I32, 1);
        for n in 0..256 {
            let next = b.create_block();
            let slow = b.create_block();
            b.brif(yes, next, &[], slow, &[]);
            b.switch_to_block(slow);
            let code = b.iconst(Type::I32, n + 2);
            b.store(MemKind::I32, base, code, 0);
            b.ret(&[code]);
            b.switch_to_block(next);
        }
        let result = b.load(MemKind::I32, base, 0);
        b.ret(&[result]);
        b.finish();
        simplify_body(&mut f, Optimization::Speed);
        lumen_codegen::verify::verify(&f).unwrap();
        assert!(f.layout.len() <= 257);
        assert!(f.layout.iter().all(|block| f.blocks[block.index()].insts.iter().all(|&i|
            !matches!(f.inst(i), lumen_codegen::InstData::Store { .. }))));
    }

    #[test]
    fn only_global_operations_and_guards_select_constructors() {
        let mut b = Builder::new("init", 0);
        let r = b.reg();
        b.constant(r, "BigInt");
        b.get_global(r, "Date");
        b.get_field(r, r, "RegExp");
        b.ret([]);
        let m = ir::Module {
            functions: vec![b.finish().unwrap()],
            relied: vec![("Math".into(), "sin".into(), Const::Native(abi::Intrinsic::Sin))],
            ..Default::default()
        };
        let uses = LibraryUses::of(&m, &[Default::default()], &BTreeSet::new(), None);
        assert_eq!(uses.members, BTreeSet::from(["RegExp".as_bytes(), "sin".as_bytes()]));
        assert_eq!(uses.globals, BTreeSet::from(["Date".as_bytes(), "Math".as_bytes()]));
    }

    #[test]
    fn hook_registrations_do_not_make_methods_reachable_from_text_output() {
        let mut b = Builder::new("init", 0);
        let (r, dst) = (b.reg(), b.reg());
        b.constant(r, "a string longer than a short word");
        b.library(dst, abi::Intrinsic::Print, [r]);
        b.ret([]);
        let mut m = ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], ..Default::default() };
        m.library.globals.push(("key".into(), Global::Value(Const::Symbol(b"items".to_vec()))));
        m.library.hooks.push((abi::Hook::Iterate, "items".into()));
        for kind in [abi::ON_TEXT, abi::ON_LIST] {
            m.library.methods.push((kind, "items".into(), abi::Intrinsic::Iterator));
        }
        let mut img = image::Image {
            pool: named(&m), functions: vec![], globals: Default::default(), methods: Default::default(),
            hooks: Default::default(), kinds: Default::default(), errors: Default::default(), callees: Default::default(), exports: Default::default(),
            statics: 0, relied: Default::default(), sites: 0, patterns: Default::default(), unnamed: Vec::new(),
        };
        img.pool.natives.insert(abi::Intrinsic::Print as u32);
        let types = ir::infer::module(&m);
        let uses = LibraryUses::of(&m, &types, &img.pool.natives, None);
        let features = runtime::features(&m, &types, &uses, &img.pool.natives, &[m.rules], false,
            [Service::Load, Service::Intrinsic, Service::Return].into_iter());
        let features = register_library(&m, &uses, &mut img, &[m.rules], features);
        assert_eq!(features.features, BTreeSet::from(["aot-lib-output"]));
        assert_eq!(features.intrinsics, BTreeSet::from([abi::Intrinsic::Print as u32]));
        assert!(img.pool.symbols.is_empty());
        let mut needs = runtime::Needs::default();
        needs.features.insert("aot-lib-objects");
        let _ = register_library(&m, &uses, &mut img, &[m.rules], needs);
        assert!(img.pool.natives.contains(&(abi::Intrinsic::Iterator as u32)));
    }

    #[test]
    fn generated_host_imports_match_the_dynamic_entry_points() {
        use Host::*;
        // ContinueAt belongs to the optional suspension runtime, and the pattern helpers to that of patterns.
        let imports = [Open, Code, Run, Call, LookupIdentity, LookupName, EntryMethod, EntryGet,
            EntryEdit, EntryPutAt, EntryNext, ItemGet, ListGrow, Method, Search, ReadNumber];
        assert_eq!(imports.map(|h| h.contract().0), &abi::ENTRY_POINTS[..imports.len()]);
        assert_eq!(ContinueAt.contract().0, "lumen_v1_continue_at");
        assert_eq!(Search.contract().1, [Type::I64, Type::I32, Type::I32, Type::I64, Type::I64]);
        // Everything but the key is an address, which is shorter than an I64 on small targets.
        assert_eq!(EntryNext.contract().2.len(), 5);
        assert_eq!(EntryPutAt.contract().2, [(0, 1), (2, 8), (4, 8)]);
        assert_eq!([Search, ItemGet, ReadNumber].map(|h| h.result().0), [Type::I32, Type::I64, Type::F64]);
    }

    #[test]
    fn field_site_named_indices_are_disjoint_from_earlier_and_later_fields() {
        let mut sites = Sites::default();
        assert_eq!(sites.reserve(3, 5), 1);
        assert_eq!(sites.reserve(9, 2), 2);
        assert_eq!(sites.index_base(), 3);
        assert_eq!(sites.reserve(3, 5), 1);
        assert_eq!(sites.reserve(9, 5), 3 + abi::INDEX_SLOTS);
        assert_eq!(sites.index_base(), 3);
        assert_eq!(sites.reserve(8, 1), 4 + abi::INDEX_SLOTS);
        assert_eq!(sites.records(), Ok(4 + abi::INDEX_SLOTS));
    }

    #[test]
    fn the_names_of_an_object_have_numbers_in_a_row() {
        let mut b = Builder::new("f", 1);
        let (made, items) = (b.reg(), b.regs(4));
        let field = |name: &str| Op::GetField { dst: 0, on: 0, name: Const::text(name), called: false };
        b.emit(field("read"));
        b.emit(field("y"));
        for (r, name) in [(items, "x"), (items + 2, "y")] {
            b.constant(r, Const::text(name));
            b.constant(r + 1, Const::Nil);
        }
        b.emit(Op::New { dst: made, kind: abi::OBJECT, items: (items..items + 4).collect() });
        b.emit(Op::SetField { on: made, name: Const::text("z"), src: 0 });
        b.ret([made]);
        let mut pool = named(&ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], ..Default::default() });
        assert_eq!(["x", "y", "z", "read"].map(|name| pool.text(name)), [0, 1, 2, 3]);
    }

    #[test]
    fn only_ordinary_reads_of_the_same_name_share_a_history() {
        let mut b = Builder::new("columns", 2);
        let dst = b.regs(1);
        for (on, key, called) in [(0, "x", false), (0, "y", false), (0, "x", true), (1, "x", false), (0, "x", false)] {
            b.emit(Op::GetField { dst, on, name: Const::text(key), called });
        }
        b.copy(0, 1);
        for _ in 0..3 {
            b.emit(Op::GetField { dst, on: 0, name: Const::text("x"), called: false });
        }
        b.ret([dst]);
        let mut m = ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], ..Default::default() };
        assert_eq!(repeated_fields(&m), BTreeMap::from([((0, 4), 0), ((0, 7), 6), ((0, 8), 6)]));
        m.functions[0].code[7].rules = Some(Rules::FIELD_ROLES);
        m.functions[0].code[8].rules = Some(Rules::MISSING_THROWS);
        assert_eq!(repeated_fields(&m), BTreeMap::from([((0, 4), 0)]));
    }
}
