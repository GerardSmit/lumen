//! One ordering for synchronous calls, captures and resumable edges.
use super::*;

pub(super) const MAX_BODIES: usize = 64;

/// Visit callees before their callers. A backedge would need an explicit
/// recursion budget and a defined stack-exhaustion outcome at the call site.
#[derive(Default)]
pub(super) struct Order {
    active: BTreeSet<usize>,
    pub(super) steps: Vec<usize>,
    height: BTreeMap<usize, u32>,
    pub(super) callbacks: BTreeSet<usize>,
}

impl Order {
    pub(super) fn visit<T>(
        &mut self, bodies: &[T], n: usize,
        edges: &impl Fn(&T) -> Result<Vec<(usize, bool)>, String>,
    ) -> Result<u32, String> {
        if let Some(&h) = self.height.get(&n) { return Ok(h); }
        let body = bodies.get(n).ok_or("unknown managed callee")?;
        if !self.active.insert(n) { return Err("recursive managed call needs a depth budget".into()); }
        let mut height = 1;
        for (target, callback) in edges(body)? {
            if callback { self.callbacks.insert(target); }
            height = height.max(1 + self.visit(bodies, target, edges)?);
        }
        if height > aot_abi::MAX_CALL_DEPTH { return Err("managed call graph too deep".into()); }
        self.active.remove(&n);
        self.steps.push(n);
        self.height.insert(n, height);
        Ok(height)
    }
}
