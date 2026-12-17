//! Closed Python method, handler and capture proofs for managed AOT.
use super::{plain_declaration, Interp, Kind, Rc, Value};

pub(super) fn caught(f: &crate::ast::FunctionDef) -> Result<lumen_vm::bytecode::jit::llvm::CaughtReturn, String> {
    use crate::ast::{CmpOp, Constant, Expr, ExprKind as E, Stmt, StmtKind as S};
    use lumen_vm::bytecode::{Op, jit::llvm::CaughtReturn};
    let params: Vec<_> = f.args.posonlyargs.iter().chain(&f.args.args).map(|p| &p.arg).collect();
    if params.iter().any(|s| s.as_ref() == "ValueError") { return Err("shadowed Python ValueError".into()); }
    let param = |value: &Expr| -> Result<usize, String> {
        let E::Name { id, .. } = &value.kind else { return Err("expected a Python argument".into()) };
        params.iter().position(|&n| n == id).ok_or_else(|| "unknown Python argument".into())
    };
    let ret = |stmt: &Stmt| -> Result<usize, String> {
        let S::Return(Some(value)) = &stmt.kind else { return Err("expected a direct handler return".into()) };
        param(value)
    };
    let [outer] = f.body.as_slice() else { return Err("expected one protected Python block".into()) };
    let S::Try { body, handlers, orelse, finalbody, is_star: false } = &outer.kind else {
        return Err("unsupported Python protected block".into());
    };
    let ([guard, normal], [handler], [], []) = (body.as_slice(), handlers.as_slice(), orelse.as_slice(), finalbody.as_slice())
        else { return Err("expected one Python catch without cleanup".into()) };
    let [alternate] = handler.body.as_slice() else { return Err("unsupported Python catch body".into()) };
    let is_error = |expr: &Expr| matches!(&expr.kind, E::Name { id, .. } if &**id == "ValueError");
    if handler.name.is_some() || !handler.typ.as_ref().is_some_and(is_error) {
        return Err("unproved Python exception type or binding".into());
    }
    let S::If { test, body, orelse } = &guard.kind else { return Err("expected a guarded Python raise".into()) };
    let ([raise], []) = (body.as_slice(), orelse.as_slice()) else { return Err("unsupported raise branch".into()) };
    let S::Raise { exc: Some(exc), cause: None } = &raise.kind else { return Err("expected a direct raise".into()) };
    if !matches!(&exc.kind, E::Call { func, args, keywords }
        if is_error(func) && args.is_empty() && keywords.is_empty())
    {
        return Err("only a matching default Python exception can be discarded".into());
    }
    let E::Compare { left, ops, comparators } = &test.kind else { return Err("expected Python comparison".into()) };
    let branch = match ops.as_slice() {
        [CmpOp::Lt] => Op::JumpIfLt, [CmpOp::LtE] => Op::JumpIfLe, [CmpOp::Gt] => Op::JumpIfGt,
        [CmpOp::GtE] => Op::JumpIfGe, [CmpOp::Eq] => Op::JumpIfEq,
        _ => return Err("unsupported Python exception comparison".into()),
    };
    let [rhs] = comparators.as_slice() else { return Err("missing constant comparison operand".into()) };
    let limit = match &rhs.kind {
        E::Constant(Constant::Float(x)) => *x,
        E::Constant(Constant::Int(n)) => f64::from(n.parse::<i32>().map_err(|_| "inexact Python integer limit")?),
        _ => return Err("expected a numeric Python limit".into()),
    };
    Ok(CaughtReturn { test: param(left)?, branch, limit, success: ret(normal)?, caught: ret(alternate)?,
        line: raise.pos.line, message: None })
}

impl Interp {
    pub(super) fn lower_instance(
        &self, module: &crate::bytecode::Code, class: &crate::ast::ClassDef,
        code: &Rc<crate::bytecode::Code>, compiler: &mut lumen_vm::bytecode::jit::llvm::Compiler,
    ) -> Result<(), String> {
        use crate::ast::StmtKind;
        use crate::bytecode::{Code, Op as P};
        use crate::shared::CodeSlot;
        use lumen_vm::bytecode::{Op, jit::llvm::{ManagedBody, ManagedOp as M, ControlOp as C}};
        fn child<'a>(parent: &'a Code, name: &str) -> Result<&'a Rc<Code>, String> {
            let mut candidates = parent.consts.iter().filter_map(|value| {
                let Value::Obj(o) = value else { return None };
                let Kind::Code(c) = &o.kind else { return None };
                (c.qualname.as_ref() == name).then_some(c)
            });
            let one = candidates.next().ok_or_else(|| format!("missing Python code for {name}"))?;
            if candidates.next().is_some() { return Err("ambiguous Python member code".into()); }
            Ok(one)
        }
        let [member] = class.body.as_slice() else { return Err("Python class needs one plain method".into()) };
        let StmtKind::FunctionDef(method) = &member.kind else { return Err("executable Python class body".into()) };
        plain_declaration(method, false)?;
        if !class.bases.is_empty() || !class.decorators.is_empty() || !class.keywords.is_empty()
            || !class.type_params.is_empty() || method.name.starts_with("__")
        {
            return Err("unproved Python base, descriptor or special method".into());
        }
        let definition = child(module, &class.name)?;
        let implementation = child(definition, &format!("{}.{}", class.name, method.name))?;
        for c in [code, implementation] {
            if c.flags != 0 || !c.cellvars.is_empty() || !c.freevars.is_empty() {
                return Err("expected synchronous Python code without captures".into());
            }
        }
        if !(1..=3).contains(&implementation.argcount) || implementation.ops.iter().any(|op|
            matches!(op, P::LoadFast(0) | P::StoreFast(0) | P::DelFast(0)))
        {
            return Err("receiver-dependent Python method".into());
        }
        let p = CodeSlot::proto(code).ok_or_else(|| CodeSlot::why(code))?;
        let callee = CodeSlot::proto(implementation).ok_or_else(|| CodeSlot::why(implementation))?;
        let mut caller = ManagedBody::new(p, 0..usize::from(p.nparams));
        let body = ManagedBody::new(callee, 1..usize::from(callee.nparams));
        for (pc, i) in p.insns() {
            let dst = i.a();
            let name = || p.consts.get(i.k()).and_then(Value::as_str);
            let op = match i.op() {
                Some(Op::GetGlobal) if name() == Some(class.name.as_ref()) => M::Class { dst },
                Some(Op::Call) if i.b() == 1 && i.c() == 2 => C::Instance { dst, class: dst }.into(),
                Some(Op::Method) if name() == Some(method.name.as_ref()) =>
                    C::Member { dst, src: i.b(), target: 1, window: true }.into(),
                Some(Op::Call) if i.b() >= 2 && i.c() == 2 =>
                    C::Call { dst, callee: dst, args: (dst+1..dst+i.b()).collect() }.into(),
                _ => continue,
            };
            caller.ops.insert(pc, op);
        }
        compiler.add_control(self, &[caller, body], 0)
    }

    pub(super) fn lower_closure(
        &self, code: &Rc<crate::bytecode::Code>, compiler: &mut lumen_vm::bytecode::jit::llvm::Compiler,
    ) -> Result<(), String> {
        use crate::bytecode::MF_CLOSURE;
        use crate::shared::{ext, CodeSlot};
        use lumen_vm::bytecode::{Op, jit::llvm::{ManagedBody, ManagedOp, ControlOp as C}};
        // The shared translator puts cells after the fast locals. Follow
        // their exact permutation into the closure tuple and code literal.
        // No tuple or code object escapes into user-visible state.
        #[derive(Clone, Copy)]
        enum Meta { Cell(usize), Tuple, Code(usize) }
        let p = CodeSlot::proto(code).ok_or("missing outer Python bytecode")?;
        if code.flags != 0 || code.kwonly != 0 || !code.freevars.is_empty() || code.cellvars.is_empty() {
            return Err("unsupported Python activation".into());
        }
        let mut outer = ManagedBody::new(p, 0..usize::from(p.nparams));
        let mut evidence = [None; 256];
        let base = usize::from(p.data.cell_base);
        if base < outer.params.end || base + code.cellvars.len() > evidence.len() {
            return Err("invalid Python cell layout".into());
        }
        let mut tuple = Vec::new();
        let mut inner = None;
        for (pc, i) in p.insns() {
            let (dst, b) = (i.a(), i.b());
            let op = if pc == 0 {
                if i.opcode() != ext::ENTER || dst != base || b != code.cellvars.len() || i.c() != 0 {
                    return Err("unproved Python cell entry".into());
                }
                C::Metadata { dst }
            } else if inner.is_none() && i.op() == Some(Op::SetCell) {
                // Only the compiler prologue copies an original parameter
                // into a fresh cell. A second store would change the value
                // seeded by the generated activation record.
                let cell = dst.checked_sub(base).ok_or("invalid Python cell index")?;
                if !outer.params.contains(&b) || evidence[dst].is_some() ||
                    !code.cell_args.contains(&(cell as u32, b as u32)) {
                    return Err("unproved Python cell initialization".into());
                }
                evidence[dst] = Some(Meta::Cell(cell));
                C::Metadata { dst }
            } else if i.opcode() == ext::MAKE_FUNCTION {
                if inner.is_some() || b as u32 != MF_CLOSURE || !matches!(evidence[dst], Some(Meta::Tuple)) {
                    return Err("expected one fixed Python closure without defaults".into());
                }
                let Some(Some(Meta::Code(k))) = evidence.get(dst + 1) else {
                    return Err("unproven closure code".into());
                };
                let Some(Value::Obj(object)) = p.consts.get(*k) else { return Err("missing code literal".into()) };
                let Kind::Code(child) = &object.kind else { return Err("expected nested code".into()) };
                if child.flags != 0 || child.kwonly != 0 || !child.cellvars.is_empty()
                    || child.freevars.len() != tuple.len() {
                    return Err("unsupported nested Python signature".into());
                }
                for (&index, name) in tuple.iter().zip(&child.freevars) {
                    if code.cellvars.get(index) != Some(name) { return Err("mismatched closure binding".into()); }
                    let &(_, param) = code.cell_args.iter().find(|&&(c, _)| c as usize == index)
                        .ok_or("capture is not a Python parameter")?;
                    outer.cells.push(param as usize);
                }
                let proto = CodeSlot::proto(child).ok_or_else(|| CodeSlot::why(child))?;
                let mut callee = ManagedBody::new(proto, 0..usize::from(proto.nparams));
                callee.outer_cells = tuple.len();
                for (site, op) in proto.insns() {
                    if site == 0 {
                        if op.opcode() != ext::ENTER || op.a() != usize::from(proto.data.cell_base) ||
                            op.b() != 0 || op.c() != tuple.len() || op.a() < callee.params.end {
                            return Err("invalid Python free variable layout".into());
                        }
                        callee.ops.insert(site, C::Metadata { dst: op.a() }.into());
                    } else if op.opcode() == ext::LOAD_DEREF {
                        let field = op.c();
                        if field >= tuple.len() || op.b() != usize::from(proto.data.cell_base) + field {
                            return Err("invalid free variable load".into());
                        }
                        callee.ops.insert(site, C::Read { dst: op.a(), outer: true, field }.into());
                    }
                }
                inner = Some(callee);
                C::Closure { dst, target: 1 }
            } else if inner.is_none() {
                if dst < base + code.cellvars.len() {
                    return Err("unproved Python write before capture".into());
                }
                let meta = if i.op() == Some(Op::Move) {
                    evidence[b].ok_or("unresolved Python closure input")?
                } else if i.opcode() == ext::BUILD_TUPLE && tuple.is_empty() {
                    for item in evidence.get(dst..dst+b).ok_or("invalid closure tuple")? {
                        let Some(Meta::Cell(cell)) = item else { return Err("expected a captured cell".into()) };
                        tuple.push(*cell);
                    }
                    Meta::Tuple
                } else if let Some(k) = ManagedOp::literal(&i) {
                    Meta::Code(k)
                } else {
                    return Err(format!("unproved operation before Python closure at pc {pc}"));
                };
                evidence[dst] = Some(meta);
                C::Metadata { dst }
            } else if i.op() == Some(Op::Call) && b > 0 && i.c() == 2 {
                C::Call { dst, callee: dst, args: (dst+1..dst+b).collect() }
            } else {
                continue;
            };
            outer.ops.insert(pc, op.into());
        }
        compiler.add_control(self, &[outer, inner.ok_or("no nested Python body")?], 0)
    }
}
