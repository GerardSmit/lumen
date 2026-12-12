//! The object heap and cycle collector, end to end: deterministic death, PEP 442 finalizers,
//! weak references, generations and the `gc` module.

use lumen_py::{Interp, Output};
use std::cell::RefCell;
use std::rc::Rc;

#[derive(Default)]
struct Captured {
    out: Vec<u8>,
    err: Vec<u8>,
}

struct Capture(Rc<RefCell<Captured>>);

impl Output for Capture {
    fn write_stdout(&mut self, bytes: &[u8]) {
        self.0.borrow_mut().out.extend_from_slice(bytes);
    }

    fn write_stderr(&mut self, bytes: &[u8]) {
        self.0.borrow_mut().err.extend_from_slice(bytes);
    }
}

/// Runs `src` on a thread with a `stack`-byte stack and checks its output and exit status.
fn check(src: &'static str, expected: &'static str, stack: usize) {
    std::thread::Builder::new()
        .stack_size(stack)
        .spawn(move || {
            let cap = Rc::new(RefCell::new(Captured::default()));
            let mut it = Interp::new();
            it.set_output(Box::new(Capture(cap.clone())));
            let code = it.run_source(src, "<heap>");
            it.flush_out();
            let c = cap.borrow();
            let out = String::from_utf8_lossy(&c.out);
            assert_eq!(code, 0, "stderr: {}", String::from_utf8_lossy(&c.err));
            assert_eq!(out, expected);
        })
        .unwrap()
        .join()
        .unwrap();
}

/// Objects die when their last reference goes: `__del__` and weakref callbacks run right there.
#[test]
fn del_runs_at_refcount_zero() {
    check(
        r#"import weakref
log = []
class A:
    def __init__(self, n): self.n = n
    def __del__(self): log.append(self.n)
a = A(1); del a
print(log)
def f():
    x = A(2)
    log.append("body")
f()
print(log)
o = A(3); w = weakref.ref(o, lambda r: log.append("cb3")); o = None
print(log)
class H: pass
h = H(); h.a = A(4); h.a = None
print(log)
l = [A(5)]; l.clear()
print(log)
d = {"k": A(6)}; del d["k"]
print(log)
t = (A(7),); del t
print(log)
def g():
    A(8)
    log.append("after temp")
g()
print(log)
"#,
        r#"[1]
[1, 'body', 2]
[1, 'body', 2, 3, 'cb3']
[1, 'body', 2, 3, 'cb3', 4]
[1, 'body', 2, 3, 'cb3', 4, 5]
[1, 'body', 2, 3, 'cb3', 4, 5, 6]
[1, 'body', 2, 3, 'cb3', 4, 5, 6, 7]
[1, 'body', 2, 3, 'cb3', 4, 5, 6, 7, 8, 'after temp']
"#,
        1 << 26,
    );
}

/// PEP 442: a finalizer runs once and may resurrect its object (or others in its cycle).
#[test]
fn finalizers_may_resurrect() {
    check(
        r#"import gc
gc.collect()
saved = []
class P:
    def __init__(self, n): self.n = n
    def __del__(self):
        saved.append(self)
p = P(1); del p
print(len(saved), saved[0].n, gc.is_finalized(saved[0]))
saved.clear()
print(len(saved))
c = P(2); c.me = c; del c
n = gc.collect()
print(n, len(saved), saved[0].me is saved[0])
saved[0].me = None
saved.clear()
print(gc.collect())
class Q:
    def __del__(self):
        global keep
        keep = self.peer
a = Q(); b = Q(); a.peer = b; b.peer = a
del a, b
print(gc.collect(), type(keep).__name__, type(keep.peer).__name__)
keep = None
print(gc.collect())
"#,
        r#"1 1 True
0
0 1 True
0
0 Q Q
4
"#,
        1 << 26,
    );
}

/// Weak references to cyclic garbage are cleared, and the callbacks of live ones called, before finalizers.
#[test]
fn weakref_callbacks_during_collection() {
    check(
        r#"import gc, weakref
gc.collect()
log = []
class N: pass
a = N(); b = N(); a.o = b; b.o = a
wa = weakref.ref(a, lambda r: log.append(("a", r() is None)))
wb = weakref.ref(b, lambda r: log.append(("b", r() is None)))
del a, b
print(log, wa() is not None)
print(gc.collect())
print(sorted(log), wa(), wb())
log.clear()
c = N(); c.self = c
c.w = weakref.ref(c, lambda r: log.append("self-cb"))
del c
gc.collect()
print(log)
d = {}
x = N(); x.me = x
r = weakref.ref(x, lambda ref: d.setdefault("seen", True))
del x
gc.collect()
print(d)
"#,
        r#"[] True
4
[('a', True), ('b', True)] None None
[]
{'seen': True}
"#,
        1 << 26,
    );
}

/// Cycles of objects with `__del__` (and suspended generators) are finalized and freed.
#[test]
fn cycles_with_finalizers() {
    check(
        r#"import gc
gc.collect()
log = []
class F:
    def __init__(self, n): self.n = n
    def __del__(self): log.append((self.n, self.peer is not None))
a = F("a"); b = F("b"); a.peer = b; b.peer = a
del a, b
print(log)
print(gc.collect())
print(sorted(log))
log.clear()
class G:
    def __init__(self, n): self.n = n; self.peer = None
    def __del__(self): log.append(self.n)
ring = [G(i) for i in range(5)]
for i in range(5): ring[i].peer = ring[(i + 1) % 5]
del ring, i
print(gc.collect(), sorted(log))
log.clear()
def gen(box):
    try:
        yield 1
    finally:
        log.append("gen closed")
box = []
g = gen(box); next(g); box.append(g)
del g, box
gc.collect()
print(log)
"#,
        r#"[]
4
[('a', True), ('b', True)]
10 [0, 1, 2, 3, 4]
['gen closed']
"#,
        1 << 26,
    );
}

/// `gc.collect` return values per generation, counts, thresholds, callbacks, `DEBUG_SAVEALL`.
#[test]
fn gc_module_counts() {
    check(
        r#"import gc
gc.collect()
gc.disable()
print(gc.isenabled())
class N: pass
for k in range(3):
    a = N(); b = N(); a.o = b; b.o = a
    del a, b
print(gc.collect())
l = []; l.append(l); del l
print(gc.collect(0))
x = []; x.append(x)
gc.collect(0)
del x
print(gc.collect(0), gc.collect(1), gc.collect(2))
print(gc.get_threshold())
gc.set_threshold(500, 5)
print(gc.get_threshold())
gc.set_threshold(700, 10, 10)
before = gc.get_count()[0]
junk = [[] for _ in range(50)]
print(gc.get_count()[0] - before >= 50)
gc.collect()
print(gc.get_count())
gc.enable()
print(gc.isenabled())
print([sorted(s) for s in gc.get_stats()][0])
calls = []
def cb(phase, info): calls.append((phase, info["generation"], info["collected"]))
gc.callbacks.append(cb)
z = []; z.append(z); del z
gc.collect()
gc.callbacks.remove(cb)
print(calls)
gc.set_debug(gc.DEBUG_SAVEALL)
s = []; s.append(s); del s
print(gc.collect(), len(gc.garbage), gc.garbage[0][0] is gc.garbage[0])
gc.set_debug(0)
gc.garbage[0].clear(); gc.garbage.clear()
o = []
print(gc.is_tracked(o), any(x is o for x in gc.get_objects()), gc.get_referents([o]) == [o])
holder = [o]
print(any(r is holder for r in gc.get_referrers(o)))
"#,
        r#"False
12
1
0 1 0
(700, 10, 10)
(500, 5, 10)
True
(0, 0, 0)
True
['collected', 'collections', 'uncollectable']
[('start', 2, 0), ('stop', 2, 1)]
1 1 True
True True True
True
"#,
        1 << 26,
    );
}

/// `gc.freeze` moves every tracked object out of reach of collections until `gc.unfreeze`.
#[test]
fn gc_freeze() {
    check(
        r#"import gc
gc.collect()
class N: pass
a = N(); a.me = a
gc.freeze()
print(gc.get_freeze_count() > 0)
del a
print(gc.collect())
gc.unfreeze()
print(gc.get_freeze_count())
print(gc.collect())
b = []
gc.freeze()
print(any(x is b for x in gc.get_objects()), gc.is_tracked(b))
gc.unfreeze()
print(any(x is b for x in gc.get_objects(generation=2)))
"#,
        r#"True
0
0
2
False True
True
"#,
        1 << 26,
    );
}

/// Threads allocate in and collect the one heap, which moves with the GIL.
#[test]
fn threads_share_one_heap() {
    check(
        r#"import gc, threading
log = []
class D:
    def __init__(self, n): self.n = n
    def __del__(self): log.append(self.n)
def work(k):
    for i in range(200):
        a = D(k); a.me = a
        del a
        if i % 50 == 0:
            gc.collect()
ts = [threading.Thread(target=work, args=(k,)) for k in range(4)]
for t in ts: t.start()
for t in ts: t.join()
gc.collect()
print(len(log), sorted(set(log)))
"#,
        r#"800 [0, 1, 2, 3]
"#,
        1 << 26,
    );
}

/// Freeing a million-deep structure (by refcount, or by the collector clearing it) takes bounded
/// native stack: teardown past a nesting limit is deferred.
#[test]
fn deep_structures_free_without_stack_overflow() {
    check(
        r#"class Node:
    __slots__ = ("next",)
head = None
for i in range(1000000):
    n = Node(); n.next = head; head = n
head = None
print("linked list freed")
l = []
for i in range(1000000):
    l = [l]
l = None
print("nested lists freed")
d = None
for i in range(300000):
    d = {"d": d}
del d
print("nested dicts freed")
import gc
x = None
for i in range(200000):
    x = [x]
x[0] if False else None
y = [x]; x.append(y)
del x, y
print(gc.collect() > 0)
"#,
        r#"linked list freed
nested lists freed
nested dicts freed
True
"#,
        8 << 20,
    );
}
