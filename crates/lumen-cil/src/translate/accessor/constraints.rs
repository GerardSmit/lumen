//! Accessor constraints must imply the target's constraints for all legal
//! instantiations. Checking a single closed call would accept an accessor
//! with no constraints when the current argument happens to satisfy them.

use super::{AsmId, GenericArgs, MethodId, Pattern, Result, TypeSystem, CONSTRAINTS};
use crate::metadata::assembly::GenericParamInfo as Param;
use crate::types::TypeKind;
use cildec::{TableId, Token};

struct Bound {
    flags: u16,
    types: Vec<Pattern>,
}

struct Bounds {
    class: Vec<Bound>,
    method: Vec<Bound>,
}

fn read(ts: &mut TypeSystem, asm: AsmId, params: Vec<Param>) -> Result<Vec<Bound>> {
    let mut bounds = Vec::with_capacity(params.len());
    for parameter in params {
        if parameter.number as usize != bounds.len() {
            return Err(CONSTRAINTS.into());
        }
        let mut flags = parameter.flags;
        if flags & Param::VALUE_TYPE != 0 {
            flags |= Param::DEFAULT_CTOR;
        }
        let mut types = Vec::new();
        for token in parameter.constraints {
            let ty = Pattern::token(ts, asm, token)?;
            if let Pattern::Named(t) | Pattern::Generic(t, _) = &ty {
                if ts.ty(*t).kind == TypeKind::Class &&
                    !matches!(&*ts.ty(*t).name, "System.Object" | "System.ValueType" | "System.Enum")
                {
                    flags |= Param::REFERENCE_TYPE;
                }
            }
            types.push(ty);
        }
        bounds.push(Bound { flags, types });
    }
    Ok(bounds)
}

impl Bounds {
    fn of(ts: &mut TypeSystem, method: MethodId) -> Result<Self> {
        let md = ts.method(method);
        let (asm, rid, owner) = (md.asm, md.rid, md.owner);
        let ty = ts.generic_param_infos(owner);
        let params = ts.universe.get(asm).generic_params(Token::new(TableId::MethodDef, rid));
        Ok(Self { class: read(ts, asm, ty)?, method: read(ts, asm, params)? })
    }

    fn implies(&self, ts: &mut TypeSystem, from: &Bound, required: &Bound) -> bool {
        const ALLOWS_BYREF_LIKE: u16 = 0x20;
        let positive = Param::REFERENCE_TYPE | Param::VALUE_TYPE | Param::DEFAULT_CTOR;
        if required.flags & positive & !from.flags != 0 ||
            from.flags & ALLOWS_BYREF_LIKE & !required.flags != 0
        {
            return false;
        }
        if required.types.is_empty() {
            return true;
        }
        // A : B and B : IFoo imply A : IFoo. Resolve only the accessor
        // parameter graph here, not the current caller's type arguments.
        let mut reachable: Vec<&Pattern> = from.types.iter().collect();
        let mut i = 0;
        while i < reachable.len() {
            if let Pattern::Var(method, index) = reachable[i] {
                let declarations = if *method { &self.method } else { &self.class };
                let Some(next) = declarations.get(*index as usize) else { return false };
                for constraint in &next.types {
                    if !reachable.contains(&constraint) {
                        reachable.push(constraint);
                    }
                }
            }
            i += 1;
        }
        let mut open = None;
        for needed in &required.types {
            if reachable.contains(&needed) {
                continue;
            }
            if let Pattern::Named(t) = needed {
                if &*ts.ty(*t).name == "System.Object" ||
                    (&*ts.ty(*t).name == "System.ValueType" && from.flags & Param::VALUE_TYPE != 0)
                {
                    continue;
                }
            }
            if reachable.is_empty() || matches!(needed, Pattern::Var(..)) {
                return false;
            }
            // Only inheritance / variance needs a type-system query. Use
            // distinct symbolic descriptors so, for example, IFoo<T> can
            // never imply IFoo<U> merely because T and U closed identically.
            let context = open.get_or_insert_with(|| GenericArgs {
                class: (0..self.class.len()).map(|i| ts.reflection_parameter("!", i as u32, false)).collect(),
                method: (0..self.method.len()).map(|i| ts.reflection_parameter("!!", i as u32, true)).collect(),
            });
            let Ok(target) = needed.close(ts, context) else { return false };
            if !reachable.iter().any(|source| {
                !matches!(source, Pattern::Var(..)) &&
                    source.close(ts, context).is_ok_and(|base| ts.is_assignable(base, target))
            }) {
                return false;
            }
        }
        true
    }
}

pub(super) fn verify(ts: &mut TypeSystem, accessor: MethodId, target: MethodId, args: &GenericArgs) -> Result<()> {
    let owner = ts.method(target).owner;
    let class_def = ts.ty(owner).generic_def;
    if class_def.is_none() && args.method.is_empty() {
        return Ok(());
    }
    let declared = Bounds::of(ts, accessor)?;
    let needed = Bounds::of(ts, target)?;
    if class_def.is_some() && declared.class.len() != needed.class.len()
        || declared.method.len() != needed.method.len()
    {
        return Err(CONSTRAINTS.into());
    }
    for (from, target) in declared.class.iter().zip(&needed.class).chain(declared.method.iter().zip(&needed.method)) {
        if !declared.implies(ts, from, target) {
            return Err(CONSTRAINTS.into());
        }
    }
    // A type selected by a string may have no TypeSpec in the calling
    // assembly. Verify the closed target using ordinary generic validation.
    if let Some(def) = class_def {
        let actual = ts.ty(owner).generic_args.clone();
        ts.check_constraints(def, &actual).map_err(|_| CONSTRAINTS)?;
    }
    if !args.method.is_empty() {
        ts.check_method_constraints(target, &args.method).map_err(|_| CONSTRAINTS)?;
    }
    Ok(())
}
