//! Loop versioning: an innermost loop gets a fast copy that assumes its loop-invariant guards
//! hold, entered through a dispatcher that checks them once.
//!
//! # The fast copy
//!
//! The analysis looks at the loop with its rarely executed blocks set aside: blocks marked
//! cold, those only cold blocks reach, and those that only lead to cold blocks. Memory the
//! remaining (hot) blocks never write is *protected* (a store of a known class writes only its
//! bytes off its own address value, so a load of the same class from that value at a disjoint
//! offset stays protected). A cold block that may write memory a load of the hot ones needs
//! protected, or passes a value of its own back to the hot ones, is *cut*: the fast copy branches to
//! the original block instead (a slow path calling into the runtime may write anything), finishing
//! the iteration in the original loop. The other cold blocks are copied as they are. A load with an invariant address of protected memory is
//! then invariant in the fast copy, and so is everything pure computed from invariant values.
//!
//! The header's parameters are assumed invariant (each entering the fast copy holds the value
//! it had on entry) until shown otherwise, optimistically: a `brif` on an invariant condition
//! with one side staying in the hot part of the loop and the other leaving it (an exit, a cold
//! or cut block) is folded to the hot side, and a parameter whose latch arguments are not
//! itself under those folds is not invariant. That covers the front end's lazily filled caches
//! (`if cache == 0 { cache = fill() }` on a cold path) as well as guards on loaded values. The
//! parameters of the headers of loops inside are treated the same way: one stands for the value
//! it enters its loop with until a latch of that loop passes back another. A parameter where
//! different unchanging values meet does not change either when unchanging branches decide by
//! which way its block is reached (the ways of an inline cache): the dispatcher picks its value.
//!
//! # The dispatcher
//!
//! A new block `P'` takes the header's parameters, computes the invariant instructions the fast
//! copy uses (in loop order, so each load follows the guards that protected it in the loop) and
//! checks every folded condition; any failure jumps to the original header, otherwise it enters
//! the fast copy's header. The original loop's entries go to `P'`, and so do its latches once
//! it has run a number of iterations: after a cut block the original loop goes on for some before it
//! tries the fast copy again, so a cut taken on every iteration costs a dispatch now and then, not
//! one each time. After a failed dispatch it goes on for several times as many as last time.
//!
//! Blocks that run in some iterations only, by a condition that varies, form regions: blocks that
//! all run when one of them does. What is folded there is no reason to stay out of the fast copy.
//! The dispatcher finds whether all of a region's conditions hold, one after the other, and gives
//! one flag, which the fast copy tests where it enters the region: it goes on in the original loop
//! when they do not.
//!
//! A loop that may be left for good at the start of any iteration ([`BlockData::leaves`]) and has
//! no cut block to go on from needs no original: when a check fails, the dispatcher goes to a copy
//! of what leaves the loop, for the values it was entered with. Nothing leads into the middle of an
//! iteration of the original then, so what is folded in a region that not every iteration runs
//! stays there, as a test of what the dispatcher computed. When what a check failed for leads to a
//! call that only brings memory up to date ([`CallEffects::early`]), the dispatcher makes that call
//! before it leaves: the check holds the next time.
//!
//! A hoisted load must not fault where the loop would not have run it: it is `notrap`, or its
//! block runs on the first iteration however the fast copy is left — it dominates every latch
//! and every block that exits or is cut (folded edges are gone) — or the dispatcher checks the
//! branches that lead to it from the header (the exit test, say), computing their variant
//! conditions from the header's parameters and the memory the first iteration would read, when
//! nothing on the way writes any. Nothing that may trap or not return precedes it in its block
//! or on the way (the rule of `licm`).
//!
//! A `stable` load (see `MemFlags`) needs only the invariant conditions leading to it (see `told`):
//! it is hoisted from any block that no unfolded branch on an invariant condition decides, and
//! runs under those that do name what decides its block. A block
//! such a branch does decide runs on every iteration or on none, so the dispatcher requires
//! its folded conditions only when the branch goes its way. What a region's loads depend on besides
//! are the conditions folded in it so far, and in those around it: they run under those.
//!
//! # Nests
//!
//! A loop with others inside comes before them when its fast copy never has to go on in the original
//! from within one of those, but for loops of few iterations: what does not change in all of the nest is checked once then, and only
//! what is left in the copy is looked at again for the loops inside. The other way around each loop
//! would have both its versions, and the dispatcher between them, in both versions of the one around
//! it. Those that cannot be done so come after the loops inside.
//!
//! ValueList of the original loop reaching code both copies now reach (the exits, and the blocks
//! the cut edges enter) get block parameters merging the two definitions.

use crate::cfg::{rare_in_loop, Cfg, Loop};
use crate::ir::*;
use crate::licm::may_not_continue;
use crate::opt::memory::{address, base_offset, cell_address, disjoint};
use crate::told::{add_incoming, Found, Incoming, Told, Ways, When, MAX_WAYS};
pub(crate) use crate::told::Way;
use lumen_common::fasthash::FastMap;

/// Loops above this many instructions outside rarely executed blocks are not copied.
const MAX_LOOP_INSTS: usize = 8000;

/// Iterations the original loop runs after a cut block before it returns to the dispatcher. That
/// takes about what the fast copy saves in one of them, in one with a loop inside much less.
const STAY: i64 = 2;

/// The same after a failed dispatch, at most.
const FAIL_STAY: i64 = 128;

/// How many times as long as before it runs when that fails again.
const LONGER: i64 = 4;

/// Blocks between a branch and where its ways meet again that are looked at, at most.
const MAX_BETWEEN: usize = 32;

/// Instructions a loop may have for each one that the fast copy does without.
const SIZE_PER_GAIN: usize = 20;

/// Version at most this many loops per function.
const MAX_LOOPS: usize = 16;

/// Copies stop once the function has grown to this many times its instructions (outside rarely
/// executed blocks) before the first round, plus [`GROWTH_SLACK`]: a loop copied around copies of
/// the loops inside it doubles them again, so nests grow with the power of their depth. More than
/// [`GROWTH_MOST`] are not worth what compiling them takes.
const GROWTH: usize = 5;
const GROWTH_SLACK: usize = 2000;
const GROWTH_MOST: usize = 4000;

/// The instructions of the blocks in the layout.
pub(crate) fn live_insts(func: &Function) -> usize {
    func.layout.iter().map(|b| func.blocks[b.index()].insts.len()).sum()
}

/// What [`version_loops_cached`] lets a function of `insts` instructions grow to.
pub(crate) fn growth_limit(insts: usize, brief: bool) -> usize {
    let extra = (insts * (GROWTH - 2) / 2).min(GROWTH_MOST) + GROWTH_SLACK;
    // A speculative copy pays for register allocation and emission on every
    // replacement. Bound the total new instructions across all loop nests,
    // leaving room for the innermost loops even in a small function.
    insts + if brief { extra / 4 } else { extra }
}

#[test]
fn speculative_growth_is_bounded_even_across_nested_versions() {
    for size in [1, 200, 400, 800, 4_000, 32_000] {
        let normal = growth_limit(size, false);
        let speculative = growth_limit(size, true);
        assert!(speculative > size && speculative < normal);
        assert!(speculative <= size + (GROWTH_MOST + GROWTH_SLACK) / 4);
        assert_eq!(normal - size, (size * (GROWTH - 2) / 2).min(GROWTH_MOST) + GROWTH_SLACK);
    }
}

struct Plan {
    /// The fast copy's blocks (reachable once the folds apply, not cut), in loop order.
    order: Vec<Block>,
    fast: Vec<bool>,
    /// ValueList computed once in the dispatcher.
    inv: Vec<bool>,
    /// Instructions copied to the dispatcher.
    hoist: Vec<bool>,
    /// The successor slot a folded terminator keeps, by block.
    fold: Vec<Option<usize>>,
    /// The successor slot the dispatcher requires of a block's variant `brif` (the path a
    /// hoisted load needs the first iteration to take), by block.
    guard: Vec<Option<usize>>,
    /// Variant instructions the dispatcher computes for those conditions.
    replay: Vec<bool>,
    /// For an invariant block parameter of a non-header block: the value it always equals.
    rep: FastMap<Value, Value>,
    /// By block: what the unfolded branches that the fast copy takes to reach it tell of invariant
    /// conditions. The dispatcher requires what `fold` or `guard` say of it only under them.
    when: Vec<When>,
    /// For an invariant block parameter that invariant branches choose the value of.
    pick: FastMap<Value, Vec<(Way, Value)>>,
    /// By block: whether what `fold` says of it only decides whether its region is entered.
    soft: Vec<bool>,
    /// By block: the last such block on every way to it.
    under: Vec<Option<Block>>,
    /// By block that a region is entered at: the last such block of the region.
    gate: Vec<Option<Block>>,
    /// Where the dispatcher goes when it does not let the fast copy run; none for the original loop.
    way_out: Option<WayOut>,
}

impl Plan {
    /// Whether the fast copy goes on in the original from within a loop inside `lp` that may still have
    /// much to do.
    fn leaves_inner(&self, func: &Function, lp: &Loop, loops: &[Loop]) -> bool {
        let mut within = vec![false; func.blocks.len()];
        let long = |l: &&Loop| l.header != lp.header && !func.blocks[l.header.index()].few_trips && lp.blocks.contains(&l.header);
        for l in loops.iter().filter(long) {
            l.blocks.iter().for_each(|b| within[b.index()] = true);
        }
        let mut in_loop = vec![false; func.blocks.len()];
        lp.blocks.iter().for_each(|b| in_loop[b.index()] = true);
        self.order.iter().filter(|b| within[b.index()]).any(|&b| {
            let t = func.terminator(b).expect("a loop block ends in a branch");
            let kept = |s: usize| self.fold[b.index()].is_none_or(|f| f == s);
            func.inst(t).successors().iter().enumerate().any(|(s, c)| kept(s) && in_loop[c.block.index()] && !self.fast[c.block.index()])
        })
    }
}

/// The blocks that leave a loop for good ([`BlockData::leaves`]), when they can run right before it
/// as well.
struct WayOut {
    /// To the end of the function, the one that is entered first.
    blocks: Vec<Block>,
    /// The parameters of the blocks between the loop's header and those, and of the first of those,
    /// with their values there.
    args: Vec<(Value, Value)>,
    /// What is computed from the parameters of the loop's header before that, operands first.
    before: Vec<Inst>,
}

/// Blocks of a [`WayOut`], at most.
const MAX_LEAVING: usize = 6;

impl WayOut {
    fn of(func: &Function, cfg: &Cfg, in_loop: &[bool], h: Block, inst_block: &[Block]) -> Option<WayOut> {
        let first = func.blocks[h.index()].leaves.filter(|&b| cfg.is_reachable(b) && !in_loop[b.index()])?;
        let writes = |&i: &Inst| matches!(func.inst(i), InstData::Store { .. }) || may_not_continue(func.inst(i));
        if func.blocks[h.index()].insts.iter().any(writes) {
            return None;
        }
        // The way there. (Other copies of the loop may go to the same blocks.)
        let mut args: Vec<(Value, Value)> = Vec::new();
        let mut to = first;
        for _ in 0..MAX_HOPS {
            let mut from = cfg.preds[to.index()].iter().filter(|&&p| cfg.dominates(h, p));
            let p = match (&cfg.preds[to.index()], from.next(), from.next()) {
                (&[p], ..) | (_, Some(&p), None) => p,
                _ => return None,
            };
            let ways = func.inst(func.terminator(p)?).successors();
            let mut ways = ways.iter().filter(|c| c.block == to);
            let (Some(way), None) = (ways.next(), ways.next()) else { return None };
            args.extend(func.blocks[to.index()].params.iter().copied().zip(way.args.iter().map(|&a| func.resolve(a))));
            to = p;
            if p == h {
                break;
            }
        }
        if to != h {
            return None;
        }
        // (Those closer to the header first.)
        args.reverse();
        let mut blocks = vec![first];
        let mut at = 0;
        while at < blocks.len() {
            let b = blocks[at];
            for c in func.inst(func.terminator(b)?).successors() {
                if in_loop[c.block.index()] || cfg.rpo_index[c.block.index()] <= cfg.rpo_index[b.index()] {
                    return None;
                }
                if !blocks.contains(&c.block) {
                    blocks.push(c.block);
                }
            }
            at += 1;
            if blocks.len() > MAX_LEAVING {
                return None;
            }
        }
        let mut before: Vec<Inst> = Vec::new();
        // (ValueList, and instructions behind their operands.)
        let mut work: Vec<Result<Value, Inst>> = Vec::new();
        for &i in blocks.iter().flat_map(|b| &func.blocks[b.index()].insts) {
            func.inst(i).for_each_arg(|a| work.push(Ok(func.resolve(a))));
        }
        while let Some(next) = work.pop() {
            let v = match next {
                Ok(v) => v,
                Err(i) => {
                    if !before.contains(&i) {
                        before.push(i);
                    }
                    continue;
                }
            };
            let d = def_block(func, inst_block, v)?;
            if d != h && cfg.dominates(d, h) || blocks.contains(&d) && !args.iter().any(|a| a.0 == v) {
                continue;
            }
            match func.values[v.index()].def {
                ValueDef::Param(..) if d == h => {}
                ValueDef::Param(..) => work.push(Ok(args.iter().find(|a| a.0 == v)?.1)),
                ValueDef::Result(i, _) if before.contains(&i) => {}
                ValueDef::Result(i, _) if func.inst(i).is_pure() && work.len() < MAX_LOOP_INSTS => {
                    work.push(Err(i));
                    func.inst(i).for_each_arg(|a| work.push(Ok(func.resolve(a))));
                }
                _ => return None,
            }
        }
        Some(WayOut { blocks, args, before })
    }

    /// Copy the blocks, `now` in place of the parameters of the loop's header: the first is `to`.
    /// The others are returned.
    fn copy(&self, func: &mut Function, to: Block, mut now: FastMap<Value, Value>) -> Vec<Block> {
        let known = |now: &mut FastMap<Value, Value>| {
            for &(p, a) in &self.args {
                let v = now.get(&a).copied().unwrap_or(a);
                now.insert(p, v);
            }
        };
        known(&mut now);
        let more: Vec<Block> = self.blocks[1..].iter().map(|_| func.create_block()).collect();
        let place = |b: Block| self.blocks.iter().position(|&x| x == b).map(|k| if k == 0 { to } else { more[k - 1] });
        fn copy(func: &mut Function, i: Inst, at: Block, now: &mut FastMap<Value, Value>, place: &dyn Fn(Block) -> Option<Block>) {
            let mut data = func.inst(i).clone();
            data.map_args(|a| {
                let a = func.resolve(a);
                now.get(&a).copied().unwrap_or(a)
            });
            data.for_each_successor_mut(|c| c.block = place(c.block).expect("a block on the way out"));
            let ni = func.make_inst(data);
            func.copy_inst_meta(i, ni);
            func.blocks[at.index()].insts.push(ni);
            now.extend(func.results(i).to_vec().into_iter().zip(func.results(ni).to_vec()));
        }
        for &i in &self.before {
            copy(func, i, to, &mut now, &place);
            known(&mut now);
        }
        for (k, &b) in self.blocks.iter().enumerate() {
            let at = place(b).expect("a block on the way out");
            func.blocks[at.index()].cold = true;
            for p in func.blocks[b.index()].params.clone().into_iter().filter(|_| k != 0) {
                let ty = func.value_type(p);
                let v = func.append_block_param(at, ty);
                now.insert(p, v);
            }
        }
        for &b in &self.blocks {
            let at = place(b).expect("a block on the way out");
            for i in func.blocks[b.index()].insts.clone() {
                copy(func, i, at, &mut now, &place);
            }
        }
        more
    }
}

/// The fast copy's blocks by the ones they always run with, by position in loop order.
struct Regions {
    /// The first block of the region a block is in.
    entry: Vec<usize>,
    /// By first block: the region runs in every iteration that the fast copy finishes, or branches
    /// that do not change decide whether it does. The dispatcher requires what is folded in it.
    required: Vec<bool>,
}

/// The regions of the fast copy `order` (dominators `idom`, ways in `fpred`, `fold`, positions
/// `pos`). `ends`: positions of its latches. `again`: whether an edge starts a loop inside again.
/// `steady`: whether a block ends in an unfolded branch that does not change. A block in a loop
/// inside that all its iterations run counts as running whenever that loop is come to.
#[allow(clippy::too_many_arguments)]
fn regions(
    func: &Function, order: &[Block], pos: &[usize], idom: &[usize], fpred: &Incoming, fold: &[Option<usize>], h: Block,
    ends: &[usize], again: &dyn Fn(Block, Block) -> bool, steady: &dyn Fn(Block) -> bool,
) -> Regions {
    let n = order.len();
    let one = || Regions { entry: vec![0; n], required: vec![true; n] };
    let mut always = vec![false; n];
    let mut x = ends.iter().copied().reduce(|a, b| meet(idom, a, b)).unwrap_or(0);
    while !std::mem::replace(&mut always[x], true) {
        x = idom[x];
    }
    if (0..n).all(|k| always[k] || fold[order[k].index()].is_none()) {
        return one();
    }
    // Where each block goes: positions, `n` for the header, and whether that starts a loop inside
    // again.
    let mut edges: Vec<(usize, bool)> = Vec::with_capacity(2 * n);
    let mut first: Vec<usize> = Vec::with_capacity(n + 1);
    for &b in order {
        first.push(edges.len());
        let t = func.terminator(b).expect("a loop block ends in a branch");
        for (s, c) in func.inst(t).successors().iter().enumerate() {
            let to = pos[c.block.index()];
            if fold[b.index()].is_some_and(|f| f != s) || to == usize::MAX {
                continue;
            }
            edges.push(if c.block == h { (n, false) } else { (to, again(b, c.block)) });
        }
    }
    first.push(edges.len());
    let out_of = |k: usize| &edges[first[k]..first[k + 1]];
    let mut starts: Vec<Vec<usize>> = vec![Vec::new(); n];
    for k in 0..n {
        for &(to, _) in out_of(k).iter().filter(|e| e.1) {
            starts[to].push(k);
        }
    }
    // The loops inside, by header: their blocks and where they go on to.
    struct Inner {
        has: Vec<bool>,
        exits: Vec<usize>,
    }
    let mut inner_at = vec![usize::MAX; n];
    let mut inside: Vec<Inner> = Vec::new();
    // The headers of the loops a block is in.
    let mut within: Vec<Vec<usize>> = vec![Vec::new(); n];
    // The last one whose exits have the position.
    let mut listed = vec![usize::MAX; n + 1];
    for x in 0..n {
        if starts[x].is_empty() {
            continue;
        }
        let mut has = vec![false; n];
        has[x] = true;
        let mut work = starts[x].clone();
        while let Some(k) = work.pop() {
            if !std::mem::replace(&mut has[k], true) {
                work.extend(fpred[k].iter().map(|&(p, _)| p));
                work.extend_from_slice(&starts[k]);
            }
        }
        let mut exits: Vec<usize> = Vec::new();
        for j in (0..n).rev().filter(|&j| has[j]) {
            within[j].push(x);
            for &(p, _) in out_of(j).iter().rev() {
                if (p == n || !has[p]) && std::mem::replace(&mut listed[p], x) != x {
                    exits.push(p);
                }
            }
        }
        exits.reverse();
        inner_at[x] = inside.len();
        inside.push(Inner { has, exits });
    }
    // Where each block goes on to, `n` for the end of the iteration. A loop inside goes on behind
    // it from its last blocks, and leaves from others only where they do nothing else.
    let mut next: Vec<Vec<usize>> = Vec::with_capacity(n);
    for k in 0..n {
        let mut to: Vec<usize> = Vec::new();
        for &(p, back) in out_of(k) {
            if back {
                to.extend_from_slice(&inside[inner_at[p]].exits);
            } else {
                to.push(p);
            }
        }
        let leaves = |to: usize| {
            within[k].iter().any(|&x| !out_of(k).contains(&(x, true)) && (to == n || !inside[inner_at[x]].has[to]))
        };
        let stay: Vec<usize> = to.iter().copied().filter(|&p| !leaves(p)).collect();
        next.push(if stay.is_empty() { to } else { stay });
    }
    // Post-dominators, over the blocks that come to the end.
    let mut post: Vec<usize> = vec![usize::MAX; n + 1];
    let mut depth = vec![0u32; n + 1];
    post[n] = n;
    let mut state = vec![0u8; n];
    let mut work = vec![0usize];
    while let Some(&k) = work.last() {
        if state[k] == 0 {
            state[k] = 1;
            work.extend(next[k].iter().copied().filter(|&p| p != n && state[p] == 0));
            continue;
        }
        work.pop();
        if std::mem::replace(&mut state[k], 2) == 2 {
            continue;
        }
        let mut at = usize::MAX;
        for &p in &next[k] {
            if post[p] == usize::MAX {
                continue;
            }
            let (mut a, mut b) = (if at == usize::MAX { p } else { at }, p);
            while a != b {
                if depth[a] >= depth[b] { a = post[a] } else { b = post[b] }
            }
            at = a;
        }
        if at != usize::MAX {
            post[k] = at;
            depth[k] = depth[at] + 1;
        }
    }
    let mut out = one();
    for k in 1..n {
        let d = idom[k];
        let mut x = d;
        while post[x] != usize::MAX && depth[x] > depth[k] {
            x = post[x];
        }
        if x == k && post[k] != usize::MAX {
            out.entry[k] = out.entry[d];
            continue;
        }
        out.entry[k] = k;
        out.required[k] = matches!(fpred[k], [(p, _)] if out.required[out.entry[p]] && steady(order[p]));
    }
    out
}

/// Whether some condition chooses differently in `a` and `b`.
fn apart(a: &Way, b: &Way) -> bool {
    a.iter().any(|&(d, s)| b.iter().any(|&(e, t)| d == e && s != t))
}

/// Version the innermost loops worth it; whether the function changed.
pub fn version_loops(func: &mut Function) -> bool {
    let limit = growth_limit(live_insts(func), false);
    version_loops_cached(func, &mut None, &mut Vec::new(), limit)
}

/// A fast copy and the way past it: from anywhere on the way into the loop at `header`, control
/// may go to `fail` (with the arguments the dispatcher's edges give it) instead.
#[derive(Clone, Copy)]
pub(crate) struct Fast {
    pub header: Block,
    pub fail: Block,
    /// The original loop's header.
    pub slow: Block,
}

/// [`version_loops`] over `cfg_slot` when present (it must describe `func`); afterwards it
/// describes `func` or is `None`. The copies made are added to `copies`; the loops `copies` were
/// made of already are left alone. No copy takes the function past `limit` instructions.
pub(crate) fn version_loops_cached(func: &mut Function, cfg_slot: &mut Option<Cfg>, copies: &mut Vec<Fast>, limit: usize) -> bool {
    if func.layout.is_empty() {
        return false;
    }
    func.resolve_aliases();
    let mut done: Vec<bool> = Vec::new();
    // By header: whether it was looked at before the loops inside.
    let mut tried: Vec<bool> = Vec::new();
    let mut versioned = 0;
    while versioned < MAX_LOOPS {
        let cfg = cfg_slot.take().unwrap_or_else(|| Cfg::new(func));
        let loops = cfg.natural_loops();
        if loops.is_empty() {
            *cfg_slot = Some(cfg);
            break;
        }
        let entry = func.entry();
        let mut header_of = vec![u32::MAX; func.blocks.len()];
        for (k, lp) in loops.iter().enumerate() {
            header_of[lp.header.index()] = k as u32;
        }
        tried.resize(func.blocks.len(), false);
        let mut looked: Vec<Block> = Vec::new();
        // The loops of a round share no block, so what is planned for one stays right whatever is
        // done to the others.
        let mut plans: Vec<(&Loop, Plan)> = Vec::new();
        let mut grown = live_insts(func);
        let places = std::cell::OnceCell::new();
        for lp in loops {
            let h = lp.header;
            let slow = |b: Block| copies.iter().any(|c| c.slow == b);
            let settled = |b: Block| {
                done.get(b.index()).copied().unwrap_or(false) || func.blocks[b.index()].few_trips || slow(b)
            };
            if h == entry || settled(h) {
                continue;
            }
            let open = |b: Block| header_of[b.index()] != u32::MAX && b != entry && !settled(b);
            let nest = lp.blocks[1..].iter().any(|&b| open(b));
            // Those around it are looked at first, and for good after what is inside.
            let first = |l: &Loop| l.header != h && open(l.header) && !tried[l.header.index()] && l.blocks.contains(&h);
            if nest && tried[h.index()] || loops.iter().any(first) {
                continue;
            }
            if nest {
                looked.push(h);
            }
            let cold = rare_in_loop(func, &cfg, lp);
            let size: usize = lp
                .blocks
                .iter()
                .filter(|b| !cold[b.index()])
                .map(|b| func.blocks[b.index()].insts.len())
                .sum();
            if size > MAX_LOOP_INSTS || grown + size > limit {
                continue;
            }
            let plan = plan(func, &cfg, lp, &cold, places.get_or_init(|| Places::of(func)));
            if nest && plan.as_ref().is_none_or(|p| p.leaves_inner(func, lp, loops)) {
                continue;
            }
            let Some(plan) = plan else {
                if done.len() <= h.index() {
                    done.resize(h.index() + 1, false);
                }
                done[h.index()] = true;
                continue;
            };
            grown += size;
            plans.push((lp, plan));
        }
        for h in &looked {
            tried[h.index()] = true;
        }
        if plans.is_empty() {
            *cfg_slot = Some(cfg);
            if looked.is_empty() {
                break;
            }
            continue;
        }
        // The original loops take counts, which are values of the loops for the repair.
        let counts: Vec<Option<[Value; 2]>> = plans
            .iter()
            .map(|(lp, plan)| plan.way_out.is_none().then(|| [(); 2].map(|_| func.append_block_param(lp.header, Type::I32))))
            .collect();
        let n_old = func.values.len();
        let first_new = func.blocks.len();
        let mut todo: Vec<(&Loop, Plan, Option<[Value; 2]>)> = plans.into_iter().zip(counts).map(|((lp, plan), c)| (lp, plan, c)).collect();
        versioned += todo.len();
        // The last ones first: a copy is made with its ways on to other loops as they are now.
        todo.sort_by_key(|(lp, ..)| std::cmp::Reverse(cfg.rpo_index[lp.header.index()]));
        let mut vmap: FastMap<Value, Value> = FastMap::default();
        let mut region: Vec<Block> = Vec::new();
        let mut inner: Vec<Block> = Vec::new();
        for (lp, plan, counts) in todo {
            let twin = apply(func, &cfg, lp, &plan, counts, first_new, copies, &mut vmap);
            region.extend(&lp.blocks);
            done.resize(func.blocks.len(), false);
            for &b in lp.blocks.iter().filter(|b| header_of[b.index()] != u32::MAX) {
                let before = std::mem::replace(&mut done[b.index()], true);
                if b != lp.header && !before {
                    inner.extend(twin.get(&b));
                }
            }
        }
        done[first_new..].fill(true);
        for b in inner {
            done[b.index()] = false;
        }
        // The repair needs the new dominators. It changes only values and edge arguments, so that
        // graph is kept for the next round.
        let updated = Cfg::new(func);
        repair(func, &updated, &region, &vmap, n_old);
        *cfg_slot = Some(updated);
    }
    versioned != 0
}

/// What some blocks write: calls by class; stores also by address, so a load of the same class at a
/// disjoint offset from the same base stays protected.
#[derive(Default)]
struct Writes {
    calls: AliasSet,
    stored: AliasSet,
    /// Class, address, first byte and the one past the last.
    stores: Vec<(AliasClass, Value, i64, i64)>,
}

impl Writes {
    fn record(&mut self, func: &Function, b: Block) {
        for &i in &func.blocks[b.index()].insts {
            let (class, addr, offset, bytes) = match *func.inst(i) {
                InstData::Store { kind, addr, offset, .. } if func.mem_flags(i).class.is_known() => {
                    (func.mem_flags(i).class, func.resolve(addr), offset, kind.bytes())
                }
                _ => match func.call_writes_at(i) {
                    Some((rest, (c, addr, offset, bytes))) if c.is_known() => {
                        self.calls = self.calls.union(rest);
                        (c, addr, offset, bytes)
                    }
                    _ => {
                        self.calls = self.calls.union(func.writes(i));
                        continue;
                    }
                },
            };
            self.stored = self.stored.with(class);
            let lo = offset as i64;
            self.stores.push((class, addr, lo, lo + bytes as i64));
        }
    }

    fn add(&mut self, other: Writes) {
        self.calls = self.calls.union(other.calls);
        self.stored = self.stored.union(other.stored);
        self.stores.extend(other.stores);
    }

    /// Whether `i` is a load of a known class whose memory none of the writes touches. Bases are
    /// compared through `rep`: block parameters that hold one value on the hot path (a pointer
    /// merged with its reload on a cold path) stand for that value.
    fn spare(&self, func: &Function, i: Inst, rep: &FastMap<Value, Value>) -> bool {
        let c = func.mem_flags(i).class;
        let InstData::Load { kind, addr, offset } = *func.inst(i) else {
            return false;
        };
        if !c.is_known() || self.calls.may_touch(c) {
            return false;
        }
        // No address arithmetic is needed if none of the stores can alias.
        if !self.stored.may_touch(c) {
            return true;
        }
        let canon = |v: Value| {
            let (mut b, mut d) = base_offset(func, v);
            for _ in 0..4 {
                let Some(&r) = rep.get(&b) else { break };
                let (b2, d2) = base_offset(func, r);
                b = b2;
                d = d.wrapping_add(d2);
            }
            (b, d)
        };
        let (a, lo) = cell_address(addr, offset as i64, canon(addr), func.cell(c));
        self.stores.iter().all(|&(sc, sa, slo, shi)| {
            if !sc.may_alias(c) {
                return true;
            }
            // A store into a cell (a tagged value) clobbers the whole cell.
            let g = func.cell(sc);
            let (sb, start) = cell_address(sa, slo, canon(sa), g);
            sb == a && disjoint(func.value_type(a), start, (shi - slo) as u32, g, lo, kind.bytes())
        })
    }
}

#[test]
fn recorded_stores_keep_parent_aliases_and_distinguish_sibling_fields() {
    let a = AliasClass(32);
    let b = AliasClass(AliasClass::LAST);
    for write in [AliasClass::HEAP, AliasClass::FIELDS, AliasClass::BYTES, a, b] {
        for read in [AliasClass::HEAP, AliasClass::FIELDS, AliasClass::BYTES, a, b] {
            let mut f = Function::new("loop-stores", Signature::new(vec![Type::I64], vec![Type::I64]));
            let mut builder = crate::FunctionBuilder::new(&mut f);
            let block = builder.create_entry_block();
            let base = builder.block_params(block)[0];
            builder.store_with(MemKind::I64, base, base, 0, MemFlags::new(write));
            let out = builder.load_with(MemKind::I64, base, 0, MemFlags::new(read));
            builder.ret(&[out]);
            builder.finish();
            let ValueDef::Result(load, _) = f.values[out.index()].def else { unreachable!() };
            let mut own = Writes::default();
            own.record(&f, block);
            let mut all = Writes::default();
            all.add(own);
            assert_eq!(all.spare(&f, load, &FastMap::default()), !write.may_alias(read));
        }
    }
}

/// In which part of the iterations each block of a fast copy runs, by the odds of the branches it keeps: `ways`
/// has the position in `order` and the successor slot of those that lead to each block. What is in a loop inside
/// counts once.
fn shares(func: &Function, order: &[Block], ways: &Incoming) -> Vec<f32> {
    let mut kept = vec![[false; 2]; order.len()];
    for &(p, slot) in ways.items().iter().filter(|w| w.1 < 2) {
        kept[p][slot] = true;
    }
    let mut runs = vec![1.0f32; order.len()];
    for k in 1..order.len() {
        runs[k] = ways[k]
            .iter()
            .map(|&(p, slot)| {
                let t = func.terminator(order[p]).expect("a loop block ends in a branch");
                let part = match func.inst(t) {
                    InstData::Brif { odds, .. } if kept[p] == [true; 2] => {
                        let then = if odds.0 == 0 { 0.5 } else { f32::from(odds.0) / 256.0 };
                        if slot == 0 { then } else { 1.0 - then }
                    }
                    InstData::Brif { .. } | InstData::Jump { .. } => 1.0,
                    data => 1.0 / data.successors().len() as f32,
                };
                runs[p] * part
            })
            .sum::<f32>()
            .min(1.0);
    }
    runs
}

/// The nearest common dominator of two positions (`idom` points to smaller positions).
fn meet(idom: &[usize], mut x: usize, mut y: usize) -> usize {
    while x != y {
        while x > y {
            x = idom[x];
        }
        while y > x {
            y = idom[y];
        }
    }
    x
}

fn brif_cond(func: &Function, b: Block) -> Value {
    let t = func.terminator(b).expect("a loop block ends in a branch");
    let InstData::Brif { cond, .. } = *func.inst(t) else {
        unreachable!("only a brif is folded or guarded")
    };
    func.resolve(cond)
}

/// Whether the dispatcher can compute `v` from the header's parameters: pure instructions
/// (collected in `replay`) over them, invariant values (`roots`) and values from outside.
fn collect(
    func: &Function,
    in_loop_val: &dyn Fn(Value) -> bool,
    inv: &[bool],
    h: Block,
    v: Value,
    loads: bool,
    replay: &mut Vec<Inst>,
    roots: &mut Vec<Value>,
) -> bool {
    let v = func.resolve(v);
    if !in_loop_val(v) {
        return true;
    }
    if inv[v.index()] {
        roots.push(v);
        return true;
    }
    match func.values[v.index()].def {
        ValueDef::Param(b, _) => b == h,
        ValueDef::Result(i, _) => {
            if replay.contains(&i) {
                return true;
            }
            let d = func.inst(i);
            let computed = if matches!(d, InstData::Load { .. }) { loads } else { d.is_pure() };
            if d.is_terminator() || !computed {
                return false;
            }
            replay.push(i);
            let mut ok = true;
            d.for_each_arg(|a| ok &= collect(func, in_loop_val, inv, h, a, loads, replay, roots));
            ok
        }
        ValueDef::Alias(_) => false,
    }
}

/// Require, in `guard`, the branches from the header to the block at `k`; false when it is
/// not reached by a chain of blocks each the only one reaching the next, or the one the ways
/// that unchanging branches choose between all lead to, with nothing that may not continue, and
/// variant exit conditions the dispatcher can compute, or when `guard` disagrees. The dispatcher
/// finds in memory what the first iteration does up to the first block that writes (`wrote`: the
/// block at an index does, or one before it).
#[allow(clippy::too_many_arguments)]
fn peel(
    func: &Function,
    order: &[Block],
    fpred: &Incoming,
    idom: &[usize],
    fold: &[Option<usize>],
    inv: &[bool],
    in_loop_val: &dyn Fn(Value) -> bool,
    pos: &[usize],
    h: Block,
    k: usize,
    wrote: &[bool],
    peeled: &[Option<bool>],
    guard: &mut [Option<usize>],
) -> bool {
    let mut need: Vec<(usize, usize)> = Vec::new();
    let mut x = k;
    while x != 0 {
        match peeled[x] {
            Some(true) => break,
            Some(false) => return false,
            None => {}
        }
        let goes_on = |k: usize| !func.blocks[order[k].index()].insts.iter().any(|&i| may_not_continue(func.inst(i)));
        let [(p, s)] = fpred[x] else {
            let from = idom[x];
            let mut between: Vec<usize> = Vec::new();
            let mut work = vec![x];
            while let Some(k) = work.pop() {
                for &(p, _) in &fpred[k] {
                    if p != from && !between.contains(&p) {
                        if between.len() == MAX_BETWEEN {
                            return false;
                        }
                        between.push(p);
                        work.push(p);
                    }
                }
            }
            let chosen = between.iter().chain([&from]).all(|&k| {
                let b = order[k];
                let t = func.inst(func.terminator(b).expect("a loop block ends in a branch"));
                goes_on(k)
                    && match (t, fold[b.index()]) {
                        (InstData::Jump { .. }, _) | (InstData::Brif { .. }, Some(_)) => true,
                        (InstData::Brif { cond, .. }, None) => {
                            let cond = func.resolve(*cond);
                            !in_loop_val(cond) || inv[cond.index()]
                        }
                        _ => false,
                    }
                    && t.successors().iter().enumerate().all(|(s, c)| {
                        let to = pos[c.block.index()];
                        fold[b.index()].is_some_and(|f| f != s) || to == x || between.contains(&to)
                    })
            });
            if !chosen {
                return false;
            }
            x = from;
            continue;
        };
        let d = order[p];
        if !goes_on(p) {
            return false;
        }
        let t = func.terminator(d).expect("a loop block ends in a branch");
        match func.inst(t) {
            InstData::Jump { .. } => {}
            InstData::Brif { cond, then, else_, .. } => {
                let cond = func.resolve(*cond);
                let other = if s == 0 { else_.block } else { then.block };
                // An invariant condition decides the arm once: the dispatcher runs its loads only
                // when it is taken. Any other branch may be required to go this way only when the
                // other one leaves the iteration; a choice inside the loop is not the
                // dispatcher's to make.
                if fold[d.index()].is_none() && in_loop_val(cond) && !inv[cond.index()] {
                    if other != h && pos[other.index()] != usize::MAX {
                        return false;
                    }
                    need.push((p, s));
                }
            }
            _ => return false,
        }
        x = p;
    }
    for &(p, s) in &need {
        let d = order[p];
        if guard[d.index()].is_some_and(|g| g != s) {
            return false;
        }
        let (mut ri, mut rv) = (Vec::new(), Vec::new());
        if !collect(func, in_loop_val, inv, h, brif_cond(func, d), !wrote[p], &mut ri, &mut rv) {
            return false;
        }
    }
    for (p, s) in need {
        guard[order[p].index()] = Some(s);
    }
    true
}

/// The addresses off which `cond` reads memory that changes in the loop, into `out`. `inv`: whether
/// a value stays the same in the loop. `seen`: the values looked at already, by value.
/// What enters the loop at `h` for a value that changes in it was read ahead of the loop: the cells it
/// is from go into `cells`.
fn changing_reads(
    func: &Function, cfg: &Cfg, h: Block, inv: impl Fn(Value) -> bool, cond: Value, seen: &mut [bool], out: &mut Vec<Value>,
    cells: &mut Vec<Cell>,
) {
    let mut work = vec![cond];
    while let Some(v) = work.pop() {
        let v = func.resolve(v);
        if inv(v) || std::mem::replace(&mut seen[v.index()], true) {
            continue;
        }
        match func.values[v.index()].def {
            ValueDef::Result(i, _) => {
                let data = func.inst(i);
                if let InstData::Load { addr, .. } = *data {
                    out.push(base_offset(func, func.resolve(addr)).0);
                }
                data.for_each_arg(|a| work.push(a));
            }
            ValueDef::Param(b, k) => {
                for &p in &cfg.preds[b.index()] {
                    let t = func.terminator(p).expect("a predecessor ends in a branch");
                    let succ = func.inst(t).successors();
                    let given = succ.iter().filter(|c| c.block == b).map(|c| c.args[k as usize]);
                    if b == h && !cfg.dominates(h, p) {
                        given.for_each(|a| cells_of(func, cfg, a, cells));
                    } else {
                        work.extend(given);
                    }
                }
            }
            ValueDef::Alias(_) => {}
        }
    }
}

/// A cell (see [`Function::set_cell`]): its class, and where it is from what base.
type Cell = (AliasClass, Value, i64);

/// Values looked at for the cells one is from, at most.
const MAX_FROM: usize = 24;

fn cell_of(func: &Function, i: Inst) -> Option<Cell> {
    let InstData::Load { addr, offset, .. } = *func.inst(i) else { return None };
    let class = func.mem_flags(i).class;
    let size = func.cell(class);
    let (base, at) = address(func, addr, offset, size);
    (size > 1).then(|| (class, func.resolve(base), at.div_euclid(size)))
}

/// The cells that `v` was read from, by way of joins and pure instructions, into `cells`.
fn cells_of(func: &Function, cfg: &Cfg, v: Value, cells: &mut Vec<Cell>) {
    let mut all = vec![func.resolve(v)];
    let mut next = 0;
    while let Some(&v) = all.get(next) {
        next += 1;
        let mut add = |a: Value| {
            let a = func.resolve(a);
            if all.len() < MAX_FROM && !all.contains(&a) {
                all.push(a);
            }
        };
        match func.values[v.index()].def {
            ValueDef::Result(i, _) => {
                let data = func.inst(i);
                if matches!(data, InstData::Load { .. }) {
                    cells.extend(cell_of(func, i).filter(|c| !cells.contains(c)));
                } else if data.is_pure() {
                    data.for_each_arg(add);
                }
            }
            ValueDef::Param(b, k) => {
                for &p in &cfg.preds[b.index()] {
                    let Some(t) = func.terminator(p) else { continue };
                    func.inst(t).successors().iter().filter(|c| c.block == b).for_each(|c| add(c.args[k as usize]));
                }
            }
            ValueDef::Alias(_) => {}
        }
    }
}

/// Whether the address of the load `i`, or one it was read from, is in `reads`, or it was read from one of
/// `cells`: a test of what else is there (the tag over a payload) is what makes it an address. Not where
/// [headers](MemFlags::header) alone lead to it.
fn reads_off(
    func: &Function, cfg: &Cfg, rep: &FastMap<Value, Value>, pick: &FastMap<Value, Vec<(Way, Value)>>,
    in_loop_val: &dyn Fn(Value) -> bool, i: Inst, reads: &[Value], cells: &[Cell],
) -> bool {
    if reads.is_empty() && cells.is_empty() {
        return false;
    }
    let mut from = Vec::new();
    // Each with whether headers alone lead from there to the load.
    let mut seen: Vec<(Value, bool)> = Vec::new();
    let mut work = Vec::new();
    func.inst(i).for_each_arg(|a| work.push((a, func.mem_flags(i).stable == Stable::Header)));
    while let Some((v, header)) = work.pop() {
        let v = func.resolve(v);
        let v = rep.get(&v).copied().unwrap_or(v);
        let (base, _) = base_offset(func, v);
        if !header && (reads.contains(&v) || reads.contains(&base)) {
            return true;
        }
        if seen.contains(&(v, header)) {
            continue;
        }
        seen.push((v, header));
        if !in_loop_val(v) {
            if !cells.is_empty() {
                cells_of(func, cfg, v, &mut from);
            }
            continue;
        }
        match func.values[v.index()].def {
            ValueDef::Result(d, _) => {
                if let Some((class, base, at)) = cell_of(func, d) {
                    from.push((class, rep.get(&base).copied().unwrap_or(base), at));
                }
                let header = header && (func.inst(d).is_pure() || func.mem_flags(d).stable == Stable::Header);
                func.inst(d).for_each_arg(|a| work.push((a, header)));
            }
            _ => work.extend(pick.get(&v).into_iter().flatten().map(|&(_, a)| (a, header))),
        }
    }
    from.iter().any(|c| cells.contains(c))
}

pub(crate) fn def_block(func: &Function, inst_block: &[Block], v: Value) -> Option<Block> {
    match func.values[v.index()].def {
        ValueDef::Param(b, _) => Some(b),
        ValueDef::Result(i, _) => inst_block
            .get(i.index())
            .copied()
            .filter(|b| b.0 != u32::MAX),
        ValueDef::Alias(_) => None,
    }
}

/// The block each instruction is in.
pub(crate) fn inst_blocks(func: &Function) -> Vec<Block> {
    let mut inst_block = vec![Block(u32::MAX); func.insts.len()];
    for &b in &func.layout {
        for &i in &func.blocks[b.index()].insts {
            inst_block[i.index()] = b;
        }
    }
    inst_block
}

/// What the plans of a round have in common.
struct Places {
    inst_block: Vec<Block>,
    /// The values used in other blocks than theirs, and where.
    across: std::cell::OnceCell<Vec<(Value, Block)>>,
}

impl Places {
    fn of(func: &Function) -> Places {
        Places { inst_block: inst_blocks(func), across: Default::default() }
    }

    fn across(&self, func: &Function) -> &[(Value, Block)] {
        self.across.get_or_init(|| {
            let mut all: Vec<(Value, Block)> = Vec::new();
            for &b in &func.layout {
                for &i in &func.blocks[b.index()].insts {
                    func.inst(i).for_each_arg(|a| {
                        let a = func.resolve(a);
                        if def_block(func, &self.inst_block, a).is_some_and(|d| d != b) && all.last() != Some(&(a, b)) {
                            all.push((a, b));
                        }
                    });
                }
            }
            all
        })
    }
}

/// `cold`: the blocks of `lp` that rarely run (`rare_in_loop`).
fn plan(func: &Function, cfg: &Cfg, lp: &Loop, cold: &[bool], places: &Places) -> Option<Plan> {
    let mut in_loop = vec![false; func.blocks.len()];
    for &b in &lp.blocks {
        in_loop[b.index()] = true;
    }
    let mut way_out = WayOut::of(func, cfg, &in_loop, lp.header, &places.inst_block);
    let mut steady: Option<Vec<Inst>> = None;
    while way_out.is_some() {
        let once_more = steady.is_none();
        match plan_with(func, cfg, lp, cold, places, &mut way_out, steady.as_deref()) {
            Ok(plan) => return plan,
            Err(Original(loads)) if once_more => steady = Some(loads),
            Err(_) => break,
        }
    }
    plan_with(func, cfg, lp, cold, places, &mut None, steady.as_deref()).unwrap_or(None)
}

/// The loop needs its original for the sake of these loads, which do not change without the rare
/// blocks that write what they read.
struct Original(Vec<Inst>);

/// [`plan`], without the original loop when there is a `way_out`, which the plan takes. `steady`:
/// the loads that no block of the fast copy may write to, when they are known.
fn plan_with(
    func: &Function, cfg: &Cfg, lp: &Loop, cold: &[bool], places: &Places, way_out: &mut Option<WayOut>, steady: Option<&[Inst]>,
) -> Result<Option<Plan>, Original> {
    let n = func.blocks.len();
    let h = lp.header;
    let mut in_loop = vec![false; n];
    for &b in &lp.blocks {
        in_loop[b.index()] = true;
    }
    let inst_block = &places.inst_block[..];
    let in_loop_val = |v: Value| def_block(func, inst_block, v).is_some_and(|b| in_loop[b.index()]);
    // Where loops inside start again. (Not by dominance: the original copy of a versioned loop is
    // also entered at the blocks its fast copy leaves for.)
    let returns = |p: Block, b: Block| cfg.rpo_index[p.index()] >= cfg.rpo_index[b.index()];
    let mut inner_head = vec![false; n];
    for &b in lp.blocks.iter().filter(|&&b| b != h) {
        inner_head[b.index()] = cfg.preds[b.index()].iter().any(|&p| in_loop[p.index()] && returns(p, b));
    }

    if cold[h.index()] {
        return Ok(None);
    }
    let mut writes = Writes::default();
    for b in lp.blocks.iter().filter(|b| !cold[b.index()]) {
        writes.record(func, *b);
    }
    let as_is = FastMap::default();
    let hot = lp.blocks.iter().filter(|b| !cold[b.index()]).flat_map(|b| &func.blocks[b.index()].insts);
    let watched: Vec<Inst> = match steady {
        Some(loads) => loads.to_vec(),
        None => hot.copied().filter(|&i| writes.spare(func, i, &as_is)).collect(),
    };
    // The fast copy leaves the rarely executed blocks that may write what those loads read to the
    // original loop, and those that go on with values of their own.
    let mut cut = cold.to_vec();
    let own_value = |v: Value| def_block(func, inst_block, func.resolve(v)).is_some_and(|b| cold[b.index()]);
    for b in lp.blocks.iter().filter(|b| cold[b.index()]) {
        let mut own = Writes::default();
        own.record(func, *b);
        let t = func.terminator(*b).expect("a loop block ends in a branch");
        let back = func.inst(t).successors();
        let adds = back.iter().any(|c| in_loop[c.block.index()] && !cold[c.block.index()] && c.args.iter().any(|&a| own_value(a)));
        if (way_out.is_some() || !adds && own.calls != AliasSet::ALL) && watched.iter().all(|&i| own.spare(func, i, &as_is)) {
            cut[b.index()] = false;
            writes.add(own);
        }
    }
    let protected = |i: Inst, rep: &FastMap<Value, Value>| writes.spare(func, i, rep);
    // Whether the way from `a` to `b` is one the fast copy goes on by, when another can be ruled out.
    let good = |a: Block, b: Block| in_loop[b.index()] && !cut[b.index()] && (cold[a.index()] || !cold[b.index()]);

    let hp = func.blocks[h.index()].params.clone();
    let mut inv_h = vec![true; hp.len()];
    // Parameters of inner headers that change from one iteration of their loop to the next.
    let mut varies = vec![false; func.values.len()];
    let mut blocked = vec![false; func.insts.len()];
    let nv = func.values.len();
    // Blocks whose branch stays, though it does not change.
    let mut stays = vec![false; n];
    // The chosen branches can change on each iteration. Keep the buffers.
    let mut fpred = Incoming::ordered(lp.blocks.len());
    loop {
        let mut reach = vec![false; n];
        reach[h.index()] = true;
        let mut fold: Vec<Option<usize>> = vec![None; n];
        let mut inv = vec![false; nv];
        let mut rep: FastMap<Value, Value> = FastMap::default();
        let mut pick: FastMap<Value, Vec<(Way, Value)>> = FastMap::default();
        let is_inv = |inv: &[bool], v: Value| !in_loop_val(v) || inv[v.index()];
        let mut order: Vec<Block> = Vec::new();
        // Dominators of the folded fast copy (a DAG once the latch edges are left out, in loop
        // order), and the ways into each block.
        let mut pos = vec![usize::MAX; n];
        let mut idom: Vec<usize> = Vec::new();
        fpred.clear();
        // A block on one side of an unfolded invariant branch runs only when the branch goes
        // its way, on every iteration or on none. By position, and for each of several ways in.
        let mut told: Vec<Told> = Vec::new();
        let mut told_along: Vec<Vec<Told>> = Vec::new();
        let found = Found::default();
        for &b in &lp.blocks {
            if !reach[b.index()] || cut[b.index()] {
                continue;
            }
            let k = order.len();
            order.push(b);
            pos[b.index()] = k;
            let mut d = usize::MAX;
            add_incoming(&mut fpred, func, cfg, b, &pos, &fold, |pk| {
                d = if d == usize::MAX { pk } else { meet(&idom, d, pk) };
            });
            idom.push(if d == usize::MAX { 0 } else { d });
            // The branches that lead to `b` through each of its ways, and which pairs of them are
            // apart, once that is asked.
            let ways = &fpred[k];
            let mut pairs: Option<Vec<u32>> = None;
            let params = &func.blocks[b.index()].params;
            let (here, along) = Ways {
                func, cfg, order: &order, pos: &pos, idom: &idom, into: &fpred, fold: &fold, rep: &rep, at: &told, along: &told_along,
                steady: &|v| is_inv(&inv, v), kept: &|i| blocked[i.index()] || func.mem_flags(i).readonly || protected(i, &rep),
                heads: &|b| inner_head[b.index()], found: &found,
            }
            .enter(k);
            told.push(here);
            told_along.push(along);
            let into = &told_along[k];
            if b == h {
                for (k, &p) in params.iter().enumerate() {
                    inv[p.index()] = inv_h[k];
                }
            } else {
                // (The latches of an inner header are not reached yet: only its entries count.)
                for (k, &p) in params.iter().enumerate() {
                    if varies[p.index()] {
                        continue;
                    }
                    let mut same: Option<Value> = None;
                    let mut ok = true;
                    for &pr in &cfg.preds[b.index()] {
                        if !reach[pr.index()] || cut[pr.index()] || !in_loop[pr.index()] {
                            continue;
                        }
                        let t = func.terminator(pr).expect("a predecessor ends in a branch");
                        for (slot, c) in func.inst(t).successors().iter().enumerate() {
                            if c.block != b || fold[pr.index()].is_some_and(|s| s != slot) {
                                continue;
                            }
                            let a = func.resolve(c.args[k]);
                            let a = rep.get(&a).copied().unwrap_or(a);
                            if a == p {
                                continue;
                            }
                            if !is_inv(&inv, a) || same.is_some_and(|s| s != a) {
                                ok = false;
                            }
                            same = Some(a);
                        }
                    }
                    if let (true, Some(s)) = (ok, same) {
                        inv[p.index()] = true;
                        rep.insert(p, s);
                        continue;
                    }
                    if inner_head[b.index()] || ways.len() > MAX_WAYS {
                        continue;
                    }
                    // Different values, but which one it is does not change.
                    let from: Vec<Value> = ways
                        .iter()
                        .map(|&(pk, s)| {
                            let t = func.terminator(order[pk]).expect("a predecessor ends in a branch");
                            let a = func.resolve(func.inst(t).successors()[s].args[k]);
                            rep.get(&a).copied().unwrap_or(a)
                        })
                        .collect();
                    if from.len() < 2 || !from.iter().all(|&a| is_inv(&inv, a)) {
                        continue;
                    }
                    let pairs = pairs.get_or_insert_with(|| {
                        let with = |x: usize| (0..x).filter(|&y| apart(&into[x].way, &into[y].way)).fold(0, |all, y| all | 1 << y);
                        (0..into.len()).map(with).collect()
                    });
                    if (0..from.len()).all(|x| (0..x).all(|y| from[x] == from[y] || pairs[x] >> y & 1 != 0)) {
                        inv[p.index()] = true;
                        pick.insert(p, into.iter().map(|t| t.way.clone()).zip(from).collect());
                    }
                }
            }
            for &i in &func.blocks[b.index()].insts {
                let data = func.inst(i);
                if data.is_terminator() {
                    if let InstData::Brif { cond, then, else_, .. } = data {
                        if !cold[b.index()] && !stays[b.index()] && is_inv(&inv, func.resolve(*cond)) {
                            match (good(b, then.block), good(b, else_.block)) {
                                (true, false) => fold[b.index()] = Some(0),
                                (false, true) => fold[b.index()] = Some(1),
                                _ => {}
                            }
                        }
                    }
                    for (slot, c) in data.successors().iter().enumerate() {
                        if fold[b.index()].is_some_and(|s| s != slot) {
                            continue;
                        }
                        if in_loop[c.block.index()] && !cut[c.block.index()] {
                            reach[c.block.index()] = true;
                        }
                    }
                    continue;
                }
                let results = func.results(i);
                // (What only rare blocks need is not worth computing each time the loop is entered.)
                if results.is_empty() || cold[b.index()] {
                    continue;
                }
                let mut args_inv = true;
                data.for_each_arg(|a| args_inv &= is_inv(&inv, func.resolve(a)));
                let movable = args_inv
                    && match data {
                        InstData::Load { .. } => {
                            let f = func.mem_flags(i);
                            !blocked[i.index()] && (f.readonly || protected(i, &rep))
                        }
                        d => d.is_pure(),
                    };
                if movable {
                    for &r in results {
                        inv[r.index()] = true;
                    }
                }
            }
        }

        let mut changed = false;
        // A header parameter stays invariant when every latch passes it back unchanged.
        let mut latches = Vec::new();
        for &b in &order {
            let t = func.terminator(b).expect("a loop block ends in a branch");
            for (slot, c) in func.inst(t).successors().iter().enumerate() {
                if c.block != h || fold[b.index()].is_some_and(|s| s != slot) {
                    continue;
                }
                if !latches.contains(&b) {
                    latches.push(b);
                }
                for (k, &a) in c.args.iter().enumerate() {
                    let a = func.resolve(a);
                    let a = rep.get(&a).copied().unwrap_or(a);
                    if inv_h[k] && a != hp[k] {
                        inv_h[k] = false;
                        changed = true;
                    }
                }
            }
        }
        if latches.is_empty() {
            return Ok(None);
        }
        for &b in &order {
            let t = func.terminator(b).expect("a loop block ends in a branch");
            for (slot, c) in func.inst(t).successors().iter().enumerate() {
                if !inner_head[c.block.index()] || !returns(b, c.block) || fold[b.index()].is_some_and(|s| s != slot) {
                    continue;
                }
                for (&p, &a) in func.blocks[c.block.index()].params.iter().zip(&c.args) {
                    let a = func.resolve(a);
                    let a = rep.get(&a).copied().unwrap_or(a);
                    if inv[p.index()] && a != p && rep.get(&p) != Some(&a) {
                        varies[p.index()] = true;
                        changed = true;
                    }
                }
            }
        }
        if changed {
            continue;
        }

        let ends: Vec<usize> = latches.iter().map(|b| pos[b.index()]).collect();
        let mut parts = regions(
            func,
            &order,
            &pos,
            &idom,
            &fpred,
            &fold,
            h,
            &ends,
            &|p, b| inner_head[b.index()] && returns(p, b),
            &|b| {
                let t = func.terminator(b).expect("a loop block ends in a branch");
                fold[b.index()].is_none() && matches!(func.inst(t), InstData::Brif { cond, .. } if is_inv(&inv, func.resolve(*cond)))
            },
        );
        // The dispatcher picks a value by the ways to it alone: they need all they were folded for.
        for (k, &b) in order.iter().enumerate() {
            if func.blocks[b.index()].params.iter().any(|p| pick.contains_key(p)) {
                for &(p, _) in &fpred[k] {
                    let mut x = p;
                    while x > idom[k] {
                        parts.required[parts.entry[x]] = true;
                        x = idom[x];
                    }
                }
            }
        }
        let soft_at = |k: usize| fold[order[k].index()].is_some() && !parts.required[parts.entry[k]];
        if way_out.is_some() {
            let soft: Vec<Block> = (0..order.len()).filter(|&k| soft_at(k)).map(|k| order[k]).collect();
            if !soft.is_empty() {
                for b in soft {
                    stays[b.index()] = true;
                }
                continue;
            }
        }
        let mut under_at: Vec<Option<usize>> = vec![None; order.len()];
        let mut gate: Vec<Option<Block>> = vec![None; n];
        for (k, &b) in order.iter().enumerate() {
            if k != 0 {
                under_at[k] = if soft_at(idom[k]) { Some(idom[k]) } else { under_at[idom[k]] };
            }
            if soft_at(k) {
                gate[order[parts.entry[k]].index()] = Some(b);
            }
        }

        // As in `licm`: a load that may fault must run on the first iteration whatever way
        // the loop is left, so its block dominates every latch and every block leaving the
        // fast copy (an exit or a cut edge; folded edges are gone), and nothing that may not
        // continue precedes it.
        let mut anchor: Option<usize> = None;
        for (k, &b) in order.iter().enumerate() {
            let t = func.terminator(b).expect("a loop block ends in a branch");
            let leaves = func.blocks[b.index()]
                .insts
                .iter()
                .any(|&i| may_not_continue(func.inst(i)))
                || func.inst(t).successors().iter().enumerate().any(|(s, c)| {
                    fold[b.index()].is_none_or(|f| f == s)
                        && (c.block == h || pos[c.block.index()] == usize::MAX)
                });
            if leaves {
                anchor = Some(anchor.map_or(k, |a| meet(&idom, a, k)));
            }
            // The fast copy may be left on the way into a region.
            if gate[b.index()].is_some() {
                anchor = Some(anchor.map_or(idom[k], |a| meet(&idom, a, idom[k])));
            }
        }
        let mut spine = vec![false; order.len()];
        let mut x = anchor.unwrap_or(0);
        loop {
            spine[x] = true;
            if x == 0 {
                break;
            }
            x = idom[x];
        }
        // A load off that spine still runs on the first iteration when the dispatcher checks
        // the branches leading to it (the header's exit test, say): each block on the way is
        // the only one reaching the next, and none may not continue.
        let mut guard: Vec<Option<usize>> = vec![None; n];
        let mut peeled: Vec<Option<bool>> = vec![None; order.len()];
        let mut wrote: Vec<bool> = Vec::with_capacity(order.len());
        for (k, &b) in order.iter().enumerate() {
            let stores = func.blocks[b.index()].insts.iter().any(|&i| matches!(func.inst(i), InstData::Store { .. }));
            wrote.push(stores || fpred[k].iter().any(|&(p, _)| wrote[p]));
        }
        let was_blocked = blocked.clone();
        let seen = Ways {
            func, cfg, order: &order, pos: &pos, idom: &idom, into: &fpred, fold: &fold, rep: &rep, at: &told, along: &told_along,
            steady: &|v| is_inv(&inv, v), kept: &|i| was_blocked[i.index()] || func.mem_flags(i).readonly || protected(i, &rep),
            heads: &|b| inner_head[b.index()], found: &found,
        };
        // Where loads need to know by which way it was come to.
        let mut merges: Vec<usize> = Vec::new();
        // Off which addresses the branches so far that vary tested memory that changes.
        let mut tested: Vec<Value> = Vec::new();
        // The cells that what they test was read from ahead of the loop.
        let mut cells: Vec<Cell> = Vec::new();
        let mut looked = vec![false; nv];
        for (k, &b) in order.iter().enumerate() {
            let mut clear = true;
            for &i in &func.blocks[b.index()].insts {
                let data = func.inst(i);
                if may_not_continue(data) {
                    clear = false;
                    continue;
                }
                let InstData::Load { addr, .. } = *data else { continue };
                if !(!func.mem_flags(i).notrap
                    && func.results(i).iter().any(|r| inv[r.index()])
                    && !blocked[i.index()])
                {
                    continue;
                }
                // A stable load needs only the invariant conditions leading to it: the
                // dispatcher requires them outright, or runs the load under the unfolded
                // branches that decide its block. A test that varies because the memory behind
                // the address does (the length next to a pointer) may be such a condition too.
                let mut ok = clear
                    && (spine[k]
                        || func.mem_flags(i).is_stable()
                            && !reads_off(func, cfg, &rep, &pick, &in_loop_val, i, &tested, &cells)
                            && !seen.needs_more(k, addr, &mut merges));
                if clear && !ok {
                    if peeled[k].is_none() {
                        let way = peel(func, &order, &fpred, &idom, &fold, &inv, &in_loop_val, &pos, h, k, &wrote, &peeled, &mut guard);
                        peeled[k] = Some(way);
                    }
                    ok = peeled[k] == Some(true);
                }
                if !ok {
                    blocked[i.index()] = true;
                    changed = true;
                }
            }
            let t = func.terminator(b).expect("a loop block ends in a branch");
            if let (InstData::Brif { cond, .. }, None) = (func.inst(t), fold[b.index()]) {
                let before = tested.len();
                changing_reads(func, cfg, h, |v| is_inv(&inv, v), *cond, &mut looked, &mut tested, &mut cells);
                for v in &mut tested[before..] {
                    *v = rep.get(v).copied().unwrap_or(*v);
                }
            }
        }
        if changed {
            continue;
        }

        if way_out.is_some() {
            let enters_cut = |b: &Block| {
                let t = func.terminator(*b).expect("a loop block ends in a branch");
                let kept = |s: usize| fold[b.index()].is_none_or(|f| f == s);
                func.inst(t).successors().iter().enumerate().any(|(s, c)| kept(s) && in_loop[c.block.index()] && cut[c.block.index()])
            };
            if order.iter().any(enters_cut) {
                let loads = order.iter().flat_map(|b| &func.blocks[b.index()].insts).copied().filter(|&i| {
                    matches!(func.inst(i), InstData::Load { .. }) && inv[func.results(i)[0].index()] && !func.mem_flags(i).readonly
                });
                return Err(Original(loads.collect()));
            }
        }

        // What the fast copy needs from the dispatcher: folded conditions, invariant operands
        // of the rest, and invariant values used after the loop.
        let mut need = vec![false; nv];
        let mut work: Vec<Value> = Vec::new();
        let mut fast = vec![false; n];
        for &b in &order {
            fast[b.index()] = true;
        }
        let mut when: Vec<When> = vec![When::default(); n];
        for (k, &b) in order.iter().enumerate() {
            when[b.index()] = seen.when(k, &merges);
        }
        let root = |v: Value, need: &mut Vec<bool>, work: &mut Vec<Value>| {
            let v = func.resolve(v);
            if in_loop_val(v) && inv[v.index()] && !need[v.index()] {
                need[v.index()] = true;
                work.push(v);
            }
        };
        for &b in &order {
            for &i in &func.blocks[b.index()].insts {
                let data = func.inst(i);
                if let (Some(_), InstData::Brif { cond, .. }) = (fold[b.index()], data) {
                    root(*cond, &mut need, &mut work);
                    when[b.index()].each_value(&mut |v| root(v, &mut need, &mut work));
                    continue;
                }
                let hoisted = !data.is_terminator()
                    && !func.results(i).is_empty()
                    && func.results(i).iter().all(|r| inv[r.index()]);
                if !hoisted {
                    data.for_each_arg(|a| root(a, &mut need, &mut work));
                }
            }
        }
        for &(v, b) in places.across(func) {
            if !in_loop[b.index()] {
                root(v, &mut need, &mut work);
            }
        }
        let mut replay = vec![false; func.insts.len()];
        for &b in &order {
            if guard[b.index()].is_some() {
                let (mut ri, mut rv) = (Vec::new(), Vec::new());
                let cond = brif_cond(func, b);
                collect(func, &in_loop_val, &inv, h, cond, true, &mut ri, &mut rv);
                for i in ri {
                    replay[i.index()] = true;
                }
                for v in rv {
                    root(v, &mut need, &mut work);
                }
            }
        }
        let mut hoist = vec![false; func.insts.len()];
        let (mut loads, mut pure, mut folds) = (0usize, 0usize, 0usize);
        while let Some(v) = work.pop() {
            match func.values[v.index()].def {
                ValueDef::Result(i, _) => {
                    if !hoist[i.index()] {
                        hoist[i.index()] = true;
                        if matches!(func.inst(i), InstData::Load { .. }) {
                            loads += 1;
                            if !func.mem_flags(i).notrap {
                                when[inst_block[i.index()].index()].each_value(&mut |v| root(v, &mut need, &mut work));
                            }
                        } else {
                            pure += 1;
                        }
                        func.inst(i).for_each_arg(|a| root(a, &mut need, &mut work));
                    }
                }
                ValueDef::Param(..) => {
                    if let Some(&r) = rep.get(&v) {
                        root(r, &mut need, &mut work);
                    }
                    for (way, a) in pick.get(&v).into_iter().flatten() {
                        root(*a, &mut need, &mut work);
                        way.iter().for_each(|&(v, _)| root(v, &mut need, &mut work));
                    }
                }
                ValueDef::Alias(_) => {}
            }
        }
        pick.retain(|v, _| need[v.index()]);
        for &b in &order {
            folds += fold[b.index()].is_some() as usize;
        }
        // Constants alone are left to the backends' rematerialization.
        let consts = order
            .iter()
            .flat_map(|b| &func.blocks[b.index()].insts)
            .filter(|i| {
                hoist[i.index()]
                    && matches!(
                        func.inst(**i),
                        InstData::Iconst { .. } | InstData::F32const { .. } | InstData::F64const { .. }
                    )
            })
            .count();
        let pure = pure - consts;
        let gain = 2 * folds + loads + pure;
        let size: usize = order.iter().map(|b| func.blocks[b.index()].insts.len()).sum();
        if folds + loads == 0 || gain < 4 {
            return Ok(None);
        }
        // Much of a big loop runs in few of its iterations, what heads it in each.
        if gain * SIZE_PER_GAIN < size {
            let runs = shares(func, &order, &fpred);
            let (mut spared, mut run) = (0.0, 0.0);
            for (&b, often) in order.iter().zip(runs) {
                let insts = &func.blocks[b.index()].insts;
                let gone = |i: &&Inst| hoist[i.index()] && !func.results(**i).iter().any(|&v| crate::opt::const_of(func, v).is_some());
                spared += often * (insts.iter().filter(gone).count() + 2 * usize::from(fold[b.index()].is_some())) as f32;
                run += often * insts.len() as f32;
            }
            if spared * (SIZE_PER_GAIN as f32) < run {
                return Ok(None);
            }
        }
        let mut soft = vec![false; n];
        let mut under = vec![None; n];
        for (k, &b) in order.iter().enumerate() {
            soft[b.index()] = soft_at(k);
            under[b.index()] = under_at[k].map(|d| order[d]);
        }
        return Ok(Some(Plan {
            way_out: way_out.take(),
            soft,
            under,
            gate,
            order,
            fast,
            inv,
            hoist,
            fold,
            guard,
            replay,
            rep,
            when,
            pick,
        }));
    }
}

/// The result of `data`, at the end of `b`.
pub(crate) fn put(func: &mut Function, b: Block, data: InstData) -> Value {
    let i = func.make_inst(data);
    func.blocks[b.index()].insts.push(i);
    func.results(i)[0]
}

/// Whether `v` is 0 or 1 by how it is made, looking `deep` instructions back.
fn is_flag(func: &Function, v: Value, deep: usize) -> bool {
    match func.values[v.index()].def {
        ValueDef::Result(i, _) => match *func.inst(i) {
            InstData::IntCmp { .. } | InstData::FloatCmp { .. } => true,
            InstData::Binary { op: BinaryOp::Band, args } if deep != 0 => {
                args.iter().any(|&a| is_flag(func, func.resolve(a), deep - 1)) && func.value_type(v) == Type::I32
            }
            _ => false,
        },
        _ => false,
    }
}

/// Whether the first conditions of a way hold, by whether those before the last one of them do.
pub(crate) type Taken = FastMap<(Option<Value>, Value, usize), Value>;

/// Whether the conditions of `way`, which has some, all choose its way, computed at the end of `b`
/// from what `at` gives for them. `made` has what was computed so far, in blocks that dominate `b`.
pub(crate) fn taken(func: &mut Function, b: Block, way: &Way, made: &mut Taken, at: impl Fn(Value) -> Value) -> Value {
    let mut all: Option<Value> = None;
    for &(v, s) in way {
        let key = (all, v, s);
        if let Some(&known) = made.get(&key) {
            all = Some(known);
            continue;
        }
        let c = at(v);
        let on = if s == 0 && is_flag(func, c, 4) {
            c
        } else {
            let ty = func.value_type(c);
            let z = put(func, b, InstData::Iconst { ty, imm: 0 });
            put(func, b, InstData::IntCmp { cc: if s == 0 { IntCC::Ne } else { IntCC::Eq }, args: [c, z] })
        };
        let on = match all {
            None => on,
            Some(r) => put(func, b, InstData::Binary { op: BinaryOp::Band, args: [r, on] }),
        };
        made.insert(key, on);
        all = Some(on);
    }
    all.expect("a way has a condition")
}

/// Whether a block is come to under `when`, computed like [`taken`]; `None` when it always is.
fn reached(func: &mut Function, b: Block, when: &When, made: &mut Taken, at: &dyn Fn(Value) -> Value) -> Option<Value> {
    let mut all = (!when.all.is_empty()).then(|| taken(func, b, &when.all, made, at));
    for ways in &when.merges {
        let on: Option<Vec<Value>> = ways.iter().map(|way| reached(func, b, way, made, at)).collect();
        let Some(one) = on.and_then(|on| on.into_iter().reduce(|x, y| put(func, b, InstData::Binary { op: BinaryOp::Bor, args: [x, y] }))) else {
            continue;
        };
        all = Some(match all {
            Some(all) => put(func, b, InstData::Binary { op: BinaryOp::Band, args: [all, one] }),
            None => one,
        });
    }
    all
}

/// Blocks of the dispatcher that run under the conditions of a region: each condition is a branch
/// of its own, so that a loop around tells those that never change from the others. They end in a
/// block that takes whether each condition held, and what the blocks computed: zero where they were
/// not reached.
struct Nest {
    /// The region's last block with a condition that holds here, and the invariant branches taken.
    key: (Option<Block>, When),
    base: Block,
    /// Decides in `base` whether any of it runs, when something does.
    reached: Option<Value>,
    first: Block,
    /// Whether each condition held when nothing ran.
    outside: Option<Value>,
    conditions: Vec<Block>,
    /// Where a condition does not hold: how many did, and how much was computed by then.
    exits: Vec<(Block, usize, usize)>,
    /// ValueList of the loop, with those of this region for them.
    defined: Vec<(Value, Value)>,
    made: Taken,
}

impl Nest {
    fn open(
        func: &mut Function, cur: &mut Block, key: (Option<Block>, When), oks: &FastMap<Block, Value>, made: &mut Taken, at: &dyn Fn(Value) -> Value,
    ) -> Nest {
        let base = *cur;
        let outside = key.0.map(|d| oks[&d]);
        let on = reached(func, base, &key.1, made, at);
        let reached = match (outside, on) {
            (Some(ok), Some(on)) => Some(put(func, base, InstData::Binary { op: BinaryOp::Band, args: [ok, on] })),
            (ok, on) => ok.or(on),
        };
        let first = func.create_block();
        *cur = first;
        Nest { key, base, reached, first, outside, conditions: vec![], exits: vec![], defined: vec![], made: made.clone() }
    }

    fn defines(&self, v: Value) -> bool {
        self.defined.iter().any(|d| d.1 == v)
    }

    /// Go on in a new block only when `cond` chooses `slot`, which is what `b` folds.
    fn require(&mut self, func: &mut Function, cur: &mut Block, b: Block, cond: Value, slot: usize) -> Block {
        let next = func.create_block();
        let out = func.create_block();
        func.blocks[out.index()].cold = true;
        self.exits.push((out, self.conditions.len(), self.defined.len()));
        self.conditions.push(b);
        self.key.0 = Some(b);
        let to = |block| BlockCall { block, args: ValueList::new() };
        let (then, else_) = if slot == 0 { (to(next), to(out)) } else { (to(out), to(next)) };
        let br = func.make_inst(InstData::Brif { cond, then, else_, odds: Odds::default() });
        func.blocks[cur.index()].insts.push(br);
        *cur = next;
        out
    }

    /// Go on in the block returned whatever was reached.
    fn close(self, func: &mut Function, cur: Block, pmap: &mut FastMap<Value, Value>, oks: &mut FastMap<Block, Value>, made: &mut Taken) -> Block {
        *made = self.made;
        let merge = func.create_block();
        let int = |func: &mut Function, imm| put(func, self.base, InstData::Iconst { ty: Type::I32, imm });
        let (no, yes) = (int(func, 0), int(func, 1));
        let zeros: Vec<Value> = self
            .defined
            .iter()
            .map(|&(_, v)| {
                let zero = zero_data(func.value_type(v));
                put(func, self.base, zero)
            })
            .collect();
        let n = self.conditions.len();
        let given = |held: usize, computed: usize| -> Vec<Value> {
            let flags = (0..n).map(|k| if k < held { yes } else { no });
            flags.chain((0..zeros.len()).map(|k| if k < computed { self.defined[k].1 } else { zeros[k] })).collect()
        };
        let jump = |func: &mut Function, from: Block, args: Vec<Value>| {
            let j = func.make_inst(InstData::Jump { dest: BlockCall { block: merge, args: args.into() } });
            func.blocks[from.index()].insts.push(j);
        };
        jump(func, cur, given(n, zeros.len()));
        for &(out, held, computed) in &self.exits {
            jump(func, out, given(held, computed));
        }
        let first = BlockCall { block: self.first, args: ValueList::new() };
        let enter = func.make_inst(match self.reached {
            Some(cond) => {
                let outside = std::iter::repeat_n(self.outside.unwrap_or(yes), n).chain(zeros.iter().copied()).collect();
                InstData::Brif { cond, then: first, else_: BlockCall { block: merge, args: outside }, odds: Odds::default() }
            }
            None => InstData::Jump { dest: first },
        });
        func.blocks[self.base.index()].insts.push(enter);
        for &b in &self.conditions {
            oks.insert(b, func.append_block_param(merge, Type::I32));
        }
        for &(o, v) in &self.defined {
            let ty = func.value_type(v);
            let p = func.append_block_param(merge, ty);
            pmap.insert(o, p);
        }
        merge
    }
}

/// Blocks looked at for the calls of [`early_calls`], at most.
const MAX_HOPS: usize = 4;

/// The calls that may be made early on the way successor `slot` of `b` starts, in a new block that
/// goes on to `to`; `from` tells what a value of the function is there. `None` without any.
fn early_calls(func: &mut Function, b: Block, slot: usize, to: Block, from: impl Fn(&Function, Value) -> Option<Value>) -> Option<Block> {
    let mut at = func.inst(func.terminator(b)?).successors()[slot].block;
    let mut here: FastMap<Value, Value> = FastMap::default();
    let mut before: Vec<Inst> = Vec::new();
    let mut some = false;
    for _ in 0..MAX_HOPS {
        for i in func.blocks[at.index()].insts.clone() {
            let data = func.inst(i);
            let early = matches!(data, InstData::Call { .. }) && func.call_effects(i).early;
            if !early && !data.is_pure() {
                continue;
            }
            let mut known = true;
            data.for_each_arg(|a| {
                let a = func.resolve(a);
                known &= here.contains_key(&a) || from(func, a).is_some();
            });
            if !known {
                continue;
            }
            some |= early;
            before.push(i);
            for &r in func.results(i) {
                here.insert(r, r);
            }
        }
        match func.inst(func.terminator(at)?) {
            InstData::Jump { dest } if !some => at = dest.block,
            _ => break,
        }
    }
    if !some {
        return None;
    }
    let x = func.create_block();
    func.blocks[x.index()].cold = true;
    here.clear();
    for i in before {
        let mut data = func.inst(i).clone();
        data.map_args(|a| {
            let a = func.resolve(a);
            here.get(&a).copied().or_else(|| from(func, a)).expect("a value known here")
        });
        let ni = func.make_inst(data);
        func.copy_inst_meta(i, ni);
        func.blocks[x.index()].insts.push(ni);
        here.extend(func.results(i).to_vec().into_iter().zip(func.results(ni).to_vec()));
    }
    let j = func.make_inst(InstData::Jump { dest: BlockCall { block: to, args: ValueList::new() } });
    func.blocks[x.index()].insts.push(j);
    Some(x)
}

/// The block nearest above the loop at `copy.header` that branches past it, when all that enters the loop
/// goes through there.
fn branch_past(func: &Function, cfg: &Cfg, copy: &Fast) -> Option<Block> {
    let mut from = cfg.preds[copy.header.index()].iter().filter(|&&p| !cfg.dominates(copy.header, p));
    let (Some(&from), None) = (from.next(), from.next()) else { return None };
    let mut b = from;
    loop {
        if func.inst(func.terminator(b)?).successors().iter().any(|c| c.block == copy.fail) {
            return Some(b);
        }
        let &[p] = &cfg.preds[b.index()] else { return None };
        b = p;
    }
}

/// Build the dispatcher and the fast copy of `lp` per `plan`, for `repair` to finish: `vmap` gets
/// what stands for the loop's values in the copy. `counts`: the parameters the header of the original
/// got for that. The blocks from `first_new` on are not in `cfg`. Gives the copy of each block.
#[allow(clippy::too_many_arguments)]
fn apply(
    func: &mut Function, cfg: &Cfg, lp: &Loop, plan: &Plan, counts: Option<[Value; 2]>, first_new: usize, copies: &mut Vec<Fast>,
    vmap: &mut FastMap<Value, Value>,
) -> FastMap<Block, Block> {
    let h = lp.header;
    let news = first_new..func.blocks.len();
    let mut hp = func.blocks[h.index()].params.clone();
    // The iterations the original loop has left before its latch returns to the dispatcher, and
    // how many they were.
    hp.retain(|p| counts.is_none_or(|c| !c.contains(p)));
    let ph = func.create_block();
    let pp: Vec<Value> = hp
        .iter()
        .map(|&p| {
            let ty = func.value_type(p);
            func.append_block_param(ph, ty)
        })
        .collect();
    let last = counts.map(|_| func.append_block_param(ph, Type::I32));
    let fail = func.create_block();
    let twin: FastMap<Block, Block> = plan
        .order
        .iter()
        .map(|&b| {
            let t = func.create_block();
            func.as_rare_as(t, b);
            func.blocks[t.index()].leaves = func.blocks[b.index()].leaves;
            func.blocks[t.index()].few_trips = func.blocks[b.index()].few_trips;
            func.blocks[t.index()].many_trips = func.blocks[b.index()].many_trips;
            func.blocks[t.index()].trips = func.blocks[b.index()].trips;
            (b, t)
        })
        .collect();
    let fh = twin[&h];
    let gates: FastMap<Block, Block> = plan
        .order
        .iter()
        .filter(|b| plan.gate[b.index()].is_some())
        .map(|&b| {
            let g = func.create_block();
            func.as_rare_as(g, b);
            (b, g)
        })
        .collect();
    // The branches past the copies of loops inside stay, though it is known here which way they go:
    // what is tested later on the way into those copies leads there.
    let mut stay: Vec<Block> = Vec::new();
    for k in 0..copies.len() {
        let inner = copies[k];
        if let (Some(&header), None) = (twin.get(&inner.header), twin.get(&inner.fail)) {
            copies.push(Fast { header, ..inner });
            if plan.way_out.is_none() {
                stay.extend(branch_past(func, cfg, &inner).into_iter().filter(|b| twin.contains_key(b)));
            }
        }
    }
    copies.push(Fast { header: fh, fail, slow: h });

    // The dispatcher: invariant instructions in loop order, each folded condition checked
    // after its block's instructions.
    let mut pmap: FastMap<Value, Value> = FastMap::default();
    for (k, &p) in hp.iter().enumerate() {
        pmap.insert(p, pp[k]);
    }
    fn get(pmap: &FastMap<Value, Value>, rep: &FastMap<Value, Value>, v: Value) -> Value {
        let mut v = v;
        loop {
            if let Some(&x) = pmap.get(&v) {
                return x;
            }
            match rep.get(&v) {
                Some(&r) => v = r,
                None => return v,
            }
        }
    }
    let mut cur = ph;
    let mut chain = vec![ph];
    let mut past = vec![fail];
    let inst_block = inst_blocks(func);
    // Whether the conditions of a region up to a block hold, and what may be zero.
    let mut oks: FastMap<Block, Value> = FastMap::default();
    let mut unsure: Vec<bool> = vec![false; func.values.len()];
    let mut made: Taken = FastMap::default();
    let mut nest: Option<Nest> = None;
    for &b in &plan.order {
        let insts = func.blocks[b.index()].insts.clone();
        let copied = |i: &&Inst| plan.hoist[i.index()] || plan.replay[i.index()];
        let kept = plan.fold[b.index()].or(plan.guard[b.index()]);
        if kept.is_none() && !insts.iter().any(|i| copied(&i)) && !func.blocks[b.index()].params.iter().any(|p| plan.pick.contains_key(p)) {
            continue;
        }
        let arm = &plan.when[b.index()];
        let key = (plan.under[b.index()], arm.clone());
        if nest.as_ref().is_some_and(|n| n.key != key) {
            let done = nest.take().expect("a region that is open");
            cur = done.close(func, cur, &mut pmap, &mut oks, &mut made);
            chain.push(cur);
        }
        for p in func.blocks[b.index()].params.clone() {
            let Some(from) = plan.pick.get(&p) else { continue };
            let mut chosen: Option<Value> = None;
            let mut new = false;
            for (way, a) in from {
                let a = get(&pmap, &plan.rep, *a);
                chosen = Some(match chosen {
                    None => a,
                    Some(other) if other == a => a,
                    Some(other) => {
                        let on = taken(func, cur, way, &mut made, |v| get(&pmap, &plan.rep, v));
                        new = true;
                        put(func, cur, InstData::Select { cond: on, if_true: a, if_false: other })
                    }
                });
            }
            let chosen = chosen.expect("a parameter has a way in");
            pmap.insert(p, chosen);
            unsure[p.index()] = from.iter().any(|(_, a)| unsure[a.index()]);
            if let Some(nest) = nest.as_mut().filter(|n| new || n.defines(chosen)) {
                nest.defined.push((p, chosen));
                unsure[p.index()] = true;
            }
        }
        // A block some unfolded invariant branch decides has its loads run only when the
        // branch goes its way, and one in a region when what was folded there so far holds (they
        // may fault otherwise); what they define is zero if not.
        let mut guarded = false;
        if !arm.is_empty() || key.0.is_some() {
            for &i in insts.iter().filter(copied) {
                let mut off = false;
                func.inst(i).for_each_arg(|a| {
                    let a = func.resolve(a);
                    off |= unsure[a.index()] || plan.rep.get(&a).is_some_and(|r| unsure[r.index()]);
                });
                if matches!(func.inst(i), InstData::Load { .. }) {
                    off |= !func.mem_flags(i).notrap;
                    guarded |= off;
                }
                for r in func.results(i) {
                    unsure[r.index()] = off;
                }
            }
        }
        let soft = kept.is_some() && plan.soft[b.index()];
        if (guarded || soft) && nest.is_none() {
            let open = Nest::open(func, &mut cur, key, &oks, &mut made, &|v| get(&pmap, &plan.rep, v));
            chain.push(cur);
            nest = Some(open);
        }
        for &i in insts.iter().filter(copied) {
            let mut data = func.inst(i).clone();
            data.map_args(|a| get(&pmap, &plan.rep, func.resolve(a)));
            // What needs nothing of a region holds outside of it as well: it is not zero there.
            let within = nest.as_ref().is_some_and(|n| {
                let mut of = match data {
                    InstData::Load { .. } => !func.mem_flags(i).notrap || unsure[func.results(i)[0].index()],
                    _ => !data.is_pure(),
                };
                data.for_each_arg(|a| of |= n.defines(a));
                of
            });
            let ni = func.make_inst(data);
            func.copy_inst_meta(i, ni);
            let at = nest.as_ref().filter(|_| !within).map_or(cur, |n| n.base);
            func.blocks[at.index()].insts.push(ni);
            let (old, new) = (func.results(i).to_vec(), func.results(ni).to_vec());
            for (o, nw) in old.into_iter().zip(new) {
                pmap.insert(o, nw);
                if let Some(nest) = nest.as_mut().filter(|_| within) {
                    nest.defined.push((o, nw));
                }
            }
        }
        if let Some(slot) = kept {
            let cond = brif_cond(func, b);
            let mut c = get(&pmap, &plan.rep, cond);
            let mut slot = slot;
            if let Some(nest) = nest.as_mut().filter(|_| soft) {
                past.push(nest.require(func, &mut cur, b, c, slot));
                chain.push(cur);
                continue;
            }
            let (under, when) = (plan.under[b.index()].filter(|_| nest.is_none()), &plan.when[b.index()]);
            if nest.is_none() && (!when.is_empty() || under.is_some()) {
                // Required only when the fast copy reaches the block: `!reached | holds`.
                let push = |func: &mut Function, data: InstData| {
                    let i = func.make_inst(data);
                    func.blocks[cur.index()].insts.push(i);
                    func.results(i)[0]
                };
                let is = |func: &mut Function, v: Value, slot: usize| {
                    let ty = func.value_type(v);
                    let z = push(func, InstData::Iconst { ty, imm: 0 });
                    let cc = if slot == 0 { IntCC::Ne } else { IntCC::Eq };
                    push(func, InstData::IntCmp { cc, args: [v, z] })
                };
                let mut ok = is(func, c, slot);
                if let Some(on) = reached(func, cur, when, &mut made, &|v| get(&pmap, &plan.rep, v)) {
                    let away = is(func, on, 1);
                    ok = push(func, InstData::Binary { op: BinaryOp::Bor, args: [ok, away] });
                }
                if let Some(d) = under {
                    let away = is(func, oks[&d], 1);
                    ok = push(func, InstData::Binary { op: BinaryOp::Bor, args: [ok, away] });
                }
                c = ok;
                slot = 0;
            }
            let next = func.create_block();
            let mut other = fail;
            if let (Some(kept), true) = (plan.fold[b.index()], plan.way_out.is_some()) {
                let from = |func: &Function, v: Value| {
                    let x = get(&pmap, &plan.rep, v);
                    let before = |d: Block| d != h && d.index() < first_new && cfg.is_reachable(d) && cfg.dominates(d, h);
                    (x != v || def_block(func, &inst_block, v).is_some_and(before)).then_some(x)
                };
                if let Some(x) = early_calls(func, b, 1 - kept, fail, from) {
                    past.push(x);
                    other = x;
                }
            }
            let (then, else_) = if slot == 0 { (next, other) } else { (other, next) };
            let br = func.make_inst(InstData::Brif {
                cond: c,
                then: BlockCall {
                    block: then,
                    args: ValueList::new(),
                },
                else_: BlockCall {
                    block: else_,
                    args: ValueList::new(),
                },
                odds: Odds::default(),
            });
            func.blocks[cur.index()].insts.push(br);
            cur = next;
            chain.push(next);
        }
    }
    if let Some(open) = nest {
        cur = open.close(func, cur, &mut pmap, &mut oks, &mut made);
        chain.push(cur);
    }
    let longer = |func: &mut Function, last: Value, b: Block, most: i64| {
        let int = |func: &mut Function, imm: i64| put(func, b, InstData::Iconst { ty: Type::I32, imm });
        let (times, one, most) = (int(func, LONGER), int(func, 1), int(func, most));
        let n = put(func, b, InstData::Binary { op: BinaryOp::Imul, args: [last, times] });
        let n = put(func, b, InstData::Binary { op: BinaryOp::Iadd, args: [n, one] });
        let less = put(func, b, InstData::IntCmp { cc: IntCC::Slt, args: [n, most] });
        put(func, b, InstData::Select { cond: less, if_true: n, if_false: most })
    };
    if let Some(counts) = counts {
        // What the cut blocks start the original loop with.
        let nest = cfg.natural_loops().iter().any(|l| l.header != h && plan.order.contains(&l.header));
        let stay = put(func, cur, InstData::Iconst { ty: Type::I32, imm: if nest { 1 } else { STAY } });
        vmap.extend(counts.map(|c| (c, stay)));
    }
    let enter = func.make_inst(InstData::Jump { dest: BlockCall { block: fh, args: pp[..].into() } });
    func.blocks[cur.index()].insts.push(enter);
    if let Some(way) = &plan.way_out {
        past.extend(way.copy(func, fail, hp.iter().copied().zip(pp.iter().copied()).collect()));
    }
    if let Some(last) = last {
        let stay = longer(func, last, fail, FAIL_STAY);
        let args = pp.iter().copied().chain([stay, stay]).collect();
        let back = func.make_inst(InstData::Jump { dest: BlockCall { block: h, args } });
        func.blocks[fail.index()].insts.push(back);
    }
    func.blocks[fail.index()].cold = true;

    // The fast copy.
    // Parameters that are some value from before the copy. For what leaves the copy they are
    // defined where the copy's own parameter is, not at that value: between the two the original
    // loop may have run and given the parameter another value.
    let mut bound: Vec<(Value, Value)> = Vec::new();
    let map = |vmap: &FastMap<Value, Value>, v: Value| vmap.get(&v).copied().unwrap_or(v);
    for &b in &plan.order {
        let Some(&g) = gates.get(&b) else { continue };
        let types: Vec<Type> = func.blocks[b.index()].params.iter().map(|&p| func.value_type(p)).collect();
        let args: Vec<Value> = types.into_iter().map(|ty| func.append_block_param(g, ty)).collect();
        let br = func.make_inst(InstData::Brif {
            cond: oks[&plan.gate[b.index()].expect("a region has a last condition")],
            then: BlockCall { block: twin[&b], args: args[..].into() },
            else_: BlockCall { block: b, args: args.into() },
            odds: Odds::default(),
        });
        func.blocks[g.index()].insts.push(br);
    }
    let mut copied = vec![false; plan.fast.len()];
    for &b in &plan.order {
        copied[b.index()] = true;
        let t = twin[&b];
        // (A parameter equal to an earlier value takes that value's copy.)
        let params = func.blocks[b.index()].params.clone();
        for &p in &params {
            if counts.is_some_and(|c| c.contains(&p)) {
                continue;
            }
            let ty = func.value_type(p);
            let np = func.append_block_param(t, ty);
            let known = match (b == h, plan.inv[p.index()], plan.rep.get(&p)) {
                (true, true, _) => Some(pmap[&p]),
                (false, true, Some(&r)) => Some(map(vmap, r)),
                (false, true, None) if plan.pick.contains_key(&p) => Some(pmap[&p]),
                _ => None,
            };
            if known.is_some() && b != h {
                bound.push((p, np));
            }
            vmap.insert(p, known.unwrap_or(np));
        }
        let insts = func.blocks[b.index()].insts.clone();
        for &i in &insts {
            if plan.hoist[i.index()] {
                for &r in func.results(i).to_vec().iter() {
                    vmap.insert(r, pmap[&r]);
                }
                continue;
            }
            let mut data = func.inst(i).clone();
            if let (Some(slot), true, false) = (plan.fold[b.index()], data.is_terminator(), stay.contains(&b)) {
                let kept = data.successors()[slot].clone();
                data = InstData::Jump { dest: kept };
            }
            data.map_args(|a| map(vmap, func.resolve(a)));
            data.for_each_successor_mut(|c| {
                if plan.fast.get(c.block.index()) == Some(&true) {
                    // (A loop inside starts again behind the test for its region.)
                    let gate = gates.get(&c.block).filter(|_| !copied[c.block.index()]);
                    c.block = gate.copied().unwrap_or_else(|| twin[&c.block]);
                }
            });
            let ni = func.make_inst(data);
            func.copy_inst_meta(i, ni);
            func.blocks[t.index()].insts.push(ni);
            let (old, new) = (func.results(i).to_vec(), func.results(ni).to_vec());
            for (o, nw) in old.into_iter().zip(new) {
                vmap.insert(o, nw);
            }
        }
    }

    // Entries of the original loop go to the dispatcher. Its latches count the iteration down
    // and return to the dispatcher at zero.
    let mut placed: Vec<Block> = Vec::new();
    let mut ways = [ph, ph];
    if let Some([hc, hl]) = counts {
        let pre = func.create_block();
        let prep: Vec<Value> = hp
            .iter()
            .map(|&p| {
                let ty = func.value_type(p);
                func.append_block_param(pre, ty)
            })
            .collect();
        let zero = func.make_inst(InstData::Iconst {
            ty: Type::I32,
            imm: 0,
        });
        let zero_v = func.results(zero)[0];
        let go = func.make_inst(InstData::Jump {
            dest: BlockCall {
                block: ph,
                args: prep.iter().copied().chain([zero_v]).collect(),
            },
        });
        func.blocks[pre.index()].insts.extend([zero, go]);

        let lt = func.create_block();
        let lp_params: Vec<Value> = hp
            .iter()
            .map(|&p| {
                let ty = func.value_type(p);
                func.append_block_param(lt, ty)
            })
            .collect();
        let one = func.make_inst(InstData::Iconst {
            ty: Type::I32,
            imm: 1,
        });
        let one_v = func.results(one)[0];
        let add = func.make_inst(InstData::Binary {
            op: BinaryOp::Isub,
            args: [hc, one_v],
        });
        let cn = func.results(add)[0];
        let zero = func.make_inst(InstData::Iconst {
            ty: Type::I32,
            imm: 0,
        });
        let zero_v = func.results(zero)[0];
        let over = func.make_inst(InstData::IntCmp {
            cc: IntCC::Sgt,
            args: [cn, zero_v],
        });
        let over_v = func.results(over)[0];
        let br = func.make_inst(InstData::Brif {
            cond: over_v,
            then: BlockCall {
                block: h,
                args: lp_params.iter().copied().chain([cn, hl]).collect(),
            },
            else_: BlockCall {
                block: ph,
                args: lp_params.iter().copied().chain([hl]).collect(),
            },
            odds: Odds::default(),
        });
        func.blocks[lt.index()]
            .insts
            .extend([one, add, zero, over, br]);
        func.blocks[lt.index()].cold = true;
        placed.push(pre);
        past.push(lt);
        ways = [pre, lt];
    }

    let mut in_loop = vec![false; func.blocks.len()];
    for &b in &lp.blocks {
        in_loop[b.index()] = true;
    }
    for p in cfg.preds[h.index()].iter().copied().chain(news.map(|b| Block(b as u32))) {
        let to = ways[in_loop[p.index()] as usize];
        let Some(t) = func.terminator(p) else { continue };
        func.insts[t.index()].for_each_successor_mut(|c| {
            if c.block == h {
                c.block = to;
            }
        });
    }
    lp.blocks.iter().for_each(|b| func.blocks[b.index()].come_second());
    let at = func
        .layout
        .iter()
        .position(|&b| b == h)
        .unwrap_or(func.layout.len());
    placed.extend(chain);
    placed.extend(past);
    placed.extend(plan.order.iter().flat_map(|b| gates.get(b).copied().into_iter().chain([twin[b]])));
    func.layout.splice(at..at, placed);

    vmap.extend(bound);
    twin
}

/// Give every value defined in the copied `region` a definition wherever both copies now reach
/// a use of it: block parameters where the original value and its copy (`vmap`) meet. ValueList
/// from `n_old` on are the copies'.
pub(crate) fn repair(func: &mut Function, cfg: &Cfg, region: &[Block], vmap: &FastMap<Value, Value>, n_old: usize) {
    repair_where(func, cfg, region, vmap, n_old, false);
}

/// [`repair`] where the copy, too, may be entered anywhere (`amid`), also from what the region leads to.
pub(crate) fn repair_where(func: &mut Function, cfg: &Cfg, region: &[Block], vmap: &FastMap<Value, Value>, n_old: usize, amid: bool) {
    let n = func.blocks.len();
    let inst_block = inst_blocks(func);
    let mut in_loop = vec![false; n];
    for &b in region {
        in_loop[b.index()] = true;
    }
    let origin: FastMap<Value, Value> = if amid { vmap.iter().map(|(&v, &twin)| (twin, v)).collect() } else { FastMap::default() };
    // Uses no longer dominated by their definition: the value and the block, by value.
    let mut broken: Vec<(Value, Block)> = Vec::new();
    for &b in &func.layout {
        if !cfg.is_reachable(b) {
            continue;
        }
        for &i in &func.blocks[b.index()].insts {
            func.inst(i).for_each_arg(|a| {
                if amid {
                    // One dominates a use alone unless it dominates the other, which may come after it then.
                    let v = origin.get(&a).copied().unwrap_or(a);
                    let Some(&twin) = vmap.get(&v) else { return };
                    let other = if v == a { twin } else { v };
                    let (d, o) = (def_block(func, &inst_block, a), def_block(func, &inst_block, other));
                    let sure = |d: Block| d == b || cfg.dominates(d, b) && !o.is_some_and(|o| cfg.is_reachable(o) && cfg.dominates(d, o));
                    if !d.is_some_and(sure) && broken.last() != Some(&(v, b)) {
                        broken.push((v, b));
                    }
                    return;
                }
                if a.index() >= n_old {
                    return;
                }
                let Some(d) = def_block(func, &inst_block, a) else {
                    return;
                };
                if !in_loop[d.index()] || d == b || cfg.dominates(d, b) {
                    return;
                }
                if broken.last() != Some(&(a, b)) {
                    broken.push((a, b));
                }
            });
        }
    }
    if broken.is_empty() {
        return;
    }
    broken.sort_by_key(|u| u.0 .0);
    broken.dedup();
    // What a use block reads instead of a value.
    let mut instead: Vec<(Block, Value, Value)> = Vec::new();
    // By block: the block where ways last met before it, and how many blocks after that one it is.
    // Those that share the first are a tree, in which the ways to a block are those that dominate it.
    let mut chain: Vec<(Block, u32)> = (0..n as u32).map(|b| (Block(b), 0)).collect();
    for &b in &cfg.rpo {
        if let [p] = cfg.preds[b.index()][..] {
            let (top, k) = chain[p.index()];
            chain[b.index()] = (top, k + 1);
        }
    }
    // By block, for the value at hand: the last one that needs it there, and its parameter for it.
    let mut phi = vec![(0u32, Value(0)); n];
    let mut work: Vec<Block> = Vec::new();
    let mut between: Vec<Block> = Vec::new();
    for (turn, uses) in (1u32..).zip(broken.chunk_by(|a, b| a.0 == b.0)) {
        let v = uses[0].0;
        let d = def_block(func, &inst_block, v).expect("a placed definition");
        let twin = vmap.get(&v).map(|&t| func.resolve(t));
        let twin = twin.and_then(|t| Some((def_block(func, &inst_block, t)?, t)));
        let ty = func.value_type(v);
        // The last definition in the first `k` blocks from `top` on the way to `b`.
        let defs = [Some((d, v)), twin].map(|def| def.map(|(d, x)| (chain[d.index()], d, x)));
        let made = |(top, k, b): (Block, u32, Block)| {
            let on_way = |&&((t, at), d, _): &&((Block, u32), Block, Value)| t == top && at < k && cfg.dominates(d, b);
            defs.iter().flatten().filter(on_way).max_by_key(|((_, at), ..)| *at).map(|&(.., x)| x)
        };
        let before = |b: Block| (chain[b.index()].0, chain[b.index()].1, b);
        let after = |b: Block| (chain[b.index()].0, chain[b.index()].1 + 1, b);
        // A parameter where ways meet between the definitions and the uses.
        between.clear();
        work.extend(uses.iter().map(|u| before(u.1)).filter(|&at| made(at).is_none()).map(|at| at.0));
        while let Some(b) = work.pop() {
            let preds = &cfg.preds[b.index()];
            if phi[b.index()].0 == turn || preds.is_empty() {
                continue;
            }
            phi[b.index()] = (turn, func.append_block_param(b, ty));
            between.push(b);
            work.extend(preds.iter().map(|&p| after(p)).filter(|&at| made(at).is_none()).map(|at| at.0));
        }
        let mut undef: Option<Value> = None;
        let mut at = |func: &mut Function, at: (Block, u32, Block)| -> Value {
            made(at).or_else(|| (phi[at.0.index()].0 == turn).then(|| phi[at.0.index()].1)).unwrap_or_else(|| {
                debug_assert!(false, "{v} has no definition reaching {}", at.0);
                *undef.get_or_insert_with(|| zero_of(func, ty))
            })
        };
        for &b in &between {
            for &p in &cfg.preds[b.index()] {
                let a = at(func, after(p));
                let t = func.terminator(p).expect("a predecessor ends in a branch");
                func.insts[t.index()].for_each_successor_mut(|c| {
                    if c.block == b {
                        c.args.push(a);
                    }
                });
            }
        }
        for &(_, u) in uses {
            let r = at(func, before(u));
            instead.push((u, v, r));
        }
        if let Some(z) = undef {
            let e = func.entry();
            let ValueDef::Result(zi, _) = func.values[z.index()].def else {
                unreachable!()
            };
            func.blocks[e.index()].insts.insert(0, zi);
        }
    }
    instead.sort_by_key(|u| u.0 .0);
    let mut now: Vec<Value> = (0..if amid { func.values.len() } else { n_old } as u32).map(Value).collect();
    // (A copy that its block makes itself is what is used there.)
    let twin = |b: Block, v: Value| vmap.get(&v).copied().filter(|&t| amid && def_block(func, &inst_block, t) != Some(b));
    let own = |b: Block, v: Value| amid && def_block(func, &inst_block, v) == Some(b);
    let instead: Vec<(Block, Value, Value)> =
        instead.into_iter().flat_map(|(b, v, r)| [(!own(b, v)).then_some((b, v, r)), twin(b, v).map(|t| (b, t, r))]).flatten().collect();
    for all in instead.chunk_by(|a, b| a.0 == b.0) {
        for &(_, v, r) in all {
            now[v.index()] = r;
        }
        for &i in &func.blocks[all[0].0.index()].insts {
            func.insts[i.index()].map_args(|a| now.get(a.index()).copied().unwrap_or(a));
        }
        for &(_, v, _) in all {
            now[v.index()] = v;
        }
    }
}

fn zero_data(ty: Type) -> InstData {
    match ty {
        Type::F32 => InstData::F32const { bits: 0 },
        Type::F64 => InstData::F64const { bits: 0 },
        Type::V128 => InstData::Vzero,
        t => InstData::Iconst { ty: t, imm: 0 },
    }
}

fn zero_of(func: &mut Function, ty: Type) -> Value {
    let i = func.make_inst(zero_data(ty));
    func.results(i)[0]
}
