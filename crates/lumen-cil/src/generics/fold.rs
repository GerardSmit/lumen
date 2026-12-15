//! Folding of type tests on generic parameters and of hardware checks, and removal of the code they make dead.
//!
//! CoreLib (and user code) write `if (typeof(T) == typeof(int)) { ... }` and
//! `if (default(T) != null)` to pick an implementation per instantiation, relying on the JIT to
//! evaluate the test and drop the other branch. [`plan`] does the same on the IL of one
//! instantiation before it is translated: it recognises the test sequences, decides them when
//! the types are known, and marks the instructions only the other branch reaches as dead so the
//! translator never looks at them (they may name operations that only make sense for the other
//! type). The same goes for the hardware checks that are always false here. In shared code `T` is `System.__Canon`: a test against a value type is false, a test
//! against another reference type stays a run-time test.

use cildec::{Instruction, OpCode, Operand, Token};

use super::GenericArgs;
use crate::metadata::{AsmId, IlBody};
use crate::types::{TypeId, TypeKind, TypeSystem};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Translate the instruction as it is.
    Normal,
    /// Part of a folded sequence: emit nothing.
    Skip,
    /// Push this `int32` instead of the folded sequence.
    Konst(i32),
    /// Pop the stack top (a folded `box` whose result is no longer tested).
    Pop,
    /// An unconditional branch to this instruction index (a conditional branch decided true).
    Branch(usize),
    /// A conditional branch decided false.
    Nop,
}

pub struct Plan {
    pub actions: Vec<Action>,
    pub dead: Vec<bool>,
    /// How many tests were folded (diagnostics, tests).
    pub folded: usize,
}

impl Plan {
    pub fn identity(n: usize) -> Plan {
        Plan { actions: vec![Action::Normal; n], dead: vec![false; n], folded: 0 }
    }
}

fn member_name(ts: &TypeSystem, asm: AsmId, t: Token) -> Option<(String, String)> {
    member_named(ts, asm, t, |_| true)
}

/// The type and the name of member `t` if `want` takes the name.
fn member_named(ts: &TypeSystem, asm: AsmId, t: Token, want: impl Fn(&str) -> bool) -> Option<(String, String)> {
    use cildec::TableId;
    let a = ts.universe.get(asm);
    match t.table()? {
        TableId::MemberRef => {
            let info = a.member_ref(t.rid()).ok()?;
            if !want(info.name) {
                return None;
            }
            Some((ts.token_type_name(asm, info.parent)?, info.name.to_string()))
        }
        TableId::MethodDef => {
            if !want(a.method_name(t.rid())) {
                return None;
            }
            let owner = a.method_owner(t.rid())?;
            Some((a.full_type_name(owner), a.method_name(t.rid()).to_string()))
        }
        _ => None,
    }
}

pub(crate) fn is_member(ts: &TypeSystem, asm: AsmId, ins: &Instruction, ty: &str, name: &str) -> bool {
    matches!(ins.opcode, OpCode::Call | OpCode::Callvirt)
        && matches!(&ins.operand, Operand::Method(t) if member_name(ts, asm, *t).is_some_and(|(t, n)| t == ty && n == name))
}

/// Whether `ins` calls a hardware check that is false here.
fn is_never(ts: &TypeSystem, asm: AsmId, ins: &Instruction) -> bool {
    ins.opcode == OpCode::Call
        && matches!(&ins.operand, Operand::Method(t)
            if member_named(ts, asm, *t, |n| n.starts_with("get_Is")).is_some_and(|(t, n)| crate::corelib::natives::intrinsics::never(&t, &n)))
}

/// Whether two types are the same, `None` when shared code cannot tell.
pub fn type_eq(ts: &TypeSystem, a: TypeId, b: TypeId) -> Option<bool> {
    let (ca, cb) = (ts.contains_canon(a), ts.contains_canon(b));
    if a == b {
        return if ca { None } else { Some(true) };
    }
    if !ca && !cb {
        return Some(false);
    }
    if could_match(ts, a, b) {
        None
    } else {
        Some(false)
    }
}

fn could_match(ts: &TypeSystem, a: TypeId, b: TypeId) -> bool {
    if a == b {
        return true;
    }
    if ts.is_canon(a) {
        return !ts.is_value_type(b);
    }
    if ts.is_canon(b) {
        return !ts.is_value_type(a);
    }
    let (da, db) = (ts.ty(a), ts.ty(b));
    if da.kind != db.kind {
        return false;
    }
    if let (Some(x), Some(y)) = (da.element, db.element) {
        return could_match(ts, x, y);
    }
    match (da.generic_def, db.generic_def) {
        (Some(x), Some(y)) if x == y => da.generic_args.iter().zip(&db.generic_args).all(|(&p, &q)| could_match(ts, p, q)),
        _ => false,
    }
}

pub fn plan(ts: &mut TypeSystem, asm: AsmId, body: &IlBody, args: &GenericArgs, leaders: &[bool]) -> Plan {
    let n = body.insns.len();
    let mut p = Plan::identity(n);
    let typed = !args.is_empty();
    let ins = |i: usize| -> Option<&Instruction> { body.insns.get(i).map(|f| &f.instruction) };
    let not_leader = |lo: usize, hi: usize| (lo + 1..=hi).all(|k| !leaders.get(k).copied().unwrap_or(true));

    let type_const = |ts: &mut TypeSystem, i: usize| -> Option<TypeId> {
        let (a, b) = (ins(i)?, ins(i + 1)?);
        let Operand::Tok(tok) = a.operand else { return None };
        if a.opcode != OpCode::Ldtoken || !is_member(ts, asm, b, "System.Type", "GetTypeFromHandle") {
            return None;
        }
        match tok.table()? {
            cildec::TableId::TypeDef | cildec::TableId::TypeRef | cildec::TableId::TypeSpec => ts.resolve_type_token(asm, tok, args).ok(),
            _ => None,
        }
    };

    let mut i = 0;
    while i < n {
        let mut decided: Option<(usize, bool)> = None;
        if ins(i).is_some_and(|x| is_never(ts, asm, x)) {
            decided = Some((i, false));
        } else if let Some(t1) = type_const(ts, i) {
            if let (Some(t2), Some(op)) = (type_const(ts, i + 2), ins(i + 4)) {
                if not_leader(i, i + 4) {
                    let eq = is_member(ts, asm, op, "System.Type", "op_Equality");
                    let ne = is_member(ts, asm, op, "System.Type", "op_Inequality");
                    if eq || ne {
                        if let Some(same) = type_eq(ts, t1, t2) {
                            decided = Some((i + 4, same == eq));
                        }
                    }
                }
            }
            if decided.is_none() {
                if let Some(op) = ins(i + 2) {
                    if not_leader(i, i + 2) {
                        if is_member(ts, asm, op, "System.Type", "get_IsValueType") {
                            decided = Some((i + 2, ts.is_value_type(t1)));
                        } else if is_member(ts, asm, op, "System.Type", "get_IsEnum") {
                            decided = Some((i + 2, ts.ty(t1).kind == TypeKind::Enum));
                        } else if is_member(ts, asm, op, "System.Type", "get_IsPrimitive") {
                            decided = Some((i + 2, ts.ty(t1).kind != TypeKind::Enum && ts.prim_of_type(t1).is_some()));
                        } else if is_member(ts, asm, op, "System.Type", "get_IsByRefLike") {
                            decided = Some((i + 2, ts.is_byref_like(t1)));
                        }
                    }
                }
            }
        }
        if let Some((last, value)) = decided {
            for a in &mut p.actions[i..last] {
                *a = Action::Skip;
            }
            p.folded += 1;
            let next = ins(last + 1);
            let br = next.filter(|b| matches!(b.opcode, OpCode::Brtrue | OpCode::BrtrueS | OpCode::Brfalse | OpCode::BrfalseS) && not_leader(last, last + 1));
            match br {
                Some(b) => {
                    p.actions[last] = Action::Skip;
                    let taken = value == matches!(b.opcode, OpCode::Brtrue | OpCode::BrtrueS);
                    p.actions[last + 1] = match (&b.operand, taken) {
                        (Operand::BranchTarget(t), true) => body.index_of.get(t).map_or(Action::Normal, |&ix| Action::Branch(ix)),
                        (_, false) => Action::Nop,
                        _ => Action::Normal,
                    };
                    i = last + 2;
                }
                None => {
                    p.actions[last] = Action::Konst(value as i32);
                    i = last + 1;
                }
            }
            continue;
        }
        if let (true, Some(b), Some(t)) = (typed, ins(i), ins(i + 1)) {
            if let (OpCode::Box, Operand::Type(tok)) = (b.opcode, &b.operand) {
                let is_br = matches!(t.opcode, OpCode::Brtrue | OpCode::BrtrueS | OpCode::Brfalse | OpCode::BrfalseS);
                if is_br && not_leader(i, i + 1) {
                    if let Ok(bt) = ts.resolve_type_token(asm, *tok, args) {
                        if ts.is_value_type(bt) && !ts.is_nullable(bt) && !ts.contains_canon(bt) {
                            p.actions[i] = Action::Pop;
                            let taken = matches!(t.opcode, OpCode::Brtrue | OpCode::BrtrueS);
                            p.actions[i + 1] = match (&t.operand, taken) {
                                (Operand::BranchTarget(tg), true) => body.index_of.get(tg).map_or(Action::Normal, |&ix| Action::Branch(ix)),
                                (_, false) => Action::Nop,
                                _ => Action::Normal,
                            };
                            p.folded += 1;
                            i += 2;
                            continue;
                        }
                    }
                }
            }
        }
        i += 1;
    }
    if p.folded > 0 {
        p.dead = dead_code(body, &p.actions);
    }
    p
}

fn dead_code(body: &IlBody, actions: &[Action]) -> Vec<bool> {
    let n = body.insns.len();
    let mut live = vec![false; n];
    let mut work = vec![0usize];
    for h in &body.handlers {
        work.extend(body.index_of.get(&h.try_offset));
        work.extend(body.index_of.get(&h.handler_offset));
        if let cildec::HandlerKind::Filter { filter_offset } = h.kind {
            work.extend(body.index_of.get(&filter_offset));
        }
    }
    while let Some(i) = work.pop() {
        if i >= n || live[i] {
            continue;
        }
        live[i] = true;
        let ins = &body.insns[i].instruction;
        let (mut targets, mut falls): (Vec<usize>, bool) = (Vec::new(), true);
        let tix = |t: &u32| body.index_of.get(t).copied();
        match actions[i] {
            Action::Branch(t) => {
                targets.push(t);
                falls = false;
            }
            Action::Nop => {}
            _ => match ins.opcode.info().flow {
                cildec::FlowControl::Branch => {
                    falls = false;
                    if let Operand::BranchTarget(t) = &ins.operand {
                        targets.extend(tix(t));
                    }
                }
                cildec::FlowControl::CondBranch => match &ins.operand {
                    Operand::BranchTarget(t) => targets.extend(tix(t)),
                    Operand::Switch(ts) => targets.extend(ts.iter().filter_map(tix)),
                    _ => {}
                },
                cildec::FlowControl::Return | cildec::FlowControl::Throw => falls = false,
                _ => {}
            },
        }
        work.extend(targets);
        if falls {
            work.push(i + 1);
        }
    }
    live.into_iter().map(|l| !l).collect()
}
