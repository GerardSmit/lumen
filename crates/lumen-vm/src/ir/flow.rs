//! The paths through a function.
use super::{Function, Op, Reg};
use std::collections::BTreeMap;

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

pub struct Flow {
    /// Every reachable node, with the state after it.
    pub nodes: BTreeMap<Node, usize>,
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
        let base: Handlers = f.frame_handler.into_iter().collect();
        let mut flow = Self { nodes: BTreeMap::new(), states: vec![], base: base.clone(), start: 0, none: 0 };
        flow.start = flow.id(base);
        flow.none = flow.id(vec![]);
        let mut work = vec![flow.entry()];
        work.extend(f.frame_handler.map(|h| (flow.none, h.at)));
        while let Some((state, at)) = work.pop() {
            if flow.nodes.contains_key(&(state, at)) { continue; }
            let i = f.code.get(at).ok_or_else(|| format!("control leaves the function at {at}"))?;
            let fail = |why: &str| Err(format!("line {}, at {at}: {why}", i.at.line));
            let mut active = flow.states[state].clone();
            match i.op {
                Op::Enter { handler, value, cleanup } => {
                    work.push(flow.node(state, handler));
                    active.push(Handler { at: handler, value, cleanup });
                    if active.len() > MAX_HANDLERS { return fail("handlers pile up in a loop"); }
                }
                Op::Leave if active.pop().is_none() => return fail("leaves a handler that was not entered"),
                _ => {}
            }
            let out = flow.id(active);
            flow.nodes.insert((state, at), out);
            for to in successors(at, &i.op) { work.push(flow.node(out, to)); }
        }
        Ok(flow)
    }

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
