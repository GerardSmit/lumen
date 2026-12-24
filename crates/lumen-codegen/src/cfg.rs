//! Control-flow analyses: reverse postorder, dominators and natural-loop depth.

use crate::ir::{Block, Function, Inst, InstData};

/// Per-block lists in one allocation, indexed by block number.
pub struct Adj {
    ranges: Vec<(u32, u32)>,
    items: Vec<Block>,
}

impl Adj {
    fn with_blocks(n: usize) -> Adj {
        Adj {
            ranges: vec![(0, 0); n],
            items: Vec::new(),
        }
    }
}

impl std::ops::Index<usize> for Adj {
    type Output = [Block];
    #[inline]
    fn index(&self, i: usize) -> &[Block] {
        let (start, len) = self.ranges[i];
        &self.items[start as usize..(start + len) as usize]
    }
}

pub struct Loop {
    pub header: Block,
    /// The header first, then the rest in reverse postorder.
    pub(crate) blocks: Vec<Block>,
    pub latches: Vec<Block>,
}

fn find_loops(cfg: &Cfg) -> Vec<Loop> {
    let mut mark = vec![u32::MAX; cfg.idom.len()];
    let mut loops = Vec::new();
    let mut work = Vec::new();
    for &h in &cfg.rpo {
        let latches: Vec<Block> = cfg.preds[h.index()]
            .iter()
            .copied()
            .filter(|&p| cfg.dominates(h, p))
            .collect();
        if latches.is_empty() {
            continue;
        }
        let id = loops.len() as u32;
        let mut blocks = vec![h];
        mark[h.index()] = id;
        work.clear();
        work.extend(latches.iter().copied());
        while let Some(x) = work.pop() {
            if mark[x.index()] == id {
                continue;
            }
            mark[x.index()] = id;
            blocks.push(x);
            work.extend(cfg.preds[x.index()].iter().copied());
        }
        blocks.sort_by_key(|b| cfg.rpo_index[b.index()]);
        loops.push(Loop {
            header: h,
            blocks,
            latches,
        });
    }
    // Natural loops nest. A smaller body precedes any enclosing loop.
    loops.sort_by_key(|lp| lp.blocks.len());
    loops
}

pub struct Cfg {
    /// Computed during dominance construction. A forward-only graph has no cycles.
    forward: bool,
    /// All consumers share this until the first control-flow edit discards the CFG.
    loops: std::sync::OnceLock<Vec<Loop>>,
    children: std::sync::OnceLock<Adj>,
    /// Reachable blocks in reverse postorder from the entry.
    pub rpo: Vec<Block>,
    /// Position of each block in `rpo`, or `usize::MAX` when unreachable.
    pub rpo_index: Vec<usize>,
    pub preds: Adj,
    pub succs: Adj,
    /// Immediate dominator; the entry is its own, unreachable blocks have `None`.
    pub idom: Vec<Option<Block>>,
    /// Loop nesting depth (0 outside loops); filled by [`Cfg::with_loops`].
    pub loop_depth: Vec<u32>,
    /// Preorder number and subtree size of each block in the dominator tree.
    dom_pre: Vec<u32>,
    dom_size: Vec<u32>,
}

/// The blocks the entry reaches, indexed by block number.
pub fn reachable(func: &Function) -> Vec<bool> {
    let mut seen = vec![false; func.blocks.len()];
    if func.layout.is_empty() {
        return seen;
    }
    let entry = func.entry();
    seen[entry.index()] = true;
    let mut work = vec![entry];
    while let Some(b) = work.pop() {
        for s in func.successors(b) {
            if !seen[s.index()] {
                seen[s.index()] = true;
                work.push(s);
            }
        }
    }
    seen
}

impl Cfg {
    /// Blocks, edges and dominators.
    pub fn new(func: &Function) -> Cfg {
        let n = func.blocks.len();
        let mut succs = Adj::with_blocks(n);
        let mut preds = Adj::with_blocks(n);
        // List where `b` goes, each block once, and count the ways into those. The offsets of the
        // predecessors are unused until the prefix sum below: they have each target's last source,
        // so a large branch table costs one pass, even with repeated targets.
        let mut list = |b: Block, succs: &mut Adj| {
            let start = succs.items.len();
            let mark = b.0 + 1;
            for x in func.successors(b) {
                let (last, count) = &mut preds.ranges[x.index()];
                if *last != mark {
                    *last = mark;
                    *count += 1;
                    succs.items.push(x);
                }
            }
            succs.ranges[b.index()] = (start as u32, (succs.items.len() - start) as u32);
            start
        };

        let mut rpo = Vec::with_capacity(func.layout.len());
        // The same walk in preorder, with the preorder number of each block's tree parent.
        let mut order: Vec<Block> = Vec::with_capacity(func.layout.len());
        let mut parent: Vec<u32> = Vec::with_capacity(func.layout.len());
        let mut visited = vec![false; n];
        if !func.layout.is_empty() {
            let entry = func.entry();
            // A block, which of the listed ones it goes to next, and its number.
            let mut stack = vec![(entry, list(entry, &mut succs), 0u32)];
            order.push(entry);
            parent.push(0);
            visited[entry.index()] = true;
            while let Some(&mut (b, ref mut next, number)) = stack.last_mut() {
                let (start, len) = succs.ranges[b.index()];
                if *next < (start + len) as usize {
                    let s = succs.items[*next];
                    *next += 1;
                    if !visited[s.index()] {
                        visited[s.index()] = true;
                        stack.push((s, list(s, &mut succs), order.len() as u32));
                        order.push(s);
                        parent.push(number);
                    }
                } else {
                    rpo.push(b);
                    stack.pop();
                }
            }
            rpo.reverse();
        }
        let mut rpo_index = vec![usize::MAX; n];
        for (i, &b) in rpo.iter().enumerate() {
            rpo_index[b.index()] = i;
        }

        let mut total = 0u32;
        for r in &mut preds.ranges {
            r.0 = total;
            total += r.1;
            r.1 = 0;
        }
        preds.items = vec![Block(0); total as usize];
        let mut forward = true;
        for (i, &b) in rpo.iter().enumerate() {
            for &s in &succs[b.index()] {
                forward &= rpo_index[s.index()] > i;
                let r = &mut preds.ranges[s.index()];
                preds.items[(r.0 + r.1) as usize] = b;
                r.1 += 1;
            }
        }

        let mut idom: Vec<Option<Block>> = vec![None; n];
        // Where every edge        let mut idom: Vec<Option<Block>> = vec![None; n];
        // In the preorder of the walk, a block's number exceeds its dominators'.
        for (&b, &d) in order.iter().zip(&immediate_dominators(&order, parent, &preds)) {
            idom[b.index()] = Some(order[d as usize]);
        }

        // A dominator precedes what it dominates in reverse postorder, so subtree sizes
        // accumulate backwards and preorder numbers forwards.
        let mut dom_size = vec![1u32; n];
        for &b in rpo.iter().skip(1).rev() {
            if let Some(d) = idom[b.index()] {
                dom_size[d.index()] += dom_size[b.index()];
            }
        }
        let mut dom_pre = vec![0u32; n];
        let mut next = vec![1u32; n];
        for &b in rpo.iter().skip(1) {
            if let Some(d) = idom[b.index()] {
                dom_pre[b.index()] = dom_pre[d.index()] + next[d.index()];
                next[d.index()] += dom_size[b.index()];
            }
        }

        Cfg {
            forward,
            loops: Default::default(),
            children: Default::default(),
            rpo,
            rpo_index,
            preds,
            succs,
            idom,
            loop_depth: vec![0; n],
            dom_pre,
            dom_size,
        }
    }

    /// [`Cfg::new`] plus loop nesting depths.
    pub fn with_loops(func: &Function) -> Cfg {
        let mut cfg = Cfg::new(func);
        cfg.compute_loops();
        cfg
    }

    /// One natural loop per header, in inner-first order. Irreducible
    /// cycles with no dominating header deliberately do not qualify.
    pub fn natural_loops(&self) -> &[Loop] {
        if self.forward {
            return &[];
        }
        self.loops.get_or_init(|| find_loops(self))
    }

    pub fn is_reachable(&self, b: Block) -> bool {
        self.rpo_index[b.index()] != usize::MAX
    }

    /// Whether `a` dominates `b` (reflexive).
    #[inline]
    pub fn dominates(&self, a: Block, b: Block) -> bool {
        if !self.is_reachable(b) {
            return true;
        }
        if !self.is_reachable(a) {
            return false;
        }
        let (pa, pb) = (self.dom_pre[a.index()], self.dom_pre[b.index()]);
        pa <= pb && pb < pa + self.dom_size[a.index()]
    }

    /// The number of `b` in a walk of the dominator tree that has a block before those below it, in the
    /// order of [`Cfg::cached_dom_children`], and the first number after those.
    pub(crate) fn dom_span(&self, b: Block) -> (u32, u32) {
        let start = self.dom_pre[b.index()];
        (start, start + self.dom_size[b.index()])
    }

    /// Whether every cycle has one block that all ways into it come through.
    pub(crate) fn is_reducible(&self) -> bool {
        self.forward
            || self.rpo.iter().all(|&b| {
                let back = |p: &&Block| self.rpo_index[p.index()] >= self.rpo_index[b.index()];
                self.preds[b.index()].iter().filter(back).all(|&p| self.dominates(b, p))
            })
    }

    /// The nearest block dominating both `a` and `b` (both reachable).
    pub fn common_dominator(&self, a: Block, b: Block) -> Block {
        intersect(&self.idom, &self.rpo_index, a, b)
    }

    /// Children of each block in the dominator tree, in RPO order.
    pub fn dom_children(&self) -> Vec<Vec<Block>> {
        let mut ch = vec![Vec::new(); self.idom.len()];
        for &b in self.rpo.iter().skip(1) {
            if let Some(d) = self.idom[b.index()] {
                ch[d.index()].push(b);
            }
        }
        ch
    }

    /// Children of each block in the dominator tree, in RPO order.
    pub fn dom_children_adj(&self) -> Adj {
        let n = self.idom.len();
        let mut ch = Adj::with_blocks(n);
        for &b in self.rpo.iter().skip(1) {
            if let Some(d) = self.idom[b.index()] {
                ch.ranges[d.index()].1 += 1;
            }
        }
        let mut total = 0u32;
        for r in &mut ch.ranges {
            r.0 = total;
            total += r.1;
            r.1 = 0;
        }
        ch.items = vec![Block(0); total as usize];
        for &b in self.rpo.iter().skip(1) {
            if let Some(d) = self.idom[b.index()] {
                let r = &mut ch.ranges[d.index()];
                ch.items[(r.0 + r.1) as usize] = b;
                r.1 += 1;
            }
        }
        ch
    }

    /// GVN and range propagation make the same dominator walk. Reuse its
    /// adjacency while the graph is unchanged, including across cleanup passes.
    pub(crate) fn cached_dom_children(&self) -> &Adj {
        self.children.get_or_init(|| self.dom_children_adj())
    }

    fn compute_loops(&mut self) {
        if self.forward {
            return;
        }
        // A back edge p -> h has h dominating p; the loop body is everything reaching p without
        // passing h.
        let mut depth = vec![0u32; self.idom.len()];
        // `mark[b] == stamp` while `b` is in the body being collected (one stamp per back edge).
        let mut mark = vec![0u32; self.idom.len()];
        let mut stamp = 0u32;
        let mut body = Vec::new();
        let mut work = Vec::new();
        for &h in &self.rpo {
            for &p in &self.preds[h.index()] {
                if !self.dominates(h, p) {
                    continue;
                }
                stamp += 1;
                body.clear();
                body.push(h);
                mark[h.index()] = stamp;
                work.clear();
                work.push(p);
                while let Some(x) = work.pop() {
                    if mark[x.index()] == stamp {
                        continue;
                    }
                    mark[x.index()] = stamp;
                    body.push(x);
                    work.extend(self.preds[x.index()].iter().copied());
                }
                for &b in &body {
                    depth[b.index()] += 1;
                }
            }
        }
        self.loop_depth = depth;
    }
}

/// Immediate dominators by preorder number (Georgiadis, "Linear-Time Algorithms for Dominators
/// and Related Problems": semidominators, then nearest common ancestors). Near-linear also
/// where thousands of blocks share one successor.
fn immediate_dominators(order: &[Block], parent: Vec<u32>, preds: &Adj) -> Vec<u32> {
    let n = order.len();
    let mut number = vec![u32::MAX; preds.ranges.len()];
    for (i, b) in order.iter().enumerate() {
        number[b.index()] = i as u32;
    }
    let mut idom = parent.clone();
    let mut ancestor = parent;
    let mut label: Vec<u32> = (0..n as u32).collect();
    let mut semi = label.clone();
    let mut path = Vec::new();
    for v in (1..n).rev() {
        let mut best = idom[v];
        for p in &preds[order[v].index()] {
            // The least semidominator on the tree path of the finished blocks above `p`.
            let mut u = number[p.index()];
            while ancestor[u as usize] > v as u32 {
                path.push(u);
                u = ancestor[u as usize];
            }
            let mut least = label[u as usize];
            let top = ancestor[u as usize];
            while let Some(x) = path.pop() {
                ancestor[x as usize] = top;
                if semi[least as usize] < semi[label[x as usize] as usize] {
                    label[x as usize] = least;
                } else {
                    least = label[x as usize];
                }
            }
            best = best.min(semi[least as usize]);
        }
        semi[v] = best;
    }
    for v in 1..n {
        let mut d = idom[v];
        while d > semi[v] {
            d = idom[d as usize];
        }
        idom[v] = d;
    }
    idom
}

fn intersect(idom: &[Option<Block>], rpo_index: &[usize], mut a: Block, mut b: Block) -> Block {
    while a != b {
        while rpo_index[a.index()] > rpo_index[b.index()] {
            a = idom[a.index()].expect("processed");
        }
        while rpo_index[b.index()] > rpo_index[a.index()] {
            b = idom[b.index()].expect("processed");
        }
    }
    a
}

/// Compute the native block order once for all native backends. Also return
/// the explicit cold paths for call preservation in register allocation.
pub(crate) fn native_layout(f: &Function, cfg: &Cfg) -> (Vec<Block>, Vec<bool>) {
    let mut order: Vec<_> = f
        .layout
        .iter()
        .copied()
        .filter(|&b| cfg.is_reachable(b))
        .collect();
    if !cfg.forward {
        rotate_loops(f, cfg, &mut order);
    }
    let marked = marked_paths(f, cfg);
    (place_cold(f, cfg, order, &marked), marked)
}

/// Move a loop's exit test after its last unconditional latch. The latch
/// then falls through to the test and only the branch back to the body
/// runs each iteration. A dedicated header can travel with its test.
fn rotate_loops(f: &Function, cfg: &Cfg, order: &mut [Block]) {
    use crate::ir::InstData;
    let branch = |b| {
        f.terminator(b)
            .is_some_and(|t| matches!(f.inst(t), InstData::Brif { .. }))
    };
    let jump = |b| match f.inst(f.terminator(b)?) {
        InstData::Jump { dest } => Some(dest.block),
        _ => None,
    };
    let mut pos = vec![usize::MAX; f.blocks.len()];
    for (i, &b) in order.iter().enumerate() {
        pos[b.index()] = i;
    }
    for &header in &f.layout {
        let start = pos[header.index()];
        if start == usize::MAX || header == f.entry() {
            continue;
        }
        let Some((end, latch)) = cfg.preds[header.index()]
            .iter()
            .copied()
            .filter(|&p| cfg.dominates(header, p))
            .map(|p| (pos[p.index()], p))
            .max()
        else {
            continue;
        };
        if end <= start || jump(latch) != Some(header) {
            continue;
        }
        let width = if branch(header) {
            1
        } else {
            let Some(test) = jump(header) else { continue };
            if end <= start + 1
                || pos[test.index()] != start + 1
                || cfg.preds[test.index()] != [header]
                || !branch(test)
            {
                continue;
            }
            2
        };
        order[start..=end].rotate_left(width);
        for (i, &b) in order[start..=end].iter().enumerate() {
            pos[b.index()] = start + i;
        }
    }
}

/// Keep loop bodies together, followed by ordinary exits, then explicitly
/// cold paths. Even in a loop-free function (where every path eventually
/// returns), a frontend's slow paths should come after the normal return.
pub fn sink_cold(f: &Function, cfg: &Cfg, order: Vec<Block>) -> Vec<Block> {
    place_cold(f, cfg, order, &marked_paths(f, cfg))
}

fn place_cold(f: &Function, cfg: &Cfg, order: Vec<Block>, marked: &[bool]) -> Vec<Block> {
    if cfg.forward && !marked.iter().any(|&v| v) {
        return order;
    }
    let exits = (!cfg.forward).then(|| cold_blocks(f, cfg, &order));
    let rank = |b: Block| {
        if b == f.entry() {
            0
        } else if marked[b.index()] {
            2
        } else if exits.as_ref().is_some_and(|e| e[b.index()]) {
            1
        } else {
            0
        }
    };
    if order.windows(2).all(|pair| rank(pair[0]) <= rank(pair[1])) {
        return order;
    }
    let mut result = Vec::with_capacity(order.len());
    for r in 0..=2 {
        result.extend(order.iter().copied().filter(|&b| rank(b) == r));
    }
    result
}

/// The blocks [sink_cold] moves out of the way, indexed by block.
pub fn rarely_run(f: &Function, cfg: &Cfg, order: &[Block]) -> Vec<bool> {
    let mut cold = cold_blocks(f, cfg, order);
    let marked = marked_paths(f, cfg);
    for &b in order {
        cold[b.index()] |= marked[b.index()];
    }
    cold
}

/// A rare path that is the only way through is not rare: where every way on from a block that is
/// not rare comes to a cold one, one of them is unmarked, up to where the ways end (a latch, for the
/// ways around a loop, and a return). That is the cheapest one, of those that do something before.
pub(crate) fn warm_only_ways(f: &mut Function, cfg: &Cfg) {
    if !f.layout.iter().any(|b| f.blocks[b.index()].cold) {
        return;
    }
    let mut ways = Ways {
        inside: vec![false; f.blocks.len()],
        cost: vec![u64::MAX; f.blocks.len()],
        warm: vec![false; f.blocks.len()],
    };
    for lp in cfg.natural_loops() {
        if lp.blocks.iter().any(|b| f.blocks[b.index()].cold) {
            ways.unmark(f, cfg, &lp.blocks, &lp.latches);
        }
    }
    ways.unmark(f, cfg, &cfg.rpo, &[]);
}

/// Per block, the state of [`warm_only_ways`].
struct Ways {
    inside: Vec<bool>,
    /// What the cold blocks on the cheapest way to an end cost, the block included.
    cost: Vec<u64>,
    warm: Vec<bool>,
}

impl Ways {
    /// `blocks` in reverse postorder, the first one the start; they end at `ends`, or without any at
    /// the blocks nothing follows.
    fn unmark(&mut self, f: &mut Function, cfg: &Cfg, blocks: &[Block], ends: &[Block]) {
        use crate::ir::InstData;
        blocks.iter().for_each(|b| self.inside[b.index()] = true);
        for &b in blocks.iter().rev() {
            let data = &f.blocks[b.index()];
            let own = if data.cold {
                let call = |i: &Inst| matches!(f.inst(*i), InstData::Call { .. } | InstData::CallIndirect { .. });
                1 + (data.insts.len() + 64 * data.insts.iter().filter(|i| call(i)).count()) as u64
            } else {
                0
            };
            let end = if ends.is_empty() {
                f.terminator(b).is_some_and(|t| matches!(f.inst(t), InstData::Return { .. }))
            } else {
                ends.contains(&b)
            };
            let on = self.onward(f, cfg, b).map(|s| self.cost[s.index()]).min();
            let rest = if end { 0 } else { on.unwrap_or(u64::MAX) };
            self.cost[b.index()] = rest.saturating_add(own);
        }
        self.warm[blocks[0].index()] = true;
        for &b in blocks {
            if !self.warm[b.index()] {
                continue;
            }
            let mut any = false;
            for s in f.successors(b) {
                if self.is_onward(cfg, b, s) && !self.leads_to_cold(f, cfg, s) {
                    self.warm[s.index()] = true;
                    any = true;
                }
            }
            if any || ends.contains(&b) {
                continue;
            }
            let ends_somewhere = self.onward(f, cfg, b).filter(|s| self.cost[s.index()] != u64::MAX);
            let best = ends_somewhere.min_by_key(|&s| (self.starts_cold(f, cfg, s), self.cost[s.index()]));
            if let Some(s) = best {
                f.blocks[s.index()].cold = false;
                self.warm[s.index()] = true;
            }
        }
        for b in blocks {
            self.inside[b.index()] = false;
            self.warm[b.index()] = false;
            self.cost[b.index()] = u64::MAX;
        }
    }

    /// The blocks after `b` that are no way back.
    fn onward<'a>(&'a self, f: &'a Function, cfg: &'a Cfg, b: Block) -> impl Iterator<Item = Block> + 'a {
        f.successors(b).filter(move |&s| self.is_onward(cfg, b, s))
    }

    fn is_onward(&self, cfg: &Cfg, b: Block, s: Block) -> bool {
        self.inside[s.index()] && cfg.rpo_index[s.index()] > cfg.rpo_index[b.index()]
    }

    /// Whether `b` is cold, or only the edge to such a block.
    fn starts_cold(&self, f: &Function, cfg: &Cfg, mut b: Block) -> bool {
        while !f.blocks[b.index()].cold {
            let only = f.terminator(b).is_some_and(|t| f.blocks[b.index()].insts.first() == Some(&t) && f.inst(t).successors().len() == 1);
            match self.onward(f, cfg, b).next() {
                Some(s) if only => b = s,
                _ => return false,
            }
        }
        true
    }

    /// Whether `b` is cold, or goes to a cold block whatever happens (the miss edge of a guard).
    fn leads_to_cold(&self, f: &Function, cfg: &Cfg, mut b: Block) -> bool {
        loop {
            if f.blocks[b.index()].cold {
                return true;
            }
            let mut on = self.onward(f, cfg, b);
            match (on.next(), on.next()) {
                (Some(s), None) if f.terminator(b).is_some_and(|t| f.inst(t).successors().len() == 1) => b = s,
                _ => return false,
            }
        }
    }
}

/// Explicit cold paths, including all dominated blocks. Every immediate
/// dominator precedes its children in reverse postorder, even in a loop.
fn marked_paths(f: &Function, cfg: &Cfg) -> Vec<bool> {
    let mut marked = vec![false; f.blocks.len()];
    for &b in &cfg.rpo {
        marked[b.index()] = f.blocks[b.index()].cold
            || cfg.idom[b.index()].is_some_and(|d| marked[d.index()])
            || only_from(cfg, b, |p| marked[p.index()]);
    }
    marked
}

/// Whether all ways to `b` but those back to a loop come from blocks that `of` holds for.
fn only_from(cfg: &Cfg, b: Block, of: impl Fn(Block) -> bool) -> bool {
    let mut before = cfg.preds[b.index()]
        .iter()
        .filter(|p| cfg.is_reachable(**p) && cfg.rpo_index[p.index()] < cfg.rpo_index[b.index()])
        .peekable();
    before.peek().is_some() && before.all(|&p| of(p))
}

/// Blocks marked cold by the front end and those they dominate, in `order`.
pub fn marked_cold(f: &Function, cfg: &Cfg, order: &[Block]) -> Vec<bool> {
    let marked = marked_paths(f, cfg);
    let mut cold = vec![false; f.blocks.len()];
    for &b in order {
        cold[b.index()] = marked[b.index()] || f.blocks[b.index()].cold;
    }
    cold
}

/// The blocks of `lp` an iteration rarely runs: marked cold, only reached through such blocks, or
/// only leading to such blocks (a guard's miss edge through a jump).
pub(crate) fn rare_in_loop(f: &Function, cfg: &Cfg, lp: &Loop) -> Vec<bool> {
    let mut inside = vec![false; f.blocks.len()];
    for &b in &lp.blocks {
        inside[b.index()] = true;
    }
    let mut rare = vec![false; f.blocks.len()];
    for &b in &lp.blocks {
        let up = cfg.idom[b.index()].filter(|&d| d != b && inside[d.index()]);
        rare[b.index()] = f.blocks[b.index()].cold
            || up.is_some_and(|d| rare[d.index()])
            || b != lp.header && only_from(cfg, b, |p| rare[p.index()]);
    }
    loop {
        let mut more = false;
        for &b in &lp.blocks {
            if rare[b.index()] || b == lp.header {
                continue;
            }
            let t = f.terminator(b).expect("a loop block ends in a branch");
            let succ = f.inst(t).successors();
            if !succ.is_empty() && succ.iter().all(|c| inside[c.block.index()] && rare[c.block.index()]) {
                rare[b.index()] = true;
                more = true;
            }
        }
        if !more {
            return rare;
        }
    }
}

/// What of the iterations of a loop runs a block at most for the block to be one that few run: tried
/// in this order.
const FEW: [f32; 2] = [1.0 / 4.0, 1.0 / 16.0];

/// What of its iterations may come to those blocks at most.
const LEAVE: f32 = 1.0 / 5.0;

/// The blocks of `lp` that few of its iterations run, by what is known of its branches
/// ([`crate::ir::BlockData::share`]). A way nothing is known of counts as always taken, one from a
/// block that is `rare` ([`rare_in_loop`]) as never, and a loop inside as left by each of its ways out
/// whenever it is entered.
pub(crate) fn seldom_in_loop(f: &Function, cfg: &Cfg, lp: &Loop, rare: &[bool]) -> Option<(Vec<bool>, f32)> {
    const NONE: u32 = u32::MAX;
    let n = f.blocks.len();
    if lp.blocks.iter().all(|b| f.blocks[b.index()].share == 0) {
        return None;
    }
    let mut inside = vec![false; n];
    for b in &lp.blocks {
        inside[b.index()] = true;
    }
    // The innermost loop inside of `lp` that a block is in, and the one around that, by header.
    let (mut inner, mut around) = (vec![NONE; n], vec![NONE; n]);
    for l in cfg.natural_loops().iter().filter(|l| l.header != lp.header && inside[l.header.index()]) {
        let h = l.header.index() as u32;
        for b in &l.blocks {
            match inner[b.index()] {
                NONE => inner[b.index()] = h,
                i if i == b.index() as u32 && around[b.index()] == NONE => around[b.index()] = h,
                _ => {}
            }
        }
    }
    let within = |mut l: u32, of: u32| {
        while l != NONE && l != of {
            l = around[l as usize];
        }
        l == of
    };
    let share = |p: Block, b: Block| {
        let known = |b: Block| match f.blocks[b.index()].share {
            s if s != 0 && cfg.preds[b.index()].len() == 1 => Some(f32::from(s) / 16.0),
            _ => None,
        };
        let Some(InstData::Brif { then, else_, .. }) = f.terminator(p).map(|t| f.inst(t)) else { return 1.0 };
        if then.block == else_.block {
            return 1.0;
        }
        let other = if then.block == b { else_.block } else { then.block };
        known(b).or_else(|| known(other).map(|s| 1.0 - s)).unwrap_or(1.0)
    };
    // The outermost loop inside of `lp` that has `p` but not `b`.
    let left = |p: Block, b: Block| {
        let mut from = inner[p.index()];
        if from == NONE || within(inner[b.index()], from) {
            return None;
        }
        while around[from as usize] != NONE && !within(inner[b.index()], around[from as usize]) {
            from = around[from as usize];
        }
        Some(from as usize)
    };
    let mut often = vec![0f32; n];
    often[lp.header.index()] = 1.0;
    for &b in lp.blocks[1..].iter().filter(|b| !rare[b.index()]) {
        let mut sum = 0.0;
        for &p in cfg.preds[b.index()].iter().filter(|p| inside[p.index()] && cfg.rpo_index[p.index()] < cfg.rpo_index[b.index()]) {
            sum += match left(p, b) {
                Some(header) => often[header],
                None => often[p.index()] * share(p, b),
            };
        }
        // Ways that nothing is known of add up to more than there is where they join.
        let above = cfg.idom[b.index()].expect("a reachable block");
        let most = often[left(above, b).unwrap_or(above.index())];
        often[b.index()] = f32::min(sum, most);
    }
    let top = |b: Block| {
        let (mut top, mut l) = (b.index(), inner[b.index()]);
        while l != NONE {
            (top, l) = (l as usize, around[l as usize]);
        }
        top
    };
    FEW.into_iter().find_map(|few| {
        let mut seldom = vec![false; n];
        let known = lp.blocks[1..].iter().filter(|b| !rare[b.index()]);
        known.for_each(|&b| seldom[b.index()] = often[top(b)] <= few);
        let mut leave = 0.0;
        for &b in lp.blocks.iter().filter(|b| seldom[b.index()]) {
            let into = cfg.preds[b.index()].iter().filter(|p| inside[p.index()] && !seldom[p.index()]);
            leave += into.map(|&p| often[top(p)] * share(p, b)).sum::<f32>();
        }
        (leave > 0.0 && leave <= LEAVE).then_some((seldom, leave))
    })
}

/// Lower priority than the loop body, or explicitly marked cold. When
/// every block leads to an exit only the explicit marks distinguish paths.
pub(crate) fn slow_paths(f: &Function, cfg: &Cfg) -> Vec<bool> {
    let mut slow = marked_paths(f, cfg);
    if !cfg.forward {
        for (s, exit) in slow.iter_mut().zip(cold_blocks(f, cfg, &cfg.rpo)) {
            *s |= exit;
        }
    }
    slow
}

/// The blocks from which every path ends the function (a return or trap).
/// In reverse postorder a backward edge reaches a DFS ancestor and thus a
/// cycle. No path to such an edge is exit-only. All remaining successors
/// are known in one backwards traversal, independent of layout order.
pub fn cold_blocks(f: &Function, cfg: &Cfg, order: &[Block]) -> Vec<bool> {
    let mut cold = vec![false; f.blocks.len()];
    for &b in order {
        cold[b.index()] = cfg.is_reachable(b)
            || f.terminator(b).is_some_and(|t| {
                matches!(f.inst(t), InstData::Return { .. } | InstData::Trap { .. })
            });
    }
    for &b in cfg.rpo.iter().rev() {
        if !cold[b.index()] {
            continue;
        }
        let successors = &cfg.succs[b.index()];
        cold[b.index()] = if successors.is_empty() {
            f.terminator(b).is_some_and(|t| {
                matches!(f.inst(t), InstData::Return { .. } | InstData::Trap { .. })
            })
        } else {
            successors
                .iter()
                .all(|s| cfg.rpo_index[s.index()] > cfg.rpo_index[b.index()] && cold[s.index()])
        };
    }
    cold
}
