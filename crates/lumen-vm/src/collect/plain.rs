//! Boxes that are mostly [plain](GcPayload::drop_words), for the tests of the collectors.
use crate::heap::{Gc, GcPayload, GcScratch, Heap, Visitor};
use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::RefCell;

/// Some have more than what makes them plain.
pub(super) struct Plain {
    scratch: GcScratch,
    id: usize,
    class: Option<Gc<Plain>>,
    edges: [Option<Gc<Plain>>; 2],
    more: Vec<Gc<Plain>>,
    gone: Rc<RefCell<Vec<u8>>>,
}

unsafe impl GcPayload for Plain {
    type HandleAlign = ();
    const SCRATCH_OFFSET: usize = core::mem::offset_of!(Plain, scratch);
    const DIES_IN_ANY_ORDER: bool = true;

    fn trace<V: Visitor<Self>>(&self, from: usize, limit: usize, v: &mut V) -> Option<usize> {
        if from == 0 {
            self.class.iter().chain(self.edges.iter().flatten()).for_each(|e| v.strong(e));
        }
        super::trace_slice(self.more.iter(), from, limit, |e| v.strong(e))
    }

    fn clear(&mut self) {
        self.edges = [None, None];
        self.more.clear();
    }

    unsafe fn drop_words(this: *mut Self, mut later: impl FnMut(Gc<Self>), mut shared: impl FnMut(Gc<Self>)) -> bool {
        let p = &mut *this;
        if !p.more.is_empty() {
            return false;
        }
        p.edges.iter_mut().for_each(|e| drop(e.take().map(&mut later)));
        drop(p.class.take().map(&mut shared));
        core::ptr::drop_in_place(this);
        true
    }
}

impl Drop for Plain {
    fn drop(&mut self) {
        self.gone.borrow_mut()[self.id] += 1;
    }
}

fn random(state: &mut u64) -> usize {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    (*state >> 20) as usize
}

/// Collections with graphs that change at random lose nothing that is alive, and leave no garbage once `all` was run.
/// `turn` is called often and may collect some.
pub(super) fn change_at_random(start: impl Fn(&Heap<Plain>), mut turn: impl FnMut(&Heap<Plain>), mut all: impl FnMut(&Heap<Plain>)) {
    for seed in 1..=8u64 {
        let heap: Box<Heap<Plain>> = Box::new(unsafe { Heap::new() });
        start(&heap);
        let gone = Rc::new(RefCell::new(Vec::new()));
        let node = |class: Option<Gc<Plain>>| {
            gone.borrow_mut().push(0);
            let id = gone.borrow().len() - 1;
            heap.alloc_box(Plain { scratch: GcScratch::new(), id, class, edges: [None, None], more: Vec::new(), gone: gone.clone() })
        };
        let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
        let mut roots: Vec<_> = (0..64).map(|_| node(None)).collect();
        let check = |roots: &[Gc<Plain>], exact: bool| {
            let mut found = vec![false; gone.borrow().len()];
            let mut todo = roots.to_vec();
            while let Some(n) = todo.pop() {
                let n = n.borrow();
                assert_eq!(gone.borrow()[n.id], 0, "seed {seed}");
                if !core::mem::replace(&mut found[n.id], true) {
                    todo.extend(n.class.iter().chain(n.edges.iter().flatten()).chain(&n.more).cloned());
                }
            }
            assert!(gone.borrow().iter().all(|n| *n <= 1), "seed {seed}");
            if exact {
                assert!(gone.borrow().iter().zip(&found).all(|(gone, found)| (*gone == 0) == *found), "seed {seed}");
                assert_eq!(heap.live_objects() as usize, found.iter().filter(|f| **f).count());
            }
        };
        let mut weak = Vec::new();
        for n in 0..40_000 {
            let [i, j, k] = [0; 3].map(|_| random(&mut state) % roots.len());
            // A pair that refers to itself, to boxes of any age, and to a class that may go with it.
            let class = match random(&mut state) % 8 {
                0 => {
                    let class = node(None);
                    class.borrow_mut().edges[0] = Some(class.clone());
                    Some(class)
                }
                1 => Some(roots[k].clone()),
                2 => roots[k].borrow().class.clone(),
                _ => None,
            };
            let (a, b) = (node(class.clone()), node(class));
            a.borrow_mut().edges = [Some(b.clone()), Some(roots[i].clone())];
            b.borrow_mut().edges[0] = Some(a.clone());
            match random(&mut state) % 16 {
                0..=2 => roots[j] = a,
                3 => roots[j].borrow_mut().edges[1] = Some(b),
                4 => b.borrow_mut().more.extend([a.clone(), b.clone(), roots[k].clone()]),
                5 => weak.push((Gc::downgrade(&b), b.borrow().id)),
                6 => roots[i].borrow_mut().edges = [None, None],
                _ => {}
            }
            turn(&heap);
            if n % 4_000 == 0 {
                check(&roots, false);
                assert!(weak.iter().all(|(w, id)| w.upgrade().is_some() == (gone.borrow()[*id] == 0)));
            }
        }
        all(&heap);
        check(&roots, true);
        roots.clear();
        all(&heap);
        check(&roots, true);
    }
}
