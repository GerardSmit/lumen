//! Control-flow analyses: reverse postorder, dominators and natural-loop depth.

use crate::ir::{Block, Function, Inst, InstData};

/// Per-block lists in one allocation, indexed by block number.
pub struct Adj<T = Block> {
    ranges: Vec<(u32, u32)>,
    items: Vec<T>,
}

impl Adj {
    fn with_blocks(n: usize) -> Adj {
        Adj {
            ranges: vec![(0, 0); n],
            items: Vec::new(),
        }
    }
}

impl<T> Adj<T> {
    /// Build rows in order when no predecessor count is known in advance.
    pub(crate) fn ordered(n: usize) -> Self {
        Self { ranges: Vec::with_capacity(n), items: Vec::with_capacity(n) }
    }

    pub(crate) fn clear(&mut self) {
        self.ranges.clear();
        self.items.clear();
    }

    pub(crate) fn rows(&self) -> usize {
        self.ranges.len()
    }

    pub(crate) fn items(&self) -> &[T] {
        &self.items
    }

    pub(crate) fn push_row(&mut self, fill: impl FnOnce(&mut Vec<T>)) {
        let start = self.items.len();
        fill(&mut self.items);
        let end = u32::try_from(self.items.len()).expect("too many edges");
        self.ranges.push((start as u32, end - start as u32));
    }
}

impl<T> std::ops::Index<usize> for Adj<T> {
    type Output = [T];
    #[inline]
    fn index(&self, i: usize) -> &[T] {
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

impl Loop {
    /// Whether it usually goes round at all: some way back to its start is no rare one.
    pub(crate) fn turns(&self, func: &Function) -> bool {
        self.latches.iter().any(|l| !func.blocks[l.index()].cold)
    }
}

fn find_loops(cfg: &Cfg) -> Vec<Loop> {
    // A bit per RPO position. Only the words in the current loop need
    // ordering or clearing, even if other paths lie between its blocks.
    let mut bits = vec![0u64; cfg.rpo.len().div_ceil(64)];
    let mut words = Vec::new();
    let mut loops = Vec::new();
    let mut work = Vec::new();
    for &h in &cfg.rpo {
        let back = cfg.backward_preds(h);
        if back.is_empty() {
            continue;
        }
        let latches: Vec<Block> = back.iter().copied().filter(|&p| cfg.dominates(h, p)).collect();
        if latches.is_empty() {
            continue;
        }
        work.extend_from_slice(&latches);
        work.push(h);
        let mut count = 0;
        while let Some(x) = work.pop() {
            let at = cfg.rpo_index[x.index()];
            let bit = 1u64 << (at % 64);
            let word = &mut bits[at / 64];
            if *word & bit != 0 {
                continue;
            }
            if *word == 0 {
                words.push(at / 64);
            }
            *word |= bit;
            count += 1;
            if x != h {
                work.extend_from_slice(&cfg.preds[x.index()]);
            }
        }
        words.sort_unstable();
        let mut blocks = Vec::with_capacity(count);
        for at in words.drain(..) {
            let mut word = std::mem::take(&mut bits[at]);
            while word != 0 {
                blocks.push(cfg.rpo[at * 64 + word.trailing_zeros() as usize]);
                word &= word - 1;
            }
        }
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
    /// Dominator preorder with siblings in reverse postorder.
    dom_order: Vec<Block>,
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
        let blocks = func.layout.len();
        let mut succs = Adj::with_blocks(n);
        succs.items.reserve(blocks);
        let mut preds = Adj::with_blocks(n);
        for &b in &func.layout {
            let start = succs.items.len();
            // The predecessor offsets are unused until the prefix sum below.
            // Use them to mark each target's last source, so a large branch
            // table costs one pass, even with repeated targets.
            let mark = b.0 + 1;
            func.successors(b).for_each(|x| {
                let last = &mut preds.ranges[x.index()].0;
                if *last != mark {
                    *last = mark;
                    succs.items.push(x);
                }
            });
            succs.ranges[b.index()] = (start as u32, (succs.items.len() - start) as u32);
        }

        let mut rpo = Vec::with_capacity(blocks);
        // The dominator walk needs preorder numbers. Assign them when
        // discovering a block so they serve as the visited set too.
        let mut order = Vec::with_capacity(blocks);
        let mut tree = Vec::with_capacity(blocks);
        let mut preorder = vec![u32::MAX; n];
        if !func.layout.is_empty() {
            let entry = func.entry();
            // Keep each unfinished edge range on the DFS stack. Count
            // predecessors here: exactly the reachable edges are visited.
            let edges = |b: Block| {
                let (start, len) = succs.ranges[b.index()];
                start..start + len
            };
            let mut stack = vec![(entry, edges(entry), 0u32)];
            order.push(entry);
            tree.push(DfsNode::new(0, 0));
            preorder[entry.index()] = 0;
            while let Some((b, range, number)) = stack.last_mut() {
                if let Some(i) = range.next() {
                    let s = succs.items[i as usize];
                    preds.ranges[s.index()].1 += 1;
                    if preorder[s.index()] == u32::MAX {
                        let next = order.len() as u32;
                        preorder[s.index()] = next;
                        order.push(s);
                        tree.push(DfsNode::new(*number, next));
                        stack.push((s, edges(s), next));
                    }
                } else {
                    rpo.push(*b);
                    stack.pop();
                }
            }
            rpo.reverse();
        }
        let mut total = 0u32;
        for r in &mut preds.ranges {
            r.0 = total;
            total += r.1;
            r.1 = 0;
        }
        preds.items = vec![Block(0); total as usize];
        // Predecessors are inserted in RPO. Only an edge to a block
        // already numbered (including itself) goes backwards.
        let mut forward = true;
        let mut rpo_index = vec![usize::MAX; n];
        for (i, &b) in rpo.iter().enumerate() {
            rpo_index[b.index()] = i;
            for &s in &succs[b.index()] {
                forward &= rpo_index[s.index()] == usize::MAX;
                let r = &mut preds.ranges[s.index()];
                preds.items[(r.0 + r.1) as usize] = b;
                r.1 += 1;
            }
        }

        let mut idom = vec![None; n];
        immediate_dominators(&order, &preorder, tree, &preds, &mut idom);

        // A dominator precedes what it dominates in reverse postorder, so subtree sizes
        // accumulate backwards and preorder numbers forwards.
        let mut dom_size = vec![1u32; n];
        for &b in rpo.iter().skip(1).rev() {
            if let Some(d) = idom[b.index()] {
                dom_size[d.index()] += dom_size[b.index()];
            }
        }
        let mut dom_pre = vec![0u32; n];
        let mut next = preorder;
        if let Some(&entry) = rpo.first() {
            next[entry.index()] = 1;
        }
        for &b in rpo.iter().skip(1) {
            if let Some(d) = idom[b.index()] {
                dom_pre[b.index()] = dom_pre[d.index()] + next[d.index()];
                next[b.index()] = 1;
                next[d.index()] += dom_size[b.index()];
                // Reuse DFS storage. The entry stays in position zero.
                order[dom_pre[b.index()] as usize] = b;
            }
        }

        Cfg {
            forward,
            loops: Default::default(),
            dom_order: order,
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

    /// Predecessors are in RPO. Only this suffix can contain latches.
    fn backward_preds(&self, b: Block) -> &[Block] {
        let preds = &self.preds[b.index()];
        let at = self.rpo_index[b.index()];
        let mut start = preds.len();
        while start > 0 && self.rpo_index[preds[start - 1].index()] >= at {
            start -= 1;
        }
        &preds[start..]
    }

    /// A flow graph is reducible if every retreating edge goes to a
    /// dominator. In that case deleting those edges leaves a DAG.
    pub(crate) fn reducible(&self) -> bool {
        self.forward || self.rpo.iter().all(|&h| self.backward_preds(h).iter().all(|&p| self.dominates(h, p)))
    }

    /// Whether `b`, which is reachable, is the header of a natural loop.
    pub(crate) fn heads_loop(&self, b: Block) -> bool {
        !self.forward && self.backward_preds(b).iter().any(|&p| self.dominates(b, p))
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

    /// Share the preorder of the dominator tree across scoped analyses.
    /// No child lists or pending-visit stack are needed.
    pub(crate) fn dom_walk<T>(&self) -> DomWalk<'_, T> {
        DomWalk { cfg: self, next: 0, pending: Vec::new() }
    }

    fn compute_loops(&mut self) {
        if self.forward {
            return;
        }
        // A back edge p -> h has h dominating p; the loop body is everything reaching p without
        // passing h.
        let mut depth = std::mem::take(&mut self.loop_depth);
        // `mark[b] == stamp` while `b` is in the body being collected (one stamp per back edge).
        let mut mark = vec![0u32; self.idom.len()];
        let mut stamp = 0u32;
        let mut work = Vec::new();
        for &h in &self.rpo {
            for &p in self.backward_preds(h) {
                if !self.dominates(h, p) {
                    continue;
                }
                stamp += 1;
                depth[h.index()] += 1;
                mark[h.index()] = stamp;
                work.push(p);
                while let Some(x) = work.pop() {
                    if mark[x.index()] == stamp {
                        continue;
                    }
                    mark[x.index()] = stamp;
                    depth[x.index()] += 1;
                    work.extend_from_slice(&self.preds[x.index()]);
                }
            }
        }
        self.loop_depth = depth;
    }
}

/// Dominator scratch in DFS order. Initialize all four fields as the
/// block is discovered, so neither the parent nor label array needs
/// copying. A block with a single predecessor keeps its initial semi.
struct DfsNode {
    parent: u32,
    ancestor: u32,
    label: u32,
    semi: u32,
}

impl DfsNode {
    fn new(parent: u32, number: u32) -> Self {
        Self { parent, ancestor: parent, label: number, semi: parent }
    }
}

/// Immediate dominators by preorder number (Georgiadis, "Linear-Time Algorithms for Dominators
/// and Related Problems": semidominators, then nearest common ancestors). Near-linear also
/// where thousands of blocks share one successor.
fn immediate_dominators(order: &[Block], number: &[u32], mut tree: Vec<DfsNode>, preds: &Adj, idom: &mut [Option<Block>]) {
    let mut path = Vec::new();
    for v in (1..order.len()).rev() {
        let incoming = &preds[order[v].index()];
        if incoming.len() == 1 {
            continue;
        }
        // The DFS parent is a predecessor, already included in best.
        let mut best = tree[v].parent;
        for p in incoming {
            let mut u = number[p.index()];
            if u <= v as u32 {
                // Still unprocessed: use its preorder number directly.
                best = best.min(u);
                continue;
            }
            // The least semidominator on the tree path of the finished blocks above p.
            while tree[u as usize].ancestor > v as u32 {
                path.push(u);
                u = tree[u as usize].ancestor;
            }
            let mut least = tree[u as usize].label;
            let top = tree[u as usize].ancestor;
            while let Some(x) = path.pop() {
                let x = x as usize;
                tree[x].ancestor = top;
                let here = tree[x].label;
                if tree[least as usize].semi < tree[here as usize].semi {
                    tree[x].label = least;
                } else {
                    least = here;
                }
            }
            best = best.min(tree[least as usize].semi);
        }
        tree[v].semi = best;
    }
    // A dominator always has a smaller preorder number (except for
    // the entry). Reuse parent for the finished immediate dominators.
    for (v, &b) in order.iter().enumerate() {
        let mut d = tree[v].parent;
        while d > tree[v].semi {
            d = tree[d as usize].parent;
        }
        tree[v].parent = d;
        idom[b.index()] = Some(order[d as usize]);
    }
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

pub(crate) enum DomVisit<T> {
    Enter(Block),
    Leave(T),
}

/// A dominator subtree occupies one contiguous interval. Only scopes
/// with changes to undo before visiting another subtree need a mark.
pub(crate) struct DomWalk<'a, T> {
    cfg: &'a Cfg,
    next: usize,
    pending: Vec<(usize, T)>,
}

impl<T> DomWalk<'_, T> {
    /// Undo to this mark after the current block and its descendants.
    /// No undo is emitted after the last block of the walk.
    pub(crate) fn save(&mut self, mark: T) {
        let start = self.next - 1;
        let b = self.cfg.dom_order[start];
        let end = start + self.cfg.dom_size[b.index()] as usize;
        if end < self.cfg.dom_order.len() {
            self.pending.push((end, mark));
        }
    }
}

impl<T> Iterator for DomWalk<'_, T> {
    type Item = DomVisit<T>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.pending.last().is_some_and(|&(end, _)| end == self.next) {
            return Some(DomVisit::Leave(self.pending.pop().unwrap().1));
        }
        let &b = self.cfg.dom_order.get(self.next)?;
        self.next += 1;
        Some(DomVisit::Enter(b))
    }
}

/// Where native code goes, and how rarely it is come to.
pub(crate) struct Native {
    pub order: Vec<Block>,
    /// By block: whether it is on an explicit cold path, for call preservation in register allocation. A loop on
    /// such a path is not for that: it may turn as often as any once it is entered.
    pub rare: Vec<bool>,
    /// By block: whether it heads such a loop.
    pub apart: Vec<bool>,
}

impl Native {
    /// Whether the way from `b` to `to` is rarely gone.
    pub fn rarely(&self, cfg: &Cfg, b: Block, to: Block) -> bool {
        !self.rare[b.index()] && (self.rare[to.index()] || self.apart[to.index()] && !cfg.dominates(to, b))
    }
}

/// Compute the native block order once for all native backends.
pub(crate) fn native_layout(f: &Function, cfg: &Cfg) -> Native {
    let mut order: Vec<_> = f
        .layout
        .iter()
        .copied()
        .filter(|&b| cfg.is_reachable(b))
        .collect();
    if !cfg.forward {
        rotate_loops(f, cfg, &mut order);
    }
    let (runs, apart) = runs(f, cfg);
    Native { order: place_cold(f, cfg, order, &runs), rare: runs.iter().map(|&r| r == Runs::Rarely).collect(), apart }
}

/// The order and block weights used for lowering. The early return
/// pass also needs these weights to decide whether to split a block.
pub(crate) struct Schedule {
    pub order: Vec<Block>,
    pub rare: Vec<bool>,
    pub often: Vec<f64>,
}

impl Native {
    pub(crate) fn schedule(self, f: &Function, cfg: &Cfg) -> Schedule {
        let often = frequencies(f, cfg, |b, to| self.rarely(cfg, b, to));
        Schedule { order: self.order, rare: self.rare, often }
    }
}

/// Where a block is, by how rarely that is come to.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Runs {
    Usually,
    /// In a loop on a cold path, on a way that is usual there.
    Apart,
    Rarely,
}

/// How each block runs, and the headers of the loops that are [`Runs::Apart`].
fn runs(f: &Function, cfg: &Cfg) -> (Vec<Runs>, Vec<bool>) {
    let (loops, nest) = (cfg.natural_loops(), Nest::new(cfg));
    let (mut runs, mut apart) = (vec![Runs::Usually; f.blocks.len()], vec![false; f.blocks.len()]);
    // By loop: how what is around it runs.
    let mut around = vec![Runs::Usually; loops.len()];
    for &b in &cfg.rpo {
        let mut run = if f.blocks[b.index()].cold { Runs::Rarely } else { Runs::Usually };
        if let Some(d) = cfg.idom[b.index()] {
            let left = nest.of(d).take_while(|&l| !nest.of(b).any(|k| k == l)).map(|l| around[l]);
            run = left.fold(run.max(runs[d.index()]), Ord::max);
        }
        if let Some(l) = nest.of(b).next().filter(|&l| loops[l].header == b) {
            around[l] = run;
            if run == Runs::Rarely && loops[l].turns(f) {
                (run, apart[b.index()]) = (Runs::Apart, true);
            }
        }
        runs[b.index()] = run;
    }
    (runs, apart)
}

/// The loops of a graph by the blocks in them.
struct Nest {
    /// The innermost loop of each block, and the loop around each; [`Nest::NONE`] where there is none.
    inner: Vec<usize>,
    around: Vec<usize>,
}

impl Nest {
    const NONE: usize = usize::MAX;

    fn new(cfg: &Cfg) -> Nest {
        const NONE: usize = Nest::NONE;
        let loops = cfg.natural_loops();
        let (mut inner, mut around) = (vec![NONE; cfg.rpo_index.len()], vec![NONE; loops.len()]);
        for (k, lp) in loops.iter().enumerate() {
            for b in &lp.blocks {
                // (Loops around others come after them.)
                let mut at = inner[b.index()];
                if at == NONE {
                    inner[b.index()] = k;
                }
                while at != NONE && at != k {
                    let next = around[at];
                    if next == NONE {
                        around[at] = k;
                    }
                    at = next;
                }
            }
        }
        Nest { inner, around }
    }

    /// The loops that `b` is in, the innermost one first.
    fn of(&self, b: Block) -> impl Iterator<Item = usize> + '_ {
        let some = |k: usize| (k != Nest::NONE).then_some(k);
        std::iter::successors(some(self.inner[b.index()]), move |&k| some(self.around[k]))
    }
}

/// Move a loop's exit test after its last unconditional latch. The latch
/// then falls through to the test and only the branch back to the body
/// runs each iteration. A dedicated header can travel with its test.
fn rotate_loops(f: &Function, cfg: &Cfg, order: &mut [Block]) {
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
    let runs: Vec<Runs> = marked_paths(f, cfg).iter().map(|&m| if m { Runs::Rarely } else { Runs::Usually }).collect();
    place_cold(f, cfg, order, &runs)
}

fn place_cold(f: &Function, cfg: &Cfg, order: Vec<Block>, runs: &[Runs]) -> Vec<Block> {
    if cfg.forward && !runs.contains(&Runs::Rarely) {
        return order;
    }
    let exits = (!cfg.forward).then(|| cold_blocks(f, cfg, &order));
    let rank = |b: Block| {
        if b == f.entry() {
            0
        } else if runs[b.index()] != Runs::Usually {
            1 + runs[b.index()] as u8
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
    for r in 0..=3 {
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
/// not rare is marked cold, the cheapest one is unmarked, up to where the ways end (a latch, for the
/// ways around a loop, and a return). What is only marked because another copy is tried first is as good a way
/// as that one, and where it is the way, so is all that is usual there.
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
        ways.unmark(f, cfg, &lp.blocks, &lp.latches);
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
        if !blocks.iter().any(|b| f.blocks[b.index()].cold) {
            return;
        }
        blocks.iter().for_each(|b| self.inside[b.index()] = true);
        for &b in blocks.iter().rev() {
            let data = &f.blocks[b.index()];
            let own = if data.cold && data.second == 0 {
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
            let on = self.onward(cfg, b).map(|s| self.cost[s.index()]).min();
            let rest = if end { 0 } else { on.unwrap_or(u64::MAX) };
            self.cost[b.index()] = rest.saturating_add(own);
        }
        self.warm[blocks[0].index()] = true;
        let mut on = Vec::new();
        for &b in blocks {
            if !self.warm[b.index()] {
                continue;
            }
            on.clear();
            on.extend(self.onward(cfg, b));
            let mut any = false;
            for &s in &on {
                if !self.leads_to_cold(f, cfg, s) {
                    self.warm[s.index()] = true;
                    any = true;
                }
            }
            let ends_here = |s: &Block| self.cost[s.index()] != u64::MAX;
            let best = on.iter().copied().min_by_key(|s| self.cost[s.index()]).filter(|_| !any && !ends.contains(&b)).filter(ends_here);
            // Which copies are the ones that run here.
            let copy = f.blocks[b.index()].second.max(best.map_or(0, |s| f.blocks[s.index()].second));
            for s in on.iter().copied().filter(ends_here) {
                let to = &mut f.blocks[s.index()];
                if best == Some(s) || to.cold && (1..=copy).contains(&to.second) {
                    to.cold = false;
                    self.warm[s.index()] = true;
                }
            }
        }
        for b in blocks {
            self.inside[b.index()] = false;
            self.warm[b.index()] = false;
            self.cost[b.index()] = u64::MAX;
        }
    }

    /// The blocks after `b` that are no way back.
    fn onward<'a>(&'a self, cfg: &'a Cfg, b: Block) -> impl Iterator<Item = Block> + 'a {
        cfg.succs[b.index()].iter().copied().filter(move |s| self.inside[s.index()] && cfg.rpo_index[s.index()] > cfg.rpo_index[b.index()])
    }

    /// Whether `b` is cold, or goes to a cold block whatever happens (the miss edge of a guard).
    fn leads_to_cold(&self, f: &Function, cfg: &Cfg, mut b: Block) -> bool {
        loop {
            if f.blocks[b.index()].cold {
                return true;
            }
            let mut on = self.onward(cfg, b);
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
        marked[b.index()] =
            f.blocks[b.index()].cold || cfg.idom[b.index()].is_some_and(|d| marked[d.index()]);
    }
    marked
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

/// The blocks of `lp` an iteration rarely runs: marked cold, only reached through such a block, or
/// only leading to such blocks (a guard's miss edge through a jump).
pub(crate) fn rare_in_loop(f: &Function, cfg: &Cfg, lp: &Loop) -> Vec<bool> {
    let mut inside = vec![false; f.blocks.len()];
    for &b in &lp.blocks {
        inside[b.index()] = true;
    }
    let mut rare = vec![false; f.blocks.len()];
    for &b in &lp.blocks {
        let up = cfg.idom[b.index()].filter(|&d| d != b && inside[d.index()]);
        rare[b.index()] = f.blocks[b.index()].cold || up.is_some_and(|d| rare[d.index()]);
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

/// How many loops each block is in.
pub(crate) fn loop_depths(f: &Function, cfg: &Cfg) -> Vec<u32> {
    let mut depth = vec![0; f.blocks.len()];
    cfg.natural_loops().iter().flat_map(|l| &l.blocks).for_each(|b| depth[b.index()] += 1);
    depth
}

/// The share of a way that is rarely gone, and of one out of a loop, next to one that is as likely as others.
const RARELY: f64 = 1.0 / 1024.0;
const LEAVES: f64 = 1.0 / 7.0;
/// The most iterations a loop is taken to run.
const TRIPS: f64 = 64.0;
/// Bounds of what a block is estimated to run.
const OFTEN: f64 = (1u64 << 24) as f64;
const SELDOM: f64 = RARELY * RARELY;

/// How often blocks run, estimated from [`crate::ir::Odds`] and `cold` ones being rare.
struct Flow<'a> {
    cfg: &'a Cfg,
    /// The ways on from each block, with their shares: `ways[of[b].0..of[b].1]`.
    of: Vec<(u32, u32)>,
    ways: Vec<(Block, f64)>,
    /// How often each block runs.
    often: Vec<f64>,
    /// How often the loop a block heads is gone through each time; 1 for others.
    turns: Vec<f64>,
}

impl Flow<'_> {
    /// Go through `blocks`, in reverse postorder, the first one run once. How often it is come back to.
    fn run(&mut self, blocks: &[Block]) -> f64 {
        let Flow { cfg, of, ways, often, turns } = self;
        blocks.iter().for_each(|b| often[b.index()] = 0.0);
        let start = blocks[0];
        let mut back = 0.0;
        for &b in blocks {
            let own = &mut often[b.index()];
            *own = if b == start { 1.0 } else { (*own * turns[b.index()]).clamp(SELDOM, OFTEN) };
            let own = *own;
            let (from, to) = of[b.index()];
            for &(s, share) in &ways[from as usize..to as usize] {
                if s == start {
                    back += own * share;
                } else if !cfg.dominates(s, b) {
                    often[s.index()] += own * share;
                }
            }
        }
        back
    }
}

/// How often each block runs each time the function does, estimated. `rarely` tells of the way from one block to
/// another whether it is rarely gone.
pub(crate) fn frequencies(f: &Function, cfg: &Cfg, rarely: impl Fn(Block, Block) -> bool) -> Vec<f64> {
    let loops = cfg.natural_loops();
    let n = f.blocks.len();
    let nest = Nest::new(cfg);
    let mut flow = Flow { cfg, of: vec![(0, 0); n], ways: Vec::with_capacity(2 * n), often: vec![0.0; n], turns: vec![1.0; n] };
    for &b in &cfg.rpo {
        let Some(t) = f.terminator(b) else { continue };
        let next = f.inst(t).successors();
        let known = match f.inst(t) {
            InstData::Brif { odds, .. } if odds.0 != 0 => Some(f64::from(odds.0) / 256.0),
            _ => None,
        };
        let l = nest.of(b).next();
        let from = flow.ways.len();
        let mut all = 0.0;
        for (slot, c) in next.iter().enumerate() {
            let share = match known {
                _ if rarely(b, c.block) => RARELY,
                Some(odds) => if slot == 0 { odds } else { 1.0 - odds },
                _ if l.is_some_and(|l| nest.of(c.block).all(|k| k != l)) => LEAVES,
                _ => 1.0,
            };
            all += share;
            flow.ways.push((c.block, share));
        }
        for (s, share) in &mut flow.ways[from..] {
            // (A rare way stays one also when there is no other.)
            if !rarely(b, *s) {
                *share /= all;
            }
        }
        flow.of[b.index()] = (from as u32, flow.ways.len() as u32);
    }
    for lp in loops {
        let head = &f.blocks[lp.header.index()];
        let turns = match head.trips {
            0 => 1.0 / (1.0 - flow.run(&lp.blocks).min(1.0 - 1.0 / TRIPS)),
            n => f64::from(n),
        };
        flow.turns[lp.header.index()] = turns;
    }
    if !cfg.rpo.is_empty() {
        flow.run(&cfg.rpo);
    }
    flow.often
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
