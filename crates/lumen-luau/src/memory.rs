//! What the scripts of a runtime hold, and the limit on it ([`Runtime::set_heap_limit`]).
//!
//! Every runtime has a heap of its own, which is the thread's while the runtime runs. What scripts
//! make is counted as they make it, which costs little and tells when they may hold too much. What
//! they do hold is then measured by going through all of it, and collected if that is too much.
//!
//! A single step may make at most about as much as it is given, so the check that follows it is soon
//! enough. What can make more out of less asks first ([`Runtime::make_room`]).

use std::cell::{Cell, OnceCell};
use std::rc::Rc;
use std::sync::Arc;

use lumen_common::fasthash::FastSet;
use lumen_vm::bytecode::Proto;
use lumen_vm::collect::compact::Workspace;
use lumen_vm::footprint::{self, block};
use lumen_vm::heap::{Gc, Heap, CHUNK_BYTES};
use lumen_vm::string::{ByteStr, StrCore};

use crate::error::{LResult, LuauError};
use crate::obj::{new_heap_state, HeapState, LuauHeap, Obj, ObjKind};
use crate::runtime::{Continuation, Runtime, VmThread};
use crate::stdlib::string::MAX_STRING;
use crate::table::KeyError;
use crate::value::Value;

/// Requests of fewer bytes are served unseen.
pub(crate) const SMALL: usize = 4 << 10;

/// The least that can be made between two measurements, as a part of the limit.
const LEAST: usize = 32;

/// What a heap may hold, and what is known about what it holds.
#[derive(Default)]
pub(crate) struct Meter {
    /// 0 without a limit.
    limit: Cell<usize>,
    /// The most bytes of a single allocation, 0 without such a limit.
    pub(crate) single: Cell<usize>,
    /// What was held when the limit was set, which does not count.
    base: Cell<usize>,
    /// What can be made since the last measurement before the next one.
    room: Cell<usize>,
    /// What was made since then, but for what [`footprint::made`] tells while this is the thread's heap.
    made: Cell<usize>,
    /// The bytes of the slabs then.
    slabs: Cell<usize>,
    /// How many calls into the runtime there are.
    running: Cell<u32>,
    /// See [`Working`].
    working: Cell<usize>,
}

impl Meter {
    /// As new, for another runtime.
    fn reset(&self) {
        let Meter { limit, single, base, room, made, slabs, running: _, working: _ } = self;
        [limit, single, base, room, made, slabs].into_iter().for_each(|n| n.set(0));
    }
}

impl HeapState {
    pub(crate) fn is_limited(&self) -> bool {
        self.meter.limit.get() != 0
    }

    pub(crate) fn limit(&self) -> usize {
        self.meter.limit.get()
    }

    /// What can still be made before what is held has to be measured.
    #[inline]
    pub(crate) fn left(&self) -> usize {
        let meter = &self.meter;
        if meter.limit.get() == 0 {
            return usize::MAX;
        }
        let grown = self.heap.slab_bytes().saturating_sub(meter.slabs.get());
        meter.room.get().saturating_sub(meter.made.get() + footprint::made() + grown + meter.working.get())
    }

    /// Whether `bytes` in one piece are more than there may be in all.
    pub(crate) fn refuses(&self, bytes: usize) -> bool {
        let over = |limit: &Cell<usize>| limit.get() != 0 && bytes > limit.get();
        over(&self.meter.limit) || over(&self.meter.single)
    }

    fn is_current(&self) -> bool {
        LuauHeap::try_with(|now| std::ptr::eq(now, self)).unwrap_or(false)
    }
}

thread_local! {
    /// What the host still has of runtimes that are gone. It counts for none.
    static KEPT: OnceCell<Arc<HeapState>> = const { OnceCell::new() };
}

impl Drop for HeapState {
    fn drop(&mut self) {
        if self.heap.live_objects() > 0 {
            let _ = KEPT.try_with(|kept| kept.get_or_init(new_heap_state).heap.absorb(&self.heap));
        }
    }
}

/// Collect what the host had of runtimes that are gone. Call it where [`Runtime::collect_gc`] may be.
pub(crate) fn collect_kept() {
    let _ = KEPT.try_with(|kept| {
        if let Some(kept) = kept.get().filter(|kept| kept.heap.live_objects() > 0) {
            let _ = Workspace::default().collect(&kept.heap);
            kept.heap.release_unused();
        }
    });
}

/// Make `state` the thread's heap.
fn put(state: Arc<HeapState>) -> Option<Arc<HeapState>> {
    let made = footprint::take();
    let before = LuauHeap::put(state);
    if let Some(before) = &before {
        before.meter.made.set(before.meter.made.get().saturating_add(made));
    }
    before
}

/// Bytes that a native keeps while a function that it called runs, which count for the runtime until this is dropped.
pub(crate) struct Working(Option<(Arc<HeapState>, usize)>);

impl Drop for Working {
    #[inline]
    fn drop(&mut self) {
        if let Some((heap, bytes)) = &self.0 {
            heap.meter.working.set(heap.meter.working.get() - bytes);
        }
    }
}

/// A call into a runtime, whose heap is the thread's until this is dropped. It stays so after that if
/// no other runtime is in the middle of a call.
pub(crate) struct Entered {
    heap: Arc<HeapState>,
    before: Option<Arc<HeapState>>,
}

impl Entered {
    #[cold]
    #[inline(never)]
    fn new(heap: Arc<HeapState>) -> Entered {
        let before = if heap.is_current() { None } else { put(heap.clone()) };
        heap.meter.running.set(heap.meter.running.get() + 1);
        Entered { heap, before: before.filter(|b| b.meter.running.get() > 0) }
    }

    /// Into a new heap, or the thread's if no runtime has it and nothing is in it.
    pub(crate) fn fresh() -> Entered {
        let now = LuauHeap::handle();
        let free = Arc::strong_count(&now) == 2 && now.heap.live_objects() == 0;
        if free {
            now.meter.reset();
        }
        Entered::new(if free { now } else { new_heap_state() })
    }

    pub(crate) fn heap(&self) -> Arc<HeapState> {
        self.heap.clone()
    }
}

impl Drop for Entered {
    fn drop(&mut self) {
        self.heap.meter.running.set(self.heap.meter.running.get() - 1);
        if let Some(before) = self.before.take() {
            put(before);
        }
    }
}

/// Goes through what a heap holds, twice for [`footprint::strings`].
struct Walk<'a> {
    heap: &'a Heap<Obj>,
    /// Only the first time are sizes added up, and functions and tables looked for.
    first: bool,
    bytes: usize,
    functions: Vec<Rc<Proto<Runtime>>>,
    /// Tables of other heaps: a script could keep in them what does not fit its own.
    others: Vec<Gc<Obj>>,
    seen: FastSet<usize>,
}

impl Walk<'_> {
    fn add(&mut self, bytes: usize) {
        if self.first {
            self.bytes += bytes;
        }
    }

    fn function(&mut self, proto: &Rc<Proto<Runtime>>) {
        if self.first && self.seen.insert(Rc::as_ptr(proto) as usize) {
            self.functions.push(proto.clone());
        }
    }

    fn value(&mut self, value: &Value, text: &mut dyn FnMut(&StrCore)) {
        match value {
            Value::Str(s) => text(s.core()),
            Value::Table(t) => self.table(t),
            _ => {}
        }
    }

    fn table(&mut self, t: &Gc<Obj>) {
        if self.first && !self.heap.owns(t) && self.seen.insert(Gc::word(t)) {
            self.others.push(t.clone());
        }
    }

    fn values<'v>(&mut self, values: impl IntoIterator<Item = &'v Value>, text: &mut dyn FnMut(&StrCore)) {
        values.into_iter().for_each(|v| self.value(v, text));
    }

    fn list(&mut self, values: &Vec<Value>, text: &mut dyn FnMut(&StrCore)) {
        self.add(block(values.capacity() * size_of::<Value>()));
        self.values(values, text);
    }

    fn thread(&mut self, th: &VmThread, text: &mut dyn FnMut(&StrCore)) {
        self.add(th.bytes());
        self.values(th.held(), text);
    }

    fn object(&mut self, object: &Gc<Obj>, text: &mut dyn FnMut(&StrCore)) {
        let Ok(object) = object.try_borrow() else { return };
        match &object.kind {
            ObjKind::Table(t) => {
                self.add(t.bytes());
                let boxes = t.each(&mut *text, |t| self.table(t));
                self.add(boxes * crate::value::BOX_BYTES);
            }
            ObjKind::Closure(f) => {
                self.add(block(f.cl.upvals.bytes()));
                self.values(&*f.cl.upvals, text);
                self.function(&f.cl.proto);
            }
            ObjKind::Native(n) => self.list(&n.upvals, text),
            ObjKind::Userdata(u) => self.add(block(size_of_val(&*u.data))),
            ObjKind::Unfinished(u) => {
                let kept = u.kept();
                self.add(block(size_of_val(&**u)) + block(kept.bytes));
                kept.objects.iter().for_each(|t| self.table(t));
                self.values(kept.each_value(), text);
                kept.texts.iter().for_each(|kept| text(kept.core()));
            }
            ObjKind::Thread(t) => {
                self.add(block(size_of_val(&**t)));
                if let Some(th) = &t.th {
                    self.thread(th, text);
                }
                self.value(&t.func, text);
                self.values(&t.err, text);
                match &t.cont {
                    Some(Continuation::Run(cont)) => self.add(block(size_of_val(&**cont))),
                    Some(Continuation::Call(f)) => self.value(f, text),
                    Some(Continuation::Resumed(..)) | None => {}
                }
                self.list(&t.finalizers, text);
                t.given.iter().for_each(|list| self.list(list, text));
                self.add(block(t.dead_frames.capacity() * size_of::<(Value, u32)>()));
                for f in t.finishing.iter() {
                    [&f.args, &f.left, &f.result].into_iter().for_each(|list| self.list(list, text));
                }
            }
            ObjKind::Buffer(b) => self.add(block(b.store.len())),
            ObjKind::Upval(u) => self.value(&u.value, text),
            ObjKind::Class(c) => {
                self.add(block(size_of_val(&**c)));
                self.add(c.names_bytes());
                self.list(&c.statics, text);
            }
            ObjKind::Object(o) => self.list(&o.members, text),
        }
    }

    /// What was found on the way.
    fn rest(&mut self, text: &mut dyn FnMut(&StrCore)) {
        let mut at = 0;
        while let Some(p) = self.functions.get(at).cloned() {
            at += 1;
            if self.first {
                self.bytes += p.bytes();
                p.parts().iter().for_each(|p| self.function(p));
            }
            self.values(&*p.consts, text);
        }
        let mut at = 0;
        while let Some(t) = self.others.get(at).cloned() {
            at += 1;
            self.add(size_of::<lumen_vm::heap::GcBox<Obj>>());
            self.object(&t, text);
        }
    }
}

pub(crate) fn out_of_memory() -> LuauError {
    KeyError::Memory.error()
}

impl Runtime {
    /// Run `f` with the heap of this runtime as the thread's: the tables, functions and userdata that
    /// it makes then belong to this runtime and count for its limit, whatever ran last. A native that a
    /// script calls needs no such thing.
    pub fn within<R>(&mut self, f: impl FnOnce(&mut Runtime) -> R) -> R {
        let _in = self.enter();
        f(self)
    }

    /// See [`Entered`]. None if the runtime runs already.
    #[inline]
    pub(crate) fn enter(&self) -> Option<Entered> {
        let runs = self.heap.meter.running.get() > 0 && self.heap.is_current();
        (!runs).then(|| Entered::new(self.heap.clone()))
    }

    /// The bytes of everything that the scripts hold.
    fn held(&self) -> usize {
        let heap = &self.heap.heap;
        let mut walk =
            Walk { heap, first: true, bytes: 0, functions: Vec::new(), others: Vec::new(), seen: FastSet::default() };
        let text = footprint::strings(|text| {
            heap.for_each_live_gc(|object| walk.object(object, text));
            for &th in self.resumers.iter().chain([&self.th]) {
                // SAFETY: the threads that run, or wait for one they resumed, are alive, and nothing
                // writes to their stacks meanwhile.
                walk.thread(unsafe { &*th }, text);
            }
            self.names.borrow().each(|name| text(name.core()));
            walk.rest(text);
            walk.first = false;
        });
        heap.slab_bytes().saturating_sub(heap.released_bytes()) + walk.bytes + text + self.heap.meter.working.get()
    }

    /// The bytes held since the limit was set, from which the next count starts.
    pub(crate) fn measure(&self) -> usize {
        let HeapState { heap, meter, .. } = &*self.heap;
        let used = self.held().saturating_sub(meter.base.get());
        if self.heap.is_current() {
            footprint::take();
        }
        meter.made.set(0);
        meter.slabs.set(heap.slab_bytes());
        let limit = meter.limit.get();
        // Memory that slabs gave back is taken again without a count.
        let left = limit.saturating_sub(used).saturating_sub(heap.released_bytes());
        meter.room.set(if used > limit { 0 } else { left.max(limit / LEAST) + meter.working.get() });
        self.spend_ticks(heap.live_objects().max(0) as u64);
        used
    }

    /// Cap the bytes the scripts may hold, counted from now (0 removes the cap): objects with all they
    /// point to, text, stacks, functions and their native code. When there is more, garbage is
    /// collected, and if that does not help the script fails with "not enough memory". It can catch
    /// that, but fails again at the next safepoint while it holds too much.
    ///
    /// It holds for this runtime alone, whatever other runtimes the thread has. What a host's own types
    /// allocate does not count.
    pub fn set_heap_limit(&mut self, bytes: usize) {
        let _in = self.enter();
        let meter = &self.heap.meter;
        meter.limit.set(bytes);
        meter.base.set(0);
        if bytes != 0 {
            meter.base.set(self.held());
            self.measure();
        }
        self.update_gc_threshold();
    }

    /// The bytes the scripts hold, or how many more than when the limit was set. It goes through
    /// all of them.
    pub fn heap_used(&self) -> usize {
        self.held().saturating_sub(self.heap.meter.base.get())
    }

    /// The largest single allocation that succeeds (0: unlimited), as a host's limited allocator.
    pub fn set_alloc_limit(&mut self, bytes: usize) {
        self.heap.meter.single.set(bytes);
    }

    /// Fail with upstream's out-of-memory error when `bytes` are more than one allocation may take.
    pub fn check_alloc(&self, bytes: usize) -> LResult<()> {
        if self.heap.refuses(bytes) { Err(out_of_memory()) } else { Ok(()) }
    }

    /// Have room for `bytes` that a script asks for, or fail.
    ///
    /// Nothing may be borrowed mutably: it may collect garbage.
    #[inline]
    pub(crate) fn make_room(&mut self, bytes: usize) -> LResult<()> {
        self.check_alloc(bytes)?;
        if bytes < self.heap.left() {
            return Ok(());
        }
        self.find_room(bytes)
    }

    #[cold]
    #[inline(never)]
    fn find_room(&mut self, bytes: usize) -> LResult<()> {
        let fits = |used: usize, limit: usize| used.saturating_add(bytes) <= limit;
        if fits(self.measure(), self.heap.limit()) {
            return Ok(());
        }
        if self.in_leaf {
            // Compiled code around it holds values that only the stack of an ordinary call keeps.
            self.postponed = true;
            return Err(out_of_memory());
        }
        self.tidy()?;
        if fits(self.measure(), self.heap.limit()) { Ok(()) } else { Err(out_of_memory()) }
    }

    /// A native keeps `bytes`, for which there was room, while a function that it calls runs.
    #[inline]
    pub(crate) fn working(&self, bytes: usize) -> Working {
        if bytes < SMALL || !self.heap.is_limited() {
            return Working(None);
        }
        let working = &self.heap.meter.working;
        working.set(working.get() + bytes);
        Working(Some((self.heap.clone(), bytes)))
    }

    /// Have room to compile `len` bytes of source.
    pub(crate) fn room_for_source(&mut self, len: usize) -> LResult<()> {
        self.room_for_work(len.saturating_mul(SOURCE_BYTE))
    }

    /// Have room to make bytecode of so many instructions.
    pub(crate) fn room_for_code(&mut self, instructions: usize) -> LResult<()> {
        self.room_for_work(instructions.saturating_mul(INSTRUCTION))
    }

    /// Have room for `bytes` in many blocks that are gone soon.
    fn room_for_work(&mut self, bytes: usize) -> LResult<()> {
        if bytes < self.heap.left() { Ok(()) } else { self.find_room(bytes) }
    }

    /// Give up what nothing uses any more.
    pub(crate) fn tidy(&mut self) -> LResult<()> {
        self.collect_gc()?;
        self.spare = Vec::new();
        self.names.get_mut().sweep();
        self.release_gc_memory();
        Ok(())
    }

    /// The longest string there can be here.
    pub(crate) fn longest_text(&self) -> usize {
        let meter = &self.heap.meter;
        [&meter.limit, &meter.single].into_iter().map(Cell::get).filter(|&n| n != 0).fold(MAX_STRING, usize::min)
    }

    /// Refuse a string of `len` bytes that cannot be.
    pub(crate) fn check_text(&self, len: usize) -> LResult<()> {
        if len > MAX_STRING {
            return Err(LuauError::rt("string length overflow"));
        }
        self.check_alloc(len)
    }

    /// Have room for a string of `len` bytes.
    pub(crate) fn room_for_text(&mut self, len: usize) -> LResult<()> {
        self.check_text(len)?;
        if len < SMALL { Ok(()) } else { self.make_room(len) }
    }

    /// `bytes` as a string, of a length that a script chose.
    pub(crate) fn text(&mut self, bytes: &[u8]) -> LResult<ByteStr> {
        self.room_for_text(bytes.len())?;
        ByteStr::try_from_bytes(bytes).ok_or_else(out_of_memory)
    }

    /// Add `more` to a text of a length that a script chose.
    pub(crate) fn append(&mut self, out: &mut Vec<u8>, more: &[u8]) -> LResult<()> {
        crate::work::bytes(more.len());
        if more.len() > out.capacity() - out.len() {
            let len = out.len() + more.len();
            self.room_for_text(len)?;
            let capacity = len.max(out.capacity() * 2).min(MAX_STRING);
            out.try_reserve_exact(capacity - out.len()).map_err(|_| out_of_memory())?;
        }
        out.extend_from_slice(more);
        Ok(())
    }
}

/// What compiling takes on the way, of which little is left when it is done: for a byte of source until
/// there are instructions, and for an instruction from then on. Most source takes about that, the worst
/// a bit more than twice as much.
const SOURCE_BYTE: usize = 128;
const INSTRUCTION: usize = 640;

/// Whether a part of a table can have so many bytes.
pub(crate) fn refuses(bytes: usize) -> bool {
    LuauHeap::with(|now| now.refuses(bytes))
}

const _: () = assert!(MAX_STRING <= lumen_vm::string::MAX_LEN && SMALL < CHUNK_BYTES);
