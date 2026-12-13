//! The translator's side of generics: the generic context of the method being translated,
//! operands that depend on a shared parameter, folded type tests, `constrained.` calls.

use cildec::Token;

use super::*;
use crate::generics::fold::{self, Action, Plan};
use crate::generics::{GenericArgs, Lookup, LookupKind};
use crate::types::{TypeId, TypeKind};

/// Marker in the error of a translation that cannot be shared (static abstract calls resolve per
/// exact type): the caller translates the exact instantiation instead.
pub const NEEDS_EXACT: &str = "needs the exact instantiation";

pub(super) struct GState {
    /// The context `!n` / `!!n` read: canonical when code is shared, exact otherwise.
    pub args: GenericArgs,
    /// Some argument is `System.__Canon`: operands that mention it are resolved at run time.
    pub shared: bool,
    pub plan: Plan,
    /// A lookup was emitted: the closure carries its context as upvalue 0.
    pub uses_ctx: bool,
    pub lookup_consts: Vec<(u32, u32)>,
}

impl GState {
    pub(super) fn new(rt: &mut Runtime, asm: AsmId, body: &IlBody, args: GenericArgs, leaders: &[bool]) -> GState {
        let shared = args.class.iter().chain(&args.method).any(|&t| rt.ts.contains_canon(t));
        let plan = fold::plan(&mut rt.ts, asm, body, &args, leaders);
        GState { args, shared, plan, uses_ctx: false, lookup_consts: Vec::new() }
    }
}

/// The stack kind of values of runtime type `t`.
pub(super) fn kind_of_type(rt: &mut Runtime, t: TypeId) -> Result<Kind> {
    let (kind, def, under) = {
        let ty = rt.ts.ty(t);
        let under = (ty.kind == TypeKind::Enum)
            .then(|| ty.fields.iter().copied().find(|&f| !rt.ts.field(f).is_static()).map(|f| rt.ts.field(f).ty.clone()))
            .flatten();
        (ty.kind, ty.def, under)
    };
    Ok(match kind {
        TypeKind::Primitive(p) => match p {
            crate::types::Prim::I8 | crate::types::Prim::U8 => Kind::I8,
            crate::types::Prim::R4 => Kind::R4,
            crate::types::Prim::R8 => Kind::R8,
            crate::types::Prim::IntPtr | crate::types::Prim::UIntPtr => Kind::NI,
            _ => Kind::I4,
        },
        TypeKind::Enum => {
            let u = under.ok_or("enum without a value field")?;
            kind_of(rt, def.map_or(AsmId(0), |d| d.asm), &u)?
        }
        TypeKind::Struct => return Err("value types are not supported yet (P1-2)".into()),
        TypeKind::Class | TypeKind::Interface | TypeKind::Delegate | TypeKind::SzArray | TypeKind::Array { .. } => Kind::Ref,
        TypeKind::ByRef | TypeKind::Pointer => Kind::Ptr,
        TypeKind::GenericParam { .. } => return Err("unbound generic parameter".into()),
    })
}

#[allow(dead_code)]
/// A type operand: known now, or resolved per context at run time.
#[derive(Clone, Copy, Debug)]
pub(super) enum TypeOperand {
    Static(TypeId),
    Dynamic(u32),
}

impl Translator<'_> {
    fn depends_on_shared(&self, t: TypeId) -> bool {
        self.g.shared && self.rt.ts.contains_canon(t)
    }

    fn lookup(&mut self, kind: LookupKind, token: Token) -> u32 {
        self.g.uses_ctx = true;
        self.rt.ts.generics.lookup_index(Lookup { kind, asm: self.asm, token })
    }

    /// The lookup index to load method `m` (named by `token`) through, when its instantiation
    /// depends on a shared parameter.
    pub(super) fn dynamic_callee(&mut self, m: MethodId, token: Token) -> Option<u32> {
        let dep = self
            .rt
            .ts
            .generics
            .method_inst(m)
            .is_some_and(|mi| mi.args.class.iter().chain(&mi.args.method).any(|&t| self.depends_on_shared(t)));
        dep.then(|| self.lookup(LookupKind::Method, token))
    }

    pub(super) fn dynamic_field(&mut self, f: FieldId, token: Token) -> Option<u32> {
        let owner = self.rt.ts.field(f).owner;
        self.depends_on_shared(owner).then(|| self.lookup(LookupKind::Field, token))
    }

    /// A type token of an operand (`newobj`, `castclass`, `box`, `ldtoken`, ...): the exact type,
    /// or a lookup when it depends on a shared parameter.
    pub(super) fn type_operand(&mut self, token: Token) -> Result<TypeOperand> {
        let t = self.rt.ts.resolve_type_token(self.asm, token, &self.g.args)?;
        Ok(if self.depends_on_shared(t) { TypeOperand::Dynamic(self.lookup(LookupKind::Type, token)) } else { TypeOperand::Static(t) })
    }

    /// Put the runtime type handle of `op` into register `dst`.
    pub(super) fn emit_type_handle(&mut self, dst: u8, op: TypeOperand) {
        match op {
            TypeOperand::Static(t) => {
                let v = self.rt.type_handle(t);
                self.load_const(dst, format!("th:{}", t.0), v);
            }
            TypeOperand::Dynamic(idx) => self.emit_lookup(dst, idx),
        }
    }

    /// The constant that stands for lookup `idx` in this prototype (a code variant replaces it
    /// with the resolved value).
    pub(super) fn lookup_const(&mut self, idx: u32) -> u32 {
        let k = self.konst(format!("glk:{idx}"), Value::Ptr(idx as usize));
        if !self.g.lookup_consts.contains(&(k, idx)) {
            self.g.lookup_consts.push((k, idx));
        }
        k
    }

    pub(super) fn emit_lookup(&mut self, dst: u8, idx: u32) {
        let k = self.lookup_const(idx);
        self.ext2(crate::generics::GLOOKUP, dst, 0, 0, k);
    }

    /// Carry out the folding decided for instruction `i`; true when it replaced the instruction.
    pub(super) fn apply_fold(&mut self, i: usize, _ins: &Instruction) -> Result<bool> {
        match self.g.plan.actions[i] {
            Action::Normal => Ok(false),
            Action::Skip | Action::Nop => Ok(true),
            Action::Konst(v) => {
                let r = self.push_slot(Kind::I4)?;
                self.load_const(r, format!("i4:{v}"), Value::i4(v));
                Ok(true)
            }
            Action::Pop => {
                self.pop()?;
                Ok(true)
            }
            Action::Branch(t) => {
                self.flush()?;
                self.jump(i, t)?;
                self.reachable = false;
                Ok(true)
            }
        }
    }

    /// `constrained. T; call M`: the call goes to the implementation of `M` in `T`.
    pub(super) fn constrained_call(&mut self, token: Token, constrained: Token) -> Result<()> {
        let ct = self.rt.ts.resolve_type_token(self.asm, constrained, &self.g.args)?;
        let target = self.rt.ts.resolve_callee_in(self.asm, token, &self.g.args)?;
        let CallTarget::Method(decl) = target else { return self.call_resolved(target, None) };
        let is_static = self.rt.ts.method(decl).is_static();
        if self.depends_on_shared(ct) && is_static {
            return Err(format!("static abstract call on a shared type argument: {NEEDS_EXACT}"));
        }
        if !is_static && self.rt.ts.is_ref_type(ct) {
            return Err("constrained call on a reference type needs callvirt and a pointer load (P1-1, P1-2)".into());
        }
        if self.rt.ts.contains_canon(ct) {
            return Err(format!("constrained call on a shared value type: {NEEDS_EXACT}"));
        }
        let name = self.rt.ts.method_name(decl);
        let m = self.rt.ts.resolve_implementation(ct, decl).ok_or_else(|| format!("{} has no implementation of {name}", self.rt.ts.ty(ct).name))?;
        let owner_kind = self.rt.ts.ty(self.rt.ts.method(m).owner).kind;
        if !is_static && (owner_kind == TypeKind::Interface || self.rt.ts.method(m).owner != ct && self.rt.ts.is_value_type(ct)) {
            return Err(format!("constrained call to {name} needs boxing (P1-1, P1-2)"));
        }
        self.call_resolved(CallTarget::Method(m), None)
    }
}
