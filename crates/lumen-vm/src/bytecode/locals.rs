//! Definite initialization for front ends that lower checked local reads.
//! Only the front end knows which instructions can put an uninitialized
//! marker in a slot. The control-flow analysis is independent of its value.

/// Effect on local initialization, before translating to register bytecode.
/// A store must clear the marker on every path that reaches its successor.
#[derive(Clone, Copy)]
pub enum LocalFlow {
    Next,
    Reset(u8),
    Store(u8),
    Branch(usize),
    Jump(usize),
    Exit,
    /// Normal fallthrough here. An exception may also enter the target
    /// with any local that has a reset still uninitialized.
    Handler(usize),
    /// Hidden control flow without a known set of possible targets.
    Unknown,
}

/// Locals for which an uninitialized read is possible before a given instruction.
/// All locals start initialized. Every possible reset must be reported.
pub struct PendingLocals {
    reset: [u64; 4],
    stride: usize,
    before: Vec<u64>,
}

impl PendingLocals {
    /// Follow each reset only until a definite store. A visited (pc, slot)
    /// pair also cuts off back edges. Bound the total work and auxiliary
    /// storage for large inputs and fall back to checking every reset slot
    /// if the budget runs out or the front end cannot describe all edges.
    pub fn analyze(len: usize, flow: impl Fn(usize) -> LocalFlow) -> Self {
        use LocalFlow::*;
        let mut reset = [0; 4];
        let mut stride = 0;
        let mut unknown = false;
        let mut handlers = Vec::new();
        for pc in 0..len {
            match flow(pc) {
                Reset(s) => {
                    let word = (s / 64) as usize;
                    reset[word] |= 1 << (s % 64);
                    stride = stride.max(word + 1);
                }
                Handler(t) if t <= len && len <= 1 << 20 => handlers.push(t),
                Handler(_) | Unknown => unknown = true,
                _ => {}
            }
        }
        let conservative = || Self {
            reset,
            stride,
            before: Vec::new(),
        };
        if stride == 0 || unknown || len > (1 << 20) / stride {
            return conservative();
        }
        let mut before = vec![0; len * stride];
        let mut budget = 256 + 8 * len;
        let mut work = Vec::new();
        let mut seeded = [0u64; 4];
        for start in 0..len {
            let Reset(slot) = flow(start) else { continue };
            let mask = 1 << (slot % 64);
            // Give each handler all possible incoming markers, including
            // resets inside the protected region. Normal fallthrough keeps
            // its own facts. Charge duplicate handler entries to the budget.
            let word = &mut seeded[(slot / 64) as usize];
            if *word & mask == 0 {
                *word |= mask;
                let Some(left) = budget.checked_sub(handlers.len()) else {
                    return conservative();
                };
                budget = left;
                work.extend_from_slice(&handlers);
            }
            work.push(start + 1);
            while let Some(mut pc) = work.pop() {
                while pc < len {
                    let bits = &mut before[pc * stride + (slot / 64) as usize];
                    if *bits & mask != 0 {
                        break;
                    }
                    if budget == 0 {
                        return conservative();
                    }
                    budget -= 1;
                    *bits |= mask;
                    match flow(pc) {
                        Store(s) if s == slot => break,
                        Exit => break,
                        Branch(target) => work.push(target),
                        Jump(target) => {
                            pc = target;
                            continue;
                        }
                        _ => {}
                    }
                    pc += 1;
                }
            }
        }
        Self {
            reset,
            stride,
            before,
        }
    }

    /// Does reading this slot here still require the language's check?
    pub fn needs_check(&self, pc: usize, slot: u8) -> bool {
        let word = (slot / 64) as usize;
        let mask = 1 << (slot % 64);
        self.reset[word] & mask != 0
            && (self.before.is_empty() || self.before[pc * self.stride + word] & mask != 0)
    }
}

#[cfg(test)]
mod tests {
    use super::{LocalFlow::*, *};

    fn analyze(ops: &[LocalFlow]) -> PendingLocals {
        PendingLocals::analyze(ops.len(), |pc| ops[pc])
    }

    #[test]
    fn one_missing_store_keeps_the_check_at_a_join() {
        let p = analyze(&[
            Reset(0),
            Reset(193),
            Branch(4),
            Store(0),
            Store(193),
            Next,
            Store(0),
            Next,
        ]);
        assert!(p.needs_check(5, 0));
        assert!(!p.needs_check(5, 193));
        assert!(!p.needs_check(7, 0));
        assert!(!p.needs_check(4, 192));
    }

    #[test]
    fn resets_reach_back_edges_but_not_terminators() {
        let p = analyze(&[Next, Store(2), Next, Reset(2), Branch(0), Exit, Next]);
        assert!(p.needs_check(0, 2));
        assert!(!p.needs_check(2, 2));
        assert!(!p.needs_check(6, 2));
    }

    #[test]
    fn exceptional_entries_are_unknown_without_poisoning_normal_fallthrough() {
        let p = analyze(&[
            Reset(1),
            Store(1),
            Handler(8),
            Next,
            Reset(70),
            Store(70),
            Next,
            Jump(10),
            Next,
            Store(1),
            Next,
            Exit,
        ]);
        assert!(!p.needs_check(3, 1));
        assert!(!p.needs_check(6, 70));
        assert!(p.needs_check(8, 1));
        assert!(p.needs_check(8, 70));
        assert!(!p.needs_check(10, 1));
        assert!(p.needs_check(10, 70));
        assert!(!p.needs_check(10, 2));
    }

    #[test]
    fn hidden_edges_and_excessive_work_are_conservative() {
        let p = analyze(&[Reset(3), Store(3), Unknown, Next]);
        assert!(p.needs_check(3, 3));
        assert!(!p.needs_check(3, 1));
        let p = PendingLocals::analyze(500, |pc| if pc < 100 { Reset(pc as u8) } else { Next });
        assert!(p.needs_check(0, 99));
    }
}
