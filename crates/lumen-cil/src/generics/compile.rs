//! Which code runs for an instantiated method: one translation per canonical instantiation,
//! one closure per exact method carrying the exact context. A shared prototype that reads a
//! dictionary gets a code variant per exact context (`lumen_vm::bytecode::Proto::variant`): the
//! same code with every lookup constant replaced by its resolved value, which the lookup ops
//! then return without touching the dictionary (and a JIT sees as literals). Past the variant
//! limit the shared prototype runs with the dictionary.

use std::rc::Rc;

use lumen_vm::bytecode::Proto;

use super::GenericArgs;
use crate::runtime::Runtime;
use crate::translate::CilProto;
use crate::types::MethodId;
use crate::value::Value;

/// The IL method and the arguments an instantiated method descriptor stands for.
#[derive(Clone, Debug)]
pub struct MethodInst {
    pub def: MethodId,
    pub args: GenericArgs,
}

/// The prototype and upvalues of the closure for `m`: the shared translation of its canonical
/// instantiation, and, when that code reads a dictionary, the exact context as upvalue 0.
pub fn proto_for(rt: &mut Runtime, m: MethodId) -> Result<(Rc<Proto<Runtime>>, Vec<Value>), String> {
    let Some(mi) = rt.ts.generics.method_inst.get(&m).cloned() else {
        let p = crate::translate::translate(rt, m)?;
        return Ok((Rc::new(p), Vec::new()));
    };
    let canon = rt.ts.canonical_args(&mi.args);
    let key = (mi.def, canon.clone());
    let exact_key = (mi.def, mi.args.clone());
    let cached = rt.ts.generics.protos.get(&key).or_else(|| rt.ts.generics.protos.get(&exact_key)).cloned();
    let proto = match cached {
        Some(p) => p,
        None => match crate::translate::translate_in(rt, mi.def, canon) {
            Ok(p) => {
                let p = Rc::new(p);
                rt.ts.generics.protos.insert(key, p.clone());
                p
            }
            Err(e) if e.contains(crate::translate::NEEDS_EXACT) => {
                let p = Rc::new(crate::translate::translate_in(rt, mi.def, mi.args.clone())?);
                rt.ts.generics.protos.insert(exact_key, p.clone());
                p
            }
            Err(e) => return Err(e),
        },
    };
    if proto.nupvals == 0 {
        return Ok((proto, Vec::new()));
    }
    let ctx = rt.ts.generics.ctx_id(&mi.args);
    let upvals = vec![Value::NInt(ctx as i64)];
    if proto.data.lookups.is_empty() || proto.ctx_key != 0 {
        return Ok((proto, upvals));
    }
    let base = proto.clone();
    let variant = base.variant(ctx as u128 + 1, || {
        let mut overrides = Vec::with_capacity(base.data.lookups.len());
        for &(k, idx) in &base.data.lookups {
            overrides.push((k, rt.folded_lookup(ctx, idx)?));
        }
        Some((overrides, CilProto { method: base.data.method, lookups: Vec::new(), eh: base.data.eh.clone() }))
    });
    // A variant starts with fresh JIT state: it takes the base's hints (`crate::jit::prepare`).
    if !Rc::ptr_eq(&variant, &base) {
        if variant.param_guards().is_empty() && !base.param_guards().is_empty() {
            variant.set_param_guards(base.param_guards());
        }
        if base.native_requested() && !variant.native_requested() {
            variant.request_native();
        }
    }
    Ok((variant, upvals))
}
