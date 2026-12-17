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
    if let Some(p) = rt.ts.prim_of_type(t) {
        return Ok(match p {
            crate::types::Prim::I8 | crate::types::Prim::U8 => Kind::I8,
            crate::types::Prim::R4 => Kind::R4,
            crate::types::Prim::R8 => Kind::R8,
            crate::types::Prim::IntPtr | crate::types::Prim::UIntPtr => Kind::NI,
            _ => Kind::I4,
        });
    }
    Ok(match rt.ts.ty(t).kind {
        TypeKind::Struct | TypeKind::Enum | TypeKind::Primitive(_) => Kind::Val,
        TypeKind::Class | TypeKind::Interface | TypeKind::Delegate | TypeKind::SzArray | TypeKind::Array { .. } => Kind::Ref,
        TypeKind::ByRef | TypeKind::Pointer | TypeKind::FunctionPointer(_) => Kind::Ptr,
        TypeKind::GenericParam { .. } => return Err("unbound generic parameter".into()),
    })
}
impl Translator<'_> {
    pub(super) fn depends_on_shared(&self, t: TypeId) -> bool {
        self.g.shared && self.rt.ts.contains_canon(t)
    }

    pub(super) fn lookup(&mut self, kind: LookupKind, token: Token) -> u32 {
        self.g.uses_ctx = true;
        self.rt.ts.generics.lookup_index(Lookup { kind, asm: self.asm, token })
    }

    /// The lookup index to load method `m` (named by `token`) through, when its instantiation
    /// depends on a shared parameter.
    pub(super) fn dynamic_callee(&mut self, m: MethodId, token: Token) -> Option<u32> {
        self.method_depends_on_shared(m).then(|| self.lookup(LookupKind::Method, token))
    }

    pub(super) fn method_depends_on_shared(&self, m: MethodId) -> bool {
        self.g.shared && self.rt.ts.method_inst(m).is_some_and(|mi| {
            mi.args.class.iter().chain(&mi.args.method).any(|&t| self.depends_on_shared(t))
        })
    }

    /// Fail the shared translation when method `m` (named by `token`) is an instantiation that
    /// only the exact context can name: its function value cannot be a constant of shared code.
    pub(super) fn require_exact(&mut self, m: MethodId, token: Token) -> Result<()> {
        match self.dynamic_callee(m, token) {
            Some(_) => Err(format!("method of a shared instantiation: {NEEDS_EXACT}")),
            None => Ok(()),
        }
    }

    pub(super) fn dynamic_field(&mut self, f: FieldId, token: Token) -> Option<u32> {
        let owner = self.rt.ts.field(f).owner;
        self.depends_on_shared(owner).then(|| self.lookup(LookupKind::Field, token))
    }

    /// RuntimeHelpers' integral enum comparers need no box or virtual call.
    /// Keep the managed implementation for unusual underlying types, in
    /// particular floating-point enums whose equality compares raw bits.
    pub(super) fn enum_intrinsic(&mut self, m: MethodId, t: TypeId) -> Result<bool> {
        use crate::types::Prim;
        let md = self.rt.ts.method(m);
        let equals = md.name == "EnumEquals";
        let ret = if equals { SigType::Bool } else { SigType::I4 };
        if !md.is_static() || !self.rt.ts.is_framework(md.asm) || self.rt.ts.ty(t).kind != TypeKind::Enum
            || md.sig().ret != ret || md.sig().params != [SigType::Type(t), SigType::Type(t)]
        {
            return Ok(false);
        }
        let (kind, narrow, unsigned) = match self.rt.ts.prim_of_type(t) {
            Some(Prim::I1) => (Kind::I4, Some(conv::I1), false),
            Some(Prim::U1) => (Kind::I4, Some(conv::U1), true),
            Some(Prim::I2) => (Kind::I4, Some(conv::I2), false),
            Some(Prim::U2) => (Kind::I4, Some(conv::U2), true),
            Some(Prim::I4) => (Kind::I4, None, false),
            Some(Prim::U4) => (Kind::I4, None, true),
            Some(Prim::I8) => (Kind::I8, None, false),
            Some(Prim::U8) => (Kind::I8, None, true),
            _ => return Ok(false),
        };
        let Some(start) = self.stack.len().checked_sub(2) else { return Ok(false) };
        if self.stack[start..].iter().any(|e| e.kind != kind) {
            return Ok(false);
        }
        if equals && narrow.is_none() {
            self.compare_top(Cond::Eq)?;
            return Ok(true);
        }
        let (_, right) = self.pop()?;
        let (_, left) = self.pop()?;
        let dst = self.push_slot(Kind::I4)?;
        let tmp = self.reg(self.w)?;
        self.max_window = self.max_window.max(2);
        let cmp = |cond: Cond| extops::with_kinds(cond as u32, kind.tag(), kind.tag());
        if let Some(conv) = narrow {
            // Widen each operand with its declared signedness. The primitive
            // CompareTo overloads for 8/16-bit integers return the difference.
            let tmp2 = self.reg(self.w + 1)?;
            let aux = extops::with_kinds(conv, kind.tag(), None);
            self.ext2(extops::CONV, tmp, left, 0, aux);
            self.ext2(extops::CONV, tmp2, right, 0, aux);
            if equals {
                self.ext2(extops::CMP, dst, tmp, tmp2, cmp(Cond::Eq));
            } else {
                self.abc(Op::SubI32, dst, tmp, tmp2);
            }
        } else {
            // Do not subtract the full-width operands: overflow would reverse
            // the order. The comparisons return 0/1 in int32 registers.
            let (lt, gt) = if unsigned { (Cond::LtUn, Cond::GtUn) } else { (Cond::Lt, Cond::Gt) };
            self.ext2(extops::CMP, tmp, left, right, cmp(lt));
            self.ext2(extops::CMP, dst, left, right, cmp(gt));
            self.abc(Op::SubI32, dst, dst, tmp);
        }
        Ok(true)
    }

    /// A managed vararg call has a fixed signature on the method and an
    /// optional tail on its MemberRef. Pass both lists through the ordinary
    /// VM call window. The callee's vararg frame keeps the tail rooted below
    /// the fixed arguments until return, including across nested collections.
    pub(super) fn vararg_site(&mut self, token: Token, target: MethodId, mode: super::objects::CallMode) -> Result<bool> {
        let md = self.rt.ts.method(target);
        if !md.sig().vararg {
            return Ok(false);
        }
        if mode != super::objects::CallMode::Call || md.imp != crate::types::MethodImpl::Il || md.inst.is_some()
            || md.sig().generic_arity != 0 || !md.sig().vararg_params.is_empty()
        {
            return Err("unsupported managed vararg target".into());
        }
        let (asm, owner, sig) = (md.asm, md.owner, md.sig().clone());
        let site = if token.table() == Some(TableId::MemberRef) {
            self.rt.ts.member_ref_sig(self.asm, token.rid())?
        } else {
            sig.clone()
        };
        let n = sig.arg_count() + site.vararg_params.len();
        let start = self.stack.len().checked_sub(n).ok_or("vararg argument stack underflow")?;
        if self.w + 1 + n > MAX_FRAME {
            return Err("vararg call exceeds the register window".into());
        }
        for (j, param) in site.vararg_params.iter().enumerate() {
            let param = crate::generics::subst(param, &self.g.args);
            let kind = kind_of(self.rt, self.asm, &param)?;
            if self.stack[start + sig.arg_count() + j].kind != kind {
                return Err("vararg argument has an incompatible stack type".into());
            }
        }
        let ret = if sig.returns_value() { Some(kind_of(self.rt, asm, &sig.ret)?) } else { None };
        let func = self.rt.method_value(target);
        self.emit_call(n, (Const::Method(target), func), ret, None)?;
        self.adopt_pins(asm, &sig, Some(owner));
        if ret == Some(Kind::Val) {
            // emit_call moved the register result to the evaluation stack.
            // A struct also needs the normal transfer from the return buffer.
            self.pop_plain()?;
            let t = self.struct_type_of(asm, &sig.ret)?;
            self.take_result(t)?;
        }
        Ok(true)
    }

    /// The runtime type a type operand (``newobj``, ``castclass``, ``box``, ``ldtoken``, ...) names in
    /// this context. The ops take the type id as an immediate, so an operand that depends on a
    /// shared parameter makes the translation exact.
    pub(super) fn type_operand(&mut self, token: Token) -> Result<TypeId> {
        let t = self.rt.ts.resolve_type_token(self.asm, token, &self.g.args)?;
        if self.depends_on_shared(t) {
            return Err(format!("type operand of a shared instantiation: {NEEDS_EXACT}"));
        }
        Ok(t)
    }
    /// `EqualityComparer<T>.Default.Equals(a, b)` for an exact integral, `bool`, `char` or enum
    /// `T`, with `a` and `b` single loads: CoreCLR's JIT devirtualizes it to the primitive
    /// comparison, so the static read and the virtual call are skipped (`get_Default` emits
    /// nothing and the `callvirt` becomes the compare).
    pub(super) fn devirt_default_equals(&mut self, i: usize, token: Token) -> Result<bool> {
        let Ok(CallTarget::Method(m)) = self.rt.ts.resolve_callee_in(self.asm, token, &self.g.args) else { return Ok(false) };
        let (owner, name) = {
            let md = self.rt.ts.method(m);
            (md.owner, md.name)
        };
        if name != "get_Default" {
            return Ok(false);
        }
        let Some(def) = self.rt.ts.ty(owner).generic_def else { return Ok(false) };
        if &*self.rt.ts.ty(def).name != "System.Collections.Generic.EqualityComparer`1" {
            return Ok(false);
        }
        let Some(&t) = self.rt.ts.ty(owner).generic_args.first() else { return Ok(false) };
        if self.depends_on_shared(t) {
            return Ok(false);
        }
        let simple = matches!(self.rt.ts.prim_of_type(t), Some(p) if !matches!(p, crate::types::Prim::R4 | crate::types::Prim::R8 | crate::types::Prim::IntPtr | crate::types::Prim::UIntPtr));
        if !simple || i + 3 >= self.body.insns.len() || (i + 1..=i + 3).any(|k| self.leaders[k]) {
            return Ok(false);
        }
        use cildec::OpCode::*;
        let simple_load = |op: cildec::OpCode| matches!(op, Ldarg0 | Ldarg1 | Ldarg2 | Ldarg3 | LdargS | Ldloc0 | Ldloc1 | Ldloc2 | Ldloc3 | LdlocS | LdcI4M1 | LdcI40 | LdcI41 | LdcI42 | LdcI43 | LdcI44 | LdcI45 | LdcI46 | LdcI47 | LdcI48 | LdcI4S | LdcI4);
        let insns = &self.body.insns;
        if !simple_load(insns[i + 1].instruction.opcode) || !simple_load(insns[i + 2].instruction.opcode) || insns[i + 3].instruction.opcode != Callvirt {
            return Ok(false);
        }
        let cildec::Operand::Method(eq) = insns[i + 3].instruction.operand else { return Ok(false) };
        let Ok(CallTarget::Method(em)) = self.rt.ts.resolve_callee_in(self.asm, eq, &self.g.args) else { return Ok(false) };
        let md = self.rt.ts.method(em);
        if md.name != "Equals" || md.sig().params.len() != 2 || md.owner != owner {
            return Ok(false);
        }
        self.devirt_equals = Some(i + 3);
        Ok(true)
    }

    /// The constant that stands for lookup `idx` in this prototype (a code variant replaces it
    /// with the resolved value).
    pub(super) fn lookup_const(&mut self, idx: u32) -> u32 {
        let k = self.konst(Const::Lookup(idx), Value::Ptr(idx as usize));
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
                self.load_number(r, Value::i4(v));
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
        // A core-library call can resolve straight to a native implementation,
        // before there is a MethodId. Its object receiver still needs the
        // constrained pointer load or box (for example T.GetType()).
        if let CallTarget::Icall { key, sig } = &target {
            if sig.has_this && (self.rt.ts.is_ref_type(ct) || key.starts_with("System.Object::")
                || key.starts_with("System.ValueType::") || key.starts_with("System.Enum::"))
            {
                if self.rt.ts.contains_canon(ct) {
                    return Err(format!("constrained call on a shared type: {NEEDS_EXACT}"));
                }
                self.constrained = Some(ct);
                return self.call_target(target, None, super::objects::CallMode::Callvirt);
            }
        }
        let CallTarget::Method(decl) = target else { return self.call_target(target, None, super::objects::CallMode::Call) };
        // Even a concrete receiver can call a method whose declaring type
        // or method arguments depend on the caller's shared context.
        self.require_exact(decl, token)?;
        let is_static = self.rt.ts.method(decl).is_static();
        if !is_static && self.rt.ts.method(decl).sig().has_this {
            if self.rt.ts.contains_canon(ct) {
                return Err(format!("constrained call on a shared type: {NEEDS_EXACT}"));
            }
            self.constrained = Some(ct);
            return self.call_target(target, None, super::objects::CallMode::Callvirt);
        }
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
        self.call_target(CallTarget::Method(m), None, super::objects::CallMode::Call)
    }
}
