//! A private scalar interface may pass just the bits the callee observes.
//! Results instead need a proof at every exit, including failure exits.
use super::{integers, narrow_params, simplify_params, Constants, FastMap, Incoming};
use crate::ir::*;
use ConvOp::{FromSint, FromUint, ToInt32Modulo};
use Type::{F64, I32, I64};

// Nonnegative signed literals can join either interpretation of a word.
const POS: u8 = 1;
pub(super) const SIGNED: u8 = 2;
pub(super) const UNSIGNED: u8 = 4;
pub(super) const WIDE: u8 = 8;
pub(super) const FLOAT: u8 = 16;

const LOW: u8 = 1;
const FULL: u8 = 2;

fn demand(data: &InstData) -> u8 {
    if matches!(data, InstData::Convert { op: ToInt32Modulo, .. }) { LOW } else { FULL }
}

/// A forwarding edge observes no bits itself. Propagate what the destination
/// observes backwards until a whole cycle of parameters agrees.
pub(super) fn low_only(f: &Function, incoming: &Incoming) -> Vec<bool> {
    let mut uses = vec![0u8; f.values.len()];
    let mut pending = Vec::new();
    let add = |uses: &mut [u8], pending: &mut Vec<Value>, v: Value, need| {
        let v = f.resolve(v);
        if f.value_type(v) == F64 && matches!(f.values[v.index()].def, ValueDef::Param(..)) && uses[v.index()] & need != need {
            uses[v.index()] |= need;
            pending.push(v);
        }
    };
    for &b in &f.layout {
        for &i in &f.blocks[b.index()].insts {
            let data = f.inst(i);
            // Branch conditions and table indices can only be integers.
            if matches!(data, InstData::Jump { .. } | InstData::Brif { .. } | InstData::BrTable { .. }) { continue; }
            data.for_each_arg(|v| add(&mut uses, &mut pending, v, demand(data)));
        }
    }
    while let Some(p) = pending.pop() {
        let need = uses[p.index()];
        let ValueDef::Param(b, k) = f.values[p.index()].def else { unreachable!() };
        for &(t, slot) in incoming.of(b) {
            let arg = f.inst(t).successors()[slot as usize].args[k as usize];
            add(&mut uses, &mut pending, arg, need);
        }
    }
    uses.into_iter().map(|u| u == LOW).collect()
}

pub(super) fn origin(f: &Function, v: Value) -> u8 {
    if let Some(n) = integers::whole_const(f, v) {
        return if i32::try_from(n).is_ok() { if n < 0 { SIGNED } else { POS } }
            else if u32::try_from(n).is_ok() { UNSIGNED } else { WIDE };
    }
    let ValueDef::Result(i, 0) = f.values[v.index()].def else { return FLOAT };
    match *f.inst(i) {
        InstData::Convert { op: FromSint, arg, .. } if f.value_type(arg) == I32 => SIGNED,
        InstData::Convert { op: FromUint, arg, .. } if f.value_type(arg) == I32 => UNSIGNED,
        InstData::Convert { op: FromSint, arg, .. } if f.value_type(arg) == I64 => WIDE,
        _ => FLOAT,
    }
}

struct Interface {
    original: Signature,
    params: Vec<usize>,
    results: Vec<(usize, ConvOp)>,
}

impl Interface {
    fn choose(f: &Function) -> Self {
        let entry = f.entry();
        let mut uses = vec![0u8; f.sig.params.len()];
        let mut exits = vec![0u8; f.sig.results.len()];
        for &b in &f.layout {
            for &i in &f.blocks[b.index()].insts {
                let data = f.inst(i);
                let demand = demand(data);
                data.for_each_arg(|v| {
                    if let ValueDef::Param(block, k) = f.values[v.index()].def {
                        if block == entry { uses[k as usize] |= demand; }
                    }
                });
                if let InstData::Return { args } = data {
                    for (bits, &v) in exits.iter_mut().zip(args) {
                        if f.value_type(v) == F64 { *bits |= origin(f, v); }
                    }
                }
            }
        }
        let params = uses.iter().enumerate().filter_map(|(k, &u)| (u == LOW && f.sig.params[k] == F64).then_some(k)).collect();
        let results = exits.iter().enumerate().filter_map(|(k, &o)| {
            if o == 0 || o & (FLOAT | WIDE) != 0 || o & SIGNED != 0 && o & UNSIGNED != 0 { return None; }
            Some((k, if o & UNSIGNED == 0 { FromSint } else { FromUint }))
        }).collect();
        Self { original: f.sig.clone(), params, results }
    }

    fn signature(&self) -> Signature {
        let mut sig = self.original.clone();
        for &k in &self.params { sig.params[k] = I32; }
        for &(k, _) in &self.results { sig.results[k] = I32; }
        sig
    }
}

/// Private functions whose direct callers all have to use the same representation.
#[derive(Default)]
pub struct WordCalls(FastMap<u32, Interface>);

impl WordCalls {
    /// Select the physical signature once. The caller must adapt all imports
    /// of this id, including recursive ones, before lowering the module.
    pub fn specialize(&mut self, id: u32, f: &mut Function) {
        f.resolve_aliases();
        simplify_params(f);
        narrow_params(f);
        let abi = Interface::choose(f);
        if abi.params.is_empty() && abi.results.is_empty() { return; }
        f.sig = abi.signature();
        let entry = f.entry();
        for &k in &abi.params {
            let v = f.blocks[entry.index()].params[k];
            f.values[v.index()].ty = I32;
        }
        let mut constants = Constants::default();
        for b in f.layout.clone() {
            let mut list = std::mem::take(&mut f.blocks[b.index()].insts);
            list.retain(|&i| {
                if let InstData::Convert { op: ToInt32Modulo, arg, .. } = *f.inst(i) {
                    if f.value_type(arg) == I32 {
                        f.replace_uses(f.results(i)[0], arg);
                        return false;
                    }
                }
                if let InstData::Return { .. } = f.inst(i) {
                    for &(k, _) in &abi.results {
                        let InstData::Return { args } = f.inst(i) else { unreachable!() };
                        let v = args[k];
                        let word = if let Some(n) = integers::whole_const(f, v) {
                            constants.get(f, I32, n as u64)
                        } else {
                            f.i32_roundtrip(v, ToInt32Modulo).expect("a proven word result")
                        };
                        let InstData::Return { args } = &mut f.insts[i.index()] else { unreachable!() };
                        args[k] = word;
                    }
                }
                true
            });
            f.blocks[b.index()].insts = list;
        }
        constants.insert(f);
        f.resolve_aliases();
        self.0.insert(id, abi);
    }

    /// Imports can share their original signature with unrelated functions.
    /// Change the reference, leaving that signature and indirect calls alone.
    pub fn adapt(&self, f: &mut Function) -> Result<(), String> {
        if self.0.is_empty() || !f.funcs.iter().any(|e| self.0.contains_key(&e.id)) { return Ok(()); }
        f.resolve_aliases();
        for k in 0..f.funcs.len() {
            let import = &f.funcs[k];
            let Some(abi) = self.0.get(&import.id) else { continue };
            if f.sigs[import.sig.index()] != abi.original {
                return Err(format!("inconsistent private signature for {}", import.id));
            }
            let sig = f.import_signature(abi.signature());
            f.funcs[k].sig = sig;
        }
        let mut expanded = FastMap::default();
        let mut widen = Vec::new();
        for b in f.layout.clone() {
            if !f.blocks[b.index()].insts.iter().any(|&i| matches!(f.inst(i), InstData::Call { .. })) { continue; }
            let mut list = InstList::default();
            for &i in &std::mem::take(&mut f.blocks[b.index()].insts) {
                let InstData::Call { func, .. } = *f.inst(i) else { list.push(i); continue };
                let Some(abi) = self.0.get(&f.funcs[func.index()].id) else { list.push(i); continue };
                for &k in &abi.params {
                    let InstData::Call { args, .. } = f.inst(i) else { unreachable!() };
                    let arg = args[k];
                    let low = f.make_inst(InstData::Convert { op: ToInt32Modulo, to: I32, arg });
                    list.push(low);
                    let v = f.results(low)[0];
                    let InstData::Call { args, .. } = &mut f.insts[i.index()] else { unreachable!() };
                    args[k] = v;
                }
                list.push(i);
                for &(k, op) in &abi.results {
                    let arg = f.results(i)[k];
                    f.values[arg.index()].ty = I32;
                    let up = f.make_inst(InstData::Convert { op, to: F64, arg });
                    list.push(up);
                    widen.push(up);
                    expanded.insert(arg, f.results(up)[0]);
                }
            }
            f.blocks[b.index()].insts = list;
        }
        // Rewrite uses in any block order, except the widening conversions themselves.
        if !expanded.is_empty() {
            let mut next = widen.into_iter().peekable();
            for &b in &f.layout {
                for &i in &f.blocks[b.index()].insts {
                    if next.peek() == Some(&i) { next.next(); continue; }
                    f.insts[i.index()].map_args(|v| expanded.get(&v).copied().unwrap_or(v));
                }
            }
        }
        Ok(())
    }
}
