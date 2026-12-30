//! The paths through a function.
use super::{Function, Op, Reg};

/// Where an error continues.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Handler {
    /// The first instruction of the handler.
    pub at: usize,
    /// The register that receives the exception.
    pub value: Reg,
    /// It also runs when a suspended function is closed.
    pub cleanup: bool,
}

/// The active handlers at some point, innermost last.
type Handlers = Vec<Handler>;

/// An instruction under one set of active handlers: `(state, instruction)`. Paths that reach an
/// instruction with different handlers are separate nodes.
pub type Node = (usize, usize);

/// Nesting no source program reaches. A path that enters handlers without leaving them does.
const MAX_HANDLERS: usize = 256;
/// An instruction that no path reaches in a state.
const UNSEEN: u32 = u32::MAX;

pub struct Flow {
    /// Every reachable node, with the state after it, in order.
    pub nodes: Vec<(Node, usize)>,
    /// Per state, the state after every instruction reached in it.
    seen: Vec<Vec<u32>>,
    states: Vec<Handlers>,
    /// The handler of the whole function.
    base: Handlers,
    start: usize,
    none: usize,
}

/// Where ordinary control continues after an instruction.
pub fn successors(at: usize, op: &Op) -> impl Iterator<Item = usize> {
    (!op.ends()).then_some(at + 1).into_iter().chain(op.target())
}

impl Flow {
    pub fn of(f: &Function) -> Result<Self, String> {
        if f.frame_handler.is_none() && !f.code.iter().any(|i| matches!(i.op, Op::Enter { .. } | Op::Leave)) { return Self::without_handlers(f); }
        let base: Handlers = f.frame_handler.into_iter().collect();
        let mut flow = Self { nodes: Vec::new(), seen: Vec::new(), states: vec![], base: base.clone(), start: 0, none: 0 };
        flow.start = flow.id(base);
        flow.none = flow.id(vec![]);
        let mut work = vec![flow.entry()];
        work.extend(f.frame_handler.map(|h| (flow.none, h.at)));
        while let Some((state, at)) = work.pop() {
            let i = f.code.get(at).ok_or_else(|| format!("control leaves the function at {at}"))?;
            if flow.seen.len() <= state { flow.seen.resize(state + 1, Vec::new()); }
            let seen = &mut flow.seen[state];
            if seen.is_empty() { seen.resize(f.code.len(), UNSEEN); }
            if seen[at] != UNSEEN { continue; }
            let fail = |why: &str| Err(format!("line {}, at {at}: {why}", i.at.line));
            let out = match i.op {
                Op::Enter { handler, value, cleanup } => {
                    work.push(flow.node(state, handler));
                    let mut active = flow.states[state].clone();
                    active.push(Handler { at: handler, value, cleanup });
                    if active.len() > MAX_HANDLERS { return fail("handlers pile up in a loop"); }
                    flow.id(active)
                }
                Op::Leave => {
                    let mut active = flow.states[state].clone();
                    if active.pop().is_none() { return fail("leaves a handler that was not entered"); }
                    flow.id(active)
                }
                _ => state,
            };
            flow.seen[state][at] = out as u32;
            for to in successors(at, &i.op) { work.push(flow.node(out, to)); }
        }
        let seen = std::mem::take(&mut flow.seen);
        for (state, outs) in seen.iter().enumerate() {
            flow.nodes.extend(outs.iter().enumerate().filter(|e| *e.1 != UNSEEN).map(|(at, &out)| ((state, at), out as usize)));
        }
        Ok(flow)
    }

    fn without_handlers(f: &Function) -> Result<Self, String> {
        let mut seen = vec![false; f.code.len()];
        let mut work = vec![0];
        while let Some(mut at) = work.pop() {
            loop {
                let i = f.code.get(at).ok_or_else(|| format!("control leaves the function at {at}"))?;
                if std::mem::replace(&mut seen[at], true) { break; }
                work.extend(i.op.target());
                if i.op.ends() { break; }
                at += 1;
            }
        }
        let nodes = seen.iter().enumerate().filter(|s| *s.1).map(|(at, _)| ((0, at), 0)).collect();
        Ok(Self { nodes, seen: Vec::new(), states: vec![vec![]], base: vec![], start: 0, none: 0 })
    }

    /// Whether no error is ever caught.
    pub fn plain(&self) -> bool { self.states.iter().all(Vec::is_empty) }

    /// The number of a set of handlers.
    pub fn id(&mut self, handlers: Handlers) -> usize {
        self.states.iter().position(|s| *s == handlers).unwrap_or_else(|| {
            self.states.push(handlers);
            self.states.len() - 1
        })
    }
    pub fn handlers(&self, state: usize) -> &[Handler] { &self.states[state] }
    /// The state without handlers.
    pub fn none(&self) -> usize { self.none }
    /// The state in which the function starts.
    pub fn start(&self) -> usize { self.start }
    /// The node at which the function starts.
    pub fn entry(&self) -> Node { self.node(self.start, 0) }

    /// The node entered by ordinary control that reaches an instruction in `state`.
    pub fn node(&self, state: usize, at: usize) -> Node { if self.ends(state, at) { (self.none, at) } else { (state, at) } }
    /// Whether ordinary control falls into the handler of the function, which guards nothing.
    pub fn ends(&self, state: usize, at: usize) -> bool {
        self.base.first().is_some_and(|h| h.at == at) && self.states[state] == self.base
    }
}
