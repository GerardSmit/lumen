//! Open parameter identities, constraints and the reference guarantees
//! used by reflection, array casts and generic variance.
use std::collections::{HashMap, HashSet};
use cildec::{TableId, Token};

use super::GenericArgs;
use crate::metadata::{AsmId, assembly::GenericParamInfo};
use crate::types::{MethodId, TypeId, TypeKind, TypeSystem};

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Owner {
    Type(TypeId),
    Method(MethodId),
}

impl Owner {
    pub(crate) fn ty(self, ts: &TypeSystem) -> TypeId {
        match self {
            Self::Type(t) => t,
            Self::Method(m) => ts.method(m).owner,
        }
    }

    fn metadata(self, ts: &TypeSystem) -> Option<(AsmId, Token)> {
        match self {
            Self::Type(t) => ts.ty(t).def.map(|d| (d.asm, Token::new(TableId::TypeDef, d.rid))),
            Self::Method(m) => {
                let md = ts.method(m);
                Some((md.asm, Token::new(TableId::MethodDef, md.rid)))
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Parameters {
    declarations: HashMap<Owner, Vec<TypeId>>,
    metadata: HashMap<TypeId, (Owner, GenericParamInfo)>,
    resolving: HashSet<(TypeId, TypeId)>,
}

impl TypeSystem {
    pub(crate) fn parameter_metadata(&self, t: TypeId) -> Option<&(Owner, GenericParamInfo)> {
        self.generics.parameters.metadata.get(&t)
    }

    pub(crate) fn parameter_token(&self, t: TypeId) -> Option<(AsmId, Token)> {
        let (owner, info) = self.parameter_metadata(t)?;
        let (asm, parent) = owner.metadata(self)?;
        let rows = self.universe.get(asm).metadata().tables();
        let rid = rows.generic_params(parent).ok()?.into_iter().find(|&rid| {
            rows.generic_param(rid).is_ok_and(|row| u32::from(row.number) == info.number)
        })?;
        Some((asm, Token::new(TableId::GenericParam, rid)))
    }

    fn parameters(&mut self, owner: Owner) -> Result<Vec<TypeId>, String> {
        if let Some(args) = self.generics.parameters.declarations.get(&owner) {
            return Ok(args.clone());
        }
        let (asm, token) = owner.metadata(self).ok_or("missing declaring type for generic parameter")?;
        let mut infos = self.universe.get(asm).generic_params(token);
        infos.sort_by_key(|p| p.number);
        if infos.iter().enumerate().any(|(i, p)| p.number as usize != i) {
            return Err("invalid generic parameter index".into());
        }
        let mut args = Vec::with_capacity(infos.len());
        for info in infos {
            let t = self.reflection_parameter(info.name, info.number, matches!(owner, Owner::Method(_)));
            self.generics.parameters.metadata.insert(t, (owner, info));
            args.push(t);
        }
        self.generics.parameters.declarations.insert(owner, args.clone());
        Ok(args)
    }

    pub(crate) fn is_generic_definition(&self, t: TypeId) -> bool {
        let d = self.ty(t);
        d.generic_params > 0 && d.generic_def.is_none()
    }

    pub(crate) fn is_generic_method_definition(&self, m: MethodId) -> bool {
        self.method(m).sig().generic_arity != 0 && !self.method_inst(m).is_some_and(|i| !i.args.method.is_empty())
    }

    pub(crate) fn type_arguments(&mut self, t: TypeId) -> Result<Vec<TypeId>, String> {
        if self.is_generic_definition(t) {
            self.parameters(Owner::Type(t))
        } else {
            Ok(self.ty(t).generic_args.clone())
        }
    }

    pub(crate) fn method_arguments(&mut self, m: MethodId) -> Result<Vec<TypeId>, String> {
        if self.is_generic_method_definition(m) {
            self.parameters(Owner::Method(m))
        } else {
            Ok(self.method_inst(m).map(|i| i.args.method.clone()).unwrap_or_default())
        }
    }

    pub(crate) fn open_method_context(&mut self, m: MethodId) -> Result<GenericArgs, String> {
        let owner = self.method(m).owner;
        Ok(GenericArgs { class: self.type_arguments(owner)?, method: self.method_arguments(m)? })
    }

    pub(crate) fn parameter_constraints(&mut self, t: TypeId) -> Result<Vec<TypeId>, String> {
        let (owner, info) = self.parameter_metadata(t).cloned().ok_or("missing parameter metadata")?;
        let (asm, _) = owner.metadata(self).ok_or("missing parameter owner")?;
        let ctx = match owner {
            Owner::Type(t) => GenericArgs { class: self.type_arguments(t)?, method: Vec::new() },
            Owner::Method(m) => self.open_method_context(m)?,
        };
        info.constraints.into_iter().map(|token| self.resolve_type_token(asm, token, &ctx)).collect()
    }

    /// Keep parameter nodes as well as concrete constraints. Identity
    /// matters when U is constrained by T, and malformed cycles must end.
    pub(crate) fn constraint_chain(&mut self, t: TypeId) -> Result<Vec<TypeId>, String> {
        let mut work = vec![t];
        let mut seen = HashSet::new();
        let mut result = Vec::new();
        while let Some(c) = work.pop() {
            if !seen.insert(c) { continue; }
            result.push(c);
            if matches!(self.ty(c).kind, TypeKind::GenericParam { .. }) {
                work.extend(self.parameter_constraints(c)?.into_iter().rev());
            }
        }
        Ok(result)
    }

    /// Can an element participate in reference covariance without boxing?
    /// A class constraint applies directly. Along a chain of parameters,
    /// only a concrete reference base guarantees this (U : T, T : class
    /// still admits T = object and U = int). Interfaces, Object, Enum
    /// and ValueType also allow value types as arguments.
    pub(crate) fn reference_element(&mut self, t: TypeId) -> bool {
        if !matches!(self.ty(t).kind, TypeKind::GenericParam { .. }) { return self.is_ref_type(t); }
        let Some((_, info)) = self.parameter_metadata(t) else { return false };
        if info.flags & GenericParamInfo::REFERENCE_TYPE != 0 { return true; }
        let Ok(types) = self.constraint_chain(t) else { return false };
        types.into_iter().any(|c| {
            let d = self.ty(c);
            self.is_ref_type(c) && d.kind != TypeKind::Interface
                && !(matches!(&*d.name, "System.Object" | "System.ValueType" | "System.Enum")
                    && d.def.is_some_and(|def| self.universe.get(def.asm).name == crate::corelib::framework::CORELIB))
        })
    }

    pub(crate) fn variable_assignable(&mut self, t: TypeId, target: TypeId) -> Result<bool, String> {
        if t == target || self.known_type("System.Object")? == target { return Ok(true); }
        // ValueType is a special target even for a parameter constrained
        // by Enum. Enum itself is an admissible argument in that case.
        if self.known_type("System.ValueType")? == target {
            let (_, info) = self.parameter_metadata(t).ok_or("missing parameter metadata")?;
            return Ok(info.flags & GenericParamInfo::VALUE_TYPE != 0);
        }
        let chain = self.constraint_chain(t)?;
        if !self.generics.parameters.resolving.insert((t, target)) { return Ok(false); }
        let result = chain.into_iter().any(|from| {
            from == target || (!matches!(self.ty(from).kind, TypeKind::GenericParam { .. })
                && self.is_assignable(from, target))
        });
        self.generics.parameters.resolving.remove(&(t, target));
        Ok(result)
    }
}
