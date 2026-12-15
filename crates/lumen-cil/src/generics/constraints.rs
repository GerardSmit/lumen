//! Generic parameter constraints and variance, and the interface-based assignability they need.

use cildec::{TableId, Token};

use super::GenericArgs;
use crate::metadata::assembly::GenericParamInfo;
use crate::types::{MethodId, TypeId, TypeKind, TypeSystem};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Variance {
    Invariant,
    Covariant,
    Contravariant,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConstraintError(pub String);

impl std::fmt::Display for ConstraintError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl TypeSystem {
    /// The declarations of the generic parameters of definition `def`.
    pub fn generic_param_infos(&self, def: TypeId) -> Vec<GenericParamInfo> {
        match self.ty(def).def {
            Some(d) => self.universe.get(d.asm).generic_params(Token::new(TableId::TypeDef, d.rid)),
            None => Vec::new(),
        }
    }

    /// The variance of each type parameter of generic definition `def` (`in` / `out`).
    pub fn variance_of(&self, def: TypeId) -> Vec<Variance> {
        self.generic_param_infos(def)
            .iter()
            .map(|p| match p.flags & GenericParamInfo::VARIANCE_MASK {
                GenericParamInfo::COVARIANT => Variance::Covariant,
                GenericParamInfo::CONTRAVARIANT => Variance::Contravariant,
                _ => Variance::Invariant,
            })
            .collect()
    }

    /// Whether two instantiations of one generic definition are related by the variance of its
    /// parameters: `IEnumerable<string>` to `IEnumerable<object>` (`out`), `Action<object>` to
    /// `Action<string>` (`in`). Arguments that are value types must match exactly.
    pub fn variant_compatible(&mut self, from: TypeId, to: TypeId) -> bool {
        let (Some(fd), Some(td)) = (self.ty(from).generic_def, self.ty(to).generic_def) else { return false };
        if fd != td {
            return false;
        }
        let kind = self.ty(fd).kind;
        if !matches!(kind, TypeKind::Interface | TypeKind::Delegate) {
            return false;
        }
        let (fa, ta) = (self.ty(from).generic_args.clone(), self.ty(to).generic_args.clone());
        let var = self.variance_of(fd);
        fa.iter().zip(&ta).zip(&var).all(|((&f, &t), v)| match v {
            _ if f == t => true,
            Variance::Invariant => false,
            Variance::Covariant => !self.is_value_type(f) && !self.is_value_type(t) && self.is_assignable(f, t),
            Variance::Contravariant => !self.is_value_type(f) && !self.is_value_type(t) && self.is_assignable(t, f),
        })
    }

    /// Check the type arguments `args` against the constraints of generic definition `def`.
    pub fn check_constraints(&mut self, def: TypeId, args: &[TypeId]) -> Result<(), ConstraintError> {
        let infos = self.generic_param_infos(def);
        let Some(d) = self.ty(def).def else { return Ok(()) };
        let ctx = GenericArgs { class: args.to_vec(), method: Vec::new() };
        for (p, &arg) in infos.iter().zip(args) {
            let fail = |what: &str, ts: &TypeSystem| ConstraintError(format!("{} does not satisfy {what} of {}", ts.ty(arg).name, p.name));
            if p.flags & GenericParamInfo::REFERENCE_TYPE != 0 && !self.is_ref_type(arg) {
                return Err(fail("the class constraint", self));
            }
            if p.flags & GenericParamInfo::VALUE_TYPE != 0 && (!self.is_value_type(arg) || self.is_nullable(arg)) {
                return Err(fail("the struct constraint", self));
            }
            if p.flags & GenericParamInfo::DEFAULT_CTOR != 0 && !self.is_value_type(arg) && !self.has_default_ctor(arg) {
                return Err(fail("the new() constraint", self));
            }
            for &c in &p.constraints {
                let Ok(ct) = self.resolve_type_token(d.asm, c, &ctx) else { continue };
                if &*self.ty(ct).name == "System.ValueType" && p.flags & GenericParamInfo::VALUE_TYPE != 0 {
                    continue;
                }
                let ok = if self.is_value_type(arg) { self.value_type_conforms(arg, ct) } else { self.is_assignable(arg, ct) };
                if !ok {
                    return Err(fail(&format!("the constraint {}", self.ty(ct).name), self));
                }
            }
        }
        Ok(())
    }

    fn value_type_conforms(&mut self, v: TypeId, to: TypeId) -> bool {
        if v == to || matches!(&*self.ty(to).name, "System.ValueType" | "System.Object") {
            return true;
        }
        self.is_assignable(v, to)
    }

    pub fn is_nullable(&self, t: TypeId) -> bool {
        self.ty(t).generic_def.is_some_and(|d| &*self.ty(d).name == "System.Nullable`1")
    }

    fn has_default_ctor(&self, t: TypeId) -> bool {
        self.ty(t).methods.iter().any(|&m: &MethodId| {
            let md = self.method(m);
            md.is_ctor() && !md.is_static() && md.sig().params.is_empty()
        })
    }
}
