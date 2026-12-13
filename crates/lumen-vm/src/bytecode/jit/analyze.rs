//! What the translator needs to know about a prototype before emitting IR: its instructions and
//! basic blocks, the loop headers (OSR entries), register liveness under the interpreter's
//! semantics (what an exit must leave correct), and one kind per register (numbers and booleans
//! live unboxed, everything else in its slot).

use super::{ExtJit, JitSpec};
use crate::bytecode::insn::Insn;
use crate::bytecode::op::{flags, Op, CAPTURE_REG};
use crate::bytecode::{Lang, Proto};
use crate::value::VmValue;

/// How a register is kept in native code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// Not written anywhere (yet, during the fixpoint).
    Undef,
    Num,
    /// An integer (`JitSpec::int_tag`).
    Int,
    Bool,
    /// In its slot.
    Boxed,
}

impl Kind {
    fn join(self, o: Kind) -> Kind {
        match (self, o) {
            (Kind::Undef, k) | (k, Kind::Undef) => k,
            (a, b) if a == b => a,
            _ => Kind::Boxed,
        }
    }
}

/// A set of registers.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(crate) struct RegSet([u64; 4]);

impl RegSet {
    pub(crate) fn from_bits(bits: [u64; 4]) -> RegSet {
        RegSet(bits)
    }
    fn all(n: usize) -> RegSet {
        let mut s = RegSet::default();
        s.range(0, n);
        s
    }
    pub(crate) fn insert(&mut self, r: usize) {
        if r < 256 {
            self.0[r / 64] |= 1 << (r % 64);
        }
    }
    /// Insert `lo..hi`.
    fn range(&mut self, lo: usize, hi: usize) {
        for r in lo..hi.min(256) {
            self.insert(r);
        }
    }
    pub(crate) fn contains(&self, r: usize) -> bool {
        r < 256 && self.0[r / 64] >> (r % 64) & 1 != 0
    }
    fn minus(&self, o: &RegSet) -> RegSet {
        RegSet([
            self.0[0] & !o.0[0],
            self.0[1] & !o.0[1],
            self.0[2] & !o.0[2],
            self.0[3] & !o.0[3],
        ])
    }
    fn union(&self, o: &RegSet) -> RegSet {
        RegSet([
            self.0[0] | o.0[0],
            self.0[1] | o.0[1],
            self.0[2] | o.0[2],
            self.0[3] | o.0[3],
        ])
    }
    pub(crate) fn iter(&self) -> impl Iterator<Item = usize> + '_ {
        (0..256).filter(|&r| self.contains(r))
    }
}

/// The kind of a value (for entry hints and entry-failure checks).
pub(crate) fn kind_of<L: Lang>(spec: &JitSpec, v: &L::Value) -> Kind {
    // SAFETY: every value starts with its tag byte (the layout contract).
    let tag = unsafe { *(v as *const L::Value as *const u8) };
    if tag == spec.num_tag {
        Kind::Num
    } else if spec.int_tag == Some(tag) {
        Kind::Int
    } else if tag == <L::Value as VmValue>::BOOL_TAG {
        Kind::Bool
    } else {
        Kind::Boxed
    }
}

/// Whether arithmetic op `insn` at `pc` takes the inline numeric path (operand guards, a number
/// result): not widened, no boolean operand, a numeric constant. Without `speculate` only operands
/// known to be numbers qualify (no guard can fail).
pub(crate) fn arith_numeric<L: Lang>(p: &Proto<L>, insn: &Insn, kinds: &[Kind], widened: bool, speculate: bool) -> bool {
    let Some(op) = insn.op() else { return false };
    let num_ok = |k: Kind| !matches!(k, Kind::Bool | Kind::Int) && (speculate || k != Kind::Boxed);
    if widened || !num_ok(kinds[insn.b()]) {
        return false;
    }
    if op == Op::Neg {
        return true;
    }
    if is_k(op) {
        L::num(&p.consts[insn.c()]).is_some()
    } else {
        num_ok(kinds[insn.c()])
    }
}

/// Whether arithmetic op `insn` at `pc` takes the inline integer path (overflow checked, an
/// integer result): `Add`, `Sub`, `Mul` or `Neg` of integer registers and constants.
pub(crate) fn arith_int<L: Lang>(p: &Proto<L>, spec: &JitSpec, insn: &Insn, kinds: &[Kind], widened: bool) -> bool {
    let Some(op) = insn.op() else { return false };
    if widened || spec.int_tag.is_none() || kinds[insn.b()] != Kind::Int {
        return false;
    }
    match op {
        Op::Neg => true,
        Op::Add | Op::Sub | Op::Mul => kinds[insn.c()] == Kind::Int,
        Op::AddK | Op::SubK | Op::MulK => int_const::<L>(spec, &p.consts[insn.c()]).is_some(),
        _ => false,
    }
}

/// The integer `v` holds, if the JIT keeps integers unboxed.
pub(crate) fn int_const<L: Lang>(spec: &JitSpec, v: &L::Value) -> Option<i64> {
    if L::HAS_INT && spec.int_tag.is_some() {
        L::int(v)
    } else {
        None
    }
}

pub(crate) fn is_k(op: Op) -> bool {
    matches!(op, Op::AddK | Op::SubK | Op::MulK | Op::DivK | Op::IDivK | Op::ModK | Op::PowK)
}

/// A value comparison producing an unboxed boolean: both operands are unboxed numbers.
pub(crate) fn cmp_unboxed(insn: &Insn, kinds: &[Kind]) -> bool {
    let (x, y) = (kinds[insn.b()], kinds[insn.c()]);
    x == y && matches!(x, Kind::Num | Kind::Int)
}

pub(crate) struct Analysis {
    /// Every instruction, in order.
    pub insns: Vec<(usize, Insn)>,
    /// Instruction index by pc (`u32::MAX` inside an instruction).
    pub at: Vec<u32>,
    /// Reachable in native code from an entry.
    pub reachable: Vec<bool>,
    /// Starts a basic block.
    pub leader: Vec<bool>,
    /// Loop headers (OSR entries), by pc.
    pub headers: Vec<usize>,
    /// Registers live before each instruction (interpreter semantics).
    pub live_in: Vec<RegSet>,
    /// Register kinds.
    pub kinds: Vec<Kind>,
}

impl Analysis {
    pub(crate) fn index(&self, pc: usize) -> usize {
        self.at[pc] as usize
    }
}

/// Successors of the instruction at `pc` as the interpreter runs it (handlers aside), and
/// whether native code exits at it instead.
fn flow<L: Lang>(p: &Proto<L>, pc: usize, insn: &Insn) -> (Vec<usize>, bool) {
    let next = pc + insn.len as usize;
    let Some(op) = insn.op() else {
        return match L::jit_ext(insn) {
            ExtJit::Deopt => (vec![next], true),
            ExtJit::Call { branch, .. } => {
                let mut s = vec![next];
                s.extend(branch);
                (s, false)
            }
            ExtJit::Int32 { .. } | ExtJit::Equal { .. } | ExtJit::Pass { .. } => (vec![next], false),
        };
    };
    let target = insn.target(pc);
    let succ = match op {
        Op::NewClosure => vec![next + p.protos[insn.du()].nupvals as usize],
        Op::Jump | Op::JumpBack | Op::JumpX | Op::LoadBool | Op::ForGenPrep => vec![target.unwrap_or(next)],
        Op::TailCall | Op::Return => vec![],
        Op::PushHandler => vec![next],
        _ if op.has(flags::JUMP) => vec![next, target.unwrap_or(next)],
        _ => vec![next],
    };
    let exits = matches!(op, Op::TailCall | Op::Return | Op::Varargs | Op::Yield);
    (succ, exits)
}

/// Registers an instruction reads and those it surely overwrites (interpreter semantics, with
/// unknowns read rather than written).
fn use_kill<L: Lang>(p: &Proto<L>, insn: &Insn, n: usize) -> (RegSet, RegSet) {
    let mut u = RegSet::default();
    let mut k = RegSet::default();
    let Some(op) = insn.op() else {
        match L::jit_ext(insn) {
            ExtJit::Int32 { x, y, .. } | ExtJit::Equal { x, y, .. } => {
                u.insert(x as usize);
                u.insert(y as usize);
                return (u, k);
            }
            _ => {}
        }
        return match L::jit_ext_reads(p, insn) {
            Some(ranges) => {
                for (first, count) in ranges {
                    u.range(first as usize, (first as usize + count as usize).min(n));
                }
                (u, k)
            }
            None => (RegSet::all(n), k),
        };
    };
    let (a, b, c) = (insn.a(), insn.b(), insn.c());
    match op {
        Op::Nop | Op::Capture | Op::Jump | Op::JumpBack | Op::JumpX | Op::PopHandler | Op::PushHandler => {}
        Op::Move => {
            u.insert(b);
            k.insert(a);
        }
        Op::LoadNil => k.range(a, a + b + 1),
        Op::LoadBool | Op::LoadInt | Op::LoadK | Op::LoadKX | Op::GetUpval | Op::GetUpvalCell | Op::GetGlobal => {
            k.insert(a)
        }
        Op::SetUpvalCell | Op::SetGlobal => u.insert(a),
        Op::NewCell | Op::GetCell | Op::GetField | Op::Neg | Op::Not | Op::Len => {
            u.insert(b);
            k.insert(a);
        }
        Op::SetCell => {
            u.insert(a);
            u.insert(b);
        }
        Op::NewClosure => {
            let child = &p.protos[insn.du()];
            for j in 0..child.nupvals as usize {
                let cw = p.code[insn_pc_after(insn) + j];
                if crate::bytecode::insn::a_of(cw) as u8 == CAPTURE_REG {
                    u.insert(crate::bytecode::insn::b_of(cw));
                }
            }
            k.insert(a);
        }
        Op::GetIndex => {
            u.insert(b);
            u.insert(c);
            k.insert(a);
        }
        Op::SetIndex => {
            u.insert(a);
            u.insert(b);
            u.insert(c);
        }
        Op::SetField => {
            u.insert(a);
            u.insert(b);
        }
        Op::Method => {
            u.insert(b);
            k.insert(a);
            k.insert(a + 1);
        }
        Op::Add | Op::Sub | Op::Mul | Op::Div | Op::IDiv | Op::Mod | Op::Pow | Op::Eq | Op::Ne | Op::Lt
        | Op::Le | Op::Gt | Op::Ge => {
            u.insert(b);
            u.insert(c);
            k.insert(a);
        }
        Op::AddK | Op::SubK | Op::MulK | Op::DivK | Op::IDivK | Op::ModK | Op::PowK => {
            u.insert(b);
            k.insert(a);
        }
        Op::Concat => {
            u.range(b, c + 1);
            k.insert(a);
        }
        Op::JumpIf | Op::JumpIfNot => u.insert(a),
        Op::JumpIfEq | Op::JumpIfNe | Op::JumpIfLt | Op::JumpIfLe | Op::JumpIfGt | Op::JumpIfGe => {
            u.insert(a);
            u.insert((insn.aux & 0xff) as usize);
        }
        Op::Call | Op::TailCall => {
            if L::CALL_RECEIVER && a > 0 {
                u.insert(a - 1);
            }
            if b == 0 {
                u.range(a, n);
            } else {
                u.range(a, a + b);
            }
            if op == Op::Call && c > 0 {
                k.range(a, a + c - 1);
            }
        }
        Op::Return | Op::Yield => {
            if b == 0 {
                u.range(a, n);
            } else {
                u.range(a, a + b - 1);
            }
            if op == Op::Yield && c > 0 {
                k.range(a, a + c - 1);
            }
        }
        Op::Varargs => {
            if b > 0 {
                k.range(a, a + b - 1);
            }
        }
        Op::ForNPrep | Op::ForNLoop | Op::ForGenPrep => u.range(a, a + 3),
        Op::ForGenCall => {
            u.range(a, a + 3);
            k.insert(a + 3);
        }
        Op::ForGenLoop => u.insert(a + 3),
    }
    (u, k)
}

/// The pc of a `NewClosure`.s first capture word, which [`analyze`] keeps in its `aux2` (a
/// `NewClosure` has no auxiliary words of its own).
fn insn_pc_after(insn: &Insn) -> usize {
    insn.aux2 as usize
}

/// Registers an instruction reads (of an [`Analysis`]).
pub(crate) fn uses<L: Lang>(p: &Proto<L>, insn: &Insn, n: usize) -> RegSet {
    use_kill(p, insn, n).0
}

/// Register writes of an instruction with their kinds, given the current kinds.
fn writes<L: Lang>(
    p: &Proto<L>,
    pc: usize,
    insn: &Insn,
    spec: &JitSpec,
    kinds: &[Kind],
    widen: &[u32],
    speculate: bool,
    live_out: &RegSet,
    out: &mut Vec<(usize, Kind)>,
) {
    let n = kinds.len();
    let Some(op) = insn.op() else {
        match L::jit_ext(insn) {
            ExtJit::Call {
                writes: Some((first, count)),
                ..
            } => {
                for r in first as usize..(first as usize + count as usize).min(n) {
                    out.push((r, Kind::Boxed));
                }
            }
            ExtJit::Int32 { dst, x, y, .. } if (dst as usize) < n => {
                let (kx, ky) = (kinds[x as usize], kinds[y as usize]);
                let k = if matches!(kx, Kind::Num | Kind::Int) || matches!(ky, Kind::Num | Kind::Int) {
                    Kind::Num
                } else if kx == Kind::Undef || ky == Kind::Undef {
                    return;
                } else {
                    Kind::Boxed
                };
                out.push((dst as usize, k));
            }
            ExtJit::Equal { dst, .. } if (dst as usize) < n => out.push((dst as usize, Kind::Bool)),
            ExtJit::Pass { writes: Some((first, count)), .. } => {
                for r in first as usize..(first as usize + count as usize).min(n) {
                    out.push((r, Kind::Boxed));
                }
            }
            _ => {}
        }
        return;
    };
    let (a, b, c) = (insn.a(), insn.b(), insn.c());
    let widened = widen.binary_search(&(pc as u32)).is_ok();
    let boxed_range = |out: &mut Vec<(usize, Kind)>, lo: usize, hi: usize| {
        for r in lo..hi.min(n) {
            out.push((r, Kind::Boxed));
        }
    };
    // Registers a call leaves cleared above its results matter only where still read.
    let clobber = |out: &mut Vec<(usize, Kind)>, lo: usize| {
        for r in lo..n {
            if live_out.contains(r) {
                out.push((r, Kind::Boxed));
            }
        }
    };
    match op {
        Op::Move => out.push((a, kinds[b])),
        Op::LoadNil => boxed_range(out, a, a + b + 1),
        Op::LoadBool | Op::Not => out.push((a, Kind::Bool)),
        Op::LoadInt => out.push((a, const_kind::<L>(spec, &L::from_int(insn.d() as i64)))),
        Op::LoadK | Op::LoadKX => {
            let k = if op == Op::LoadK { insn.du() } else { insn.aux as usize };
            out.push((a, const_kind::<L>(spec, &p.consts[k])));
        }
        Op::GetUpval | Op::GetUpvalCell | Op::NewCell | Op::GetCell | Op::NewClosure | Op::GetGlobal
        | Op::GetIndex | Op::GetField | Op::Len | Op::Concat => out.push((a, Kind::Boxed)),
        Op::Method => boxed_range(out, a, a + 2),
        Op::Add | Op::Sub | Op::Mul | Op::Div | Op::IDiv | Op::Mod | Op::Pow | Op::AddK | Op::SubK
        | Op::MulK | Op::DivK | Op::IDivK | Op::ModK | Op::PowK | Op::Neg => {
            // An operand of a kind not known yet: decided in a later round.
            if kinds[b] == Kind::Undef || (op != Op::Neg && !is_k(op) && kinds[c] == Kind::Undef) {
                return;
            }
            let k = if arith_int(p, spec, insn, kinds, widened) {
                Kind::Int
            } else if arith_numeric(p, insn, kinds, widened, speculate) {
                Kind::Num
            } else {
                Kind::Boxed
            };
            out.push((a, k));
        }
        Op::Eq | Op::Ne | Op::Lt | Op::Le | Op::Gt | Op::Ge => {
            if kinds[b] == Kind::Undef || kinds[c] == Kind::Undef {
                return;
            }
            let unboxed = cmp_unboxed(insn, kinds) && !widened;
            out.push((a, if unboxed { Kind::Bool } else { Kind::Boxed }));
        }
        Op::Call => {
            if c == 0 {
                boxed_range(out, a, n);
            } else {
                boxed_range(out, a, a + c - 1);
                clobber(out, a + c - 1);
            }
        }
        Op::Varargs | Op::Yield => {
            let m = if op == Op::Varargs { b } else { c };
            if m == 0 {
                boxed_range(out, a, n);
            } else {
                boxed_range(out, a, a + m - 1);
            }
        }
        Op::PushHandler => out.push((a, Kind::Boxed)),
        Op::ForNLoop => {
            if spec.int_tag.is_none() {
                out.push((a + 2, Kind::Num));
            } else if kinds[a] != Kind::Undef && kinds[a + 1] != Kind::Undef {
                out.push((a + 2, if int_loop(kinds, a) { Kind::Int } else { Kind::Num }));
            }
        }
        Op::ForGenPrep => boxed_range(out, a, a + 3),
        Op::ForGenCall => {
            boxed_range(out, a + 3, a + 3 + c.max(1));
            clobber(out, a + 3 + c.max(1));
        }
        Op::ForGenLoop => out.push((a + 2, Kind::Boxed)),
        _ => {}
    }
}

/// Entry assumptions: the registers' current values for those live at the entry that asked
/// (`header`, or pc 0), parameters by their current values, other registers live at pc 0 boxed
/// (nil), and `widen_regs` boxed.
pub(crate) struct Assume<'a, V> {
    pub regs: &'a [V],
    pub header: Option<usize>,
    pub widen_pcs: &'a [u32],
    pub widen_regs: RegSet,
    /// Guard operands of unknown kinds as numbers (`arith_numeric`).
    pub speculate: bool,
}

pub(crate) fn analyze<L: Lang>(p: &Proto<L>, spec: &JitSpec, assume: &Assume<'_, L::Value>) -> Result<Analysis, String> {
    let n = p.max_stack as usize;
    let mut insns: Vec<(usize, Insn)> = p.insns().collect();
    // Remember each `NewClosure`'s pc for its capture words (see `insn_pc_after`).
    for (pc, i) in &mut insns {
        if i.op() == Some(Op::NewClosure) {
            i.aux2 = (*pc + 1) as u32;
        }
    }
    let mut at = vec![u32::MAX; p.code.len() + 1];
    for (k, (pc, _)) in insns.iter().enumerate() {
        at[*pc] = k as u32;
    }
    let count = insns.len();
    let flows: Vec<(Vec<usize>, bool)> = insns.iter().map(|(pc, i)| flow(p, *pc, i)).collect();
    for (succ, _) in &flows {
        for &s in succ {
            if s >= p.code.len() || at[s] == u32::MAX {
                return Err(format!("branch to {s} is not an instruction"));
            }
        }
    }

    let mut headers: Vec<usize> = insns
        .iter()
        .filter(|(_, i)| i.op().is_some_and(|op| op.has(flags::BACK)))
        .filter_map(|(pc, i)| i.target(*pc))
        .collect();
    headers.sort_unstable();
    headers.dedup();

    let mut leader = vec![false; count];
    if count > 0 {
        leader[0] = true;
    }
    for (k, (pc, i)) in insns.iter().enumerate() {
        let next = pc + i.len as usize;
        let (succ, exits) = &flows[k];
        // A jump to the next instruction still ends its block.
        let ends = *exits || succ.len() != 1 || succ.first() != Some(&next) || i.target(*pc).is_some();
        for &s in succ {
            if s != next || ends {
                leader[at[s] as usize] = true;
            }
        }
        if ends && next < p.code.len() && at[next] != u32::MAX {
            leader[at[next] as usize] = true;
        }
    }
    for &h in &headers {
        leader[at[h] as usize] = true;
    }

    // Native reachability from the entries.
    let mut reachable = vec![false; count];
    let mut work: Vec<usize> = std::iter::once(0).chain(headers.iter().map(|&h| at[h] as usize)).collect();
    while let Some(k) = work.pop() {
        if k >= count || reachable[k] {
            continue;
        }
        reachable[k] = true;
        let (succ, exits) = &flows[k];
        if !exits {
            work.extend(succ.iter().map(|&s| at[s] as usize));
        }
    }

    // Liveness (interpreter semantics). A throw anywhere may continue at a catch pc.
    let catches: Vec<usize> = insns
        .iter()
        .filter(|(_, i)| i.op() == Some(Op::PushHandler))
        .filter_map(|(pc, i)| i.target(*pc))
        .collect();
    let uk: Vec<(RegSet, RegSet)> = insns.iter().map(|(_, i)| use_kill(p, i, n)).collect();
    let mut live_in = vec![RegSet::default(); count];
    let live_out_of = |k: usize, live_in: &[RegSet]| {
        let mut out = RegSet::default();
        for &s in &flows[k].0 {
            out = out.union(&live_in[at[s] as usize]);
        }
        let i = &insns[k].1;
        if !catches.is_empty() && i.op().is_none_or(|op| op.has(flags::SLOW) || op.has(flags::CALL)) {
            for &c in &catches {
                out = out.union(&live_in[at[c] as usize]);
            }
        }
        out
    };
    loop {
        let mut changed = false;
        for k in (0..count).rev() {
            let out = live_out_of(k, &live_in);
            let (u, kill) = &uk[k];
            let inn = u.union(&out.minus(kill));
            if inn != live_in[k] {
                live_in[k] = inn;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let live_out: Vec<RegSet> = (0..count).map(|k| live_out_of(k, &live_in)).collect();

    // Kinds: a fixpoint over every write, plus the entry assumptions.
    let mut base = vec![Kind::Undef; n];
    if count > 0 {
        for r in live_in[0].iter().filter(|&r| r < n) {
            let k = if r < p.nparams as usize {
                assume.regs.get(r).map_or(Kind::Boxed, |v| kind_of::<L>(spec, v))
            } else {
                Kind::Boxed
            };
            base[r] = base[r].join(k);
        }
    }
    if let Some(h) = assume.header {
        if at.get(h).is_some_and(|&k| k != u32::MAX) {
            for r in live_in[at[h] as usize].iter().filter(|&r| r < n) {
                let k = assume.regs.get(r).map_or(Kind::Boxed, |v| kind_of::<L>(spec, v));
                base[r] = base[r].join(k);
            }
        }
    }
    for r in assume.widen_regs.iter().filter(|&r| r < n) {
        base[r] = Kind::Boxed;
    }
    let mut kinds = base.clone();
    let mut w = Vec::new();
    loop {
        let mut next = base.clone();
        for (k, (pc, i)) in insns.iter().enumerate() {
            w.clear();
            writes(p, *pc, i, spec, &kinds, assume.widen_pcs, assume.speculate, &live_out[k], &mut w);
            for &(r, kind) in &w {
                if r < n {
                    next[r] = next[r].join(kind);
                }
            }
        }
        if next == kinds {
            break;
        }
        // Monotone: never step back down.
        for r in 0..n {
            next[r] = next[r].join(kinds[r]);
        }
        if next == kinds {
            break;
        }
        kinds = next;
    }
    for k in &mut kinds {
        if *k == Kind::Undef {
            *k = Kind::Boxed;
        }
    }
    Ok(Analysis {
        insns,
        at,
        reachable,
        leader,
        headers,
        live_in,
        kinds,
    })
}

/// The kind a constant loads as.
fn const_kind<L: Lang>(spec: &JitSpec, v: &L::Value) -> Kind {
    if L::num(v).is_some() {
        Kind::Num
    } else if int_const::<L>(spec, v).is_some() {
        Kind::Int
    } else {
        Kind::Boxed
    }
}

/// A numeric `for` at `a` counts in integers: limit and step are integers, and so is the counter
/// (unless not yet known, during the fixpoint).
pub(crate) fn int_loop(kinds: &[Kind], a: usize) -> bool {
    kinds[a] == Kind::Int && kinds[a + 1] == Kind::Int && matches!(kinds[a + 2], Kind::Int | Kind::Undef)
}
