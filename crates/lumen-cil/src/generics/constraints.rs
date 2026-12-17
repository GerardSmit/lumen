//! Generic parameter constraints and variance, and the interface-based assignability they need.

use cildec::{TableId, Token};

use super::GenericArgs;
use crate::metadata::assembly::GenericParamInfo;
use crate::types::{MethodId, TypeId, TypeKind, TypeSystem};

// GenericParameterAttributes.AllowByRefLike (the "allows ref struct" anti-constraint).
const ALLOW_BYREF_LIKE: u16 = 0x0020;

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
            Variance::Covariant => self.reference_element(f) && self.is_assignable(f, t),
            Variance::Contravariant => self.reference_element(t) && self.is_assignable(t, f),
        })
    }

    /// Check the type arguments `args` against the constraints of generic definition `def`.
    pub fn check_constraints(&mut self, def: TypeId, args: &[TypeId]) -> Result<(), ConstraintError> {
        let infos = self.generic_param_infos(def);
        let d = self.ty(def).def.ok_or_else(|| ConstraintError("missing generic type definition".into()))?;
        let ctx = GenericArgs { class: args.to_vec(), method: Vec::new() };
        self.check_arguments(d.asm, &infos, args, &ctx)
    }

    /// Validate a closed method instantiation. Constraints may refer to both
    /// parameters of the declaring type (!0) and of the method (!!0).
    pub fn check_method_constraints(&mut self, method: MethodId, args: &[TypeId]) -> Result<(), ConstraintError> {
        let md = self.method(method);
        let asm = md.asm;
        let infos = self.universe.get(asm).generic_params(Token::new(TableId::MethodDef, md.rid));
        let ctx = GenericArgs { class: self.ty(md.owner).generic_args.clone(), method: args.to_vec() };
        self.check_arguments(asm, &infos, args, &ctx)
    }

    fn check_arguments(
        &mut self,
        asm: crate::metadata::AsmId,
        infos: &[GenericParamInfo],
        args: &[TypeId],
        ctx: &GenericArgs,
    ) -> Result<(), ConstraintError> {
        if infos.len() != args.len() {
            return Err(ConstraintError(format!("expected {} generic arguments, got {}", infos.len(), args.len())));
        }
        for (p, &arg) in infos.iter().zip(args) {
            let fail = |what: &str, ts: &TypeSystem| ConstraintError(format!("{} does not satisfy {what} of {}", ts.ty(arg).name, p.name));
            if self.ty(arg).kind.is_address()
                || &*self.ty(arg).name == "System.Void"
                || (p.flags & ALLOW_BYREF_LIKE == 0 && self.is_byref_like(arg))
            {
                return Err(fail("the permitted generic argument types", self));
            }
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
                let ct = self.resolve_type_token(asm, c, ctx).map_err(ConstraintError)?;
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
        self.ty(t).generic_def.is_some_and(|d| {
            let ty = self.ty(d);
            &*ty.name == "System.Nullable`1"
                && ty.def.is_some_and(|def| self.universe.get(def.asm).name == crate::corelib::framework::CORELIB)
        })
    }

    fn has_default_ctor(&self, t: TypeId) -> bool {
        let Some(def) = self.ty(t).def else { return false };
        let Ok(row) = self.universe.get(def.asm).type_def(def.rid) else { return false };
        if row.flags & 0x0080 != 0 {
            // An abstract class cannot satisfy new(), even if it exposes
            // a public parameterless constructor.
            return false;
        }
        self.ty(t).methods.iter().any(|&m: &MethodId| {
            let md = self.method(m);
            md.is_ctor() && !md.is_static() && md.flags & 7 == 6 && md.sig().params.is_empty()
        })
    }
}
