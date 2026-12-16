//! Roslyn lowers even an explicit cast from a freshly boxed number to a
//! primitive to a dynamic call site. For a closed numeric conversion there is
//! no user conversion to bind. Keep the operand unboxed and use conv.*.

use super::*;
use crate::types::Prim;
use cildec::Token;

struct Conversion {
    boxed: usize,
    flags: u32,
    input: Kind,
    result: Kind,
}

impl Translator<'_> {
    /// Resolve the declaring type, not just the spelling of a member reference.
    fn site_member(&mut self, token: Token, assembly: &str, owner: &str, member: &str) -> Option<TypeId> {
        if token.table()? != TableId::MemberRef {
            return None;
        }
        let m = self.rt.ts.universe.get(self.asm).member_ref(token.rid()).ok()?;
        if m.name != member {
            return None;
        }
        let t = self.rt.ts.resolve_type_token(self.asm, m.parent, &self.g.args).ok()?;
        let desc = self.rt.ts.ty(t);
        let def = self.rt.ts.ty(desc.generic_def.unwrap_or(t));
        (def.name.as_ref() == owner && self.rt.ts.universe.get(def.def?.asm).name == assembly).then_some(t)
    }

    fn numeric_site(&mut self, at: usize) -> Option<Conversion> {
        use OpCode::*;
        let body = self.body.clone();
        let code = body.insns.get(at..)?;
        if code.len() < 16 || !matches!(code[1].instruction.opcode, Brtrue | BrtrueS) {
            return None;
        }
        // Only a private compiler-generated cache, its initialization and
        // its corresponding use. The original source expression must have
        // no edges into the middle, side effects or calls of its own.
        if self.g.shared || self.async_body || !body.handlers.is_empty() || self.rt.debug.attached() {
            return None;
        }
        let op = |n: usize| code[n].instruction.opcode;
        let operand = |n: usize| &code[n].instruction.operand;
        let method = |n: usize| match operand(n) {
            Operand::Method(t) => Some(*t),
            _ => None,
        };
        let field = |n: usize| match operand(n) {
            Operand::Field(t) => Some(*t),
            _ => None,
        };
        let cache = field(0)?;
        if !matches!(op(2), LdcI4S | LdcI4)
            || op(3) != Ldtoken
            || op(4) != Call
            || op(5) != Ldtoken
            || op(6) != Call
            || op(7) != Call
            || op(8) != Call
            || op(9) != Stsfld
            || op(10) != Ldsfld
            || op(11) != Ldfld
            || op(12) != Ldsfld
            || field(9)? != cache
            || field(10)? != cache
            || field(12)? != cache
            || method(4)? != method(6)?
        {
            return None;
        }
        let checked = match operand(2) {
            // CSharpBinderFlags.ConvertExplicit, optionally CheckedContext.
            Operand::I8(16) | Operand::I32(16) => false,
            Operand::I8(17) | Operand::I32(17) => true,
            _ => return None,
        };
        let Operand::Tok(target) = *operand(3) else {
            return None;
        };
        let Operand::Tok(context) = *operand(5) else {
            return None;
        };
        let Operand::BranchTarget(join) = *operand(1) else {
            return None;
        };
        if join != code[10].first_offset {
            return None;
        }
        // Only numeric loads and arithmetic on the values they push. They
        // cannot consume anything below the call site's two arguments.
        let mut depth = 0;
        let mut boxed = 13;
        while boxed + 1 < code.len() && boxed < 32 && op(boxed) != Box {
            match op(boxed) {
                Ldarg0 | Ldarg1 | Ldarg2 | Ldarg3 | LdargS | Ldarg | Ldloc0 | Ldloc1 | Ldloc2 | Ldloc3 | LdlocS | Ldloc | LdcI4M1
                | LdcI40 | LdcI41 | LdcI42 | LdcI43 | LdcI44 | LdcI45 | LdcI46 | LdcI47 | LdcI48 | LdcI4S | LdcI4 | LdcI8 | LdcR4
                | LdcR8 => depth += 1,
                // A captured local lives on the lambda's display object.
                // Preserve the actual field read, including the null check.
                Ldfld if boxed > 13 && op(boxed - 1) == Ldarg0 => {
                    let f = self.rt.ts.resolve_field_token(self.asm, field(boxed)?, &self.g.args).ok()?;
                    let fd = self.rt.ts.field(f);
                    let md = self.rt.ts.method(self.mid);
                    if md.is_static() || fd.is_static() || fd.owner != md.owner
                        || !matches!(fd.ty, SigType::I4 | SigType::I8 | SigType::R4 | SigType::R8)
                    {
                        return None;
                    }
                }
                ConvR4 | ConvR8 | ConvI8 if depth >= 1 => {}
                Add | Sub | Mul | And | Or | Xor if depth >= 2 => depth -= 1,
                _ => return None,
            }
            boxed += 1;
        }
        if depth != 1 || boxed + 1 >= code.len() || op(boxed) != Box || op(boxed + 1) != Callvirt {
            return None;
        }
        let Operand::Type(source) = *operand(boxed) else {
            return None;
        };
        for (i, f) in code[..=boxed + 1].iter().enumerate() {
            if f.first_offset != f.instruction.offset || (i != 0 && i != 10 && self.leaders[at + i]) {
                return None;
            }
        }
        for (i, f) in body.insns.iter().enumerate() {
            match &f.instruction.operand {
                Operand::BranchTarget(t) if *t == join && i != at + 1 => return None,
                Operand::Switch(ts) if ts.contains(&join) => return None,
                _ => {}
            }
        }
        let owner = self.rt.ts.method(self.mid).owner;
        let context = self.rt.ts.resolve_type_token(self.asm, context, &self.g.args).ok()?;
        if context != owner {
            // A lambda's binder uses the enclosing source type as context.
            let outer = self.rt.ts.ty(context).def?;
            let nested = self.rt.ts.ty(owner).def?;
            if outer.asm != nested.asm
                || self.rt.ts.universe.get(nested.asm).enclosing(nested.rid) != Some(outer.rid)
                || !self
                    .rt
                    .ts
                    .type_has_attribute(owner, "System.Runtime.CompilerServices.CompilerGeneratedAttribute")
            {
                return None;
            }
        }
        let source = self.rt.ts.resolve_type_token(self.asm, source, &self.g.args).ok()?;
        let source = self.rt.ts.ty(source).obj.prim.get()?;
        let input = match source {
            Prim::I4 => Kind::I4,
            Prim::I8 => Kind::I8,
            Prim::R4 => Kind::R4,
            Prim::R8 => Kind::R8,
            _ => return None,
        };
        let target = self.rt.ts.resolve_type_token(self.asm, target, &self.g.args).ok()?;
        let prim = self.rt.ts.ty(target).obj.prim.get()?;
        let (mut flags, result) = match prim {
            Prim::I1 => (conv::I1, Kind::I4),
            Prim::U1 => (conv::U1, Kind::I4),
            Prim::I2 => (conv::I2, Kind::I4),
            Prim::U2 | Prim::Char => (conv::U2, Kind::I4),
            Prim::I4 => (conv::I4, Kind::I4),
            Prim::U4 => (conv::U4, Kind::I4),
            // An unchecked conversion from signed int to ulong sign extends.
            Prim::U8 if !checked && source == Prim::I4 => (conv::I8, Kind::I8),
            Prim::I8 => (conv::I8, Kind::I8),
            Prim::U8 => (conv::U8, Kind::I8),
            Prim::R4 => (conv::R4, Kind::R4),
            Prim::R8 => (conv::R8, Kind::R8),
            _ => return None,
        };
        if checked && result.is_int() {
            flags |= conv::OVF;
        }
        const CORE: &str = "System.Private.CoreLib";
        const EXPR: &str = "System.Linq.Expressions";
        const SITE: &str = "System.Runtime.CompilerServices.CallSite`1";
        self.site_member(method(4)?, CORE, "System.Type", "GetTypeFromHandle")?;
        self.site_member(method(7)?, "Microsoft.CSharp", "Microsoft.CSharp.RuntimeBinder.Binder", "Convert")?;
        let site = self.site_member(method(8)?, EXPR, SITE, "Create")?;
        let func = self.site_member(method(boxed + 1)?, CORE, "System.Func`3", "Invoke")?;
        if self.site_member(field(11)?, EXPR, SITE, "Target")? != site || self.rt.ts.ty(site).generic_args != [func] {
            return None;
        }
        let &[base, obj, ret] = self.rt.ts.ty(func).generic_args.as_slice() else {
            return None;
        };
        if ret != target
            || self.rt.ts.ty(base).name.as_ref() != "System.Runtime.CompilerServices.CallSite"
            || self.rt.ts.ty(obj).name.as_ref() != "System.Object"
        {
            return None;
        }
        let f = self.rt.ts.resolve_field_token(self.asm, cache, &self.g.args).ok()?;
        let fd = self.rt.ts.field(f);
        if !fd.is_static()
            || fd.asm != self.asm
            || !fd.name.starts_with("<>p__")
            || self.rt.ts.ty(fd.owner).cctor.is_some()
            || !self
                .rt
                .ts
                .type_has_attribute(fd.owner, "System.Runtime.CompilerServices.CompilerGeneratedAttribute")
        {
            return None;
        }
        let (asm, sig) = (fd.asm, fd.ty.clone());
        if self.rt.ts.type_of_sig(asm, &sig).ok()? != site {
            return None;
        }
        Some(Conversion { boxed, flags, input, result })
    }

    pub(super) fn dynamic_numeric_cast(&mut self, at: usize) -> Result<bool> {
        let Some(cast) = self.numeric_site(at) else {
            return Ok(false);
        };
        let body = self.body.clone();
        for j in at + 13..at + cast.boxed {
            self.insn(j, &body.insns[j].instruction)?;
        }
        if self.stack.last().map(|e| e.kind) != Some(cast.input) {
            return Err("dynamic conversion operand does not match its box type".into());
        }
        self.convert(cast.flags, cast.result)?;
        self.skip = cast.boxed + 1;
        Ok(true)
    }
}
