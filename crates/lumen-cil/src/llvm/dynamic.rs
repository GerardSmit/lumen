//! Standalone compilation of closed C# programs on the dynamic tier.
//!
//! The IL of every reachable method is lowered once, with exact generic
//! instantiations, to step lists over tagged registers. Objects are tables
//! whose class holds the methods under a slot name; structs are value tables
//! copied at every load and store; framework members are bound by exact
//! identity to library intrinsics or compiled from their own IL.
mod arrays;
mod calls;
mod delegate;
mod enums;
mod framework;
mod il;
mod keys;
mod collections;
mod linq;
mod memory;
mod numbers;
mod platform;
mod pointers;
mod reflect;
mod seq;
mod span;
mod strings;
mod sync;
mod task;
mod text;
mod tx;
mod typeinfo;

use crate::metadata::AsmId;
use crate::runtime::Runtime;
use crate::types::{FieldId, MethodId, MethodImpl, TypeId, TypeKind};
use lumen_vm::aot_abi::dynamic as abi;
use lumen_vm::aot_abi::dynamic::{Hook, Intrinsic, NumberFormat, Rules};
use lumen_vm::ir::{run, Args, Const, FuncId, Function, Global, Library, Module, Number, Op};
use lumen_vm::bytecode::jit::llvm::Compiler;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use tx::{Tx, NULL_REFERENCE};

/// Functions without a method are numbered from here.
const SYNTHETIC: FuncId = FuncId::MAX / 2;
const INIT: FuncId = FuncId::MAX;
pub(crate) const TOSTRING_HOOK: &str = "$tostring";
pub(crate) const NAME_FIELD: &str = "$name";

const LIBRARY_EXCEPTIONS: &[(&str, Option<&str>)] = &[
    ("System.Exception", None),
    ("System.SystemException", Some("System.Exception")),
    ("System.ArithmeticException", Some("System.SystemException")),
    ("System.DivideByZeroException", Some("System.ArithmeticException")),
    ("System.OverflowException", Some("System.ArithmeticException")),
    ("System.IndexOutOfRangeException", Some("System.SystemException")),
    ("System.NullReferenceException", Some("System.SystemException")),
    ("System.InvalidCastException", Some("System.SystemException")),
    ("System.ArgumentException", Some("System.SystemException")),
    ("System.ArrayTypeMismatchException", Some("System.SystemException")),
    ("System.ArgumentNullException", Some("System.ArgumentException")),
    ("System.ArgumentOutOfRangeException", Some("System.ArgumentException")),
    ("System.InvalidOperationException", Some("System.SystemException")),
    ("System.ObjectDisposedException", Some("System.InvalidOperationException")),
    ("System.NotSupportedException", Some("System.SystemException")),
    ("System.NotImplementedException", Some("System.SystemException")),
    ("System.FormatException", Some("System.SystemException")),
    ("System.TimeoutException", Some("System.SystemException")),
    ("System.OperationCanceledException", Some("System.SystemException")),
    ("System.AggregateException", Some("System.Exception")),
    ("System.Threading.Tasks.TaskCanceledException", Some("System.OperationCanceledException")),
    ("System.TypeInitializationException", Some("System.SystemException")),
    ("System.MissingMethodException", Some("System.SystemException")),
    ("System.IO.IOException", Some("System.SystemException")),
    ("System.Collections.Generic.KeyNotFoundException", Some("System.SystemException")),
];

pub(crate) struct Gen<'r> {
    pub rt: &'r mut Runtime,
    queue: Vec<MethodId>,
    /// Every wanted method with the method whose body wanted it first.
    seen: HashMap<MethodId, Option<MethodId>>,
    current: Option<MethodId>,
    pub classes: BTreeSet<TypeId>,
    pub decls: BTreeSet<MethodId>,
    pub statics: BTreeSet<FieldId>,
    pub inits: BTreeSet<TypeId>,
    library: BTreeMap<String, Option<String>>,
    builtin: BTreeSet<(u8, String, u32)>,
    pairs: HashSet<(TypeId, MethodId)>,
    methods: BTreeMap<TypeId, Vec<(String, FuncId)>>,
    natives: BTreeMap<TypeId, Vec<(String, Intrinsic)>>,
    functions: BTreeMap<FuncId, Function>,
    pub boxes: BTreeSet<TypeId>,
    iterated: BTreeSet<TypeId>,
    synths: BTreeMap<String, FuncId>,
    pub linq: bool,
    pub builders: bool,
    pub keyed: bool,
    pub trace: bool,
    pub threads: bool,
    pub type_facts: bool,
    pub delegates: bool,
    pub reflect: bool,
    pub reflect_methods: bool,
    pub facts: BTreeMap<TypeId, reflect::Facts>,
    pub typeofs: BTreeSet<TypeId>,
}

impl<'r> Gen<'r> {
    fn new(rt: &'r mut Runtime) -> Self {
        let library = LIBRARY_EXCEPTIONS.iter().map(|(n, b)| (n.to_string(), b.map(str::to_string))).collect();
        Gen {
            rt, queue: vec![], seen: HashMap::new(), current: None, classes: BTreeSet::new(), decls: BTreeSet::new(), statics: BTreeSet::new(),
            inits: BTreeSet::new(), library, builtin: BTreeSet::new(), pairs: HashSet::new(), methods: BTreeMap::new(),
            natives: BTreeMap::new(), functions: BTreeMap::new(), boxes: BTreeSet::new(), iterated: BTreeSet::new(), synths: BTreeMap::new(), linq: false, builders: false, keyed: false, trace: false, threads: false, type_facts: false, delegates: false, reflect: false, reflect_methods: false, facts: BTreeMap::new(), typeofs: BTreeSet::new(),
        }
    }

    /// The key of a method whose body will be compiled.
    pub fn want(&mut self, m: MethodId) -> Result<FuncId, String> {
        let md = self.rt.ts.method(m);
        md.check_sig()?;
        if md.imp != MethodImpl::Il {
            return Err(format!("{} has no IL body", self.rt.ts.method_name(m)));
        }
        let from = self.current;
        self.seen.entry(m).or_insert_with(|| {
            self.queue.push(m);
            from
        });
        Ok(m.0 as FuncId)
    }

    /// A constructor with IL of the program, or None for a framework one that is mapped.
    pub fn want_ctor(&mut self, m: MethodId) -> Result<Option<FuncId>, String> {
        if self.rt.ts.is_framework(self.rt.ts.method(m).asm) { return Ok(None); }
        self.want(m).map(Some)
    }

    /// A function written here, built once per name. Parameters are the
    /// first registers.
    pub fn synth(
        &mut self, name: &str, nparams: usize, build: impl FnOnce(&mut Tx<'_, 'r>) -> Result<(), String>,
    ) -> Result<FuncId, String> {
        if let Some(&k) = self.synths.get(name) { return Ok(k); }
        let key = SYNTHETIC + self.synths.len();
        self.synths.insert(name.to_string(), key);
        let mut tx = Tx::synthetic(self, name, nparams);
        build(&mut tx)?;
        let function = tx.code.finish()?;
        self.functions.insert(key, function);
        Ok(key)
    }

    pub fn slot(&self, d: MethodId) -> String {
        format!("{}#{}", self.rt.ts.method_name(d), d.0)
    }

    pub fn slot_used(&mut self, d: MethodId, fw: &calls::Fw) {
        self.decls.insert(d);
        let slot = self.slot(d);
        for (kinds, id) in framework::native_all(&fw.owner, &fw.name, fw.params.len()) {
            for k in kinds { self.builtin.insert((k, slot.clone(), id as u32)); }
        }
    }

    pub fn class(&mut self, t: TypeId) {
        if self.classes.contains(&t) { return; }
        let asm = self.rt.ts.ty(t).def.map(|d| d.asm);
        if asm.is_some_and(|a: AsmId| self.rt.ts.is_framework(a)) && self.derives_exception(t) {
            let mut cur = Some(t);
            while let Some(c) = cur {
                let name = self.rt.ts.ty(c).name.to_string();
                let base = self.rt.ts.base_of(c);
                let base_name = base.map(|b| self.rt.ts.ty(b).name.to_string());
                self.library.entry(name).or_insert(base_name);
                if &*self.rt.ts.ty(c).name == "System.Exception" { break; }
                cur = base;
            }
            return;
        }
        self.classes.insert(t);
    }

    fn derives_exception(&mut self, t: TypeId) -> bool {
        let mut cur = Some(t);
        while let Some(c) = cur {
            if &*self.rt.ts.ty(c).name == "System.Exception" { return true; }
            cur = self.rt.ts.base_of(c);
        }
        false
    }

    fn drain(&mut self) -> Result<(), String> {
        while let Some(m) = self.queue.pop() {
            self.current = Some(m);
            self.translate(m).map_err(|why| self.blame(m, why))?;
            self.current = None;
        }
        Ok(())
    }

    /// The refusal with the framework methods through which the program reached it.
    /// A framework `ToString` reached through virtual dispatch gets the body the mapping gives a direct call,
    /// when it has one, instead of its raw-memory IL.
    fn mapped_body(&mut self, m: MethodId) -> Result<bool, String> {
        let (asm, has_this, np, name, owner) = {
            let md = self.rt.ts.method(m);
            (md.asm, md.sig().has_this, md.sig().params.len(), md.name.to_string(), md.owner)
        };
        let owner_name = self.rt.ts.ty(owner).name.to_string();
        let formatted = matches!(owner_name.as_str(), "System.Decimal" | "System.Int128" | "System.UInt128" | "System.TimeSpan" | "System.DateTime" | "System.Index" | "System.Range" | "System.Half");
        if !self.rt.ts.is_framework(asm) || !has_this || name != "ToString" || !formatted { return Ok(false); }
        let n = np + 1;
        let label = format!("$mapped.{}", m.0);
        let mut tx = Tx::synthetic(self, &label, n);
        let Ok(fw) = tx.fw_of(m) else { return Ok(false) };
        if !matches!(tx.framework(&fw, 0, n), Ok(true)) { return Ok(false); }
        tx.ret([0]);
        let function = tx.code.finish()?;
        self.functions.insert(m.0 as FuncId, function);
        Ok(true)
    }

    fn blame(&self, mut m: MethodId, why: String) -> String {
        let mut path = Vec::new();
        while self.rt.ts.is_framework(self.rt.ts.method(m).asm) && path.len() < 12 {
            path.push(self.rt.ts.method_name(m));
            let Some(&Some(from)) = self.seen.get(&m) else { break };
            m = from;
        }
        if path.is_empty() { return why; }
        path.reverse();
        format!("{why} (reached from {} through {})", self.rt.ts.method_name(m), path.join(" > "))
    }

    fn translate(&mut self, m: MethodId) -> Result<(), String> {
        if self.mapped_body(m)? { return Ok(()); }
        let (tx, body, _) = Tx::for_method(self, m)?;
        let mut function = tx.lower_method(body)?;
        function.traits.asynchronous = crate::async_rt::is_async(&*self.rt, m);
        self.functions.insert(m.0 as FuncId, function);
        Ok(())
    }

    /// The text a value of `t` shows when formatted: its `IFormattable.ToString(null, null)`, if it has one.
    /// The function of `IFormattable.ToString(format, provider)` that `t` implements in IL.
    pub(super) fn formattable_key(&mut self, t: TypeId) -> Result<Option<FuncId>, String> {
        let Ok(iface) = self.rt.ts.known_type("System.IFormattable") else { return Ok(None) };
        if !self.rt.ts.is_assignable(t, iface) { return Ok(None); }
        let Some(decl) = self.rt.ts.method_named(iface, "ToString", 2) else { return Ok(None) };
        let Ok((target, _)) = self.rt.ts.resolve_virtual(t, decl) else { return Ok(None) };
        if self.rt.ts.method(target).imp != MethodImpl::Il { return Ok(None); }
        self.want(target).map(Some)
    }

    fn formattable_to_text(&mut self, t: TypeId) -> Result<Option<FuncId>, String> {
        let Some(key) = self.formattable_key(t)? else { return Ok(None) };
        let name = format!("$formattable.ToString.{}", self.rt.ts.ty(t).name);
        self.synth(&name, 1, move |tx| {
            let (w, r) = (tx.tmp(3), tx.tmp(1));
            tx.copy(w, 0);
            tx.constant(w + 1, Const::Nil);
            tx.constant(w + 2, Const::Nil);
            tx.call_key(key, &[w, w + 1, w + 2], Some(r));
            tx.emit(Op::Return { values: Args::one(r) });
            Ok(())
        }).map(Some)
    }

    fn register(&mut self, t: TypeId, d: MethodId) -> Result<(), String> {
        let (owner, name, nparams) = {
            let md = self.rt.ts.method(d);
            (md.owner, md.name.to_string(), md.sig().params.len())
        };
        if self.rt.ts.ty(t).kind == TypeKind::Interface || !self.rt.ts.is_assignable(t, owner) { return Ok(()); }
        let Ok((target, _)) = self.rt.ts.resolve_virtual(t, d) else { return Ok(()) };
        let slot = self.slot(d);
        let tmd = self.rt.ts.method(target);
        if tmd.is_abstract() { return Ok(()); }
        let (tname, towner) = (tmd.name.to_string(), self.rt.ts.ty(tmd.owner).name.to_string());
        if towner == "System.Exception" && tname == "ToString" {
            let key = self.exception_to_string()?;
            self.methods.entry(t).or_default().push((slot, key));
            self.methods.entry(t).or_default().push((TOSTRING_HOOK.to_string(), key));
            return Ok(());
        }
        if towner == "System.Exception" && tname == "get_Message" {
            let key = self.synth("$exception.Message", 1, |tx| {
                let r = tx.tmp(1);
                tx.exception_message(r, 0);
                tx.emit(Op::Return { values: Args::one(r) });
                Ok(())
            })?;
            self.methods.entry(t).or_default().push((slot, key));
            return Ok(());
        }
        if matches!(towner.as_str(), "System.Object" | "System.ValueType" | "System.Enum") {
            if let Some(key) = self.object_default(&tname, nparams)? {
                self.methods.entry(t).or_default().push((slot, key));
                if tname == "ToString" {
                    let hook = self.formattable_to_text(t)?.unwrap_or(key);
                    self.methods.entry(t).or_default().push((TOSTRING_HOOK.to_string(), hook));
                }
            }
            return Ok(());
        }
        let tmd = self.rt.ts.method(target);
        if self.rt.ts.is_framework(tmd.asm) && keys::library_held(&towner) { return Ok(()); }
        if tmd.imp == MethodImpl::Il {
            let key = self.want(target)?;
            let object_to_string = name == "ToString" && nparams == 0 && &*self.rt.ts.ty(owner).name == "System.Object";
            self.methods.entry(t).or_default().push((slot, key));
            if object_to_string { self.methods.entry(t).or_default().push((TOSTRING_HOOK.to_string(), key)); }
        } else {
            let oname = self.rt.ts.ty(self.rt.ts.method(d).owner).name.to_string();
            if let Some((_, id)) = framework::native_for(&oname, &name, nparams) {
                self.natives.entry(t).or_default().push((slot, id));
            }
        }
        Ok(())
    }

    fn settle(&mut self) -> Result<(), String> {
        loop {
            self.drain()?;
            if self.reflect { self.reflect_facts()?; }
            self.drain()?;
            for t in self.classes.clone() {
                if self.iterated.insert(t) { self.register_iteration(t)?; self.register_keys(t)?; }
            }
            self.drain()?;
            let size = (self.classes.len(), self.decls.len(), self.boxes.len());
            for t in self.classes.clone() {
                for d in self.decls.clone() {
                    if self.pairs.insert((t, d)) { self.register(t, d)?; }
                }
            }
            for t in self.boxes.clone() {
                for d in self.decls.clone() {
                    if self.pairs.insert((t, d)) { self.register_box(t, d)?; }
                }
            }
            if self.queue.is_empty() && size == (self.classes.len(), self.decls.len(), self.boxes.len()) { return Ok(()); }
        }
    }

    fn seed(&mut self) -> Result<(), String> {
        let obj = self.rt.ts.known_type("System.Object")?;
        for (name, n) in [("ToString", 0), ("GetHashCode", 0), ("Equals", 1)] {
            if let Some(m) = self.rt.ts.method_named(obj, name, n) { self.decls.insert(m); }
        }
        Ok(())
    }

    fn bases(&mut self, t: TypeId) -> Result<Vec<TypeId>, String> {
        self.rt.ts.ensure_dispatch(t)?;
        let base = self.rt.ts.base_of(t).filter(|&b| &*self.rt.ts.ty(b).name != "System.Object" && &*self.rt.ts.ty(b).name != "System.ValueType");
        let inherited: Vec<TypeId> = match base {
            Some(b) => { self.rt.ts.ensure_dispatch(b)?; self.rt.ts.ty(b).interface_map.iter().map(|(i, _)| *i).collect() }
            None => vec![],
        };
        let mut out: Vec<TypeId> = base.into_iter().collect();
        for (i, _) in self.rt.ts.ty(t).interface_map.clone() {
            if !inherited.contains(&i) { out.push(i); }
        }
        Ok(out)
    }

    /// How much the program refers to so far: equal values mean nothing was added.
    fn progress(&self) -> ([usize; 9], [bool; 7]) {
        (
            [self.classes.len(), self.decls.len(), self.statics.len(), self.inits.len(), self.library.len(), self.boxes.len(), self.synths.len(), self.typeofs.len(), self.facts.len()],
            [self.linq, self.builders, self.keyed, self.type_facts, self.delegates, self.reflect, self.reflect_methods],
        )
    }

    fn build_init(&mut self, main: MethodId) -> Result<Function, String> {
        let mut order: Vec<TypeId> = Vec::new();
        let mut visiting = BTreeSet::new();
        fn visit(g: &mut Gen<'_>, t: TypeId, order: &mut Vec<TypeId>, seen: &mut BTreeSet<TypeId>) -> Result<(), String> {
            if order.contains(&t) || !seen.insert(t) { return Ok(()); }
            for b in g.bases(t)? {
                g.class(b);
                if g.classes.contains(&b) { visit(g, b, order, seen)?; }
            }
            order.push(t);
            Ok(())
        }
        for t in self.classes.clone() { visit(self, t, &mut order, &mut visiting)?; }
        let mut bases_of = Vec::new();
        for &t in &order { bases_of.push(self.bases(t)?); }
        let methods = self.methods.clone();
        let natives = self.natives.clone();
        let inits = self.inits.clone();
        let boxes = self.boxes.clone();
        let library: Vec<String> = self.library.keys().cloned().collect();
        let statics = self.statics.clone();
        let mut helpers = if self.linq { self.linq_classes()? } else { Vec::new() };
        if self.builders {
            let shown = self.synth("$builder.ToString", 1, |tx| {
                tx.builder_text();
                tx.give(0);
                Ok(())
            })?;
            helpers.push((text::BUILDER_CLASS, vec![(TOSTRING_HOOK.to_string(), shown)]));
        }
        let type_facts = self.type_facts;
        let delegates = self.delegates;
        let reflect = self.reflect;
        let mut known_types = self.typeofs.clone();
        known_types.extend(self.classes.iter().copied());
        known_types.extend(self.boxes.iter().copied());
        let mut tx = Tx::synthetic(self, "<init>", 0);
        for (i, &t) in order.iter().enumerate() {
            let name = tx.g.rt.ts.ty(t).name.to_string();
            let bases: Vec<TypeId> = bases_of[i].iter().copied().filter(|b| order.contains(b) || tx.g.library.contains_key(&tx.g.rt.ts.ty(*b).name.to_string())).collect();
            let regs = tx.tmp(bases.len().max(1));
            for (k, b) in bases.iter().enumerate() {
                let bn = tx.g.rt.ts.ty(*b).name.to_string();
                tx.get_global(regs + k, &bn);
            }
            let cls = tx.tmp(1);
            tx.emit(Op::NewClass { dst: cls, name: Const::text(&name), bases: run(regs, bases.len()) });
            tx.set_global(&name, cls);
            tx.name_class(cls, &name);
            tx.install(cls, methods.get(&t).map_or(&[][..], Vec::as_slice), natives.get(&t).map_or(&[][..], Vec::as_slice));
        }
        for t in boxes {
            let name = tx.g.rt.ts.ty(t).name.to_string();
            let cls = tx.tmp(1);
            tx.emit(Op::NewClass { dst: cls, name: Const::text(&name), bases: vec![] });
            tx.set_global(&name, cls);
            tx.name_class(cls, &name);
            tx.install(cls, methods.get(&t).map_or(&[][..], Vec::as_slice), &[]);
        }
        for (name, installed) in helpers {
            let cls = tx.tmp(1);
            tx.emit(Op::NewClass { dst: cls, name: Const::text(name), bases: vec![] });
            tx.set_global(name, cls);
            tx.install(cls, &installed, &[]);
        }
        if type_facts { tx.emit_type_table(&known_types)?; }
        if reflect { tx.emit_reflection()?; }
        if delegates {
            let map = tx.tmp(1);
            tx.emit(Op::New { dst: map, kind: abi::MAP, items: vec![] });
            tx.set_global(tx::DELEGATES_GLOBAL, map);
        }
        for name in library {
            let cls = tx.tmp(1);
            tx.get_global(cls, &name);
            tx.name_class(cls, &name);
        }
        for t in inits {
            let flag = format!("{}::$cctor", tx.g.rt.ts.ty(t).name);
            let r = tx.tmp(1);
            tx.constant(r, Const::Bool(false));
            tx.set_global(&flag, r);
        }
        for f in statics {
            let rep = tx.field_rep(f)?;
            let name = tx.field_name(f);
            let r = tx.tmp(1);
            tx.default(r, rep)?;
            if !rep.is_struct() { tx.emit(Op::NewCell { dst: r, src: r }); }
            tx.set_global(&name, r);
        }
        let owner = tx.g.rt.ts.method(main).owner;
        tx.ensure_cctor(owner, false)?;
        let key = tx.g.want(main)?;
        let takes_args = !tx.g.rt.ts.method(main).sig().params.is_empty();
        let w = tx.tmp(3);
        tx.emit(Op::Closure { dst: w, function: key, captures: vec![] });
        if takes_args {
            tx.int32(w + 2, 0);
            tx.emit(Op::NewFilled { dst: w + 1, count: w + 2, fill: Const::Nil });
            let name = Const::text("System.String[]");
            tx.name_table(w + 1, name);
        }
        let awaited = crate::async_rt::is_async(&*tx.g.rt, main);
        tx.call_at(w, usize::from(takes_args), awaited);
        if awaited { tx.library(w, Intrinsic::TaskWait, [w]); }
        tx.run_pending_threads();
        tx.code.finish()
    }

    fn rules(&self) -> Rules {
        let rules = Rules::new(lumen_vm::aot_abi::ZERO_BASED, lumen_vm::aot_abi::UTF16, NumberFormat::Invariant)
            .with(Rules::MISSING_THROWS)
            .with(Rules::FALSY_ZERO)
            .with(Rules::FIELDS_ARE_KEYS)
            .with(Rules::TITLE_BOOLEANS)
            .with(Rules::NIL_IS_EMPTY)
            .with(Rules::COMPONENTWISE_VALUES);
        if self.trace { rules.with(Rules::TRACE_FRAMES) } else { rules }
    }

    fn library(&mut self) -> Library {
        let mut hooks = vec![(Hook::ToText, TOSTRING_HOOK), (Hook::Iterate, seq::ITERATE_HOOK), (Hook::Next, seq::NEXT_HOOK), (Hook::Return, seq::CLOSE_HOOK)];
        if self.keyed { hooks.extend([(Hook::Hash, keys::KEY_HASH_HOOK), (Hook::KeyEq, keys::KEY_EQ_HOOK)]); }
        let errors = [
            (abi::ZERO_DIVISION, "System.DivideByZeroException"),
            (abi::OVERFLOW, "System.OverflowException"),
            (lumen_vm::aot_abi::BOUNDS, "System.IndexOutOfRangeException"),
            (lumen_vm::aot_abi::MISSING, "System.Collections.Generic.KeyNotFoundException"),
            (lumen_vm::aot_abi::TYPE, "System.InvalidCastException"),
            (NULL_REFERENCE, "System.NullReferenceException"),
            (abi::DOMAIN, "System.FormatException"),
            (abi::MALFORMED, "System.FormatException"),
        ];
        Library {
            globals: std::mem::take(&mut self.library).into_iter().map(|(n, base)| (n, Global::ErrorClass { base })).collect(),
            methods: std::mem::take(&mut self.builtin).into_iter()
                .map(|(k, n, id)| (k, n, Intrinsic::from_id(id).unwrap_or(Intrinsic::ToText))).collect(),
            hooks: hooks.into_iter().map(|(h, n)| (h, n.to_string())).collect(),
            errors: errors.into_iter().map(|(code, n)| (code, n.to_string())).collect(),
            ..Library::default()
        }
    }

    /// Name the methods of the program by their source line, for stack traces.
    fn name_frames(&mut self) {
        for (&key, function) in &mut self.functions {
            let m = MethodId(key as u32);
            if key >= SYNTHETIC || self.rt.ts.is_framework(self.rt.ts.method(m).asm) { continue; }
            function.name = self.rt.frame_line(m);
            function.traits.traced = true;
        }
    }
}

pub(crate) fn compile(rt: &mut Runtime, id: AsmId, compiler: &mut Compiler, exports: &[String]) -> Result<(), String> {
    let assembly = rt.ts.universe.get(id).clone();
    let entry = assembly.entry_point().ok_or("the assembly has no entry point")?;
    let main = rt.ts.method_from_def(id, entry.rid())?;
    let mut g = Gen::new(rt);
    g.seed()?;
    let mut entries = Vec::new();
    for rid in 1..=assembly.method_count() {
        if assembly.method_def(rid)?.rva == 0 { continue; }
        let Ok(m) = g.rt.ts.method_from_def(id, rid) else { continue };
        let (name, short, closed) = {
            let md = g.rt.ts.method(m);
            let closed = md.is_static() && md.sig().generic_arity == 0 && g.rt.ts.ty(md.owner).generic_params == 0;
            (format!("{}::{}", g.rt.ts.ty(md.owner).name, md.name), md.name.to_string(), closed)
        };
        if !exports.iter().any(|e| *e == name || *e == short) { continue; }
        if !closed { return Err(format!("export {name} must be a closed static method")); }
        let key = g.want(m)?;
        entries.push((short, key));
    }
    g.settle()?;
    let mut init;
    loop {
        let before = g.progress();
        init = g.build_init(main)?;
        g.settle()?;
        if before == g.progress() { break; }
    }
    if g.trace { g.name_frames(); }
    g.functions.insert(INIT, init);
    let mut module = Module {
        rules: g.rules(), usual: Number::Int32, init: vec![INIT], exports: entries, suspends: g.threads, library: g.library(), ..Module::default()
    };
    module.link(std::mem::take(&mut g.functions))?;
    compiler.add_program(module)
}
