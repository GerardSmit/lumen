//! Open, module-independent signatures. Resolve named types to descriptors,
//! but keep type and method variables distinct until overload selection.
//! For example, M(T) and M(int) both close to M(int) on Container<int>.

use super::{AsmId, GenericArgs, MethodId, Pattern, Result, SigType, TypeId, TypeSystem, AMBIGUOUS, BAD};
use cildec::{signature as sg, TableId, Token};

impl Pattern {
    pub(super) fn token(ts: &mut TypeSystem, asm: AsmId, tok: Token) -> Result<Self> {
        if tok.table() == Some(TableId::TypeSpec) {
            let sig = ts.universe.get(asm).type_spec_sig(tok.rid())?;
            Self::from_sig(ts, asm, &sig)
        } else {
            Ok(Self::Named(ts.type_of_token(asm, tok)?))
        }
    }

    pub(super) fn from_sig(ts: &mut TypeSystem, asm: AsmId, sig: &SigType) -> Result<Self> {
        use SigType as S;
        let child = |ts: &mut TypeSystem, elem: &SigType| Self::from_sig(ts, asm, elem).map(Box::new);
        Ok(match sig {
            S::Var(i) => Self::Var(false, *i),
            S::MVar(i) => Self::Var(true, *i),
            S::Class(token) | S::ValueType(token) => {
                let t = ts.type_of_token(asm, *token)?;
                if ts.is_value_type(t) != matches!(sig, S::ValueType(_)) {
                    return Err(BAD.into());
                }
                Self::Named(t)
            }
            S::GenericInst { value_type, def, args } => {
                let def = ts.type_of_token(asm, *def)?;
                if ts.is_value_type(def) != *value_type || ts.ty(def).generic_params as usize != args.len() {
                    return Err(BAD.into());
                }
                let params = args.iter().map(|s| Self::from_sig(ts, asm, s)).collect::<Result<_>>()?;
                Self::Generic(def, params)
            }
            S::Array(e, shape) => Self::Array(child(ts, e)?, (**shape).clone()),
            S::SzArray(e) => Self::Vector(child(ts, e)?),
            S::ByRef(e) => Self::ByRef(child(ts, e)?),
            S::Ptr(e) => Self::Pointer(child(ts, e)?),
            S::FnPtr(m) => Self::Function(Box::new(m.try_map_types(|s| Self::from_sig(ts, asm, s))?)),
            _ => Self::Named(ts.type_of_sig_in(asm, sig, &GenericArgs::default())?),
        })
    }
}

/// Record the positions of custom modifiers in type traversal order. The
/// first pass has already compared the entire type tree, including managed
/// vs unmanaged function pointers. The second pass also compares the precise
/// unmanaged calling convention and each required or optional modifier.
#[derive(PartialEq, Eq, Default)]
struct Details {
    positions: Vec<Vec<(bool, TypeId)>>,
    conventions: Vec<(sg::CallConv, bool)>,
}

impl Details {
    fn mods(&mut self, ts: &mut TypeSystem, asm: AsmId, mods: &[sg::CustomMod]) -> Result<()> {
        let mut values = Vec::with_capacity(mods.len());
        for m in mods {
            values.push((m.required, ts.type_of_token(asm, m.type_token)?));
        }
        self.positions.push(values);
        Ok(())
    }

    fn param(&mut self, ts: &mut TypeSystem, asm: AsmId, p: &sg::Param<'_>) -> Result<()> {
        self.mods(ts, asm, &p.custom_mods)?;
        self.ty(ts, asm, &p.type_)
    }

    fn ty(&mut self, ts: &mut TypeSystem, asm: AsmId, ty: &sg::Type<'_>) -> Result<()> {
        use sg::Type as T;
        match ty {
            T::Ptr(mods, e) | T::SzArray(mods, e) | T::Modified(mods, e) => {
                self.mods(ts, asm, mods)?;
                self.ty(ts, asm, e)?;
            }
            T::ByRef(e) | T::Array(e, _) | T::Pinned(e) => self.ty(ts, asm, e)?,
            T::GenericInst { args, .. } => {
                for arg in args {
                    self.ty(ts, asm, arg)?;
                }
            }
            T::FnPtr(m) => {
                self.conventions.push((m.calling_convention, m.explicit_this));
                self.param(ts, asm, &m.return_type)?;
                for p in m.params.iter().chain(&m.vararg_params) {
                    self.param(ts, asm, p)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn read(ts: &mut TypeSystem, method: MethodId, construct: bool, accessor: bool) -> Result<Self> {
        let md = ts.method(method);
        let (asm, rid) = (md.asm, md.rid);
        let module = ts.universe.get(asm).clone();
        // Keep the parsed signature local to the lifetime of the blob.
        module.method_sig_details(rid, |sig| {
            let mut out = Self::default();
            if !construct {
                out.param(ts, asm, &sig.return_type)?;
            }
            for p in sig.params.iter().skip(usize::from(accessor && !construct)) {
                out.param(ts, asm, p)?;
            }
            Ok(out)
        })?
    }
}

pub(super) fn disambiguate(ts: &mut TypeSystem, method: MethodId, construct: bool, candidates: &[MethodId]) -> Result<MethodId> {
    let want = Details::read(ts, method, construct, true)?;
    let mut selected = None;
    for &m in candidates {
        if Details::read(ts, m, construct, false)? == want && selected.replace(m).is_some() {
            return Err(AMBIGUOUS.into());
        }
    }
    selected.ok_or_else(|| AMBIGUOUS.into())
}
