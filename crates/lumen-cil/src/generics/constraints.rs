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

    /// Every interface `t` implements, directly, through its base types and through other
    /// interfaces, with the type arguments of `t` applied.
    pub fn all_interfaces(&mut self, t: TypeId) -> Vec<TypeId> {
        let mut out = Vec::new();
        let mut work = vec![t];
        while let Some(c) = work.pop() {
            let ty = self.ty(c);
            if let Some(d) = ty.def {
                let args = GenericArgs { class: ty.generic_args.clone(), method: Vec::new() };
                let toks = self.universe.get(d.asm).interface_impl_tokens(d.rid);
                for tok in toks {
                    if let Ok(i) = self.resolve_type_token(d.asm, tok, &args) {
                        if !out.contains(&i) {
                            out.push(i);
                            work.push(i);
                        }
                    }
                }
            }
            if let Some(b) = self.base_of(c) {
                work.push(b);
            }
        }
        out
    }

    /// Whether a value of type `from` can be used where `to` is expected (identity, base
    /// classes, interfaces, array covariance and generic variance; no user conversions).
    pub fn is_assignable(&mut self, from: TypeId, to: TypeId) -> bool {
        if from == to {
            return true;
        }
        if self.is_value_type(from) || self.is_value_type(to) {
            return false;
        }
        if &*self.ty(to).name == "System.Object" {
            return true;
        }
        let (fk, tk) = (self.ty(from).kind, self.ty(to).kind);
        if matches!(fk, TypeKind::SzArray) && matches!(tk, TypeKind::SzArray) {
            let (fe, te) = (self.ty(from).element, self.ty(to).element);
            if let (Some(fe), Some(te)) = (fe, te) {
                return !self.is_value_type(fe) && self.is_assignable(fe, te);
            }
        }
        let mut c = Some(from);
        while let Some(x) = c {
            if x == to || self.variant_compatible(x, to) {
                return true;
            }
            c = self.base_of(x);
        }
        for i in self.all_interfaces(from) {
            if i == to || self.variant_compatible(i, to) {
                return true;
            }
        }
        false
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
        self.all_interfaces(v).into_iter().any(|i| i == to || self.variant_compatible(i, to))
    }

    pub fn is_nullable(&self, t: TypeId) -> bool {
        self.ty(t).generic_def.is_some_and(|d| &*self.ty(d).name == "System.Nullable`1")
    }

    fn has_default_ctor(&self, t: TypeId) -> bool {
        self.ty(t).methods.iter().any(|&m: &MethodId| {
            let md = self.method(m);
            md.is_ctor() && !md.is_static() && md.sig.params.is_empty()
        })
    }
}
