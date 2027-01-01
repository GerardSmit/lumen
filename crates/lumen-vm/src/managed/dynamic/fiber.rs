//! Suspension of the dynamic tier: generators, coroutines, tasks, promises and
//! signals over one [`Fiber`] payload.
//!
//! # Model
//! A compiled body takes a continuation id and returns SUSPENDED to park. The
//! status travels through every compiled frame to the driver ([`Context::resume_fiber`]).
//! The park records one id per activation: the innermost activation's own id
//! comes from `Yield`, `Await` or `Delegate` (imm), and each caller adds its
//! id with `lumen_v1_continue_at` before it returns SUSPENDED. The driver
//! then moves the activations and every register word above its base into the
//! fiber. Resuming copies them back at the current top of the stack and
//! re-enters the innermost activation, then the next outer one as each finishes.
//!
//! * After `Yield` and `Await` the continuation calls `Resumed`, which stores
//!   the resume values or raises the injected error.
//! * After `Delegate` the continuation calls `Delegate` again with `c == 1`.
//! * A caller suspended at a call never sees the resume values: when its callee
//!   finished the results were delivered by `deliver_results`. An error
//!   injected into such a caller is pending when it is entered with
//!   `id | 1 << 31`.
//! * A function suspended by the `CoroutineYield` intrinsic is a call site too:
//!   its resume values are delivered to the call's recorded destination.
//!
//! Closing a fiber raises [`abi::CANCELLED`] at its suspension point. Handlers
//! other than finally-like ones must leave it pending. The fiber then finishes
//! with the value given to the close.
//!
//! Promise jobs run in a fixed order: every reaction is its own job, a
//! promise resolved with a native promise adopts it one job later, and an
//! awaiting fiber always resumes from a job.
use super::*;
use super::library::{arg, give, give_all, reserve};
use crate::exec::Coroutine;
use core::mem;

/// Why a finished coroutine does not continue.
const DEAD: &str = "cannot resume dead coroutine";
const SIGNAL: u32 = 16;
/// A generator body that also awaits. Its requests wait in `items` as
/// operation, value and promise triples.
const ASYNC_GEN: u32 = 17;
/// Set in the operation of an async generator request that settles with a `(value, done)` tuple.
const STEP: u32 = 1 << 8;
/// How the awaited result of an asynchronous iteration step reads: a value, or a `(value, done)` tuple.
const AWAITED_VALUE: u32 = 1;
const AWAITED_STEP: u32 = 2;

const COMBINE_ALL: u32 = 0;
const COMBINE_RACE: u32 = 1;
const COMBINE_SETTLED: u32 = 2;
const COMBINE_ANY: u32 = 3;

/// Set in the id of a continuation that must treat the pending exception as
/// raised there.
const RAISED_AT: u32 = 1 << 31;

/// How a run of a fiber ended.
pub enum Resumption {
    /// Parked at a yield with these values.
    Yielded(Vec<Value>),
    /// Parked at an await of this value.
    Waiting(Value),
    /// The body returned these values.
    Finished(Vec<Value>),
}

#[derive(Clone)]
enum Settled {
    Fulfilled(Value),
    Rejected(Value),
}

impl Settled {
    fn value(&self) -> &Value {
        match self { Self::Fulfilled(v) | Self::Rejected(v) => v }
    }
}

enum Reaction {
    Then { on_value: Value, on_reason: Value, derived: Value },
    Finally { callback: Value, derived: Value },
    Resume(Value),
    /// Close an async generator with a value that settled.
    Close(Value),
    Adopt(Value),
    Slot { target: Value, index: usize },
    After { derived: Value, outcome: Settled },
    /// Settle `derived` with the `(value, done)` tuple of an iterator step. The value of the last step is read
    /// for a delegation only.
    Step { derived: Value, delegated: bool },
}

/// What a fiber that delegates asked for since it last forwarded a request.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Round {
    #[default]
    Idle,
    /// The answer of the iterator as a `(value, done)` tuple. `closes`: it answered a close.
    Answer { closes: bool },
    /// The value of an answer that is already read.
    Read { last: bool, closes: bool },
    /// The end of an iterator that takes no errors.
    Refused,
    /// The value to finish with, of an iterator that needs no closing.
    Unclosed,
}

/// How an iterator answered a request that was forwarded to it.
enum Forwarded {
    /// The delegating fiber parks as well.
    Parks(Resumption),
    /// The delegation ends with these values. With `closes` the delegating fiber finishes too.
    Ends { values: Vec<Value>, closes: bool },
}

impl Reaction {
    fn edges(&self) -> [Option<&Value>; 3] {
        match self {
            Self::Then { on_value, on_reason, derived } => [Some(on_value), Some(on_reason), Some(derived)],
            Self::Finally { callback, derived } => [Some(callback), Some(derived), None],
            Self::Resume(v) | Self::Close(v) | Self::Adopt(v) | Self::Step { derived: v, .. } => [Some(v), None, None],
            Self::Slot { target, .. } => [Some(target), None, None],
            Self::After { derived, outcome } => [Some(derived), Some(outcome.value()), None],
        }
    }
}

enum Work {
    React { reaction: Reaction, outcome: Settled },
    Adopt { promise: Value, source: Value },
    Thenable { promise: Value, thenable: Value },
}

/// The stack image of a parked fiber. Activation bases are relative to its start.
#[derive(Default)]
struct Parked {
    acts: Vec<Activation>,
    words: Vec<Value>,
    /// Outermost first.
    pcs: Vec<u32>,
    /// The innermost activation parked at a call, not at a fiber service.
    call_site: bool,
}

impl Parked {
    fn edges(&self) -> impl Iterator<Item = &Value> {
        self.words.iter().chain(self.acts.iter().flat_map(|a| [&a.function, &a.target]))
    }
}

pub struct Fiber {
    kind: u32,
    lazy: bool,
    handled: bool,
    function: Value,
    args: Vec<Value>,
    /// The named arguments the call gave, for the first activation.
    named: Value,
    co: Coroutine<Parked>,
    /// A fiber or iterator this one forwards resumptions to.
    delegate: Value,
    round: Round,
    close_value: Value,
    settled: Option<Settled>,
    reactions: Vec<Reaction>,
    /// Slots of a combination, or the handlers of a signal.
    items: Vec<Value>,
    remaining: usize,
    combine: u32,
    /// An async generator is serving its first request.
    busy: bool,
    /// A table with its own properties, which inherits from its prototype. NIL while it has neither.
    own: Value,
}

impl Fiber {
    pub(super) fn receiver_kind(&self) -> u8 {
        if matches!(self.kind, PROMISE | TASK) { abi::ON_PROMISE } else { abi::ON_FIBER }
    }

    fn new(kind: u32, lazy: bool, function: Value, args: Vec<Value>) -> Self {
        Self {
            busy: false, own: Value::NIL, kind, lazy, handled: false, function, args, named: Value::NIL, co: Coroutine::new(Parked::default()),
            delegate: Value::NIL, round: Round::Idle, close_value: Value::NIL, settled: None, reactions: Vec::new(),
            items: Vec::new(), remaining: 0, combine: 0,
        }
    }

    /// A promise or signal: nothing to run.
    fn passive(kind: u32) -> Self {
        let mut fiber = Self::new(kind, false, Value::NIL, Vec::new());
        let _ = fiber.co.finish();
        fiber
    }

    fn edges(&self) -> impl Iterator<Item = &Value> {
        [&self.function, &self.delegate, &self.close_value, &self.named, &self.own].into_iter()
            .chain(self.settled.as_ref().map(Settled::value))
            .chain(&self.args)
            .chain(&self.items)
            .chain(self.reactions.iter().flat_map(Reaction::edges).flatten())
            .chain(self.co.frame().into_iter().flat_map(Parked::edges))
    }

    pub(super) fn trace<V: Visitor<Payload>>(&self, from: usize, limit: usize, visitor: &mut V) -> Option<usize> {
        super::trace(self.edges(), from, limit, visitor)
    }
}

/// Run `f` on the fiber of this value.
#[track_caller]
fn with_fiber<T>(v: &Value, f: impl FnOnce(&mut Fiber) -> T) -> Option<T> {
    match &mut v.payload()?.borrow_mut().kind {
        Kind::Dynamic(Object::Fiber(x)) => Some(f(x)),
        _ => None,
    }
}

#[track_caller]
fn fiber_kind(v: &Value) -> Option<u32> { with_fiber(v, |f| f.kind) }

/// Whether the steps of a generator are promises.
pub(super) fn steps_wait(v: &Value) -> bool { fiber_kind(v) == Some(ASYNC_GEN) }

/// The receiver kind of a fiber value, for method lookup and type names.
#[track_caller]
pub(super) fn fiber_receiver(v: &Value) -> Option<u8> {
    with_fiber(v, |f| f.receiver_kind())
}

fn kind_of(flags: u32) -> Option<u32> {
    let generator = flags & abi::GENERATOR_BODY != 0;
    let asynchronous = flags & abi::ASYNC_BODY != 0;
    match (generator, asynchronous) {
        (true, true) => Some(ASYNC_GEN),
        (true, false) => Some(GENERATOR),
        (false, true) => Some(if flags & abi::PROMISE_BODY != 0 { PROMISE } else { TASK }),
        (false, false) => Some(COROUTINE),
    }
}

fn first(values: Vec<Value>) -> Value { values.into_iter().next().unwrap_or(Value::NIL) }

/// An exception in transit: its pending kind and its thrown value.
struct Thrown {
    code: u32,
    value: Value,
}

impl Thrown {
    fn duplicate(&self) -> Self { Self { code: self.code, value: self.value.clone() } }
}

#[derive(Default)]
enum Input {
    /// Nothing to deliver.
    #[default]
    Delivered,
    Values(Vec<Value>),
    Raise(Thrown),
}

/// Fiber state of one context.
pub struct Scheduler {
    current: RefCell<Vec<Value>>,
    queue: Jobs<Work>,
    unhandled: RefCell<Vec<Value>>,
    transfer: RefCell<Vec<Value>>,
    /// Storage of values that a step delivered, for those of the next one.
    spare: RefCell<Vec<Value>>,
    pcs: RefCell<Vec<u32>>,
    input: RefCell<Input>,
    delegating: RefCell<Value>,
    awaiting: Cell<bool>,
    service: Cell<bool>,
    blocked: Cell<u32>,
    timers: RefCell<Vec<(u64, u64, Value)>>,
    clock: Cell<u64>,
}

impl Default for Scheduler {
    fn default() -> Self {
        let queue = Jobs::default();
        queue.set_limit(u32::MAX);
        Self {
            current: RefCell::new(Vec::new()), queue, unhandled: RefCell::new(Vec::new()),
            transfer: RefCell::new(Vec::new()), spare: RefCell::new(Vec::new()), pcs: RefCell::new(Vec::new()),
            input: RefCell::new(Input::Delivered), delegating: RefCell::new(Value::NIL),
            awaiting: Cell::new(false), service: Cell::new(false), blocked: Cell::new(0),
            timers: RefCell::new(Vec::new()), clock: Cell::new(0),
        }
    }
}

/// While alive, nothing may suspend: a native frame is on the stack.
pub struct Boundary<'a>(&'a Cell<u32>);

impl Drop for Boundary<'_> {
    fn drop(&mut self) { self.0.set(self.0.get().saturating_sub(1)); }
}

enum Run {
    Suspended { values: Vec<Value>, waiting: bool, delegate: Value },
    Finished(Vec<Value>),
    Failed(u32),
}

impl Context {
    pub(super) fn native_boundary(&self) -> Boundary<'_> {
        let blocked = &self.state().fibers.blocked;
        blocked.set(blocked.get() + 1);
        Boundary(blocked)
    }

    fn take_thrown(&self) -> Thrown {
        let code = self.pending.take();
        let value = self.state().raised.replace(Value::NIL);
        Thrown { code, value }
    }

    fn throw(&self, thrown: Thrown) -> u32 {
        drop(self.state().raised.replace(thrown.value));
        self.pending.set(thrown.code);
        EXCEPTION
    }

    fn single(&self, v: Value) -> Res<Vec<Value>> {
        let mut out = Vec::new();
        self.push(&mut out, v)?;
        Ok(out)
    }

    fn list_of<const N: usize>(&self, items: [Value; N]) -> Res<Vec<Value>> {
        let mut out = Vec::new();
        reserve(self, &mut out, N)?;
        out.extend(items);
        Ok(out)
    }

    fn rest(&self, args: &[Value], from: usize) -> Res<Vec<Value>> {
        let mut out = Vec::new();
        reserve(self, &mut out, args.len().saturating_sub(from))?;
        out.extend(args.iter().skip(from).cloned());
        Ok(out)
    }

    fn unsupported<T>(&self) -> Res<T> { Err(self.fail(UNSUPPORTED, abi::MALFORMED)) }

    fn role_name(&self, role: u8, default: &str) -> Res<Value> {
        let named = self.state().module.kind_names.iter().find(|(k, _)| *k == role).map(|(_, c)| *c);
        match named {
            Some(c) => Ok(self.constant(c).clone()),
            None => self.new_text(default),
        }
    }

    fn current_fiber(&self) -> Option<Value> { self.state().fibers.current.borrow().last().cloned() }

    /// Whether code runs inside a fiber.
    pub(super) fn in_fiber(&self) -> bool { !self.state().fibers.current.borrow().is_empty() }

    /// The kind of the running fiber when it may suspend here and is one of `kinds`.
    fn current_yieldable(&self, kinds: &[u32]) -> Res<u32> {
        let sched = &self.state().fibers;
        if sched.blocked.get() != 0 { return self.raise(abi::NOT_YIELDABLE); }
        let kind = self.current_fiber().and_then(|f| fiber_kind(&f));
        match kind {
            Some(k) if kinds.contains(&k) => Ok(k),
            _ => self.raise(abi::NOT_YIELDABLE),
        }
    }

    /// Keep the storage of `values` for the next step that hands over values.
    fn keep_values(&self, mut values: Vec<Value>) {
        const MOST: usize = 8;
        values.clear();
        if values.capacity() > MOST { return; }
        drop(self.state().fibers.spare.replace(values));
    }

    /// Record the park and return SUSPENDED.
    fn suspend<T>(&self, values: Vec<Value>, waiting: bool, delegate: Value, pc: Option<u32>) -> Res<T> {
        let sched = &self.state().fibers;
        if let Some(pc) = pc {
            self.push(&mut *sched.pcs.borrow_mut(), pc)?;
        }
        sched.service.set(pc.is_some());
        sched.awaiting.set(waiting);
        let old = sched.transfer.replace(values);
        drop(old);
        drop(sched.delegating.replace(delegate));
        Err(SUSPENDED)
    }

    // Stack handling.

    fn clear_to(&self, new_top: usize) {
        let st = self.state();
        let top = st.top();
        for i in new_top..top {
            // SAFETY: the owner thread holds no reference into the stack.
            drop(unsafe { mem::replace(&mut *st.stack[i].get(), Value::NIL) });
        }
        if new_top < top { st.set_top(new_top); }
    }

    /// Pop the returned top activation and give its results to its caller,
    /// or leave them in the pack when it was the fiber's base activation.
    fn finish_top(&self, depth: usize) -> Res<()> {
        let results = self.take_pack();
        self.pop_activation();
        if self.state().activations.borrow().len() > depth {
            self.deliver_results(results)
        } else {
            self.set_pack(results);
            Ok(())
        }
    }

    fn reset_stack(&self, depth: usize, start: usize) {
        while self.state().activations.borrow().len() > depth { self.pop_activation(); }
        self.clear_to(start);
    }

    /// Make room for restoring a parked fiber, leaving the fiber untouched.
    #[inline]
    fn reserve_resume(&self, words: usize, acts: usize) -> Res<()> {
        let st = self.state();
        if st.top().saturating_add(words) > st.stack.len() { return self.raise(abi::STACK_LIMIT); }
        if st.activations.has_room(acts) { return Ok(()); }
        st.activations.borrow_mut().grow(acts, Some(self))
    }

    /// Move a parked fiber's words and activations back to the current top. Their storage stays for
    /// the next park.
    fn restore(&self, parked: &mut Parked) {
        let st = self.state();
        let start = st.top();
        let count = parked.words.len();
        let room = &st.stack[start..start + count];
        // SAFETY: the words move to above the top, where every word is NIL, and the owner thread holds no reference
        // into the stack.
        unsafe {
            debug_assert!(room.iter().all(|slot| (*slot.get()).is_nil()));
            parked.words.set_len(0);
            core::ptr::copy_nonoverlapping(parked.words.as_ptr(), core::cell::UnsafeCell::raw_get(room.as_ptr()), count);
        }
        st.set_top(start + count);
        // reserve_resume made room before taking the parked frame. A delegate
        // can also return to a frame just parked at this very depth.
        let mut records = st.activations.borrow_mut();
        for mut a in parked.acts.drain(..) {
            a.base += start as u32;
            records.push_reserved(a);
        }
    }

    /// Move the activations above `depth` and the words above `start` into `parked`.
    fn park_out(&self, parked: &mut Parked, depth: usize, start: usize, pcs: Vec<u32>, call_site: bool) -> Res<()> {
        let st = self.state();
        let top = st.top();
        let Parked { mut acts, mut words, .. } = mem::take(parked);
        let start = start.min(top);
        reserve(self, &mut words, top - start)?;
        // run_body checked that there is exactly one continuation per activation.
        reserve(self, &mut acts, pcs.len())?;
        let left = &st.stack[start..top];
        let first = core::cell::UnsafeCell::raw_get(left.as_ptr());
        // SAFETY: as in `clear_to`. The words move into the room made above, and NIL is all zeros.
        unsafe {
            debug_assert!(words.is_empty() && Value::NIL.word() == mem::zeroed());
            core::ptr::copy_nonoverlapping(first, words.as_mut_ptr(), left.len());
            words.set_len(left.len());
            core::ptr::write_bytes(first, 0, left.len());
        }
        st.set_top(start);
        st.activations.borrow_mut().drain_into(depth, &mut acts);
        for a in &mut acts { a.base = a.base.saturating_sub(start as u32); }
        *parked = Parked { acts, words, pcs, call_site };
        Ok(())
    }

    /// Run the parked activations, innermost first, until the fiber's base
    /// activation returns or something suspends or fails.
    fn run_restored(&self, pcs: &mut Vec<u32>, depth: usize, call_site: bool, input: Input) -> Res<()> {
        let st = self.state();
        let sched = &st.fibers;
        let mut input = input;
        let mut innermost = true;
        loop {
            let Some(mut pc) = pcs.pop() else { return self.raise(abi::MALFORMED) };
            match mem::take(&mut input) {
                Input::Raise(t) => {
                    if innermost && !call_site {
                        drop(sched.input.replace(Input::Raise(t)));
                    } else {
                        self.throw(t);
                        pc |= RAISED_AT;
                    }
                }
                Input::Values(v) => {
                    if innermost && call_site { self.deliver_results(v)?; } else { drop(sched.input.replace(Input::Values(v))); }
                }
                Input::Delivered => {}
            }
            innermost = false;
            let status = self.run_activation(pc);
            let leftover = sched.input.replace(Input::Delivered);
            let result = if status != OK {
                Err(status)
            } else if matches!(leftover, Input::Raise(_)) {
                self.raise(abi::MALFORMED)
            } else {
                self.finish_top(depth)
            };
            drop(leftover);
            match result {
                Ok(()) => {
                    if st.activations.borrow().len() <= depth { return Ok(()); }
                }
                Err(SUSPENDED) => return Err(SUSPENDED),
                Err(EXCEPTION) => {
                    self.pop_activation();
                    if st.activations.borrow().len() <= depth { return Err(EXCEPTION); }
                    input = Input::Raise(self.take_thrown());
                }
                Err(status) => return Err(status),
            }
        }
    }

    /// One uninterrupted run of the fiber's own code.
    fn run_body(&self, kind: u32, parked: &mut Parked, start: Option<(Value, Vec<Value>)>, input: Input) -> Run {
        let st = self.state();
        let sched = &st.fibers;
        let depth = st.activations.depth();
        let base = st.top();
        sched.pcs.borrow_mut().clear();
        sched.awaiting.set(false);
        sched.service.set(false);
        let mut pcs = mem::take(&mut parked.pcs);
        let call_site = parked.call_site;
        let status = match start {
            Some((function, args)) if kind == COROUTINE => self.enter(function, args),
            Some((function, args)) => self.run_closure(function, args),
            None => {
                self.restore(parked);
                self.run_restored(&mut pcs, depth, call_site, input)
            }
        };
        match status {
            Ok(()) => {
                self.reset_stack(depth, base);
                Run::Finished(mem::take(&mut *st.pack.borrow_mut()))
            }
            Err(SUSPENDED) => {
                let mut fresh = sched.pcs.borrow_mut();
                if let Err(status) = reserve(self, &mut pcs, fresh.len()) {
                    drop(fresh);
                    self.reset_stack(depth, base);
                    return Run::Failed(status);
                }
                pcs.extend(fresh.drain(..).rev());
                drop(fresh);
                let parked_at_call = !sched.service.get();
                let count = st.activations.depth().saturating_sub(depth);
                if pcs.len() != count {
                    self.reset_stack(depth, base);
                    return Run::Failed(self.fail(EXCEPTION, abi::MALFORMED));
                }
                if let Err(status) = self.park_out(parked, depth, base, pcs, parked_at_call) {
                    self.reset_stack(depth, base);
                    return Run::Failed(status);
                }
                Run::Suspended {
                    values: mem::take(&mut *sched.transfer.borrow_mut()),
                    waiting: sched.awaiting.replace(false),
                    delegate: sched.delegating.replace(Value::NIL),
                }
            }
            Err(status) => {
                self.reset_stack(depth, base);
                Run::Failed(status)
            }
        }
    }

    fn input_of(&self, op: u32, values: Vec<Value>) -> Input {
        match op {
            THROW => Input::Raise(Thrown { code: abi::THROWN_VALUE, value: first(values) }),
            CLOSE => Input::Raise(Thrown { code: abi::CANCELLED, value: Value::NIL }),
            _ => Input::Values(values),
        }
    }

    fn finish_fiber(&self, fiber: &Value) {
        let old = with_fiber(fiber, |f| (f.co.finish(), mem::replace(&mut f.delegate, Value::NIL)));
        drop(old);
    }

    fn park_back(&self, fiber: &Value, parked: Parked) {
        let _ = with_fiber(fiber, |f| f.co.park(parked));
    }

    fn forward(&self, delegate: &Value, op: u32, values: Vec<Value>) -> Res<Forwarded> {
        let closes = op == CLOSE;
        if fiber_kind(delegate).is_some() {
            return Ok(match self.resume_fiber(delegate, op, values)? {
                Resumption::Finished(values) => Forwarded::Ends { values, closes },
                parks => Forwarded::Parks(parks),
            });
        }
        if op == NEXT && !(self.rules().has(Rules::ITERATOR_RECORDS) && self.t_hooked(delegate).is_some()) {
            return Ok(match self.advance(delegate)? {
                Some(v) => Forwarded::Parks(Resumption::Yielded(self.single(v)?)),
                None => Forwarded::Ends { values: self.single(Value::NIL)?, closes },
            });
        }
        let value = first(values);
        match self.ask(delegate, op, &value)? {
            Some(answer) => {
                let (value, done) = self.read_step(&answer, true)?;
                let values = self.single(value)?;
                Ok(if done { Forwarded::Ends { values, closes } } else { Forwarded::Parks(Resumption::Yielded(values)) })
            }
            None if closes => Ok(Forwarded::Ends { values: self.single(value)?, closes }),
            None if !self.takes_errors() => self.raise_value(value),
            None => {
                self.t_close(delegate)?;
                self.refuse()
            }
        }
    }

    /// Whether the language has a way to send an error to an iterator.
    fn takes_errors(&self) -> bool { self.state().module.hooks[Hook::Throw as usize] != abi::NONE }

    fn refuse<T>(&self) -> Res<T> { self.detail(TYPE, "the delegated iterator has no 'throw' method") }

    /// Forward a request to the object behind an iterator. None when it has no method for it.
    fn ask(&self, it: &Value, op: u32, value: &Value) -> Res<Option<Value>> {
        let Some((object, _)) = self.t_hooked(it) else { return Ok(None) };
        let role = match op { NEXT => Hook::Next, THROW => Hook::Throw, _ => Hook::Return };
        match self.hook(&object, role) {
            Some(method) => self.call_value(&method, vec![object, value.clone()]).map(Some),
            None if op == NEXT => self.raise(abi::NOT_ITERABLE),
            None => Ok(None),
        }
    }

    /// [`Self::forward`] from an async generator to anything but another one: what the iterator answers, or
    /// else the value in it, is awaited before the generator takes the next request.
    fn forward_awaiting(&self, fiber: &Value, it: &Value, op: u32, values: Vec<Value>) -> Res<Forwarded> {
        let round = with_fiber(fiber, |f| mem::take(&mut f.round)).unwrap_or_default();
        let value = first(values);
        let wait = |round: Round, on: Value| {
            let _ = with_fiber(fiber, |f| f.round = round);
            Ok(Forwarded::Parks(Resumption::Waiting(on)))
        };
        let answered = |value: Value, last: bool, closes: bool| {
            let values = self.single(value)?;
            Ok(if last { Forwarded::Ends { values, closes } } else { Forwarded::Parks(Resumption::Yielded(values)) })
        };
        match round {
            Round::Idle => {}
            _ if op == THROW => {
                if round == (Round::Read { last: false, closes: false }) {
                    if let Err(status) = self.t_close(it) {
                        if status != EXCEPTION { return Err(status); }
                        drop(self.take_thrown());
                    }
                }
                return self.raise_value(value);
            }
            Round::Answer { closes } => {
                let step = value.with_table(|t| (t.items.first().cloned().unwrap_or(Value::NIL), t.items.get(1).and_then(Value::as_bool)));
                let (value, done) = step.unwrap_or((Value::NIL, None));
                return answered(value, done != Some(false), closes);
            }
            Round::Read { last, closes } => return answered(value, last, closes),
            Round::Refused => return self.refuse(),
            Round::Unclosed => return answered(value, true, true),
        }
        let closes = op == CLOSE;
        if !matches!(self.t_hooked(it), Some((_, true))) {
            return match self.forward(it, op, self.single(value)?)? {
                Forwarded::Parks(Resumption::Yielded(v)) => wait(Round::Read { last: false, closes }, self.value_promise(&first(v))?),
                Forwarded::Ends { values, closes } => wait(Round::Read { last: true, closes }, self.value_promise(&first(values))?),
                parks => Ok(parks),
            };
        }
        match self.ask(it, op, &value)? {
            Some(answer) => wait(Round::Answer { closes }, self.step_promise(&answer, true)?),
            None if closes => wait(Round::Unclosed, value),
            None => match self.ask(it, CLOSE, &Value::NIL)? {
                Some(answer) => wait(Round::Refused, answer),
                None => self.refuse(),
            },
        }
    }

    /// A promise for a value of an iterator that is not deferred.
    fn value_promise(&self, value: &Value) -> Res<Value> {
        let source = self.promise_resolve(value)?;
        self.then(&source, Value::NIL, Value::NIL)
    }

    /// A promise for the `(value, done)` tuple in what a deferred iterator answered.
    fn step_promise(&self, answer: &Value, delegated: bool) -> Res<Value> {
        let source = self.promise_resolve(answer)?;
        let derived = self.new_promise()?;
        self.subscribe(&source, Reaction::Step { derived: derived.clone(), delegated })?;
        Ok(derived)
    }

    /// A fiber that already finished answers like an exhausted iterator.
    fn resume_finished(&self, fiber: &Value, kind: u32, op: u32, values: Vec<Value>) -> Res<Resumption> {
        match kind {
            GENERATOR | ASYNC_GEN => match op {
                THROW => self.raise_value(first(values)),
                CLOSE => Ok(Resumption::Finished(values)),
                _ => Ok(Resumption::Finished(Vec::new())),
            },
            TASK | PROMISE => {
                let outcome = with_fiber(fiber, |f| f.settled.clone()).flatten();
                match outcome {
                    Some(Settled::Rejected(r)) => self.raise_value(r),
                    Some(Settled::Fulfilled(v)) => Ok(Resumption::Finished(self.single(v)?)),
                    None => Ok(Resumption::Finished(Vec::new())),
                }
            }
            _ if op == CLOSE => Ok(Resumption::Finished(Vec::new())),
            _ => self.detail(FRAME_STATE, DEAD),
        }
    }

    /// Resume the fiber. `op` is NEXT with the sent values, THROW with the
    /// error as the only value, or CLOSE with the value to finish with.
    /// An escaped error is pending in the context as `Err(EXCEPTION)`.
    pub(super) fn resume_fiber(&self, fiber: &Value, op: u32, values: Vec<Value>) -> Res<Resumption> {
        // Read the sizes with the state, then release the payload before any
        // reservation that could collect. Only begin after all reservations succeed.
        let Some((kind, running, done, need)) = with_fiber(fiber, |f| {
            let need = f.co.frame().map(|p| (p.words.len(), p.acts.len()));
            (f.kind, f.co.running(), f.co.done(), need)
        }) else {
            return self.raise(TYPE);
        };
        if kind == SIGNAL { return self.raise(FRAME_STATE); }
        if running { return self.detail(FRAME_STATE, "cannot resume non-suspended coroutine"); }
        if done { return self.resume_finished(fiber, kind, op, values); }
        if let Some((words, acts)) = need { self.reserve_resume(words, acts)?; }
        let sched = &self.state().fibers;
        let mut current = sched.current.borrow_mut();
        reserve(self, &mut current, 1)?;
        current.push(fiber.clone());
        drop(current);
        let blocked = sched.blocked.replace(0);
        let result = self.resume_inner(fiber, kind, op, values);
        sched.blocked.set(blocked);
        let popped = sched.current.borrow_mut().pop();
        drop(popped);
        result
    }

    fn resume_inner(&self, fiber: &Value, kind: u32, op: u32, values: Vec<Value>) -> Res<Resumption> {
        let Some((Some((mut parked, fresh)), delegating)) = with_fiber(fiber, |f| (f.co.begin(), !f.delegate.is_nil())) else {
            return self.raise(FRAME_STATE);
        };
        let mut start = None;
        let mut fwd: Option<(u32, Vec<Value>)> = None;
        let mut input = Input::Delivered;
        if fresh {
            match op {
                CLOSE => {
                    self.finish_fiber(fiber);
                    return Ok(Resumption::Finished(self.single(first(values))?));
                }
                THROW => {
                    self.finish_fiber(fiber);
                    return self.raise_value(first(values));
                }
                _ => {
                    let taken = with_fiber(fiber, |f| (mem::take(&mut f.function), mem::take(&mut f.args), mem::take(&mut f.named)));
                    let (function, args, named) = taken.unwrap_or_default();
                    if !named.is_nil() { *self.state().named.borrow_mut() = named; }
                    start = Some((function, if kind == COROUTINE { values } else { args }));
                }
            }
        } else {
            if op == CLOSE {
                let old = with_fiber(fiber, |f| mem::replace(&mut f.close_value, first(values.clone())));
                drop(old);
            }
            if delegating { fwd = Some((op, values)); } else { input = self.input_of(op, values); }
        }
        loop {
            if let Some((fop, fvalues)) = fwd.take() {
                let delegate = with_fiber(fiber, |f| f.delegate.clone()).unwrap_or(Value::NIL);
                let forwarded = if kind == ASYNC_GEN && fiber_kind(&delegate) != Some(ASYNC_GEN) {
                    self.forward_awaiting(fiber, &delegate, fop, fvalues)
                } else {
                    self.forward(&delegate, fop, fvalues)
                };
                match forwarded {
                    Ok(Forwarded::Parks(r)) => {
                        self.park_back(fiber, parked);
                        return Ok(r);
                    }
                    Ok(Forwarded::Ends { values, closes }) => {
                        drop(with_fiber(fiber, |f| mem::replace(&mut f.delegate, Value::NIL)));
                        input = if closes {
                            if self.rules().has(Rules::ITERATOR_RECORDS) {
                                drop(with_fiber(fiber, |f| mem::replace(&mut f.close_value, first(values))));
                            }
                            self.input_of(CLOSE, Vec::new())
                        } else {
                            Input::Values(values)
                        };
                    }
                    Err(EXCEPTION) => {
                        drop(with_fiber(fiber, |f| mem::replace(&mut f.delegate, Value::NIL)));
                        input = Input::Raise(self.take_thrown());
                    }
                    Err(status) => {
                        self.finish_fiber(fiber);
                        return Err(status);
                    }
                }
            }
            match self.run_body(kind, &mut parked, start.take(), mem::take(&mut input)) {
                Run::Suspended { values, waiting, delegate } => {
                    if !delegate.is_nil() {
                        drop(with_fiber(fiber, |f| mem::replace(&mut f.delegate, delegate)));
                        fwd = Some((NEXT, Vec::new()));
                        continue;
                    }
                    self.park_back(fiber, parked);
                    return Ok(if waiting { Resumption::Waiting(first(values)) } else { Resumption::Yielded(values) });
                }
                Run::Finished(values) => {
                    self.finish_fiber(fiber);
                    return Ok(Resumption::Finished(values));
                }
                Run::Failed(status) => {
                    self.finish_fiber(fiber);
                    if status == EXCEPTION && self.pending.get() == abi::CANCELLED {
                        self.pending.set(0);
                        drop(self.state().raised.replace(Value::NIL));
                        let close = with_fiber(fiber, |f| f.close_value.clone()).unwrap_or(Value::NIL);
                        return Ok(Resumption::Finished(self.single(close)?));
                    }
                    return Err(status);
                }
            }
        }
    }

    // Creation.

    pub(super) fn new_fiber(&self, function: Value, args: Vec<Value>, flags: u32) -> Res<Value> {
        let Some(kind) = kind_of(flags) else { return self.unsupported() };
        let lazy = kind == TASK && self.rules().has(Rules::LAZY_ASYNC);
        let mut made = Fiber::new(kind, lazy, function, args);
        made.named = self.state().named.take();
        let fiber = self.object(Object::Fiber(self.boxed(made)?))?;
        if matches!(kind, TASK | PROMISE) && !lazy {
            self.drive_async(&fiber, NEXT, Vec::new())?;
        }
        if matches!(kind, GENERATOR | ASYNC_GEN) && flags & abi::PRIMED_BODY != 0 {
            self.resume_fiber(&fiber, NEXT, Vec::new())?;
        }
        Ok(fiber)
    }

    fn passive(&self, kind: u32) -> Res<Value> {
        self.object(Object::Fiber(self.boxed(Fiber::passive(kind))?))
    }

    fn new_promise(&self) -> Res<Value> { self.passive(PROMISE) }

    /// Resume a task or promise body and apply its outcome.
    fn drive_async(&self, fiber: &Value, op: u32, values: Vec<Value>) -> Res<()> {
        let kind = fiber_kind(fiber).unwrap_or(TASK);
        if kind == ASYNC_GEN {
            self.agen_step(fiber, op, values)?;
            return self.agen_pump(fiber);
        }
        match self.resume_fiber(fiber, op, values) {
            Ok(Resumption::Finished(v)) => {
                let v = first(v);
                if kind == PROMISE { self.resolve_promise(fiber, v) } else { self.settle(fiber, Settled::Fulfilled(v)) }
            }
            Ok(Resumption::Waiting(x)) => {
                let target = if kind == PROMISE { self.promise_resolve(&x)? } else { x };
                self.subscribe_any(&target, Reaction::Resume(fiber.clone()))
            }
            // What it awaits only gives the other jobs a turn.
            Ok(Resumption::Yielded(v)) if kind == TASK && first(v.clone()).is_nil() => {
                self.queue_work(Work::React { reaction: Reaction::Resume(fiber.clone()), outcome: Settled::Fulfilled(Value::NIL) })
            }
            Ok(Resumption::Yielded(_)) => self.raise(abi::NOT_YIELDABLE),
            Err(EXCEPTION) => {
                let reason = self.caught()?;
                self.settle(fiber, Settled::Rejected(reason))
            }
            Err(status) => Err(status),
        }
    }

    // Promises.

    fn queue_work(&self, work: Work) -> Res<()> {
        if self.state().fibers.queue.push(work) { Ok(()) } else { self.exhausted() }
    }

    fn settle(&self, p: &Value, outcome: Settled) -> Res<()> {
        let taken = with_fiber(p, |f| {
            if f.settled.is_some() { return None; }
            f.settled = Some(outcome.clone());
            Some((mem::take(&mut f.reactions), f.handled, f.kind))
        }).flatten();
        let Some((reactions, handled, kind)) = taken else { return Ok(()) };
        if matches!(outcome, Settled::Rejected(_)) && !handled && kind == PROMISE && reactions.is_empty() {
            self.push(&mut *self.state().fibers.unhandled.borrow_mut(), p.clone())?;
        }
        let at_once = kind == TASK && self.rules().has(Rules::COMPLETION_RESUMES);
        for reaction in reactions {
            if at_once && matches!(reaction, Reaction::Resume(_)) {
                self.react(reaction, outcome.clone())?;
            } else {
                self.queue_work(Work::React { reaction, outcome: outcome.clone() })?;
            }
        }
        Ok(())
    }

    /// Run `reaction` when `target` settles. A fiber that never settles (a
    /// signal) keeps it until it fires it itself.
    fn subscribe(&self, target: &Value, reaction: Reaction) -> Res<()> {
        let mut slot = Some(reaction);
        let state = with_fiber(target, |f| {
            f.handled = true;
            if let Some(o) = &f.settled { return Ok(Some(o.clone())); }
            if f.reactions.try_reserve(1).is_err() { return Err(()); }
            if let Some(r) = slot.take() { f.reactions.push(r); }
            Ok(None)
        });
        match state {
            None => self.raise(TYPE),
            Some(Err(())) => self.exhausted(),
            Some(Ok(None)) => Ok(()),
            Some(Ok(Some(outcome))) => {
                self.state().fibers.unhandled.borrow_mut().retain(|v| !v.same(target));
                match slot.take() {
                    Some(reaction) => self.queue_work(Work::React { reaction, outcome }),
                    None => Ok(()),
                }
            }
        }
    }

    fn subscribe_any(&self, target: &Value, reaction: Reaction) -> Res<()> {
        if matches!(fiber_kind(target), Some(PROMISE | TASK | SIGNAL)) {
            self.subscribe(target, reaction)
        } else {
            self.queue_work(Work::React { reaction, outcome: Settled::Fulfilled(target.clone()) })
        }
    }

    fn resolve_promise(&self, p: &Value, x: Value) -> Res<()> {
        if with_fiber(p, |f| f.settled.is_some()) != Some(false) { return Ok(()); }
        if x.same(p) {
            let _ = self.raise::<()>(TYPE);
            let reason = self.caught()?;
            return self.settle(p, Settled::Rejected(reason));
        }
        if matches!(fiber_kind(&x), Some(PROMISE | TASK)) {
            return self.queue_work(Work::Adopt { promise: p.clone(), source: x });
        }
        if x.table_kind().is_some() {
            let name = self.role_name(abi::NAME_THEN, "then")?;
            match self.lookup(&x, &name) {
                Ok(Some(then)) if self.is_callable(&then) => {
                    return self.queue_work(Work::Thenable { promise: p.clone(), thenable: x });
                }
                Ok(_) => {}
                Err(EXCEPTION) => {
                    let reason = self.caught()?;
                    return self.settle(p, Settled::Rejected(reason));
                }
                Err(status) => return Err(status),
            }
        }
        self.settle(p, Settled::Fulfilled(x))
    }

    fn promise_resolve(&self, x: &Value) -> Res<Value> {
        if matches!(fiber_kind(x), Some(PROMISE | TASK)) { return Ok(x.clone()); }
        let p = self.new_promise()?;
        self.resolve_promise(&p, x.clone())?;
        Ok(p)
    }

    fn promise_reject(&self, reason: Value) -> Res<Value> {
        let p = self.new_promise()?;
        self.settle(&p, Settled::Rejected(reason))?;
        Ok(p)
    }

    /// The table with the own properties and the prototype of a promise or generator that has any.
    pub(super) fn fiber_own(&self, v: &Value) -> Option<Value> {
        match &v.payload()?.try_borrow().ok()?.kind {
            Kind::Dynamic(Object::Fiber(f)) if !f.own.is_nil() => Some(f.own.clone()),
            _ => None,
        }
    }

    /// That table for one that gets a property, where such values can have some.
    pub(super) fn fiber_fields(&self, v: &Value) -> Res<Option<Value>> {
        if fiber_kind(v).is_none() || !self.rules().has(Rules::PROTOTYPE_FIELD) { return Ok(None); }
        if let Some(own) = self.fiber_own(v) { return Ok(Some(own)); }
        let own = self.new_table(Table::new(abi::OBJECT))?;
        with_fiber(v, |f| f.own = own.clone());
        Ok(Some(own))
    }

    /// Let the promise `v` inherit from `proto`. False when it is none.
    pub(super) fn fiber_inherit(&self, v: &Value, proto: &Value) -> Res<bool> {
        let Some(own) = self.fiber_fields(v)? else { return Ok(false) };
        self.t_set_prototype(&own, proto.clone())?;
        Ok(true)
    }

    /// The promise for what follows from `p`: of the class that constructed `p`, when that is one of the program.
    fn derived_promise(&self, p: &Value) -> Res<Value> {
        let inherits = self.fiber_own(p).is_some_and(|own| own.read_table(|t| !t.proto.is_nil()) == Some(true));
        if !inherits { return self.new_promise(); }
        let class = self.lookup(p, &self.new_text("constructor")?)?.unwrap_or(Value::NIL);
        if class.table_kind() != Some(abi::CLASS) { return self.new_promise(); }
        // It is settled here, so the class gets a function that does nothing.
        let taken = self.object(Object::Cell(Value::bool(true)))?;
        let executor = self.bound_native(Intrinsic::PromiseResolver, self.list_of([Value::NIL, taken])?)?;
        let made = self.construct_value(&class, self.single(executor)?)?;
        if fiber_kind(&made) != Some(PROMISE) { return self.raise(TYPE); }
        Ok(made)
    }

    fn then(&self, p: &Value, on_value: Value, on_reason: Value) -> Res<Value> {
        if !matches!(fiber_kind(p), Some(PROMISE | TASK)) { return self.raise(TYPE); }
        let derived = self.derived_promise(p)?;
        let on_value = if self.is_callable(&on_value) { on_value } else { Value::NIL };
        let on_reason = if self.is_callable(&on_reason) { on_reason } else { Value::NIL };
        self.subscribe(p, Reaction::Then { on_value, on_reason, derived: derived.clone() })?;
        Ok(derived)
    }

    fn finally(&self, p: &Value, callback: Value) -> Res<Value> {
        if !matches!(fiber_kind(p), Some(PROMISE | TASK)) { return self.raise(TYPE); }
        let derived = self.derived_promise(p)?;
        self.subscribe(p, Reaction::Finally { callback, derived: derived.clone() })?;
        Ok(derived)
    }

    fn new_executor(&self, executor: &Value) -> Res<Value> {
        let p = self.new_promise()?;
        let token = self.object(Object::Cell(Value::bool(false)))?;
        let resolve = self.bound_native(Intrinsic::PromiseResolver, self.list_of([p.clone(), token.clone()])?)?;
        let reject = self.bound_native(Intrinsic::PromiseRejecter, self.list_of([p.clone(), token.clone()])?)?;
        match self.call_free(executor, self.list_of([resolve, reject])?) {
            Ok(_) => {}
            Err(EXCEPTION) => {
                let reason = self.caught()?;
                if claim(&token) { self.settle(&p, Settled::Rejected(reason))?; }
            }
            Err(status) => return Err(status),
        }
        Ok(p)
    }

    fn run_work(&self, work: Work) -> Res<()> {
        match work {
            Work::Adopt { promise, source } => self.subscribe(&source, Reaction::Adopt(promise)),
            Work::Thenable { promise, thenable } => self.run_thenable(promise, thenable),
            Work::React { reaction, outcome } => self.react(reaction, outcome),
        }
    }

    fn run_thenable(&self, promise: Value, thenable: Value) -> Res<()> {
        let name = self.role_name(abi::NAME_THEN, "then")?;
        let token = self.object(Object::Cell(Value::bool(false)))?;
        let attempt = (|| -> Res<()> {
            let then = self.field(&thenable, &name)?;
            let resolve = self.bound_native(Intrinsic::PromiseResolver, self.list_of([promise.clone(), token.clone()])?)?;
            let reject = self.bound_native(Intrinsic::PromiseRejecter, self.list_of([promise.clone(), token.clone()])?)?;
            self.intrinsic(Intrinsic::CallWithReceiver, self.list_of([then, thenable.clone(), resolve, reject])?)?;
            Ok(())
        })();
        match attempt {
            Err(EXCEPTION) => {
                let reason = self.caught()?;
                if claim(&token) { self.settle(&promise, Settled::Rejected(reason))?; }
                Ok(())
            }
            other => other,
        }
    }

    fn react(&self, reaction: Reaction, outcome: Settled) -> Res<()> {
        match reaction {
            Reaction::Then { on_value, on_reason, derived } => {
                let (handler, argument, rejected) = match outcome {
                    Settled::Fulfilled(v) => (on_value, v, false),
                    Settled::Rejected(r) => (on_reason, r, true),
                };
                if handler.is_nil() {
                    let passed = if rejected { Settled::Rejected(argument) } else { Settled::Fulfilled(argument) };
                    return self.settle(&derived, passed);
                }
                match self.call_free(&handler, self.single(argument)?) {
                    Ok(result) => self.resolve_promise(&derived, result),
                    Err(EXCEPTION) => {
                        let reason = self.caught()?;
                        self.settle(&derived, Settled::Rejected(reason))
                    }
                    Err(status) => Err(status),
                }
            }
            Reaction::Finally { callback, derived } => {
                if callback.is_nil() || !self.is_callable(&callback) { return self.settle(&derived, outcome); }
                match self.call_free(&callback, Vec::new()) {
                    Ok(result) if matches!(fiber_kind(&result), Some(PROMISE | TASK)) => {
                        self.subscribe(&result, Reaction::After { derived, outcome })
                    }
                    Ok(_) => self.settle(&derived, outcome),
                    Err(EXCEPTION) => {
                        let reason = self.caught()?;
                        self.settle(&derived, Settled::Rejected(reason))
                    }
                    Err(status) => Err(status),
                }
            }
            Reaction::After { derived, outcome: original } => match outcome {
                Settled::Fulfilled(_) => self.settle(&derived, original),
                rejected => self.settle(&derived, rejected),
            },
            Reaction::Adopt(target) => self.settle(&target, outcome),
            Reaction::Resume(waiter) => match outcome {
                Settled::Fulfilled(v) => self.drive_async(&waiter, NEXT, self.single(v)?),
                Settled::Rejected(r) => self.drive_async(&waiter, THROW, self.single(r)?),
            },
            Reaction::Close(gen) => match outcome {
                Settled::Fulfilled(v) => self.drive_async(&gen, CLOSE, self.single(v)?),
                Settled::Rejected(r) => self.drive_async(&gen, THROW, self.single(r)?),
            },
            Reaction::Slot { target, index } => self.combine_step(&target, index, outcome),
            Reaction::Step { derived, delegated } => self.settle_step(&derived, outcome, delegated),
        }
    }

    fn combine_promises(&self, mode: u32, iterable: &Value) -> Res<Value> {
        let items = self.collect(iterable)?;
        let result = self.new_promise()?;
        let count = items.len();
        if count == 0 {
            match mode {
                COMBINE_ALL | COMBINE_SETTLED => {
                    let list = self.new_list(abi::LIST, Vec::new())?;
                    self.settle(&result, Settled::Fulfilled(list))?;
                }
                COMBINE_ANY => {
                    let reason = self.aggregate_error(Vec::new())?;
                    self.settle(&result, Settled::Rejected(reason))?;
                }
                _ => {}
            }
            return Ok(result);
        }
        let mut slots = Vec::new();
        reserve(self, &mut slots, count)?;
        slots.extend((0..count).map(|_| Value::NIL));
        let old = with_fiber(&result, |f| {
            f.combine = mode;
            f.remaining = count;
            mem::replace(&mut f.items, slots)
        });
        drop(old);
        for (index, item) in items.into_iter().enumerate() {
            let p = self.promise_resolve(&item)?;
            self.subscribe(&p, Reaction::Slot { target: result.clone(), index })?;
        }
        Ok(result)
    }

    fn aggregate_error(&self, errors: Vec<Value>) -> Res<Value> {
        let _ = self.raise::<()>(abi::AGGREGATE);
        let error = self.caught()?;
        let list = self.new_list(abi::LIST, errors)?;
        let name = self.role_name(abi::NAME_ERRORS, "errors")?;
        self.set_field(&error, &name, list)?;
        Ok(error)
    }

    fn settled_entry(&self, outcome: &Settled) -> Res<Value> {
        let entry = self.new_list(abi::OBJECT, Vec::new())?;
        let (status, field, value) = match outcome {
            Settled::Fulfilled(v) => (self.role_name(abi::NAME_FULFILLED, "fulfilled")?, abi::NAME_VALUE, v),
            Settled::Rejected(r) => (self.role_name(abi::NAME_REJECTED, "rejected")?, abi::NAME_REASON, r),
        };
        let name = self.role_name(abi::NAME_STATUS, "status")?;
        self.set_field(&entry, &name, status)?;
        let name = self.role_name(field, if field == abi::NAME_VALUE { "value" } else { "reason" })?;
        self.set_field(&entry, &name, value.clone())?;
        Ok(entry)
    }

    /// Store a member of a combination. True when it was the last one.
    fn store_slot(&self, target: &Value, index: usize, v: Value) -> bool {
        let stored = with_fiber(target, |f| {
            let old = f.items.get_mut(index).map(|slot| mem::replace(slot, v));
            f.remaining = f.remaining.saturating_sub(1);
            (f.remaining == 0, old)
        });
        stored.is_some_and(|(done, _)| done)
    }

    fn take_slots(&self, target: &Value) -> Vec<Value> {
        with_fiber(target, |f| mem::take(&mut f.items)).unwrap_or_default()
    }

    fn combine_step(&self, target: &Value, index: usize, outcome: Settled) -> Res<()> {
        let mode = with_fiber(target, |f| f.combine).unwrap_or(COMBINE_ALL);
        match (mode, outcome) {
            (COMBINE_RACE, outcome) => self.settle(target, outcome),
            (COMBINE_ALL, Settled::Fulfilled(v)) => {
                if self.store_slot(target, index, v) {
                    let list = self.new_list(abi::LIST, self.take_slots(target))?;
                    self.settle(target, Settled::Fulfilled(list))?;
                }
                Ok(())
            }
            (COMBINE_ALL, rejected) => self.settle(target, rejected),
            (COMBINE_SETTLED, outcome) => {
                let entry = self.settled_entry(&outcome)?;
                if self.store_slot(target, index, entry) {
                    let list = self.new_list(abi::LIST, self.take_slots(target))?;
                    self.settle(target, Settled::Fulfilled(list))?;
                }
                Ok(())
            }
            (_, fulfilled @ Settled::Fulfilled(_)) => self.settle(target, fulfilled),
            (_, Settled::Rejected(reason)) => {
                if self.store_slot(target, index, reason) {
                    let error = self.aggregate_error(self.take_slots(target))?;
                    self.settle(target, Settled::Rejected(error))?;
                }
                Ok(())
            }
        }
    }

    // Waiting from outside.

    fn run_one_job(&self) -> Res<bool> {
        let fibers = &self.state().fibers;
        let Some(work) = fibers.queue.pop() else { return self.fire_timer() };
        self.run_work(work)?;
        Ok(true)
    }

    /// The monotonic clock of the host in milliseconds, or None without one.
    fn host_milliseconds(&self) -> Option<u64> {
        let seconds = self.read_clock(0);
        (seconds > 0.0).then(|| (seconds * 1000.0) as u64)
    }

    /// With no other work left, wait for the earliest delay and fulfil it. The host's monotonic
    /// clock is polled when there is one; without it the scheduler's own clock jumps.
    fn fire_timer(&self) -> Res<bool> {
        let fibers = &self.state().fibers;
        let due = {
            let mut timers = fibers.timers.borrow_mut();
            let Some(at) = (0..timers.len()).min_by_key(|&i| (timers[i].0, timers[i].1)) else { return Ok(false) };
            timers.remove(at)
        };
        match self.host_milliseconds() {
            Some(_) => {
                while self.host_milliseconds().is_some_and(|now| now < due.0) { core::hint::spin_loop(); }
            }
            None => fibers.clock.set(fibers.clock.get().max(due.0)),
        }
        self.settle(&due.2, Settled::Fulfilled(Value::NIL))?;
        Ok(true)
    }

    /// Run jobs until `x` settles. A plain value is its own outcome.
    fn await_outcome(&self, x: &Value) -> Res<Settled> {
        loop {
            match fiber_kind(x) {
                None => return Ok(Settled::Fulfilled(x.clone())),
                Some(PROMISE | TASK) => {
                    let done = with_fiber(x, |f| {
                        f.handled = true;
                        f.settled.clone()
                    }).flatten();
                    if let Some(outcome) = done {
                        self.state().fibers.unhandled.borrow_mut().retain(|v| !v.same(x));
                        return Ok(outcome);
                    }
                }
                _ => {}
            }
            if !self.run_one_job()? { return self.raise(FRAME_STATE); }
        }
    }

    fn drive_lazy(&self, task: &Value) -> Res<Value> {
        let mut op = NEXT;
        let mut values = Vec::new();
        loop {
            match self.resume_fiber(task, op, values) {
                Ok(Resumption::Finished(v)) => {
                    let v = first(v);
                    self.settle(task, Settled::Fulfilled(v.clone()))?;
                    return Ok(v);
                }
                Ok(Resumption::Waiting(x)) => {
                    (op, values) = match self.await_outcome(&x)? {
                        Settled::Fulfilled(v) => (NEXT, self.single(v)?),
                        Settled::Rejected(r) => (THROW, self.single(r)?),
                    };
                }
                Ok(Resumption::Yielded(_)) => {
                    self.run_one_job()?;
                    (op, values) = (NEXT, Vec::new());
                }
                Err(EXCEPTION) => {
                    let thrown = self.take_thrown();
                    let copy = thrown.duplicate();
                    self.throw(thrown);
                    if let Ok(reason) = self.caught() { self.settle(task, Settled::Rejected(reason))?; }
                    return Err(self.throw(copy));
                }
                Err(status) => return Err(status),
            }
        }
    }

    fn wait_for(&self, x: &Value) -> Res<Value> {
        let lazy = with_fiber(x, |f| f.lazy && f.settled.is_none() && !f.co.done()).unwrap_or(false);
        if lazy { return self.drive_lazy(x); }
        match self.await_outcome(x)? {
            Settled::Fulfilled(v) => Ok(v),
            Settled::Rejected(r) => self.raise_value(r),
        }
    }

    // Generators and coroutines.

    fn yield_values(&self, values: Vec<Value>, pc: Option<u32>) -> Res<Value> {
        self.current_yieldable(&[GENERATOR, COROUTINE, ASYNC_GEN])?;
        self.suspend(values, false, Value::NIL, pc)
    }

    fn step_object(&self, value: Value, done: bool) -> Res<Value> {
        let names = [self.role_name(abi::NAME_VALUE, "value")?, self.role_name(abi::NAME_DONE, "done")?];
        self.new_record(&names, [value, Value::bool(done)])
    }

    /// Queue a request on an async generator. The result is the promise the
    /// request settles. A lazy-async module awaits it like any other task.
    fn agen_request(&self, gen: &Value, op: u32, value: Value) -> Res<Value> {
        let promise = self.new_promise()?;
        let queued = with_fiber(gen, |f| {
            if f.items.try_reserve(3).is_err() { return false; }
            f.items.push(Value::int(i64::from(op)));
            f.items.push(value);
            f.items.push(promise.clone());
            true
        });
        if queued != Some(true) { return self.exhausted(); }
        self.agen_pump(gen)?;
        Ok(promise)
    }

    /// Serve queued requests in order until one has to wait.
    fn agen_pump(&self, gen: &Value) -> Res<()> {
        loop {
            let head = with_fiber(gen, |f| {
                if f.busy || f.items.len() < 3 { return None; }
                f.busy = true;
                Some((f.items[0].clone(), f.items[1].clone()))
            }).flatten();
            let Some((op, value)) = head else { return Ok(()) };
            let op = op.as_index().unwrap_or(0) as u32 & !STEP;
            if op == CLOSE && self.rules().has(Rules::ITERATOR_RECORDS) {
                let settling = self.promise_resolve(&value)?;
                return self.subscribe(&settling, Reaction::Close(gen.clone()));
            }
            self.agen_step(gen, op, self.single(value)?)?;
        }
    }

    fn agen_step(&self, gen: &Value, op: u32, values: Vec<Value>) -> Res<()> {
        match self.resume_fiber(gen, op, values) {
            Ok(Resumption::Yielded(v)) => self.agen_settle(gen, Ok((first(v), false))),
            Ok(Resumption::Finished(v)) => self.agen_settle(gen, Ok((first(v), true))),
            Ok(Resumption::Waiting(x)) => {
                let p = self.promise_resolve(&x)?;
                self.subscribe(&p, Reaction::Resume(gen.clone()))
            }
            Err(EXCEPTION) => {
                let reason = self.caught()?;
                self.agen_settle(gen, Err(reason))
            }
            Err(status) => Err(status),
        }
    }

    /// Settle the first request. With record iteration the result is a
    /// `{value, done}` record. Otherwise it is the raw value, and the end of
    /// the iteration rejects with STOPPED (a close just yields NIL).
    fn agen_settle(&self, gen: &Value, result: Result<(Value, bool), Value>) -> Res<()> {
        let taken = with_fiber(gen, |f| {
            f.busy = false;
            if f.items.len() < 3 { return None; }
            let removed: Vec<Value> = f.items.drain(..3).collect();
            Some(removed)
        }).flatten();
        let Some(removed) = taken else { return Ok(()) };
        let request = removed[0].as_index().unwrap_or(0) as u32;
        let closing = request & !STEP == CLOSE;
        let promise = removed[2].clone();
        drop(removed);
        let outcome = match result {
            Err(reason) => Settled::Rejected(reason),
            Ok((value, done)) if request & STEP != 0 => Settled::Fulfilled(self.step_tuple(value, done)?),
            Ok((value, done)) if self.rules().has(Rules::ITERATOR_RECORDS) => {
                Settled::Fulfilled(self.step_object(value, done)?)
            }
            Ok((value, false)) => Settled::Fulfilled(value),
            Ok((_, true)) if closing => Settled::Fulfilled(Value::NIL),
            Ok((_, true)) => {
                let _ = self.raise::<()>(abi::STOPPED);
                Settled::Rejected(self.caught()?)
            }
        };
        self.settle(&promise, outcome)
    }

    fn iterator_step(&self, fiber: &Value, op: u32, values: Vec<Value>) -> Res<Value> {
        if fiber_kind(fiber) == Some(ASYNC_GEN) { return self.agen_request(fiber, op, first(values)); }
        match self.resume_fiber(fiber, op, values)? {
            Resumption::Yielded(v) => self.step_object(first(v), false),
            Resumption::Waiting(x) => self.step_object(x, false),
            Resumption::Finished(v) => self.step_object(first(v), true),
        }
    }

    /// The next value of a generator, or None when it finished. Further
    /// yielded values go to the pack.
    pub(super) fn advance_fiber(&self, fiber: &Value) -> Res<Option<Value>> {
        if fiber_kind(fiber) == Some(ASYNC_GEN) {
            return Ok(Some(self.agen_request(fiber, NEXT, Value::NIL)?));
        }
        match self.resume_fiber(fiber, NEXT, Vec::new())? {
            Resumption::Yielded(mut v) => {
                if v.len() > 1 {
                    let head = v.first().cloned();
                    give(self, v)?;
                    return Ok(head);
                }
                let head = v.pop();
                self.keep_values(v);
                Ok(head)
            }
            Resumption::Waiting(x) => Ok(Some(x)),
            Resumption::Finished(v) => {
                *self.state().returned.borrow_mut() = v.into_iter().next().unwrap_or(Value::NIL);
                Ok(None)
            }

        }
    }

    /// A `(value, done)` tuple, the answer of one step of asynchronous iteration.
    fn step_tuple(&self, value: Value, done: bool) -> Res<Value> {
        self.new_list(abi::TUPLE, vec![value, Value::bool(done)])
    }

    /// Whether a rejection is the end of an iteration.
    fn is_stop(&self, reason: &Value) -> Res<bool> {
        let Some(&(_, name)) = self.state().module.errors.iter().find(|(code, _)| *code == abi::STOPPED) else { return Ok(false) };
        match self.raw_get(&self.state().globals, self.constant(name))? {
            Some(class) => self.instance_of(reason, &class),
            None => Ok(false),
        }
    }

    /// The value and end flag in what the `Next` role of an iterator answered. The end has a value with `last`.
    fn read_step(&self, answer: &Value, last: bool) -> Res<(Value, bool)> {
        if !self.rules().has(Rules::ITERATOR_RECORDS) { return Ok((answer.clone(), false)); }
        self.t_check_step(answer)?;
        let done = self.role_name(abi::NAME_DONE, "done")?;
        let value = self.role_name(abi::NAME_VALUE, "value")?;
        let finished = self.field(answer, &done)?;
        let done = self.truthy(&finished)?;
        if done && !last { return Ok((Value::NIL, true)); }
        Ok((self.field(answer, &value)?, done))
    }

    /// Settle `derived` with the step an iterator answered, or with the failure that was not its end.
    fn settle_step(&self, derived: &Value, outcome: Settled, delegated: bool) -> Res<()> {
        let read = match outcome {
            Settled::Fulfilled(answer) => self.read_step(&answer, delegated),
            Settled::Rejected(reason) => match self.is_stop(&reason) {
                Ok(true) => Ok((Value::NIL, true)),
                Ok(false) => return self.settle(derived, Settled::Rejected(reason)),
                Err(status) => Err(status),
            },
        };
        match read.and_then(|(value, done)| self.step_tuple(value, done)) {
            Ok(step) => self.settle(derived, Settled::Fulfilled(step)),
            Err(EXCEPTION) => {
                let reason = self.caught()?;
                self.settle(derived, Settled::Rejected(reason))
            }
            Err(status) => Err(status),
        }
    }

    /// The iterator of `v` for asynchronous iteration: an asynchronous generator is its own, then the one the
    /// `IterateAsync` role makes, and else the ordinary iterator, whose values are awaited.
    pub(super) fn async_iterator(&self, v: &Value) -> Res<Value> {
        if fiber_kind(v) == Some(ASYNC_GEN) { return Ok(v.clone()); }
        let Some(make) = self.hook(v, Hook::IterateAsync) else { return self.iterate(v, 3) };
        let made = self.call_value(&make, vec![v.clone()])?;
        if fiber_kind(&made) == Some(ASYNC_GEN) { return Ok(made); }
        if made.table_kind().is_some() && self.hook(&made, Hook::Next).is_some() { return self.t_new_hooked(&made, true); }
        self.iterate(&made, 3)
    }

    /// Begin one step of asynchronous iteration. The result is what to await and how to read it
    /// (`AWAITED_VALUE` or `AWAITED_STEP`), or 0 for an iterator that is finished.
    pub(super) fn async_step(&self, it: &Value) -> Res<(Value, u32)> {
        if fiber_kind(it) == Some(ASYNC_GEN) {
            return Ok((self.agen_request(it, NEXT | STEP, Value::NIL)?, AWAITED_STEP));
        }
        if let Some(answer) = self.t_hook_step(it)? {
            return Ok((self.step_promise(&answer, false)?, AWAITED_STEP));
        }
        Ok(match self.advance(it)? {
            Some(v) => (self.value_promise(&v)?, AWAITED_VALUE),
            None => (Value::NIL, 0),
        })
    }

    fn fiber_arg(&self, args: &[Value], i: usize) -> Res<Value> {
        let v = arg(args, i);
        if fiber_kind(&v).is_some() { Ok(v) } else { self.raise(TYPE) }
    }

    /// `(kind, status)` of a fiber, or NIL for other values.
    pub(super) fn fiber_info(&self, v: &Value) -> Res<Value> {
        let Some(kind) = fiber_kind(v) else { return Ok(Value::NIL) };
        let status = self.new_text(self.status_text(v))?;
        let started = with_fiber(v, |f| f.co.started()).unwrap_or(true);
        self.new_list(abi::TUPLE, alloc::vec![Value::int(i64::from(kind)), status, Value::bool(started)])
    }

    fn status_text(&self, fiber: &Value) -> &'static str {
        let (running, done) = with_fiber(fiber, |f| (f.co.running(), f.co.done())).unwrap_or((false, true));
        if done {
            "dead"
        } else if running {
            if self.current_fiber().is_some_and(|c| c.same(fiber)) { "running" } else { "normal" }
        } else {
            "suspended"
        }
    }

    fn with_status(&self, ok: bool, mut values: Vec<Value>) -> Res<Value> {
        let mut out = Vec::new();
        reserve(self, &mut out, values.len() + 1)?;
        out.push(Value::bool(ok));
        out.append(&mut values);
        give(self, out)
    }

    fn step_values(&self, result: Resumption) -> Res<Value> {
        match result {
            Resumption::Yielded(v) | Resumption::Finished(v) => {
                if v.is_empty() { Ok(Value::NIL) } else { give(self, v) }
            }
            Resumption::Waiting(x) => Ok(x),
        }
    }

    // Signals.

    fn emit(&self, signal: &Value, args: Vec<Value>) -> Res<()> {
        let count = with_fiber(signal, |f| f.items.len()).unwrap_or(0);
        let mut handlers = Vec::new();
        reserve(self, &mut handlers, count)?;
        let _ = with_fiber(signal, |f| handlers.extend(f.items.iter().cloned()));
        for handler in handlers {
            let target = if handler.table_kind() == Some(abi::TUPLE) {
                let _ = with_fiber(signal, |f| f.items.retain(|h| h.handle() != handler.handle()));
                super::library::with_items(&handler, |v| v.first().cloned()).flatten().unwrap_or(Value::NIL)
            } else {
                handler
            };
            self.call_value(&target, self.rest(&args, 0)?)?;
        }
        let waiters = with_fiber(signal, |f| mem::take(&mut f.reactions)).unwrap_or_default();
        for waiter in waiters {
            let Reaction::Resume(fiber) = waiter else { continue };
            let sent = match args.len() {
                0 => Value::NIL,
                1 => args[0].clone(),
                _ => self.new_list(abi::LIST, self.rest(&args, 0)?)?,
            };
            self.drive_async(&fiber, NEXT, self.single(sent)?)?;
        }
        Ok(())
    }

    /// Library functions of fibers, promises and signals.
    #[cfg_attr(feature = "aot-specialize", inline(always))]
    pub(super) fn fiber_intrinsic(&self, id: Intrinsic, args: Vec<Value>) -> Res<Value> {
        match id {
            Intrinsic::CoroutineCreate | Intrinsic::CoroutineWrap => {
                let function = arg(&args, 0);
                if !self.is_callable(&function) { return self.raise(abi::NOT_CALLABLE); }
                let co = self.new_fiber(function, Vec::new(), 0)?;
                if id == Intrinsic::CoroutineCreate { return Ok(co); }
                let bound = self.single(co)?;
                self.bound_native(Intrinsic::CoroutineStep, bound)
            }
            Intrinsic::CoroutineResume => {
                let co = self.fiber_arg(&args, 0)?;
                if fiber_kind(&co) == Some(COROUTINE) && self.status_text(&co) == "dead" {
                    let reason = self.new_text(DEAD)?;
                    return self.with_status(false, self.single(reason)?);
                }
                match self.resume_fiber(&co, NEXT, self.rest(&args, 1)?) {
                    Ok(Resumption::Yielded(v) | Resumption::Finished(v)) => self.with_status(true, v),
                    Ok(Resumption::Waiting(x)) => self.with_status(true, self.single(x)?),
                    Err(EXCEPTION) => {
                        let error = self.caught()?;
                        let kept = error.clone();
                        drop(with_fiber(&co, |f| f.settled.replace(Settled::Rejected(kept))));
                        self.with_status(false, self.single(error)?)
                    }
                    Err(status) => Err(status),
                }
            }
            Intrinsic::CoroutineStep => {
                let co = self.fiber_arg(&args, 0)?;
                let result = self.resume_fiber(&co, NEXT, self.rest(&args, 1)?)?;
                self.step_values(result)
            }
            Intrinsic::CoroutineStatus => {
                let co = self.fiber_arg(&args, 0)?;
                self.new_text(self.status_text(&co))
            }
            Intrinsic::CoroutineRunning => {
                let current = self.current_fiber();
                let main = current.is_none();
                give_all(self, [current.unwrap_or(Value::NIL), Value::bool(main)])
            }
            Intrinsic::CoroutineYield => self.yield_values(args, None),
            Intrinsic::CoroutineClose => {
                let co = self.fiber_arg(&args, 0)?;
                let failed = with_fiber(&co, |f| match &f.settled {
                    Some(Settled::Rejected(r)) if f.co.done() => Some(r.clone()),
                    _ => None,
                }).flatten();
                if let Some(error) = failed { return self.with_status(false, self.single(error)?); }
                match self.resume_fiber(&co, CLOSE, Vec::new()) {
                    Ok(_) => Ok(Value::bool(true)),
                    Err(EXCEPTION) => {
                        let error = self.caught()?;
                        self.with_status(false, self.single(error)?)
                    }
                    Err(status) => Err(status),
                }
            }
            Intrinsic::CoroutineIsYieldable => {
                let blocked = self.state().fibers.blocked.get() != 0;
                let kind = if blocked { None } else { self.current_fiber().and_then(|f| fiber_kind(&f)) };
                Ok(Value::bool(matches!(kind, Some(GENERATOR | COROUTINE))))
            }
            Intrinsic::IteratorNext => {
                let it = arg(&args, 0);
                if table::receiver_kind(&it) == Some(abi::ON_ITERATOR) {
                    let item = self.advance(&it)?;
                    let done = item.is_none();
                    return self.step_object(item.unwrap_or(Value::NIL), done);
                }
                let g = self.fiber_arg(&args, 0)?;
                self.iterator_step(&g, NEXT, self.rest(&args, 1)?)
            }
            Intrinsic::IteratorThrow => {
                let g = self.fiber_arg(&args, 0)?;
                self.iterator_step(&g, THROW, self.single(arg(&args, 1))?)
            }
            Intrinsic::IteratorReturn => {
                let g = self.fiber_arg(&args, 0)?;
                self.iterator_step(&g, CLOSE, self.single(arg(&args, 1))?)
            }
            Intrinsic::PromiseNew => {
                let executor = arg(&args, 0);
                if !self.is_callable(&executor) { return self.raise(abi::NOT_CALLABLE); }
                self.new_executor(&executor)
            }
            Intrinsic::PromiseResolve => self.promise_resolve(&arg(&args, 0)),
            Intrinsic::PromiseReject => self.promise_reject(arg(&args, 0)),
            Intrinsic::PromiseThen => self.then(&arg(&args, 0), arg(&args, 1), arg(&args, 2)),
            Intrinsic::PromiseCatch => self.then(&arg(&args, 0), Value::NIL, arg(&args, 1)),
            Intrinsic::PromiseFinally => self.finally(&arg(&args, 0), arg(&args, 1)),
            Intrinsic::PromiseAll => self.combine_promises(COMBINE_ALL, &arg(&args, 0)),
            Intrinsic::PromiseRace => self.combine_promises(COMBINE_RACE, &arg(&args, 0)),
            Intrinsic::PromiseAllSettled => self.combine_promises(COMBINE_SETTLED, &arg(&args, 0)),
            Intrinsic::PromiseAny => self.combine_promises(COMBINE_ANY, &arg(&args, 0)),
            Intrinsic::PromiseResolver | Intrinsic::PromiseRejecter => {
                let promise = arg(&args, 0);
                if claim(&arg(&args, 1)) {
                    if id == Intrinsic::PromiseResolver {
                        self.resolve_promise(&promise, arg(&args, 2))?;
                    } else {
                        self.settle(&promise, Settled::Rejected(arg(&args, 2)))?;
                    }
                }
                Ok(Value::NIL)
            }
            Intrinsic::SignalNew => {
                let signal = self.passive(SIGNAL)?;
                let name = self.single(arg(&args, 0))?;
                let _ = with_fiber(&signal, |f| f.args = name);
                Ok(signal)
            }
            Intrinsic::SignalName => {
                let signal = arg(&args, 0);
                if fiber_kind(&signal) != Some(SIGNAL) { return Ok(Value::NIL); }
                Ok(with_fiber(&signal, |f| f.args.first().cloned()).flatten().unwrap_or(Value::NIL))
            }
            Intrinsic::SignalEmitNamed => {
                let signal = self.field(&arg(&args, 0), &arg(&args, 1))?;
                if fiber_kind(&signal) != Some(SIGNAL) { return self.raise(TYPE); }
                self.emit(&signal, self.rest(&args, 2)?)?;
                Ok(Value::NIL)
            }
            Intrinsic::SignalConnect => {
                let signal = arg(&args, 0);
                if fiber_kind(&signal) != Some(SIGNAL) { return self.raise(TYPE); }
                let handler = arg(&args, 1);
                if !self.is_callable(&handler) { return self.raise(abi::NOT_CALLABLE); }
                let handler = if args.len() > 2 && self.to_int(&args[2])? & 4 != 0 { self.new_list(abi::TUPLE, vec![handler])? } else { handler };
                let stored = with_fiber(&signal, |f| {
                    if f.items.try_reserve(1).is_err() { return false; }
                    f.items.push(handler);
                    true
                });
                if stored == Some(true) { Ok(Value::NIL) } else { self.exhausted() }
            }
            Intrinsic::SignalEmit => {
                let signal = arg(&args, 0);
                if fiber_kind(&signal) != Some(SIGNAL) { return self.raise(TYPE); }
                self.emit(&signal, self.rest(&args, 1)?)?;
                Ok(Value::NIL)
            }
            Intrinsic::TaskWait | Intrinsic::RunUntilComplete => self.wait_for(&arg(&args, 0)),
            Intrinsic::PromiseState => {
                let state = with_fiber(&arg(&args, 0), |f| match &f.settled {
                    None => 0,
                    Some(Settled::Fulfilled(_)) => 1,
                    Some(Settled::Rejected(_)) => 2,
                });
                Ok(Value::int(state.unwrap_or(1)))
            }
            Intrinsic::PromiseTimer => {
                let ms = self.to_int(&arg(&args, 0))?.max(0) as u64;
                let promise = self.new_promise()?;
                let fibers = &self.state().fibers;
                let mut timers = fibers.timers.borrow_mut();
                let order = timers.iter().map(|t| t.1).max().map_or(0, |m| m + 1);
                let base = self.host_milliseconds().unwrap_or_else(|| fibers.clock.get());
                timers.push((base.saturating_add(ms), order, promise.clone()));
                Ok(promise)
            }
            Intrinsic::RunJob => Ok(Value::bool(self.run_one_job()?)),
            Intrinsic::PromiseReason => {
                let reason = with_fiber(&arg(&args, 0), |f| match &f.settled {
                    Some(Settled::Rejected(r)) => r.clone(),
                    _ => Value::NIL,
                });
                Ok(reason.unwrap_or(Value::NIL))
            }
            _ => self.unsupported(),
        }
    }
}

/// Take the one-shot right of a resolving function pair. False when used.
fn claim(token: &Value) -> bool {
    let Some(payload) = token.payload() else { return false };
    match &mut payload.borrow_mut().kind {
        Kind::Dynamic(Object::Cell(v)) => {
            if v.as_bool() == Some(true) { return false; }
            *v = Value::bool(true);
            true
        }
        _ => false,
    }
}

/// Drain the job queue for at most `limit` jobs. SUSPENDED means jobs remain.
/// Once the queue is empty, the reason of an unhandled rejection is raised.
///
/// # Safety
/// `raw` is a live context on its owner thread and `ran` is null or writable.
pub(super) unsafe fn run_jobs(raw: *mut Context, limit: u32, ran: *mut u32) -> u32 {
    let Some(ctx) = raw.as_ref() else { return INVALID };
    if ctx.dynamic.get().is_none() || ctx.pending.get() != 0 { return INVALID; }
    let sched = &ctx.state().fibers;
    if sched.queue.set_draining(true) { return INVALID; }
    let mut count = 0;
    let mut status = OK;
    while count < limit {
        match ctx.run_one_job() {
            Ok(true) => count += 1,
            Ok(false) => break,
            Err(s) => {
                status = s;
                break;
            }
        }
    }
    sched.queue.set_draining(false);
    if !ran.is_null() { ran.write_unaligned(count); }
    if status != OK { return status; }
    if !sched.queue.is_empty() { return SUSPENDED; }
    let rejected = {
        let mut unhandled = sched.unhandled.borrow_mut();
        if unhandled.is_empty() { None } else { Some(unhandled.remove(0)) }
    };
    match rejected.and_then(|p| with_fiber(&p, |f| f.settled.clone())).flatten() {
        Some(outcome) => ctx.raise_value::<()>(outcome.value().clone()).err().unwrap_or(EXCEPTION),
        None => OK,
    }
}

/// Record the continuation id of the caller activation that is about to
/// return SUSPENDED.
///
/// # Safety
/// Called by compiled code under the module contract.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_continue_at(raw: *mut Context, pc: u32) -> u32 {
    let Some(ctx) = raw.as_ref() else { return INVALID };
    if ctx.dynamic.get().is_none() { return INVALID; }
    match ctx.push(&mut *ctx.state().fibers.pcs.borrow_mut(), pc) {
        Ok(()) => OK,
        Err(status) => status,
    }
}

service! {
    /// Park with the values and continue at `imm`.
    fn lumen_d1_yield(ctx, r, a, b, c, imm) {
        let values = if b == 0 {
            let mut values = r.list(ctx, a, c.saturating_sub(a))?;
            let pack = mem::take(&mut *ctx.state().pack.borrow_mut());
            reserve(ctx, &mut values, pack.len())?;
            values.extend(pack);
            values
        } else {
            let mut values = mem::take(&mut *ctx.state().fibers.spare.borrow_mut());
            reserve(ctx, &mut values, b as usize - 1)?;
            values.extend((a..a + b - 1).map(|i| r.get(i)));
            values
        };
        ctx.yield_values(values, Some(imm)).map(drop)
    }

    /// Deliver the resume values or the injected error.
    fn lumen_d1_resumed(ctx, r, a, b, c, imm) {
        let input = ctx.state().fibers.input.replace(Input::Delivered);
        match input {
            Input::Raise(thrown) => Err(ctx.throw(thrown)),
            Input::Values(values) => {
                if b == 0 {
                    give(ctx, values)?;
                } else {
                    let mut values = values.into_iter();
                    for i in 0..b - 1 { r.set(a + i, values.next().unwrap_or(Value::NIL)); }
                }
                Ok(())
            }
            Input::Delivered => Ok(()),
        }
    }

    fn lumen_d1_await(ctx, r, a, b, c, imm) {
        let value = r.get(b);
        let kind = ctx.current_yieldable(&[TASK, PROMISE, ASYNC_GEN])?;
        if kind == TASK {
            match fiber_kind(&value) {
                Some(PROMISE | TASK) => {
                    let (outcome, fresh) = with_fiber(&value, |f| {
                        f.handled = f.settled.is_some() || f.handled;
                        (f.settled.clone(), f.lazy && !f.co.started())
                    }).unwrap_or((None, false));
                    match outcome {
                        Some(Settled::Fulfilled(v)) => {
                            r.set(a, v);
                            return Ok(());
                        }
                        Some(Settled::Rejected(reason)) => return ctx.raise_value(reason),
                        None => {}
                    }
                    if fresh { return ctx.suspend(Vec::new(), false, value, Some(imm)); }
                }
                Some(_) => {}
                None => {
                    if let Some(role) = ctx.hook(&value, Hook::Await) {
                        let made = ctx.call_value(&role, ctx.single(value)?)?;
                        let iterator = ctx.iterate(&made, 3)?;
                        return ctx.suspend(Vec::new(), false, iterator, Some(imm));
                    }
                    if ctx.state().module.hooks[Hook::Await as usize] != abi::NONE {
                        return ctx.raise_with(TYPE, abi::MSG_NOT_AWAITABLE, vec![ctx.kind_name(&value)]);
                    }
                    r.set(a, value);
                    return Ok(());
                }
            }
        }
        let values = ctx.single(value)?;
        ctx.suspend(values, true, Value::NIL, Some(imm))
    }

    /// Run the iterator or fiber `R(b)` to its end from the enclosing fiber.
    fn lumen_d1_delegate(ctx, r, a, b, c, imm) {
        if c != 0 {
            let input = ctx.state().fibers.input.replace(Input::Delivered);
            return match input {
                Input::Raise(thrown) => Err(ctx.throw(thrown)),
                Input::Values(values) => {
                    r.set(a, first(values));
                    Ok(())
                }
                Input::Delivered => {
                    r.set(a, Value::NIL);
                    Ok(())
                }
            };
        }
        let kind = ctx.current_yieldable(&[GENERATOR, COROUTINE, TASK, ASYNC_GEN])?;
        let target = r.get(b);
        let inner = if matches!(fiber_kind(&target), Some(GENERATOR | COROUTINE | TASK | ASYNC_GEN)) {
            target
        } else {
            let iterator = if kind == ASYNC_GEN { ctx.async_iterator(&target)? } else { ctx.iterate(&target, 3)? };
            r.set(b, iterator.clone());
            iterator
        };
        ctx.suspend(Vec::new(), false, inner, Some(imm))
    }

    fn lumen_d1_iterate_async(ctx, r, a, b, c, imm) {
        let iterator = ctx.async_iterator(&r.get(b))?;
        r.set(a, iterator);
        Ok(())
    }

    fn lumen_d1_next_async(ctx, r, a, b, c, imm) {
        if imm == 0 {
            let (pending, how) = ctx.async_step(&r.get(b))?;
            r.set(a, pending);
            r.set(c, if how == 0 { Value::bool(false) } else { Value::int(i64::from(how)) });
            return Ok(());
        }
        let (value, has) = if r.get(c).word().bits as u32 == AWAITED_STEP {
            let step = r.get(a).with_table(|t| (t.items.first().cloned().unwrap_or(Value::NIL), t.items.get(1).and_then(Value::as_bool)));
            match step {
                Some((value, done)) => (value, done != Some(true)),
                None => (Value::NIL, false),
            }
        } else {
            (r.get(a), true)
        };
        r.set(a, if has { value } else { Value::NIL });
        r.set(c, Value::bool(has));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn body_flags_select_the_fiber_kind() {
        assert_eq!(kind_of(0), Some(COROUTINE));
        assert_eq!(kind_of(abi::GENERATOR_BODY), Some(GENERATOR));
        assert_eq!(kind_of(abi::ASYNC_BODY), Some(TASK));
        assert_eq!(kind_of(abi::ASYNC_BODY | abi::PROMISE_BODY), Some(PROMISE));
        assert_eq!(kind_of(abi::ASYNC_BODY | abi::GENERATOR_BODY), Some(ASYNC_GEN));
    }

    #[test]
    fn a_step_reuses_the_storage_of_a_few_values_only() {
        crate::managed::dynamic::image::tests::with_module(|ctx| {
            let held = ctx.new_list(abi::LIST, Vec::new()).unwrap();
            let owners = held.payload().unwrap().strong();
            let mut few = Vec::with_capacity(4);
            few.push(held.clone());
            ctx.keep_values(few);
            assert_eq!(held.payload().unwrap().strong(), owners);
            let spare = &ctx.state().fibers.spare;
            assert!(spare.borrow().is_empty() && spare.borrow().capacity() >= 4);
            ctx.keep_values(Vec::with_capacity(64));
            assert!(spare.borrow().capacity() < 64);
        });
    }

    #[test]
    fn parked_calls_reuse_room_above_a_caller() {
        crate::managed::dynamic::image::tests::with_module(|ctx| {
            let st = ctx.state();
            let call = |base| Activation {
                function: Value::NIL, target: Value::NIL, base, varargs: 0, given: 0, info: 0, site: [0; 2],
            };
            let outer = st.top();
            st.activations.borrow_mut().push_with_retry(ctx, call(outer as u32)).unwrap();
            let start = outer + 1;
            st.set_top(start);
            let held = ctx.new_list(abi::LIST, Vec::new()).unwrap();
            let mut parked = Parked {
                acts: vec![call(0), call(1)], words: vec![held.clone(), Value::int(42)],
                pcs: vec![3, 5], call_site: false,
            };
            ctx.reserve_resume(parked.words.len(), parked.acts.len()).unwrap();
            for _ in 0..2 {
                let caller = st.activations.borrow();
                // A capacity hit only reads the header, even with live records.
                ctx.reserve_resume(parked.words.len(), parked.acts.len()).unwrap();
                let depth = caller.len();
                drop(caller);
                let pcs = mem::take(&mut parked.pcs);
                ctx.restore(&mut parked);
                assert_eq!(st.top(), start + 2);
                assert_eq!(st.activations.borrow()[depth + 1].base, start as u32 + 1);
                ctx.park_out(&mut parked, depth, start, pcs, false).unwrap();
                assert_eq!(st.top(), start);
                assert_eq!(st.activations.depth(), 1);
                assert_eq!(parked.acts[1].base, 1);
                assert!(parked.words[0].same(&held));
                assert_eq!(parked.words[1].as_index(), Some(42));
            }
            st.activations.borrow_mut().pop().unwrap();
            st.set_top(outer);
        });
    }

    #[test]
    fn a_fresh_fiber_has_no_edges_and_parked_state_is_empty() {
        let fiber = Fiber::new(GENERATOR, false, Value::NIL, Vec::new());
        assert_eq!(fiber.edges().count(), 5);
        assert!(fiber.edges().all(Value::is_nil));
        assert!(fiber.edges().any(|v| core::ptr::eq(v, &fiber.own)));
        assert!(Fiber::passive(PROMISE).co.done());
    }
}
