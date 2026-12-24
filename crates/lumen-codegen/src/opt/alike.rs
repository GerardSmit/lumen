//! Block parameters that hold, whichever way the block is entered, what the same few computations give for
//! other values at hand there: they are computed in the block, or in front of it, instead of handed on. A
//! copy of some code computes again what that code did, and where the two meet, their results are different
//! values to all that follows, each in a register of its own from there on.
//!
//! What a parameter holds is guessed from two of the ways in, for all of them at once. A guess that one of
//! the ways does not bear out is dropped, until those that are left bear each other out.

use super::{incoming_all, remove_params};
use crate::cfg::Cfg;
use crate::ir::*;
use lumen_common::fasthash::FastMap;

/// Computations of one parameter, at most: those worth less than handing on what they give.
const MOST_OPS: usize = 2;
const MOST_NODES: usize = 8;
/// How far a value is looked into for what it is computed from.
const DEEP: usize = 3;
const ROUNDS: usize = 64;

#[derive(Clone, Copy)]
enum Node {
    /// A value from above the block, or a parameter of it.
    At(Value),
    /// What such an instruction gives for other nodes.
    Of(Inst, [u8; 3]),
}

/// A computation; its last node is what it gives.
type Tree = Vec<Node>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Term {
    Is(Value),
    /// The node of the tree of the parameter with that number.
    Part(u32, u8),
}

/// What an instruction does, apart from what it does it to.
struct View {
    what: (u8, u8, Type, u64),
    inst: Inst,
    args: [Term; 3],
    count: usize,
}

struct Alike<'a> {
    f: &'a Function,
    cfg: &'a Cfg,
    /// By value: 1 + the number of the parameter it is, 0 for others.
    number: Vec<u32>,
    params: Vec<Param>,
    /// By block: what the edges into it pass, one after the other, and how many they are.
    args: Vec<Value>,
    given: Vec<(u32, u32)>,
    home: Vec<Block>,
}

struct Param {
    value: Value,
    block: Block,
    index: usize,
    is: Option<Tree>,
}

/// Compute parameters of `f` where they are used; whether there were any to.
pub(super) fn alike(f: &mut Function, cfg: &Cfg) -> bool {
    f.resolve_aliases();
    let Some(plan) = plan(f, cfg) else { return false };
    let incoming = incoming_all(f);
    let mut front: FastMap<Block, Vec<Inst>> = FastMap::default();
    let mut drop: FastMap<Block, Vec<bool>> = FastMap::default();
    for (p, block, index, to, tree) in plan {
        let mut made: Vec<Value> = Vec::with_capacity(tree.len());
        for node in tree {
            made.push(match node {
                Node::At(v) => v,
                Node::Of(like, of) => {
                    let mut data = f.inst(like).clone();
                    let mut k = 0;
                    data.map_args(|_| {
                        k += 1;
                        made[usize::from(of[k - 1])]
                    });
                    let new = f.make_inst(data);
                    if to == block {
                        front.entry(to).or_default().push(new);
                    } else {
                        let list = &mut f.blocks[to.index()].insts;
                        list.insert(list.len() - 1, new);
                    }
                    f.results(new)[0]
                }
            });
        }
        f.replace_uses(p, made[made.len() - 1]);
        let n = f.blocks[block.index()].params.len();
        drop.entry(block).or_insert_with(|| vec![false; n])[index] = true;
    }
    for (b, new) in front {
        let list = &mut f.blocks[b.index()].insts;
        let old = std::mem::take(list);
        *list = new.into_iter().chain(old).collect();
    }
    for (b, drop) in drop {
        remove_params(f, b, &drop, incoming.of(b));
    }
    f.resolve_aliases();
    true
}

/// The parameters to compute, those that others are computed from before them: each with its block, its
/// place there, the block to compute it in and how.
fn plan(f: &Function, cfg: &Cfg) -> Option<Vec<(Value, Block, usize, Block, Tree)>> {
    let mut a = Alike::new(f, cfg)?;
    a.guess();
    if !a.settle() {
        return None;
    }
    let mut taken = vec![false; a.params.len()];
    for p in 0..a.params.len() {
        taken[p] = a.worth(p) && !a.leads_to(p, p, &taken);
    }
    let mut order = Vec::new();
    let mut seen = vec![false; a.params.len()];
    for p in (0..a.params.len()).filter(|&p| taken[p]) {
        a.after(p, &taken, &mut seen, &mut order);
    }
    let plan = order.into_iter().map(|p| {
        let own = a.tree(p).iter().any(|n| matches!(*n, Node::At(v) if a.param_of(v, a.params[p].block).is_some()));
        let Param { value, block, index, .. } = a.params[p];
        let above = cfg.idom[block.index()].filter(|_| !own && !f.blocks[block.index()].cold);
        (value, block, index, above.unwrap_or(block), a.tree(p).to_vec())
    });
    let plan: Vec<_> = plan.collect();
    (!plan.is_empty()).then_some(plan)
}

impl<'a> Alike<'a> {
    fn new(f: &'a Function, cfg: &'a Cfg) -> Option<Self> {
        let mut number = vec![0u32; f.values.len()];
        let mut params = Vec::new();
        for &b in cfg.rpo.iter().filter(|&&b| b != f.entry()) {
            for (index, &value) in f.blocks[b.index()].params.iter().enumerate() {
                params.push(Param { value, block: b, index, is: None });
                number[value.index()] = params.len() as u32;
            }
        }
        if params.is_empty() {
            return None;
        }
        let incoming = incoming_all(f);
        let (mut args, mut given) = (Vec::new(), vec![(0, 0); f.blocks.len()]);
        for &b in cfg.rpo.iter().filter(|b| !f.blocks[b.index()].params.is_empty()) {
            let edges = incoming.of(b);
            given[b.index()] = (args.len() as u32, edges.len() as u32);
            for &(t, slot) in edges {
                args.extend_from_slice(&f.inst(t).successors()[slot as usize].args);
            }
        }
        let mut home = vec![f.entry(); f.insts.len()];
        for &b in &f.layout {
            for &i in &f.blocks[b.index()].insts {
                home[i.index()] = b;
            }
        }
        Some(Alike { f, cfg, number, params, args, given, home })
    }

    fn arg(&self, b: Block, edge: usize, index: usize) -> Value {
        self.args[self.given[b.index()].0 as usize + edge * self.f.blocks[b.index()].params.len() + index]
    }

    /// Where `v` is in the parameters of `b`, when it is one.
    fn param_of(&self, v: Value, b: Block) -> Option<usize> {
        let n = self.number[v.index()].checked_sub(1)?;
        let p = &self.params[n as usize];
        (p.block == b).then_some(p.index)
    }

    /// Whether `v` is at hand on every way into `b`.
    fn above(&self, v: Value, b: Block) -> bool {
        let at = match self.f.values[v.index()].def {
            ValueDef::Result(i, _) => self.home[i.index()],
            ValueDef::Param(at, _) => at,
            ValueDef::Alias(_) => return false,
        };
        at != b && self.cfg.dominates(at, b)
    }

    /// `t`, or what it is by the guesses on parameters that only pass a value on.
    fn plain(&self, mut t: Term) -> Term {
        for _ in 0..DEEP {
            let (p, node) = match t {
                Term::Is(v) => match self.number[v.index()].checked_sub(1) {
                    Some(p) => (p, None),
                    None => return t,
                },
                Term::Part(p, node) => (p, Some(node)),
            };
            let Some(tree) = &self.params[p as usize].is else { return t };
            let node = node.unwrap_or(tree.len() as u8 - 1);
            match tree[usize::from(node)] {
                Node::At(v) => t = Term::Is(v),
                Node::Of(..) => return Term::Part(p, node),
            }
        }
        t
    }

    fn view(&self, t: Term) -> Option<View> {
        let (inst, parts) = match t {
            Term::Is(v) => match self.f.values[v.index()].def {
                ValueDef::Result(i, 0) => (i, None),
                _ => return None,
            },
            Term::Part(p, node) => match self.params[p as usize].is.as_ref()?[usize::from(node)] {
                Node::Of(i, of) => (i, Some((p, of))),
                Node::At(_) => return None,
            },
        };
        let data = self.f.inst(inst);
        let what = match *data {
            InstData::Iconst { ty, imm } => (0, 0, ty, imm as u64),
            InstData::F64const { bits, .. } => (1, 0, Type::F64, bits),
            InstData::Binary { op, .. } => match op {
                BinaryOp::Iadd | BinaryOp::Isub | BinaryOp::Band | BinaryOp::Bor | BinaryOp::Bxor | BinaryOp::Ishl | BinaryOp::Ushr | BinaryOp::Sshr => {
                    (2, op as u8, self.f.value_type(self.f.results(inst)[0]), 0)
                }
                _ => return None,
            },
            InstData::IntCmp { cc, .. } => (3, cc as u8, Type::I32, 0),
            InstData::FloatCmp { cc, .. } => (4, cc as u8, Type::I32, 0),
            InstData::Convert { op: op @ (ConvOp::Bitcast | ConvOp::Wrap | ConvOp::Sext | ConvOp::Uext), to, .. } => (5, op as u8, to, 0),
            InstData::Select { .. } => (6, 0, self.f.value_type(self.f.results(inst)[0]), 0),
            _ => return None,
        };
        let (mut args, mut count) = ([Term::Part(0, 0); 3], 0);
        data.for_each_arg(|v| {
            args[count] = parts.map_or(Term::Is(v), |(p, of)| Term::Part(p, of[count]));
            count += 1;
        });
        Some(View { what, inst, args, count })
    }

    fn same(&self, x: Term, y: Term, deep: usize) -> bool {
        let (x, y) = (self.plain(x), self.plain(y));
        if x == y {
            return true;
        }
        let (Some(a), Some(b)) = (self.view(x), self.view(y)) else { return false };
        a.what == b.what && (a.count == 0 || deep != 0 && (0..a.count).all(|k| self.same(a.args[k], b.args[k], deep - 1)))
    }

    /// Guess what each parameter holds, from two of the ways in.
    fn guess(&mut self) {
        for p in 0..self.params.len() {
            let Param { block: b, index, .. } = self.params[p];
            let edges = self.given[b.index()].1 as usize;
            if edges < 2 {
                continue;
            }
            // Ways that tell what it is made of say most, then any two that differ.
            let (mut first, mut second) = (None, None);
            for e in 0..edges {
                let t = self.plain(Term::Is(self.arg(b, e, index)));
                if self.view(t).is_some_and(|v| v.count != 0) {
                    match first {
                        None => first = Some((e, t)),
                        Some((_, was)) if was != t => {
                            second = Some((e, t));
                            break;
                        }
                        Some(_) => {}
                    }
                }
            }
            let ways = match (first, second) {
                (Some(x), Some(y)) => (x, Some(y)),
                (Some(x), None) => (x, None),
                _ => {
                    let way = |e| (e, self.plain(Term::Is(self.arg(b, e, index))));
                    (way(0), Some(way(1)))
                }
            };
            let mut tree = Tree::new();
            if self.build(p, DEEP, ways.0, ways.1, &mut tree).is_some() {
                self.params[p].is = Some(tree);
            }
        }
    }

    /// Add to `tree` what gives `x` on the one way into the block of `p`, and `y` on the other, with at most
    /// `deep` computations on one another ([`DEEP`] for all that `p` is).
    fn build(&self, p: usize, deep: usize, x: (usize, Term), y: Option<(usize, Term)>, tree: &mut Tree) -> Option<u8> {
        let Param { block: b, index, .. } = self.params[p];
        let passes = |k: usize, (e, t): (usize, Term)| self.plain(Term::Is(self.arg(b, e, k))) == t;
        let list = &self.f.blocks[b.index()].params;
        // Of two that hold the same the first one stays.
        let others = if deep == DEEP { 0..index } else { 0..list.len() };
        let ty = |t: Term| match t {
            Term::Is(v) => Some(self.f.value_type(v)),
            Term::Part(..) => self.view(t).map(|v| self.f.value_type(self.f.results(v.inst)[0])),
        };
        let mut put = |n: Node| {
            tree.push(n);
            (tree.len() <= MOST_NODES).then(|| tree.len() as u8 - 1)
        };
        for k in others.filter(|&k| k != index) {
            if passes(k, x) && y.is_none_or(|y| passes(k, y)) && ty(x.1) == Some(self.f.value_type(list[k])) {
                return put(Node::At(list[k]));
            }
        }
        if let (Term::Is(v), true) = (x.1, y.is_none_or(|y| y.1 == x.1)) {
            if self.above(v, b) {
                return put(Node::At(v));
            }
        }
        let a = self.view(x.1).filter(|a| a.count == 0 || deep != 0)?;
        let mut of = [0; 3];
        if let Some((_, t)) = y {
            let other = self.view(t)?;
            if a.what != other.what {
                return None;
            }
            for k in 0..a.count {
                of[k] = self.build(p, deep - 1, (x.0, self.plain(a.args[k])), Some((y?.0, self.plain(other.args[k]))), tree)?;
            }
        } else {
            for k in 0..a.count {
                of[k] = self.build(p, deep - 1, (x.0, self.plain(a.args[k])), None, tree)?;
            }
        }
        tree.push(Node::Of(a.inst, of));
        (tree.len() <= MOST_NODES).then(|| tree.len() as u8 - 1)
    }

    /// Drop the guesses that are wrong on some way in as long as there are any. Whether some are left.
    fn settle(&mut self) -> bool {
        for _ in 0..ROUNDS {
            let mut changed = false;
            for p in 0..self.params.len() {
                let Some(tree) = &self.params[p].is else { continue };
                let Param { block: b, index, .. } = self.params[p];
                let holds = (0..self.given[b.index()].1 as usize).all(|e| self.gives(b, e, tree, tree.len() - 1, Term::Is(self.arg(b, e, index))));
                if !holds {
                    self.params[p].is = None;
                    changed = true;
                }
            }
            if !changed {
                return self.params.iter().any(|p| p.is.is_some());
            }
        }
        false
    }

    /// Whether node `k` of `tree` gives `t` when `b` is entered by its edge `e`.
    fn gives(&self, b: Block, e: usize, tree: &Tree, k: usize, t: Term) -> bool {
        match tree[k] {
            Node::At(v) => self.same(Term::Is(self.param_of(v, b).map_or(v, |k| self.arg(b, e, k))), t, DEEP),
            Node::Of(inst, of) => {
                let Some(have) = self.view(self.plain(t)) else { return false };
                let want = self.view(Term::Is(self.f.results(inst)[0]));
                want.is_some_and(|w| w.what == have.what) && (0..have.count).all(|k| self.gives(b, e, tree, usize::from(of[k]), have.args[k]))
            }
        }
    }

    fn tree(&self, p: usize) -> &[Node] {
        self.params[p].is.as_deref().unwrap_or(&[])
    }

    fn worth(&self, p: usize) -> bool {
        let ops = self.tree(p).iter().filter(|n| matches!(**n, Node::Of(i, _) if self.f.const_bits(self.f.results(i)[0]).is_none())).count();
        self.params[p].is.is_some() && ops <= MOST_OPS
    }

    /// The parameters that `p` is computed from.
    fn from(&self, p: usize) -> impl Iterator<Item = usize> + '_ {
        self.tree(p).iter().filter_map(|n| match *n {
            Node::At(v) => self.number[v.index()].checked_sub(1).map(|n| n as usize),
            Node::Of(..) => None,
        })
    }

    /// Whether what `p` is computed from takes `to` in the end, when those `taken` are computed.
    fn leads_to(&self, p: usize, to: usize, taken: &[bool]) -> bool {
        let (mut open, mut seen) = (vec![p], Vec::new());
        while let Some(x) = open.pop() {
            for q in self.from(x) {
                if q == to {
                    return true;
                }
                if taken[q] && !seen.contains(&q) {
                    seen.push(q);
                    open.push(q);
                }
            }
        }
        false
    }

    /// Add `p` to `order`, behind those `taken` that it is computed from.
    fn after(&self, p: usize, taken: &[bool], seen: &mut [bool], order: &mut Vec<usize>) {
        if std::mem::replace(&mut seen[p], true) {
            return;
        }
        for q in self.from(p).filter(|&q| taken[q]) {
            self.after(q, taken, seen, order);
        }
        order.push(p);
    }
}
