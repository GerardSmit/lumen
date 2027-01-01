//! The places of small computations, last of all. A test is made where a branch takes it, so that no
//! register holds what it said; what takes a word apart comes where its parts are read; and the pointer
//! in a word that is known to have the highest tag is a sum, which addresses do without a register.
use super::{const_of, dce, is_truth, Constants};
use crate::cfg::{loop_depths, Cfg};
use crate::ir::*;
use lumen_common::fasthash::FastMap;

/// The tests that one branch is made of, nested at most this deep.
const DEEP: usize = 4;
/// What a load or store adds to its address itself on any target.
const FAR: i32 = 1 << 12;

/// Move and copy what `f` computes to where it is used; whether anything was.
pub(super) fn place(f: &mut Function, cfg: &Cfg) -> bool {
    f.resolve_aliases();
    let mut uses = Uses::default();
    let mut changed = uses.run(f, cfg, addresses);
    changed |= uses.run(f, cfg, bits);
    changed |= uses.run(f, cfg, pointers);
    if uses.run(f, cfg, tests) {
        // What only the old ones read is not used there any more.
        dce(f);
        changed = true;
    }
    let depth = loop_depths(f, cfg);
    if !cfg.natural_loops().is_empty() {
        changed |= uses.run(f, cfg, |f, cfg, uses| counters(f, cfg, uses, &depth));
    }
    changed |= uses.run(f, cfg, |f, cfg, uses| parts(f, cfg, uses, &depth));
    drop(uses);
    if changed {
        dce(f);
    }
    changed
}

/// One link per operand. A backwards walk builds the lists in block and
/// instruction order. Multiple uses in one instruction have the same site.
#[derive(Default)]
struct Uses {
    first: Vec<u32>,
    links: Vec<((Inst, Block), u32)>,
    valid: bool,
}

impl Uses {
    /// Each step reads a snapshot. Reuse it until a step changes the function.
    fn run(&mut self, f: &mut Function, cfg: &Cfg, step: impl FnOnce(&mut Function, &Cfg, &Uses) -> bool) -> bool {
        if !self.valid {
            self.collect(f, cfg);
        }
        let changed = step(f, cfg, self);
        self.valid = !changed;
        changed
    }

    fn collect(&mut self, f: &Function, cfg: &Cfg) {
        self.first.clear();
        self.first.resize(f.values.len(), u32::MAX);
        self.links.clear();
        self.links.reserve(f.insts.len());
        for &b in cfg.rpo.iter().rev() {
            for &i in f.blocks[b.index()].insts.iter().rev() {
                f.inst(i).for_each_arg(|a| {
                    let head = &mut self.first[a.index()];
                    let old = std::mem::replace(head, self.links.len() as u32);
                    self.links.push(((i, b), old));
                });
            }
        }
        // The end marker must remain outside the list.
        assert!(self.links.len() <= u32::MAX as usize, "too many SSA operands");
    }

    fn of(&self, v: Value) -> Sites<'_> {
        // A step can create values of its own. Those had no uses in the snapshot.
        let first = self.first.get(v.index()).copied().unwrap_or(u32::MAX);
        Sites { first, links: &self.links }
    }
}

struct Sites<'a> {
    first: u32,
    links: &'a [((Inst, Block), u32)],
}

impl<'a> Sites<'a> {
    fn is_empty(&self) -> bool {
        self.first == u32::MAX
    }

    fn single(&self) -> Option<&'a (Inst, Block)> {
        let (site, next) = self.links.get(self.first as usize)?;
        (*next == u32::MAX).then_some(site)
    }

    fn iter(&self) -> impl Iterator<Item = &'a (Inst, Block)> {
        let (links, mut at) = (self.links, self.first);
        std::iter::from_fn(move || {
            let (site, next) = links.get(at as usize)?;
            at = *next;
            Some(site)
        })
    }
}

/// The instruction that makes `v`.
fn made(f: &Function, v: Value) -> Option<Inst> {
    match f.values[v.index()].def {
        ValueDef::Result(i, 0) => Some(i),
        _ => None,
    }
}

/// Have loads and stores add the constant of an address themselves where only they read the sum: what it is
/// added to then stands for all the places around it.
fn addresses(f: &mut Function, cfg: &Cfg, uses: &Uses) -> bool {
    let mut changed = false;
    for &b in &cfg.rpo {
        for k in 0..f.blocks[b.index()].insts.len() {
            let i = f.blocks[b.index()].insts[k];
            let InstData::Binary { op: BinaryOp::Iadd, args: [x, by] } = *f.inst(i) else { continue };
            let Some(by) = const_of(f, by).and_then(|c| i32::try_from(c as i64).ok()).filter(|c| (-FAR..FAR).contains(c)) else { continue };
            let sum = f.results(i)[0];
            if f.value_type(sum) != Type::I64 {
                continue;
            }
            let users = uses.of(sum);
            let moved = |i: Inst| match *f.inst(i) {
                InstData::Load { addr, offset, .. } | InstData::Prefetch { addr, offset } if addr == sum => offset.checked_add(by),
                InstData::Store { addr, value, offset, .. } if addr == sum && value != sum => offset.checked_add(by),
                _ => None,
            };
            // Check every offset first, so an overflow leaves all users alone.
            // A qualifying instruction uses the sum exactly once, as its address.
            if users.is_empty() || !users.iter().all(|u| moved(u.0).is_some()) {
                continue;
            }
            for &(user, _) in users.iter() {
                if let InstData::Load { addr, offset, .. } | InstData::Prefetch { addr, offset } | InstData::Store { addr, offset, .. } =
                    &mut f.insts[user.index()]
                {
                    (*addr, *offset) = (x, *offset + by);
                }
            }
            changed = true;
        }
    }
    changed
}

/// Load and store floats as such where nothing else is made of their bits.
fn bits(f: &mut Function, cfg: &Cfg, uses: &Uses) -> bool {
    let mut changed = false;
    for &b in &cfg.rpo {
        for k in 0..f.blocks[b.index()].insts.len() {
            let i = f.blocks[b.index()].insts[k];
            match *f.inst(i) {
                InstData::Convert { op: ConvOp::Bitcast, to: Type::I64, arg } if f.value_type(arg) == Type::F64 => {
                    let word = f.results(i)[0];
                    let users = uses.of(word);
                    let stored = |i: Inst| matches!(*f.inst(i), InstData::Store { kind: MemKind::I64, addr, value, .. } if value == word && addr != word);
                    if users.is_empty() || !users.iter().all(|u| stored(u.0)) {
                        continue;
                    }
                    for &(user, _) in users.iter() {
                        if let InstData::Store { kind, value, .. } = &mut f.insts[user.index()] {
                            (*kind, *value) = (MemKind::F64, arg);
                        }
                    }
                    changed = true;
                }
                InstData::Load { kind: MemKind::I64, addr, offset } => {
                    let word = f.results(i)[0];
                    let users = uses.of(word);
                    let cast = |i: Inst| matches!(f.inst(i), InstData::Convert { op: ConvOp::Bitcast, to: Type::F64, .. });
                    let rare = |b: Block| f.blocks[b.index()].cold;
                    if users.is_empty() || !users.iter().all(|u| cast(u.0) || rare(u.1) && !rare(b)) || users.iter().all(|u| rare(u.1) && !rare(b)) {
                        continue;
                    }
                    let new = f.make_inst(InstData::Load { kind: MemKind::F64, addr, offset });
                    f.copy_inst_meta(i, new);
                    f.blocks[b.index()].insts[k] = new;
                    let float = f.results(new)[0];
                    let mut words: Vec<(Block, Value)> = Vec::new();
                    for &(user, home) in users.iter() {
                        if matches!(f.inst(user), InstData::Convert { op: ConvOp::Bitcast, to: Type::F64, .. }) {
                            f.replace_uses(f.results(user)[0], float);
                            continue;
                        }
                        let back = match words.iter().find(|w| w.0 == home) {
                            Some(w) => w.1,
                            None => {
                                let back = f.make_inst(InstData::Convert { op: ConvOp::Bitcast, to: Type::I64, arg: float });
                                f.blocks[home.index()].insts.insert(0, back);
                                words.push((home, f.results(back)[0]));
                                f.results(back)[0]
                            }
                        };
                        f.insts[user.index()].map_args(|a| if a == word { back } else { a });
                    }
                    changed = true;
                }
                _ => {}
            }
        }
    }
    f.resolve_aliases();
    changed
}

/// Have the lower bits of a word whose upper ones are the most they can be ([`Function::top`]) come from a
/// sum, where a branch has found that.
fn pointers(f: &mut Function, cfg: &Cfg, uses: &Uses) -> bool {
    let Some((by, top)) = f.top else { return false };
    let least = top << by;
    // The blocks that such branches lead to, the ones around others first.
    let mut known: FastMap<Value, Vec<Block>> = FastMap::default();
    for &b in &cfg.rpo {
        let Some(InstData::Brif { cond, then, else_, .. }) = f.terminator(b).map(|t| f.inst(t)) else { continue };
        let Some(&InstData::IntCmp { cc, args: [w, k] }) = made(f, *cond).map(|i| f.inst(i)) else { continue };
        let on = match cc {
            IntCC::Uge => then.block,
            IntCC::Ult => else_.block,
            _ => continue,
        };
        if const_of(f, k) == Some(least) && then.block != else_.block && cfg.preds[on.index()] == [b] {
            known.entry(w).or_default().push(on);
        }
    }
    if known.is_empty() {
        return false;
    }
    let mut constants = Constants::default();
    let mut changed = false;
    for &b in &cfg.rpo {
        for i in f.blocks[b.index()].insts.clone() {
            let InstData::Binary { op: BinaryOp::Band, args: [w, m] } = *f.inst(i) else { continue };
            let Some(at) = known.get(&w).filter(|_| const_of(f, m) == Some((1 << by) - 1)) else { continue };
            let around = |b: Block| at.iter().copied().find(|&s| cfg.dominates(s, b));
            let sum = |f: &mut Function, constants: &mut Constants| {
                let past = constants.get(f, Type::I64, least.wrapping_neg());
                InstData::Binary { op: BinaryOp::Iadd, args: [w, past] }
            };
            if around(b).is_some() {
                f.insts[i.index()] = sum(f, &mut constants);
                changed = true;
                continue;
            }
            let was = f.results(i)[0];
            let mut sums: Vec<(Block, Value)> = Vec::new();
            for &(user, home) in uses.of(was).iter() {
                let Some(s) = around(home) else { continue };
                let to = match sums.iter().find(|x| x.0 == s) {
                    Some(x) => x.1,
                    None => {
                        let data = sum(f, &mut constants);
                        let new = f.make_inst(data);
                        f.blocks[s.index()].insts.insert(0, new);
                        sums.push((s, f.results(new)[0]));
                        f.results(new)[0]
                    }
                };
                f.insts[user.index()].map_args(|a| if a == was { to } else { a });
                changed = true;
            }
        }
    }
    constants.insert(f);
    changed
}

/// Whether the user `i` of a test makes no more of it than a way to go, or a choice.
fn takes(f: &Function, uses: &Uses, (i, b): (Inst, Block), test: Value, deep: usize) -> bool {
    match *f.inst(i) {
        InstData::Brif { cond, .. } | InstData::TrapIf { cond, .. } => cond == test,
        InstData::Select { cond, if_true, if_false } => cond == test && if_true != test && if_false != test,
        InstData::Binary { op: op @ (BinaryOp::Band | BinaryOp::Bor), args: [x, y] } if deep > 0 && x != y => {
            let all = f.results(i)[0];
            let Some(&(next, home)) = uses.of(all).single() else { return false };
            let same = match *f.inst(next) {
                InstData::Brif { .. } => true,
                InstData::Binary { op: of, .. } => of == op,
                _ => false,
            };
            home == b && same && is_truth(f, all, DEEP) && takes(f, uses, (next, home), all, deep - 1)
        }
        _ => false,
    }
}

/// Make the tests of values with constants, and of whether they are numbers, where branches and choices take
/// them.
fn tests(f: &mut Function, cfg: &Cfg, uses: &Uses) -> bool {
    let mut changed = false;
    let mut original = Vec::new();
    for &b in cfg.rpo.iter().rev() {
        original.clear();
        original.extend_from_slice(&f.blocks[b.index()].insts);
        for &i in original.iter().rev() {
            let (InstData::IntCmp { args, .. } | InstData::FloatCmp { args, .. }) = *f.inst(i) else { continue };
            let was = f.results(i)[0];
            let users = uses.of(was);
            if users.is_empty() || users.single().is_some_and(|u| u.1 == b)
                || args[0] != args[1] && args.iter().all(|&a| const_of(f, a).is_none())
            {
                continue;
            }
            if !users.iter().all(|&u| takes(f, uses, u, was, DEEP)) {
                continue;
            }
            for &(user, home) in users.iter() {
                let data = f.inst(i).clone();
                let new = f.make_inst(data);
                let to = f.results(new)[0];
                let list = &mut f.blocks[home.index()].insts;
                let at = list.iter().position(|&x| x == user).expect("a user in its block");
                list.insert(at, new);
                f.insts[user.index()].map_args(|a| if a == was { to } else { a });
            }
            changed = true;
        }
    }
    changed
}

/// Have rare code and the code behind a loop compute what a number that counts was, or will be, from the one of both that the loop
/// needs there itself: one register serves them then.
fn counters(f: &mut Function, cfg: &Cfg, uses: &Uses, depth: &[u32]) -> bool {
    let rare = |f: &Function, b: Block| f.blocks[b.index()].cold;
    let mut changed = false;
    for &h in &cfg.rpo {
        let latches: Vec<(Block, Inst)> = cfg.preds[h.index()]
            .iter()
            .filter(|&&p| cfg.dominates(h, p) && !rare(f, p))
            .filter_map(|&p| Some((p, f.terminator(p)?)))
            .collect();
        if latches.is_empty() || rare(f, h) {
            continue;
        }
        let away = |f: &Function, b: Block| rare(f, b) || depth[b.index()] < depth[h.index()];
        for (k, x) in f.blocks[h.index()].params.to_vec().into_iter().enumerate() {
            let passed = |t: Inst| f.inst(t).successors().iter().find(|c| c.block == h).map(|c| c.args[k]);
            let Some(next) = passed(latches[0].1).filter(|&n| n != x && latches.iter().all(|l| passed(l.1) == Some(n))) else { continue };
            let Some(i) = made(f, next) else { continue };
            let InstData::Binary { op: op @ (BinaryOp::Iadd | BinaryOp::Isub), args: [from, by] } = *f.inst(i) else { continue };
            if from != x || const_of(f, by).is_none() {
                continue;
            }
            // The increment uses x. An earlier rewrite may have made a
            // fresh increment since the snapshot, in which case locate it.
            let home = uses.of(x).iter().find_map(|&(user, b)| (user == i).then_some(b));
            let Some(home) = home.or_else(|| cfg.rpo.iter().copied().find(|b| f.blocks[b.index()].insts.contains(&i))) else { continue };
            let last = uses.of(next).iter().all(|u| away(f, u.1) || latches.iter().any(|l| l.1 == u.0));
            let (old, data) = if last {
                (next, f.inst(i).clone())
            } else {
                let at = f.blocks[home.index()].insts.iter().position(|&j| j == i);
                let before = |u: &(Inst, Block)| {
                    if u.1 == home { f.blocks[home.index()].insts.iter().position(|&j| j == u.0) <= at } else { cfg.dominates(u.1, home) }
                };
                if !uses.of(x).iter().all(|u| away(f, u.1) || before(u)) {
                    continue;
                }
                let back = if op == BinaryOp::Iadd { BinaryOp::Isub } else { BinaryOp::Iadd };
                (x, InstData::Binary { op: back, args: [next, by] })
            };
            let mut new: Vec<(Block, Value)> = Vec::new();
            for &(user, b) in uses.of(old).iter() {
                if !away(f, b) || b == home || !cfg.dominates(home, b) {
                    continue;
                }
                let to = match new.iter().find(|n| n.0 == b) {
                    Some(n) => n.1,
                    None => {
                        let j = f.make_inst(data.clone());
                        f.blocks[b.index()].insts.insert(0, j);
                        new.push((b, f.results(j)[0]));
                        f.results(j)[0]
                    }
                };
                f.insts[user.index()].map_args(|a| if a == old { to } else { a });
                changed = true;
            }
        }
    }
    changed
}

/// Move what is made of a value and a constant to the block with all its uses, and to the end of its own
/// when only the branch there takes it.
fn parts(f: &mut Function, cfg: &Cfg, uses: &Uses, depth: &[u32]) -> bool {
    use BinaryOp::*;
    let mut changed = false;
    // Where those that were moved are now.
    let mut moved: FastMap<Inst, Block> = FastMap::default();
    let mut original = Vec::new();
    for &b in cfg.rpo.iter().rev() {
        original.clear();
        original.extend_from_slice(&f.blocks[b.index()].insts);
        for &i in original.iter().rev() {
            let InstData::Binary { op: Band | Bor | Bxor | Iadd | Isub | Ishl | Ushr | Sshr, args: [_, k] } = *f.inst(i) else { continue };
            if const_of(f, k).is_none() {
                continue;
            }
            let users = uses.of(f.results(i)[0]);
            let home = |u: &(Inst, Block)| moved.get(&u.0).copied().unwrap_or(u.1);
            let Some(to) = users.iter().next().map(home).filter(|&to| users.iter().all(|u| home(u) == to)) else { continue };
            if depth[to.index()] > depth[b.index()] {
                continue;
            }
            if to == b {
                // The next one of a number that counts comes last: until then the one before has its register.
                let list = &mut f.blocks[b.index()].insts;
                let end = list.len() - 1;
                if users.iter().all(|u| u.0 == list[end]) {
                    let at = list.iter().position(|&x| x == i).expect("an instruction in its block");
                    list[at..end].rotate_left(1);
                }
                continue;
            }
            f.blocks[b.index()].insts.retain(|&x| x != i);
            let list = &mut f.blocks[to.index()].insts;
            let at = list.iter().position(|x| users.iter().any(|u| u.0 == *x)).expect("a user in its block");
            list.insert(at, i);
            moved.insert(i, to);
            changed = true;
        }
    }
    changed
}
