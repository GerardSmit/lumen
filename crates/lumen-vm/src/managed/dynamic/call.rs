//! Activations, calls, closures, cells and exceptions of the dynamic tier.
//!
//! A call runs on the context's register stack. [`Context::push_activation`],
//! [`Context::run_activation`] and [`Context::pop_activation`] are the
//! building blocks that `enter` composes and that a fiber uses to start,
//! park and resume a body. [`Context::deliver_results`] stores the results of
//! a call whose caller was suspended while it ran.
use super::parts::Parts;
use abi::image_requirements as image_caps;
use super::*;
use alloc::{string::String, vec};
use core::mem;

/// The most arguments a call of a native function passes without a list.
pub(super) const QUICK_ARGS: usize = 8;

/// Keep owned arguments across a host call, which can run guest code and
/// move the frame. The common short calls only initialize and drop their
/// own values. The maximum here is an inline storage limit, never an arity.
/// `get` gives the argument of an index below `count`.
#[inline(always)]
pub(super) fn with_quick_args<T>(count: usize, get: impl Fn(usize) -> Value, call: impl FnOnce(&[Value]) -> T) -> T {
    match count {
        0 => call(&[]),
        1 => call(&[get(0)]),
        2 => call(&core::array::from_fn::<_, 2, _>(get)),
        3 => call(&core::array::from_fn::<_, 3, _>(get)),
        _ => {
            let args: [Value; QUICK_ARGS] = core::array::from_fn(|i| if i < count { get(i) } else { Value::NIL });
            call(&args[..count])
        }
    }
}

const GENERAL_BODY: u32 = abi::Callee::GENERAL;

impl Module {
    /// How compiled code enters a plain closure of the function `info` itself: what
    /// [`Context::direct_entry`] tells for every call that needs no varargs.
    pub(super) fn callee(&self, info: &FunctionInfo, body: Body) -> abi::Callee {
        let params = u32::from(info.params);
        // The operation that calls picks the rules, so one checked set counts for all calls.
        let checked = core::iter::once(&self.rules).chain(&self.sets).any(|rules| rules.has(Rules::CHECKED_ARITY));
        let arity = abi::Callee::arity(
            info.flags, params, u32::from(info.required), u32::from(info.only_named), !info.defaults.is_empty(), checked,
        );
        let Some((least, span)) = arity else { return abi::Callee::NONE };
        abi::Callee {
            body: body as usize as u64, size: u32::from(info.registers) + abi::SCRATCH,
            passes: u32::from(info.flags & abi::METHOD_BODY != 0), least, span,
            quick: 0, quick_given: params, drops: u32::from(abi::Callee::drops_surplus(info.flags, checked)),
        }
    }
}

/// Stack a host that states none is assumed to have.
const DEFAULT_NATIVE_STACK: usize = 512 << 10;

/// Where the program's native stack starts and how much of it may be used.
#[derive(Clone, Copy)]
pub struct NativeStack {
    origin: usize,
    bytes: usize,
}

impl NativeStack {
    #[inline(never)]
    pub(super) fn here(bytes: usize) -> Self {
        let mark = 0u8;
        Self { origin: core::ptr::from_ref(core::hint::black_box(&mark)).addr(), bytes }
    }
}

impl Default for NativeStack {
    fn default() -> Self { Self::here(DEFAULT_NATIVE_STACK) }
}
const MAX_WRAPPERS: usize = 64;

/// Positional arguments, after resolving any names.
#[derive(Default)]
struct Bound {
    /// Supplied values, with HOLE for skipped parameters when matching names.
    values: Vec<Value>,
    /// The names no parameter takes, as a map, for a function that collects them. NIL when there are none.
    collected: Value,
    /// How many arguments the call supplied.
    given: usize,
}

/// Message of a runtime error that a program has no class for.
pub(super) fn error_text(kind: u32) -> &'static str {
    match kind {
        BOUNDS => "index out of range",
        ALLOCATION => "out of memory",
        TYPE => "type error",
        ENCODING => "invalid encoding",
        MISSING | abi::MISSING_KEY | abi::MISSING_FIELD | abi::MISSING_NAME | abi::UNSET_NAME => "missing value",
        CALL_DEPTH => "stack overflow",
        SIGNATURE | METHOD => "invalid call",
        abi::OVERFLOW => "integer overflow",
        abi::ZERO_DIVISION => "division by zero",
        abi::ARITY => "wrong number of arguments",
        abi::NOT_CALLABLE => "value is not callable",
        abi::NOT_ITERABLE => "value is not iterable",
        abi::STACK_LIMIT => "stack overflow",
        abi::MALFORMED => "malformed module",
        abi::DOMAIN => "argument out of range",
        abi::CANCELLED => "cancelled",
        abi::REPORTED => "errors were reported",
        abi::NOT_YIELDABLE => "cannot suspend here",
        _ => "runtime error",
    }
}

/// `template` with each `{n}` replaced by operand `n`.
fn fill_template(template: &str, operands: &[String]) -> String {
    let mut out = String::new();
    let mut rest = template;
    while let Some(at) = rest.find('{') {
        out.push_str(&rest[..at]);
        let tail = &rest[at + 1..];
        let named = tail.find('}').and_then(|end| tail[..end].parse::<usize>().ok().map(|n| (n, end)));
        match named {
            Some((n, end)) => {
                if let Some(operand) = operands.get(n) { out.push_str(operand); }
                rest = &tail[end + 1..];
            }
            None => {
                out.push('{');
                rest = tail;
            }
        }
    }
    out.push_str(rest);
    out
}

fn cell_get(cell: &Value) -> Option<Value> {
    match &cell.payload()?.borrow().kind {
        Kind::Dynamic(Object::Cell(v)) => Some(v.clone()),
        _ => None,
    }
}

/// Store into a cell and return the previous content, to be dropped by the caller.
fn cell_set(cell: &Value, value: Value) -> Option<Value> {
    let payload = cell.payload()?;
    let mut guard = payload.borrow_mut();
    match &mut guard.kind {
        Kind::Dynamic(Object::Cell(v)) => Some(mem::replace(v, value)),
        _ => None,
    }
}

/// The table that notes where the construction of the instances of `class` was kept: that of the class, or the one with
/// the own fields of a function.
fn with_notes<T>(class: &Value, f: impl FnOnce(&Table) -> T) -> Option<T> {
    match class.table_kind() {
        Some(_) => class.read_table(f),
        None => class.with_function(|g| g.fields.read_table(f)).flatten(),
    }
}

impl Context {
    pub(super) fn slot(&self, index: usize) -> *mut Value { self.state().stack[index].get() }

    fn base_pointer(&self, base: usize) -> *mut Word { self.slot(base).cast::<Word>() }

    /// A closure of image function `index` with empty upvalues.
    pub(super) fn new_closure(&self, index: u32) -> Res<Value> {
        let Some(info) = self.state().module.functions.get(index as usize) else { return self.raise(abi::MALFORMED) };
        let count = usize::from(info.upvalues);
        #[cfg(not(feature = "aot-lib-objects"))]
        if count != 0 { return Err(self.fail(UNSUPPORTED, abi::MALFORMED)); }
        let made = self.new_function(index, count, ExtrasBox::default())?;
        self.t_keep_closure(&made, count);
        Ok(made)
    }

    fn upvalue(&self, index: u32) -> Res<Value> {
        let found = self.state().activations.borrow().last()
            .and_then(|a| a.function.with_function(|f| f.upvalues.get(index as usize).cloned()).flatten());
        match found {
            Some(v) => Ok(v),
            None => self.raise(abi::MALFORMED),
        }
    }

    /// The function `id` of the library with its first arguments given.
    pub(super) fn bound_native(&self, id: Intrinsic, bound: Vec<Value>) -> Res<Value> {
        self.new_bound(Extras { target: Value::plain(Word::native(id as u32)), arguments: bound, ..Extras::NONE })
    }

    pub(super) fn read_cell(&self, cell: &Value) -> Res<Value> {
        match cell_get(cell) {
            Some(v) if v.tag() == abi::HOLE => self.raise(abi::MISSING_NAME),
            Some(v) => Ok(v),
            #[cfg(feature = "aot-buffer")]
            None if self.memory_info(cell).is_some() => self.memory_cell_read(cell).unwrap_or_else(|| self.raise(TYPE)),
            None => self.raise(TYPE),
        }
    }

    pub(super) fn write_cell(&self, cell: &Value, value: Value) -> Res<()> {
        #[cfg(feature = "aot-buffer")]
        if self.memory_info(cell).is_some() { return self.memory_cell_write(cell, &value).unwrap_or_else(|| self.raise(TYPE)); }
        match cell_set(cell, value) {
            Some(old) => { drop(old); Ok(()) }
            None => self.raise(TYPE),
        }
    }

    /// The result pack, emptied. Its values are released by the caller.
    pub(super) fn take_pack(&self) -> Vec<Value> { mem::take(&mut *self.state().pack.borrow_mut()) }

    pub(super) fn set_pack(&self, values: Vec<Value>) {
        let old = mem::replace(&mut *self.state().pack.borrow_mut(), values);
        drop(old);
    }

    pub(super) fn clear_pack(&self) {
        if self.state().pack.borrow().is_empty() { return; }
        let mut values = self.take_pack();
        values.clear();
        *self.state().pack.borrow_mut() = values;
    }

    /// Rewrite the pack in place, keeping its storage.
    fn fill_pack(&self, fill: impl FnOnce(&mut Vec<Value>) -> Res<()>) -> Res<()> {
        let mut values = self.take_pack();
        values.clear();
        let result = fill(&mut values);
        *self.state().pack.borrow_mut() = values;
        result
    }

    /// Native stack the calls in progress took. A WebAssembly engine keeps the frames of compiled
    /// code on a stack the program cannot measure, so there this is an estimate: the runtime's own
    /// frames from what they hold in linear memory, those of the bodies from their registers.
    fn native_stack_used(&self) -> usize {
        const BODY: usize = 240;
        const REGISTER: usize = 8;
        let measured = self.native_stack.get().origin.saturating_sub(NativeStack::here(0).origin);
        if cfg!(not(target_family = "wasm")) { return measured; }
        let calls = &self.state().activations;
        measured * 2 + calls.depth() * BODY + calls.top() * REGISTER
    }

    pub(super) fn with_native_depth<T>(&self, run: impl FnOnce() -> Res<T>) -> Res<T> {
        /// Native stack one body's frame is taken to need at most, and the direct calls compiled
        /// code may nest before the runtime measures the stack again.
        const BODY_FRAME: usize = 4096;
        const DIRECT_RUN: usize = 64;
        let depth = self.depth.get();
        let bytes = self.native_stack.get().bytes;
        let used = self.native_stack_used();
        let reserve = if self.state().overflowing.get() { bytes / 32 } else { bytes / 8 };
        if used > bytes - reserve { return self.raise(abi::STACK_LIMIT); }
        let calls = &self.state().activations;
        let most = calls.set_most((calls.depth() + ((bytes - reserve - used) / BODY_FRAME).min(DIRECT_RUN)) as u64);
        self.depth.set(depth + 1);
        let result = run();
        self.depth.set(depth);
        calls.set_most(most);
        result
    }

    /// Push an activation of the closure `function` with its arguments bound
    /// to registers, and return its base. `args` already include a bound
    /// receiver. Missing parameters take the closure's defaults, else NIL; a
    /// HOLE argument counts as missing. Surplus arguments become varargs below
    /// the base for a VARARG function and are dropped otherwise; a module with
    /// CHECKED_ARITY raises ARITY instead. Nothing runs and, on failure,
    /// nothing is pushed. The activation stays until [`Context::pop_activation`].
    pub(super) fn push_activation(&self, function: Value, args: Vec<Value>) -> Res<*mut Word> {
        let state = self.state();
        let Some((index, default_count)) = function.with_function(|f| (f.index, f.defaults.len())) else {
            return self.raise(abi::NOT_CALLABLE);
        };
        let Some(info) = state.module.functions.get(index as usize) else { return self.raise(abi::MALFORMED) };
        let named = state.named.take();
        let mut target = Value::NIL;
        if state.constructing.get() {
            state.constructing.set(false);
            if info.flags & abi::READS_NEW_TARGET != 0 { target = state.target.take(); }
        }
        let bound = if named.is_nil() && info.only_named == 0 {
            let given = args.len();
            self.check_arity(&function, info, given)?;
            Bound { values: args, collected: Value::NIL, given }
        } else {
            #[cfg(feature = "aot-lib-objects")]
            { self.bind(&function, info, args, &named)? }
            #[cfg(not(feature = "aot-lib-objects"))]
            return Err(self.fail(UNSUPPORTED, abi::MALFORMED));
        };
        self.push_bound_frame(index, function, target, bound, default_count)
    }

    /// The caller has validated the image index and bound the arguments. Inline
    /// into a primitive module's no-argument entry so the loops for transferring
    /// arguments and cloning closure-specific defaults do not have to be linked.
    #[cfg_attr(not(feature = "aot-lib-objects"), inline(always))]
    fn push_bound_frame(
        &self, index: u32, function: Value, target: Value, bound: Bound, default_count: usize,
    ) -> Res<*mut Word> {
        let state = self.state();
        let info = &state.module.functions[index as usize];
        let params = usize::from(info.params);
        let vararg = info.flags & abi::VARARG != 0;
        let rules = self.rules();
        let Bound { values: args, collected, given } = bound;
        let supplied = args.len();
        let extra = if vararg { supplied.saturating_sub(params) } else { 0 };
        let start = state.top();
        let base = start + extra;
        let end = base + usize::from(info.registers) + SCRATCH;
        if !self.stack_reaches(end) { return self.raise(abi::STACK_LIMIT); }
        let marks = info.flags & abi::MARKS_MISSING != 0;
        let keep_holes = marks || rules.has(Rules::HOLE_PARAMETERS);
        let needs_defaults = (default_count != 0 || !info.defaults.is_empty() || marks)
            && (supplied < params || (!keep_holes && args.iter().take(params).any(|a| a.tag() == abi::HOLE)) || marks);
        let defaults = if needs_defaults && default_count != 0 {
            function.with_function(|f| f.defaults.clone()).unwrap_or_default()
        } else {
            Vec::new()
        };
        {
            let activation = Activation { function, target, base: base as u32, varargs: extra as u32, given: given as u32, info: index, site: [0, 0] };
            state.activations.borrow_mut().push_with_retry(self, activation)?;
        }
        state.set_top(end);
        let first_default = params.saturating_sub(defaults.len());
        let default_for = |i: usize| -> Option<Value> {
            match i.checked_sub(first_default).and_then(|d| defaults.get(d)) {
                Some(value) => Some(value.clone()),
                None => info.defaults.get(i).filter(|&&n| n != abi::NONE).map(|&n| self.constant(n).clone()),
            }
        };
        for (i, value) in args.into_iter().enumerate() {
            let target = if i < params { base + i } else if vararg { start + (i - params) } else { break };
            let value = if value.tag() != abi::HOLE {
                value
            } else if i >= params {
                Value::NIL
            } else {
                match default_for(i) {
                    Some(default) if marks || !keep_holes => default,
                    _ if keep_holes => value,
                    _ => Value::NIL,
                }
            };
            // SAFETY: inside the range reserved above; the slot holds NIL.
            drop(unsafe { mem::replace(&mut *self.slot(target), value) });
        }
        if needs_defaults {
            for i in supplied.min(params)..params {
                let value = match default_for(i) {
                    Some(value) => value,
                    None if marks => Value::HOLE,
                    None => continue,
                };
                // SAFETY: as above.
                drop(unsafe { mem::replace(&mut *self.slot(base + i), value) });
            }
        }
        if info.flags & abi::COLLECT_NAMED != 0 && !collected.is_nil() {
            // SAFETY: the register after the parameters is inside the reserved range.
            drop(unsafe { mem::replace(&mut *self.slot(base + params), collected) });
        }
        Ok(self.base_pointer(base))
    }

    /// Whether registers up to `end` fit the stack, with the room kept for errors unless an
    /// overflow is being raised.
    fn stack_reaches(&self, end: usize) -> bool {
        let state = self.state();
        let room = if state.overflowing.get() { 0 } else { state.stack.len() / 8 };
        end + room <= state.stack.len()
    }

    /// Run `body` from `pc` on the registers of the innermost activation, which start at `base`. The
    /// rule set the caller recorded is back when the body returns or parks.
    fn enter_body(&self, body: Body, base: usize, pc: u32) -> u32 {
        let activations = &self.state().activations;
        let rules = activations.rule_set();
        // SAFETY: the base addresses the registers of the innermost activation.
        let status = unsafe { body(self as *const Context as *mut Context, self.base_pointer(base), pc) };
        activations.set_rule_set(rules);
        status
    }

    /// Run the body of the innermost activation, from `pc`: 0 for a new
    /// activation, else the continuation a suspended body asked for. Returns
    /// the body's status and leaves the activation in place.
    pub(super) fn run_activation(&self, pc: u32) -> u32 {
        let state = self.state();
        let (info, base) = match state.activations.borrow().last() {
            Some(a) => (a.info, a.base as usize),
            None => return INVALID,
        };
        let Some(body) = state.module.functions[info as usize].body.get() else {
            return self.fail(UNSUPPORTED, abi::MALFORMED);
        };
        let status = self.enter_body(body, base, pc);
        if status != crate::aot_abi::RETURNED { return status; }
        // SAFETY: register 0 of the activation that returned, which is still in place.
        let value = unsafe { mem::replace(&mut *self.slot(base), Value::NIL) };
        match self.fill_pack(|pack| self.push(pack, value)) { Ok(()) => OK, Err(status) => status }
    }

    /// Remove the innermost activation and release its varargs and registers.
    pub(super) fn pop_activation(&self) {
        self.pop_frame(false);
    }

    /// A RETURNED body cleared its registers and scratch. Once register
    /// zero has been taken, only varargs below its base can still own values.
    fn pop_frame(&self, returned: bool) {
        let state = self.state();
        let depth = state.activations.borrow().len();
        let traces = self.rules().has(Rules::TRACE_FRAMES);
        let Some(activation) = state.activations.borrow_mut().pop() else { return };
        if traces {
            let shown = state.activations.marked() == depth;
            if state.activations.marked() >= depth { state.activations.set_marked(0); }
            if self.pending.get() != 0 && !shown { self.record_frame(activation.info); }
        }
        let (base, start) = (activation.base as usize, (activation.base - activation.varargs) as usize);
        let end = if returned { base } else { base + usize::from(state.module.functions[activation.info as usize].registers) + SCRATCH };
        for cell in &state.stack[start..end] {
            // SAFETY: inside the activation's range, which no reference points into now.
            drop(unsafe { mem::replace(&mut *cell.get(), Value::NIL) });
        }
        state.set_top(start);
    }

    /// Store the results of a call at the recorded site of the innermost
    /// activation: `want - 1` registers from the destination, or the pack when
    /// `want` is 0. Used by whoever resumes a caller that suspended in a Call.
    pub(super) fn deliver_results(&self, results: Vec<Value>) -> Res<()> {
        let state = self.state();
        let (base, (dest, want)) = match state.activations.borrow().last() {
            Some(a) => (a.base as usize, (a.site[0], a.site[1])),
            None => return Err(INVALID),
        };
        self.set_pack(results);
        // SAFETY: the base addresses the registers of the innermost activation.
        let regs = unsafe { Regs::new(self.base_pointer(base)) };
        self.deliver_pack(&regs, dest, want);
        Ok(())
    }

    /// Move the pack into registers (`want != 0`) and empty it.
    pub(super) fn deliver_pack(&self, regs: &Regs, dest: u32, want: u32) {
        if want == 0 { return; }
        let mut values = self.take_pack();
        let mut taken = values.drain(..);
        for i in 0..want - 1 { regs.set(dest + i, taken.next().unwrap_or(Value::NIL)); }
        drop(taken);
        self.set_pack(values);
    }

    /// Record where the results of the call in progress go.
    #[cfg(feature = "aot-fiber")]
    pub(super) fn mark_site(&self, dest: u32, want: u32) {
        if let Some(a) = self.state().activations.borrow_mut().last_mut() { a.site = [dest, want]; }
    }
    #[cfg(not(feature = "aot-fiber"))]
    pub(super) fn mark_site(&self, _dest: u32, _want: u32) {}

    /// Merge a bound receiver and bound arguments into the argument list,
    /// following wrappers to the closure that runs. Other values pass unchanged.
    fn unwrap_bound(&self, mut f: Value, mut args: Vec<Value>) -> Res<(Value, Vec<Value>)> {
        for _ in 0..MAX_WRAPPERS {
            let Some((plain, target)) = f.with_function(|g| {
                (g.unbound(), g.target.clone())
            }) else { return Ok((f, args)) };
            if plain { return Ok((f, args)); }
            let (receiver, bound, trailing) = f.with_function(|g| (g.receiver.clone(), g.arguments.clone(), g.trailing.clone())).unwrap_or_default();
            let mut merged = Vec::new();
            self.try_storage(|| merged.try_reserve(bound.len() + args.len() + trailing.len() + 1).ok())?;
            if receiver.tag() != abi::HOLE { merged.push(receiver); }
            merged.extend(bound);
            merged.extend(args);
            merged.extend(trailing);
            args = merged;
            if target.is_nil() { return Ok((f, args)); }
            f = target;
        }
        self.exhausted()
    }

    /// Host entry by image index. Without object support a fresh closure has
    /// no bound arguments, target, keyword parameters or mutable defaults.
    /// The frame still receives image defaults and missing-argument markers.
    pub(super) fn run_entry(&self, index: u32) -> Res<()> {
        let function = self.new_closure(index)?;
        #[cfg(feature = "aot-lib-objects")]
        { self.run_function(function, Vec::new()) }
        #[cfg(not(feature = "aot-lib-objects"))]
        {
            let info = &self.state().module.functions[index as usize];
            if info.flags & (abi::GENERATOR_BODY | abi::ASYNC_BODY) != 0 {
                return Err(self.fail(UNSUPPORTED, abi::MALFORMED));
            }
            self.with_native_depth(|| {
                // The loader validated every function signature against the
                // image mask. A parameterless entry always accepts zero.
                if image_caps::enabled(image_caps::ARGUMENTS) {
                    self.check_arity(&function, info, 0)?;
                }
                self.push_bound_frame(index, function, Value::NIL, Bound::default(), 0)?;
                self.run_pushed()
            })
        }
    }

    /// Run an unwrapped closure. Its results are left in the pack.
    pub(super) fn run_function(&self, function: Value, args: Vec<Value>) -> Res<()> {
        let flags = {
            let Some(index) = function.with_function(|f| f.index) else { return self.raise(abi::NOT_CALLABLE) };
            self.state().module.functions.get(index as usize).map_or(0, |i| i.flags)
        };
        if flags & (abi::GENERATOR_BODY | abi::ASYNC_BODY) != 0 {
            #[cfg(feature = "aot-fiber")]
            {
                self.check_arguments(&function, &args)?;
                let fiber = self.new_fiber(function, args, flags)?;
                self.set_pack(vec![fiber]);
                return Ok(());
            }
            #[cfg(not(feature = "aot-fiber"))]
            return Err(self.fail(UNSUPPORTED, abi::MALFORMED));
        }
        self.with_native_depth(|| self.run_closure(function, args))
    }

    /// Push an activation of the closure and run it from the start. Results
    /// are left in the pack. SUSPENDED leaves the activation in place.
    pub(super) fn run_closure(&self, function: Value, args: Vec<Value>) -> Res<()> {
        self.push_activation(function, args)?;
        self.run_pushed()
    }

    /// Run the activation just pushed from the start, as [`Context::run_closure`] does.
    fn run_pushed(&self) -> Res<()> {
        self.clear_pack();
        match self.run_activation(0) {
            OK => { self.pop_activation(); Ok(()) }
            SUSPENDED => Err(SUSPENDED),
            status => { self.pop_activation(); Err(status) }
        }
    }

    /// How a call from register `a`, or from a callback argument slice, enters
    /// `function` directly. Only register calls use Entry::source.
    pub(super) fn direct_entry(&self, function: &Value, a: Option<u32>, count: u32, has_receiver: bool) -> Option<Entry> {
        let index = function.with_function(Function::direct_index)??;
        let info = self.state().module.functions.get(index as usize)?;
        let body = info.body.get()?;
        let passes = has_receiver && info.flags & abi::METHOD_BODY != 0;
        let given = count as usize + usize::from(passes);
        let params = usize::from(info.params);
        let vararg = info.flags & abi::VARARG != 0;
        if info.flags & GENERAL_BODY != 0 || info.only_named != 0 { return None; }
        if given < params && (info.flags & abi::MARKS_MISSING != 0 || !info.defaults.is_empty()) { return None; }
        if self.rules().has(Rules::CHECKED_ARITY) && (given < usize::from(info.required) || (given > params && !vararg)) { return None; }
        let bound = if vararg { given } else { given.min(params) };
        let size = usize::from(info.registers) + SCRATCH;
        let first = a.map_or(0, |a| if passes { a - 1 } else { a + 1 });
        Some(Entry { body, info: index, size, params, given, bound, extra: bound.saturating_sub(params), first, passes })
    }

    /// Call the unbound closure in register `a` with arguments that match its parameters.
    /// `None` when the call needs the general path.
    fn call_direct(&self, r: &Regs, a: u32, count: u32, has_receiver: bool, want: u32) -> Option<Res<()>> {
        let entry = r.peek(a, |f| self.direct_entry(f, Some(a), count, has_receiver))?;
        self.enter_direct(r, a, want, entry)
    }

    /// [`Context::call_direct`] for a function in register `a` that is bound to a closure.
    fn call_bound_direct(&self, r: &Regs, a: u32, count: u32, want: u32) -> Option<Res<()>> {
        if !r.peek(a, |f| f.with_function(|g| !g.target.is_nil())).unwrap_or(false) { return None; }
        self.bound_frame(&r.get(a), count as usize, Some([a, want]), |i| r.get(a + 1 + i as u32), |status| self.leave_direct(r, a, want, status))
    }

    /// [`Context::direct_frame`] for a function that is bound to a closure as written. The frame gets the bound
    /// receiver and arguments before the `count` that `argument` gives.
    fn bound_frame<T>(
        &self, f: &Value, count: usize, site: Option<[u32; 2]>, argument: impl Fn(usize) -> Value, finish: impl FnOnce(u32) -> Res<T>,
    ) -> Option<Res<T>> {
        let (target, receiver, held) = f.with_function(|g| {
            let whole = g.trailing.is_empty() && g.arguments.iter().all(|v| v.tag() != abi::HOLE);
            (!g.target.is_nil() && whole).then(|| (g.target.clone(), g.receiver.clone(), g.arguments.len()))
        })??;
        if (0..count).any(|i| argument(i).tag() == abi::HOLE) { return None; }
        let first = usize::from(receiver.tag() != abi::HOLE);
        let entry = self.direct_entry(&target, None, u32::try_from(first + held + count).ok()?, false)?;
        self.direct_frame(target, entry, site, |i| match i.checked_sub(first) {
            None => receiver.clone(),
            Some(i) if i < held => f.with_function(|g| g.arguments[i].clone()).unwrap_or_default(),
            Some(i) => argument(i - held),
        }, finish)
    }

    /// Run the closure in register `a` as `entry` says, storing the results the call wants.
    /// `None` when an argument is missing or the stack has no room for the activation.
    fn enter_direct(&self, r: &Regs, a: u32, want: u32, entry: Entry) -> Option<Res<()>> {
        if (0..entry.given).any(|i| r.word(entry.source(i)).tag == abi::HOLE) { return None; }
        self.direct_frame(r.get(a), entry, Some([a, want]), |i| r.get(entry.source(i)),
            |status| self.leave_direct(r, a, want, status))
    }

    /// A library callback has no receiver. An unbound method gets the NIL
    /// prefix of call_free. Its caller has no register result site to record.
    pub(super) fn direct_callback(&self, f: &Value, args: &[Value]) -> Option<Res<Value>> {
        if self.state().constructing.get() { return None; }
        let Some(entry) = self.direct_entry(f, None, u32::try_from(args.len()).ok()?, true) else {
            #[cfg(feature = "aot-fiber")]
            let _boundary = self.native_boundary();
            let result = self.bound_frame(f, args.len(), None, |i| args[i].clone(), |status| self.finish_direct(status, true))?;
            return Some(result.map(|first| first.unwrap_or_else(|| self.first_result())));
        };
        if args.iter().any(|v| v.tag() == abi::HOLE) { return None; }
        let prefix = usize::from(entry.passes);
        let result = {
            #[cfg(feature = "aot-fiber")]
            let _boundary = self.native_boundary();
            self.direct_frame(f.clone(), entry, None,
                |i| if i < prefix { Value::NIL } else { args[i - prefix].clone() },
                |status| self.finish_direct(status, true))?
        };
        Some(result.map(|first| first.unwrap_or_else(|| self.first_result())))
    }

    /// The value of the getter `f` of `on`. `None` when it needs the general path.
    pub(super) fn direct_getter(&self, f: &Value, on: &Value) -> Option<Res<Value>> {
        let entry = self.direct_entry(f, None, 0, true)?;
        if self.state().constructing.get() { return None; }
        if entry.passes {
            if let Some(value) = self.quick_getter(f, &entry, on) { return Some(Ok(value)); }
        }
        let result = {
            #[cfg(feature = "aot-fiber")]
            let _boundary = self.native_boundary();
            self.direct_frame(f.clone(), entry, None, |_| on.clone(), |status| self.finish_direct(status, true))?
        };
        Some(result.map(|first| first.unwrap_or_else(|| self.first_result())))
    }

    /// The value of the getter `f` of `on` from the entry of its function without an activation (see
    /// [`abi::Callee::quick`]). `None`, with nothing done, when it has none or that declines.
    fn quick_getter(&self, f: &Value, entry: &Entry, on: &Value) -> Option<Value> {
        let state = self.state();
        let activations = &state.activations;
        let quick = activations.quick_received(entry.info as usize)?;
        // The word before the registers holds the closure, where a quick entry looks for it.
        let closure = state.top();
        let base = closure + 1;
        if !activations.may_nest() || !state.named.borrow().is_nil() || !self.stack_reaches(base + entry.size) { return None; }
        // SAFETY: above the top, where every word is NIL.
        let put = |at: usize, word: Value| drop(unsafe { mem::replace(&mut *self.slot(at), word) });
        put(closure, f.clone());
        put(base, on.clone());
        state.set_top(base + entry.size);
        let rules = activations.rule_set();
        // SAFETY: the receiver is the first register, and the closure is in the word before it.
        let tag = unsafe { quick(self as *const Context as *mut core::ffi::c_void, self.base_pointer(base)) };
        activations.set_rule_set(rules);
        state.set_top(closure);
        put(base, Value::NIL);
        put(closure, Value::NIL);
        if tag == abi::NO_RESULT { return None; }
        // SAFETY: only compiled code writes the header, and none runs now.
        let bits = unsafe { (*activations.header()).result };
        Some(Value::plain(Word { tag, aux: 0, bits }))
    }

    /// What the initializer `f` returns when it runs on `object` with the elements of `list`, as a part
    /// of constructing `target`. `None`, with nothing done, when that needs the general path.
    pub(super) fn direct_initializer(&self, f: &Value, object: &Value, list: &Value, target: &Value) -> Option<Res<Value>> {
        let state = self.state();
        if state.constructing.get() { return None; }
        let count = list.read_table(|t| {
            let plain = t.kind == abi::LIST && t.items.iter().all(|v| v.tag() != abi::HOLE);
            plain.then(|| t.items.len())
        }).flatten()?;
        let entry = self.direct_entry(f, None, u32::try_from(count).ok()?, true)?;
        if !entry.passes { return None; }
        let reads = state.module.functions.get(entry.info as usize)?.flags & abi::READS_NEW_TARGET != 0;
        let target = if reads { target.clone() } else { Value::NIL };
        let result = {
            #[cfg(feature = "aot-fiber")]
            let _boundary = self.native_boundary();
            self.direct_frame_of(f.clone(), target, entry, None, |mut frame| {
                frame.push(object.clone());
                library::read_items(list, |items| items.iter().for_each(|v| frame.push(v.clone())));
            }, |status| self.finish_direct(status, true))?
        };
        Some(result.map(|first| first.unwrap_or_else(|| self.first_result())))
    }

    /// Let `run` call `f` with `count` arguments any number of times in one activation, which every
    /// call leaves empty for the next. `None`, with nothing done, when `f` needs the general path.
    /// A function that takes a receiver gets `receiver`.
    pub(super) fn repeated<T>(&self, f: &Value, receiver: &Value, count: usize, run: impl FnOnce(&Repeated) -> Res<T>) -> Option<Res<T>> {
        let state = self.state();
        let entry = self.direct_entry(f, None, u32::try_from(count).ok()?, true)?;
        if entry.extra != 0 || state.constructing.get() || !state.named.borrow().is_nil() { return None; }
        // The word before the registers holds the closure, where a quick entry looks for it.
        let closure = state.top();
        let base = closure + 1;
        if !self.stack_reaches(base + entry.size) { return None; }
        let quick = state.activations.quick(entry.info as usize, entry.bound);
        #[cfg(feature = "aot-fiber")]
        let _boundary = self.native_boundary();
        // SAFETY: above the top, and every word there is NIL.
        let hold = |word: Value| drop(unsafe { mem::replace(&mut *self.slot(closure), word) });
        let result = self.with_native_depth(|| {
            let activation = Activation {
                function: f.clone(), target: Value::NIL, base: base as u32, varargs: 0, given: entry.given as u32, info: entry.info, site: [0, 0],
            };
            state.activations.borrow_mut().push_with_retry(self, activation)?;
            state.set_top(base + entry.size);
            hold(f.clone());
            let calls = Repeated {
                ctx: self, f, receiver: entry.passes.then_some(receiver), base, size: entry.size, bound: entry.bound, body: entry.body, quick,
            };
            let result = run(&calls);
            if !matches!(result, Err(SUSPENDED)) {
                // A quick entry leaves its arguments.
                for i in base..base + entry.bound {
                    // SAFETY: a register of the activation, and no reference points into it now.
                    drop(unsafe { mem::replace(&mut *self.slot(i), Value::NIL) });
                }
                self.pop_frame(result.is_ok());
                hold(Value::NIL);
                state.set_top(closure);
            }
            result
        });
        Some(result)
    }

    /// Enter an already checked, unbound closure. No input slice or caller
    /// register is used as the frame. Only arguments bound by the body are copied.
    fn direct_frame<T>(
        &self, function: Value, entry: Entry, site: Option<[u32; 2]>,
        argument: impl Fn(usize) -> Value, finish: impl FnOnce(u32) -> Res<T>,
    ) -> Option<Res<T>> {
        self.direct_frame_of(function, Value::NIL, entry, site, |mut frame| (0..entry.bound).for_each(|i| frame.push(argument(i))), finish)
    }

    /// [`Context::direct_frame`] as a part of constructing the class `target`, or NIL. `fill` gives all the arguments
    /// in order, and calls nothing.
    pub(super) fn direct_frame_of<T>(
        &self, function: Value, target: Value, entry: Entry, site: Option<[u32; 2]>,
        fill: impl FnOnce(Frame<'_>), finish: impl FnOnce(u32) -> Res<T>,
    ) -> Option<Res<T>> {
        let state = self.state();
        if !state.named.borrow().is_nil() { return None; }
        let start = state.top();
        let base = start + entry.extra;
        let end = base + entry.size;
        if !self.stack_reaches(end) { return None; }
        Some(self.with_native_depth(|| {
            {
                let mut activations = state.activations.borrow_mut();
                if let (Some(site), Some(caller)) = (site, activations.last_mut()) { caller.site = site; }
                let activation = Activation {
                    function, target, base: base as u32, varargs: entry.extra as u32, given: entry.given as u32, info: entry.info, site: [0, 0],
                };
                activations.push_with_retry(self, activation)?;
            }
            state.set_top(end);
            fill(Frame { ctx: self, base, start, params: entry.params, bound: entry.bound, next: 0 });
            self.clear_pack();
            let status = self.enter_body(entry.body, base, 0);
            finish(status)
        }))
    }

    /// A register result or None for a result pack. A callback would replace
    /// the old pack with its single result and immediately take it again.
    /// Preserve the clearing order without allocating that temporary vector.
    fn finish_direct(&self, status: u32, callback: bool) -> Res<Option<Value>> {
        match status {
            crate::aot_abi::RETURNED => {
                let base = self.state().activations.borrow().last().map_or(0, |top| top.base as usize);
                // SAFETY: register 0 of the activation that returned.
                let value = unsafe { mem::replace(&mut *self.slot(base), Value::NIL) };
                if callback { self.clear_pack(); }
                self.pop_frame(true);
                Ok(Some(value))
            }
            OK => { self.pop_activation(); Ok(None) }
            SUSPENDED => Err(SUSPENDED),
            status => { self.pop_activation(); Err(status) }
        }
    }

    /// Keep a single result's pack capacity. Drop any surplus values only
    /// after releasing the borrow and in the order used by call_value.
    fn first_result(&self) -> Value {
        let mut pack = self.state().pack.borrow_mut();
        if pack.len() <= 1 { return pack.pop().unwrap_or(Value::NIL); }
        let mut results = mem::take(&mut *pack);
        drop(pack);
        results.swap_remove(0)
    }

    /// Finish a direct call whose body ended with `status` and store the results the caller wants.
    pub(super) fn leave_direct(&self, r: &Regs, a: u32, want: u32, status: u32) -> Res<()> {
        match self.finish_direct(status, false)? {
            Some(value) if want == 1 => drop(value),
            Some(value) if want == 2 => r.set(a, value),
            Some(value) => { self.fill_pack(|pack| self.push(pack, value))?; self.deliver_pack(r, a, want); }
            None => self.deliver_pack(r, a, want),
        }
        Ok(())
    }

    /// The general call of [`Service::Call`].
    fn call_any(&self, r: &Regs, a: u32, b: u32, c: u32, imm: u32) -> Res<()> {
        if b < 2 || r.word(a + 1).tag != abi::HOLE || !self.rules().has(Rules::FIELD_ROLES) { return self.call_given(r, a, b, c, imm); }
        // The lookup of the method says that it takes no receiver.
        for to in a + 1..a + b - 1 { r.set(to, r.take(to + 1)); }
        let done = self.call_given(r, a, b - 1, c, imm);
        // Compiled code releases what it put in a register by where it put it, so what the results left there goes back.
        let results = (c & (abi::RECEIVER - 1)).saturating_sub(1);
        for to in (a + results.max(1) + 1..a + b).rev() { r.set(to, r.take(to - 1)); }
        done
    }

    /// [`Self::call_any`] where all arguments are given.
    fn call_given(&self, r: &Regs, a: u32, b: u32, c: u32, imm: u32) -> Res<()> {
        let ctx = self;
        let want = c & (abi::RECEIVER - 1);
        let has_receiver = c & abi::RECEIVER != 0;
        let failed = |status| ctx.call_failed(r, a, c, status);
        let native = r.word(a);
        let at = a.wrapping_sub(1);
        let passes = has_receiver && native.tag == abi::NATIVE && native.bits & abi::NATIVE_METHOD != 0;
        if passes && !r.peek(at, |on| ctx.receives_itself(native, on)) { return ctx.call_generally(r, a, b, c, imm); }
        #[cfg(feature = "aot-bind")]
        if native.tag == abi::NATIVE && native.bits as u32 >= abi::BOUND_NATIVE && b != 0 && want <= 2 && !passes {
            let count = b as usize - 1;
            if count <= QUICK_ARGS {
                let result = with_quick_args(count, |i| r.get(a + 1 + i as u32), |args| ctx.call_bound(native.bits as u32, args, &[]));
                let value = match result { Ok(v) => v, Err(status) => return failed(status) };
                match want {
                    0 => ctx.fill_pack(|pack| ctx.push(pack, value))?,
                    2 => r.set(a, value),
                    _ => drop(value),
                }
                return Ok(());
            }
        }
        if native.tag == abi::NATIVE && b != 0 && want <= 2 {
            let first = if passes { [at, a + 1, a + 2] } else { [a + 1, a + 2, a + 3] };
            let count = b as usize - usize::from(!passes);
            if let Some(id) = first.get(..count).and_then(|_| Intrinsic::from_id(native.bits as u32)) {
                if let Some(done) = ctx.quick_intrinsic(id, &r, &first[..count], Some((a, want))) {
                    let value = match done { Ok(v) => v, Err(status) => return failed(status) };
                    match want {
                        0 => ctx.fill_pack(|pack| ctx.push(pack, value))?,
                        2 => r.set(a, value),
                        _ => r.set(a, Value::NIL),
                    }
                    return Ok(());
                }
            }
        }
        if b != 0 {
            let done = ctx.call_direct(&r, a, b - 1, has_receiver, want).or_else(|| ctx.call_bound_direct(&r, a, b - 1, want));
            if let Some(done) = done { return done.or_else(failed); }
        }
        // A class that a call constructs, as the construction it kept last.
        if b != 0 && !has_receiver && want <= 2 && native.tag == abi::REF && !ctx.rules().has(Rules::CLASS_NEEDS_NEW) {
            let class = r.get(a);
            ctx.mark_site(a, want);
            if let Some(made) = ctx.construct_known(&Parts::registers(r, a + 1, b - 1), &class) {
                let value = match made { Ok(v) => v, Err(status) => return failed(status) };
                ctx.clear_pack();
                match want {
                    0 => ctx.fill_pack(|pack| ctx.push(pack, value))?,
                    2 => r.set(a, value),
                    _ => drop(value),
                }
                return Ok(());
            }
        }
        // A native whose first result alone is wanted leaves no pack behind.
        if native.tag == abi::NATIVE && b != 0 && matches!(want, 1 | 2) {
            if let Some(id) = Intrinsic::from_id(native.bits as u32) {
                let count = b as usize - usize::from(!passes);
                let result = if count <= QUICK_ARGS && !library::takes_list(id) {
                    ctx.mark_site(a, want);
                    // The receiver is below the callee, the arguments follow it.
                    let get = |i: usize| match (passes, i) {
                        (true, 0) => r.get(at),
                        (true, _) => r.get(a + i as u32),
                        (false, _) => r.get(a + 1 + i as u32),
                    };
                    with_quick_args(count, get, |args| ctx.intrinsic_with(id, args))
                } else {
                    let mut args = Vec::new();
                    ctx.try_storage(|| args.try_reserve(b as usize).ok())?;
                    if passes { args.push(r.get(at)); }
                    args.extend((a + 1..a + b).map(|i| r.get(i)));
                    ctx.mark_site(a, want);
                    ctx.intrinsic(id, args)
                };
                let value = match result { Ok(v) => v, Err(status) => return failed(status) };
                ctx.clear_pack();
                if want == 2 { r.set(a, value); } else { drop(value); }
                return Ok(());
            }
        }
        ctx.call_generally(r, a, b, c, imm)
    }

    /// [`Self::call_any`] for every kind of callee.
    #[inline(never)]
    fn call_generally(&self, r: &Regs, a: u32, b: u32, c: u32, imm: u32) -> Res<()> {
        let (ctx, at, want) = (self, a.wrapping_sub(1), c & (abi::RECEIVER - 1));
        let has_receiver = c & abi::RECEIVER != 0;
        let failed = |status| ctx.call_failed(r, a, c, status);
        let f = r.get(a);
        let mut args = if b == 0 { r.list(ctx, a + 1, imm.saturating_sub(a + 1))? } else { r.list(ctx, a + 1, b - 1)? };
        if b == 0 {
            let open = ctx.take_pack();
            ctx.try_storage(|| args.try_reserve(open.len()).ok())?;
            args.extend(open);
        }
        if has_receiver {
            match ctx.receiver_for(&f, r.get(at)) {
                Ok(Some(on)) => {
                    ctx.try_storage(|| args.try_reserve(1).ok())?;
                    args.insert(0, on);
                }
                Ok(None) => {}
                Err(status) => return failed(status),
            }
        }
        ctx.mark_site(a, want);
        if let Err(status) = ctx.invoke(&f, args) { return failed(status); }
        ctx.deliver_pack(&r, a, want);
        Ok(())
    }

    /// Name the callee of a failed call at its site.
    pub(super) fn call_failed(&self, r: &Regs, a: u32, c: u32, status: u32) -> Res<()> {
        let receiver = if c & abi::RECEIVER != 0 { r.get(a - 1) } else { r.get(a + 1) };
        self.name_callee(c >> abi::SITE_SHIFT, Some(receiver));
        Err(status)
    }

    /// Call the closure in register `a` through call site `site` when the site called it last,
    /// without the checks the site made when it learned the closure.
    fn call_cached(&self, r: &Regs, a: u32, count: u32, c: u32, site: usize) -> Option<Res<()>> {
        let (want, has_receiver) = (c & (abi::RECEIVER - 1), c & abi::RECEIVER != 0);
        let word = r.word(a);
        let state = self.state();
        let same = state.calls.borrow().get(site)
            .filter(|s| word.tag == abi::REF && s.function.tag() == abi::REF
                && (s.function.word().bits == word.bits || s.entry.is_some_and(|e| {
                    // Another closure of the same function is entered as this one is.
                    r.peek(a, |f| f.with_function(Function::direct_index)).flatten() == Some(e.info)
                })))
            .map(|s| (s.entry, s.conversion_epoch));
        match same {
            Some((Some(entry), _)) => return self.enter_direct(r, a, want, entry),
            Some((None, epoch)) => {
                // A failed argument guard needs the ordinary call. A
                // watched write, even on an unrelated prototype, needs
                // a fresh hook proof, not another callee identity.
                let current = table::changes();
                if current != epoch {
                    let renewed = r.peek(a, |f| self.conversion_site(f));
                    state.calls.borrow_mut()[site].conversion_epoch = current;
                    state.activations.set_site(site, renewed.unwrap_or(abi::Site::EMPTY));
                }
            }
            None => self.learn_call(r, a, count, has_receiver, site),
        }
        None
    }

    /// A native conversion can live behind a mutable call hook. Retain
    /// the object and monitor every table that participates in lookup.
    fn conversion_site(&self, f: &Value) -> Option<abi::Site> {
        let numbers = self.rules().has(Rules::COERCES_TO_NUMBER);
        #[cfg(feature = "aot-bigint")]
        let big = self.distinct_bigints();
        #[cfg(not(feature = "aot-bigint"))]
        let big = false;
        if !(numbers || big) || f.table_kind() != Some(abi::OBJECT) { return None; }
        let hook = self.hook(f, Hook::Call)?.word();
        let number = hook.bits == Intrinsic::NumberOf as u64 || hook.bits == Intrinsic::ToNumber as u64;
        if hook.tag != abi::NATIVE || !(number || big && hook.bits == Intrinsic::ToBig as u64)
            || !self.t_watch_call(f, Some(&[self.hook_name(Hook::Call)])) { return None; }
        let changes = table::changes();
        (changes != u32::MAX).then_some(abi::Site {
            body: f.word().bits, size: changes, spare: hook.bits as u32, ..abi::Site::EMPTY
        })
    }

    /// Keep the closure in register `a` at call site `site`, with how a call enters it directly.
    fn learn_call(&self, r: &Regs, a: u32, count: u32, has_receiver: bool, site: usize) {
        const LEARNS: u32 = 4;
        let state = self.state();
        if state.calls.borrow().get(site).is_some_and(|s| s.learned >= LEARNS) { return; }
        let entry = r.peek(a, |f| self.direct_entry(f, Some(a), count, has_receiver));
        let conversion = (entry.is_none() && count == 1).then(|| r.peek(a, |f| self.conversion_site(f))).flatten();
        let mut sites = state.calls.borrow_mut();
        if sites.len() <= site {
            let more = site + 1 - sites.len();
            if sites.try_reserve(more).is_err() { return; }
            sites.resize_with(site + 1, CallSite::default);
        }
        let learned = sites[site].learned + 1;
        let function = if entry.is_some() || conversion.is_some() { r.get(a) } else { Value::NIL };
        let conversion_epoch = conversion.map_or(0, |s| s.size);
        let old = mem::replace(&mut sites[site], CallSite { function, entry, learned, conversion_epoch });
        drop(sites);
        let record = entry.filter(|e| e.given == count as usize + usize::from(e.passes))
            .map_or_else(|| conversion.unwrap_or(abi::Site::EMPTY), |e| e.site(r.word(a).bits));
        state.activations.set_site(site, record);
        drop(old);
    }

    /// Call the native module function `f`, leaving its result in the pack.
    fn invoke_bound(&self, f: &Value, args: Vec<Value>, named: &[(Value, Value)]) -> Res<()> {
        #[cfg(feature = "aot-bind")]
        if f.word().bits as u32 >= abi::BOUND_NATIVE {
            let first = self.call_bound(f.word().bits as u32, &args, named)?;
            self.clear_pack();
            let mut results = self.take_pack();
            self.push(&mut results, first)?;
            self.set_pack(results);
            return Ok(());
        }
        let _ = (f, args, named);
        self.raise(abi::NOT_CALLABLE)
    }

    fn not_callable<T>(&self, f: &Value) -> Res<T> {
        self.raise_with(abi::NOT_CALLABLE, abi::MSG_CALL, alloc::vec![self.kind_name(f)])
    }

    fn invoke_native(&self, f: &Value, args: Vec<Value>) -> Res<()> {
        let Some(id) = Intrinsic::from_id(f.word().bits as u32) else { return self.invoke_bound(f, args, &[]) };
        self.state().spread.set(false);
        let first = self.dispatch(id, args)?;
        if !self.state().spread.take() {
            self.clear_pack();
            let mut results = self.take_pack();
            self.push(&mut results, first)?;
            self.set_pack(results);
        }
        Ok(())
    }

    /// Call any callable. The results are left in the pack. A SUSPENDED
    /// status propagates with the callee's activation in place.
    pub(super) fn invoke(&self, f: &Value, args: Vec<Value>) -> Res<()> {
        let (mut f, mut args) = (f.clone(), args);
        for _ in 0..MAX_WRAPPERS {
            if f.tag() == abi::NATIVE { return self.invoke_native(&f, args); }
            if f.tag() != abi::REF { return self.not_callable(&f); }
            if f.with_function(|_| ()).is_some() {
                let (g, merged) = self.unwrap_bound(f, args)?;
                if g.with_function(|_| ()).is_some() { return self.run_function(g, merged); }
                (f, args) = (g, merged);
                continue;
            }
            #[cfg(not(feature = "aot-lib-objects"))]
            return self.not_callable(&f);
            #[cfg(feature = "aot-lib-objects")]
            match f.table_kind() {
                Some(abi::CLASS) if self.rules().has(Rules::CLASS_NEEDS_NEW) => return self.not_callable(&f),
                Some(abi::CLASS) => return self.construct_pack(&f, args, None),
                Some(_) => {
                    let Some(hook) = self.hook(&f, Hook::Call) else { return self.not_callable(&f) };
                    if hook.tag() == abi::NATIVE {
                        f = hook;
                        continue;
                    }
                    let mut with_receiver = Vec::new();
                    self.try_storage(|| with_receiver.try_reserve(args.len() + 1).ok())?;
                    with_receiver.push(f);
                    with_receiver.extend(args);
                    (f, args) = (hook, with_receiver);
                }
                None => return self.not_callable(&f),
            }
        }
        self.exhausted()
    }

    /// Call a function value. The results are left in the pack.
    pub(super) fn enter(&self, function: Value, args: Vec<Value>) -> Res<()> { self.invoke(&function, args) }

    fn invoke_from_native(&self, f: &Value, args: Vec<Value>) -> Res<()> {
        #[cfg(feature = "aot-fiber")]
        let _boundary = self.native_boundary();
        self.invoke(f, args)
    }

    pub(super) fn call_values(&self, f: &Value, args: Vec<Value>) -> Res<Vec<Value>> {
        self.invoke_from_native(f, args)?;
        Ok(self.take_pack())
    }

    /// Whether the function takes a receiver as its first argument.
    pub(super) fn wants_receiver(&self, f: &Value) -> bool {
        // A built-in method looked up for a call is the intrinsic that takes its receiver first.
        let word = f.word();
        if word.tag == abi::NATIVE && word.bits & abi::NATIVE_METHOD != 0 { return true; }
        let Some((index, bound)) = f.with_function(|g| (g.index, !g.target.is_nil())) else { return false };
        !bound && self.state().module.functions.get(index as usize).is_some_and(|i| i.flags & abi::METHOD_BODY != 0)
            && f.with_function(|g| g.receiver.tag() == abi::HOLE) == Some(true)
    }

    /// What a call of `f` on `on` passes first, if `f` takes a receiver. No method of the library is one of nothing,
    /// and an object around a primitive stands for that.
    pub(super) fn receiver_for(&self, f: &Value, on: Value) -> Res<Option<Value>> {
        if !self.wants_receiver(f) { return Ok(None); }
        if f.tag() != abi::NATIVE { return Ok(Some(on)); }
        #[cfg(feature = "aot-buffer")]
        if f.word().bits & abi::LIST_METHOD != 0 { if let Some(list) = self.elements_for(f, &on)? { return Ok(Some(list)); } }
        let native = Word { bits: f.word().bits & !abi::LIST_METHOD, ..f.word() };
        if self.receives_itself(native, &on) { return Ok(Some(on)); }
        match on.read_table(|t| t.wrapped().cloned()).flatten() { Some(inner) => Ok(Some(inner)), None => self.raise(TYPE) }
    }

    /// A list with the elements of the typed view `on`, for the method `f` of lists that makes a sequence like the one it
    /// is called on.
    #[cfg(feature = "aot-buffer")]
    fn elements_for(&self, f: &Value, on: &Value) -> Res<Option<Value>> {
        use Intrinsic as I;
        if !matches!(Intrinsic::from_id(f.word().bits as u32), Some(I::ListMap | I::ListFilter | I::ListReversed | I::ListSorted | I::ListWith)) {
            return Ok(None);
        }
        let Some(info) = self.typed_info(on) else { return Ok(None) };
        self.new_list(abi::LIST, self.typed_values(&info)?).map(Some)
    }

    pub(super) fn is_view(&self, on: &Value) -> bool {
        #[cfg(feature = "aot-buffer")]
        return self.typed_info(on).is_some();
        #[cfg(not(feature = "aot-buffer"))]
        { let _ = on; false }
    }

    /// Whether the library function `native` runs on `on` as a method. For one read as a value from lists, only
    /// [`Context::receiver_for`] knows.
    #[inline(always)]
    pub(super) fn receives_itself(&self, native: Word, on: &Value) -> bool {
        if on.tag() != abi::REF { return !on.is_empty() || self.absent_receives(native); }
        native.bits & abi::LIST_METHOD == 0 && (!on.is_object() || self.object_receives(native, on))
    }

    /// Whether the library has the method for a value that is absent.
    #[cold]
    fn absent_receives(&self, native: Word) -> bool {
        self.state().module.methods.iter().any(|m| m.0 == abi::ON_NIL && m.2 == native.bits as u32)
    }

    #[inline(never)]
    fn object_receives(&self, native: Word, on: &Value) -> bool {
        // A conversion of an object would ask that object for its own method, which can be this one.
        let converts = matches!(Intrinsic::from_id(native.bits as u32),
            Some(Intrinsic::ToText | Intrinsic::NumberOf | Intrinsic::NumberToRadix | Intrinsic::ToBool | Intrinsic::ToBig));
        !(converts && self.rules().has(Rules::OBJECT_PRIMITIVES)) && on.read_table(|t| t.wrapped().is_none()) == Some(true)
    }

    /// Call a callback, which has no receiver.
    pub(super) fn call_free(&self, f: &Value, mut args: Vec<Value>) -> Res<Value> {
        if let Some(on) = self.receiver_for(f, Value::NIL)? {
            self.try_storage(|| args.try_reserve(1).ok())?;
            args.insert(0, on);
        }
        self.call_value(f, args)
    }

    pub(super) fn call_value(&self, f: &Value, args: Vec<Value>) -> Res<Value> {
        self.invoke_from_native(f, args)?;
        Ok(self.first_result())
    }

    /// Call with `named` as a map from parameter names to values. Names bind
    /// to parameters by the image's names. A VARARG function receives names
    /// that match no parameter as one more map after its other varargs.
    pub(super) fn call_keywords(&self, f: &Value, args: Vec<Value>, named: &Value) -> Res<Value> {
        #[cfg(feature = "aot-fiber")]
        let _boundary = self.native_boundary();
        self.invoke_keywords(f, args, named)?;
        let mut results = self.take_pack();
        Ok(if results.is_empty() { Value::NIL } else { results.swap_remove(0) })
    }

    /// Named arguments of an intrinsic bind by the positions of its name table.
    /// Print takes `sep` and `end`, and the map constructor takes its names as entries.
    fn invoke_native_keywords(&self, f: &Value, mut args: Vec<Value>, named: &Value) -> Res<()> {
        let keys = self.iterate(named, 1)?;
        let mut pairs = Vec::new();
        while let Some(key) = self.advance(&keys)? {
            let value = self.raw_get(named, &key)?.unwrap_or_default();
            self.push(&mut pairs, (key, value))?;
        }
        let Some(id) = Intrinsic::from_id(f.word().bits as u32) else { return self.invoke_bound(f, args, &pairs) };
        let is_name = |key: &Value, name: &str| self.text_of(key).is_some_and(|t| t.bytes() == name.as_bytes());
        match id {
            Intrinsic::MapFrom => {
                let map = match args.first().filter(|v| !v.is_nil()) {
                    Some(source) => self.dispatch(Intrinsic::MapFrom, vec![source.clone()])?,
                    None => self.new_list(abi::MAP, Vec::new())?,
                };
                for (key, value) in pairs { self.raw_set(&map, key, value)?; }
                return self.invoke_native(f, vec![map]);
            }
            Intrinsic::Print | Intrinsic::PrintJoined | Intrinsic::PrintTabs | Intrinsic::Write => {
                let default = match id {
                    Intrinsic::Print => " ",
                    Intrinsic::PrintTabs => "\t",
                    _ => "",
                };
                let newline = if id == Intrinsic::Write { "" } else { "\n" };
                let (mut separator, mut end) = (self.new_text(default)?, self.new_text(newline)?);
                for (key, value) in pairs {
                    if is_name(&key, "sep") { separator = value; }
                    else if is_name(&key, "end") { end = value; }
                    else { return self.unexpected_keyword(f, &key); }
                }
                let mut all = vec![separator, end];
                all.extend(args);
                return self.invoke_native(&Value::plain(Word::native(Intrinsic::PrintWith as u32)), all);
            }
            Intrinsic::TextFormatBraces => {
                args.push(self.map_of(pairs)?);
                return self.invoke_native(f, args);
            }
            Intrinsic::Instantiate if args.first().is_some_and(|c| c.table_kind() == Some(abi::CLASS)) => {
                let class = args.remove(0);
                return self.construct_raw(&class, args, Some(named));
            }
            _ => {}
        }
        let table = library::named_arguments(id);
        for (key, value) in pairs {
            let Some(entry) = table.iter().find(|n| is_name(&key, n.name)) else { return self.unexpected_keyword(f, &key) };
            if args.len() <= entry.position.max(entry.implies.unwrap_or(0)) {
                let target = entry.position.max(entry.implies.unwrap_or(0)) + 1;
                self.try_storage(|| args.try_reserve(target - args.len()).ok())?;
                args.resize(target, Value::NIL);
            }
            if !args[entry.position].is_nil() { return self.raise(abi::ARITY); }
            args[entry.position] = value;
            if let Some(flag) = entry.implies { args[flag] = Value::bool(true); }
        }
        self.invoke_native(f, args)
    }

    /// The name of the callee for a language that names it in call errors.
    fn callee_name(&self, f: &Value) -> Option<String> {
        if !self.rules().has(Rules::CHECKED_ARITY) { return None; }
        match library::function_name(self, f) {
            Ok(name) if !name.is_nil() => self.display(&name, false).ok(),
            _ => None,
        }
    }

    /// Raise `kind` with the template of `variant`, whose first operand is the callee. Without a name for
    /// the callee the error has its generic text.
    fn call_failure<T>(&self, kind: u32, variant: u32, f: &Value, mut operands: Vec<String>) -> Res<T> {
        let Some(name) = self.callee_name(f) else { return self.raise(kind) };
        operands.insert(0, name);
        self.raise_with(kind, variant, operands)
    }

    fn unexpected_keyword<T>(&self, callee: &Value, key: &Value) -> Res<T> {
        self.name_failure(TYPE, abi::MSG_NAME_UNKNOWN, callee, key)
    }

    pub(super) fn name_failure<T>(&self, kind: u32, variant: u32, callee: &Value, key: &Value) -> Res<T> {
        let name = self.display_plain(key, true).unwrap_or_default();
        self.call_failure(kind, variant, callee, alloc::vec![name])
    }

    /// Raise ARITY for `missing` parameters that a call must supply.
    fn missing_failure<T>(&self, f: &Value, info: &FunctionInfo, missing: &[usize], by_name: bool) -> Res<T> {
        let spelled: Vec<String> = missing.iter()
            .filter_map(|&i| info.names.get(i))
            .map(|&n| self.display_plain(self.constant(n), true).unwrap_or_default())
            .collect();
        self.missing_spelled(f, spelled, by_name)
    }

    /// Raise ARITY for the parameters `names`, which a call must supply.
    #[cfg(feature = "aot-bind")]
    pub(super) fn missing_named<T>(&self, f: &Value, names: &[&str], by_name: bool) -> Res<T> {
        let mut spelled = Vec::new();
        for name in names {
            let text = self.new_text(name)?;
            spelled.push(self.display_plain(&text, true).unwrap_or_default());
        }
        self.missing_spelled(f, spelled, by_name)
    }

    fn missing_spelled<T>(&self, f: &Value, spelled: Vec<String>, by_name: bool) -> Res<T> {
        let base = if by_name { abi::MSG_NAMED_MISSING_ONE } else { abi::MSG_ARGS_MISSING_ONE };
        match spelled.as_slice() {
            [] => self.raise(abi::ARITY),
            [one] => self.call_failure(abi::ARITY, base, f, alloc::vec![one.clone()]),
            [a, b] => self.call_failure(abi::ARITY, base + 1, f, alloc::vec![a.clone(), b.clone()]),
            [rest @ .., last] => {
                let operands = alloc::vec![alloc::format!("{}", spelled.len()), rest.join(", "), last.clone()];
                self.call_failure(abi::ARITY, base + 2, f, operands)
            }
        }
    }

    /// Raise ARITY for `given` positional arguments, more than the function takes.
    fn too_many_failure<T>(&self, f: &Value, info: &FunctionInfo, given: usize) -> Res<T> {
        let params = usize::from(info.params - info.only_named);
        self.too_many(f, params, usize::from(info.required), given)
    }

    /// Raise ARITY for `given` positional arguments to `f`, which takes `params`, `required` of them
    /// without a default.
    pub(super) fn too_many<T>(&self, f: &Value, params: usize, required: usize, given: usize) -> Res<T> {
        let required = required.min(params);
        let shown = |n: usize| alloc::format!("{n}");
        let (variant, operands) = if params != required {
            (abi::MSG_ARGS_TOO_MANY_RANGE, alloc::vec![shown(required), shown(params), shown(given)])
        } else if params == 1 {
            (abi::MSG_ARGS_TOO_MANY_ONE, alloc::vec![shown(given)])
        } else if given == 1 {
            (abi::MSG_ARGS_TOO_MANY_ONE_GIVEN, alloc::vec![shown(params)])
        } else {
            (abi::MSG_ARGS_TOO_MANY, alloc::vec![shown(params), shown(given)])
        };
        self.call_failure(abi::ARITY, variant, f, operands)
    }

    /// Raise ARITY when a call without names gives too few or too many arguments, in a module that checks.
    #[inline]
    fn check_arity(&self, function: &Value, info: &FunctionInfo, given: usize) -> Res<()> {
        let (params, required) = (usize::from(info.params), usize::from(info.required));
        let varargs = info.flags & abi::VARARG != 0;
        if (given >= required && (given <= params || varargs)) || !self.rules().has(Rules::CHECKED_ARITY) { return Ok(()); }
        self.arity_failure(function, info, given)
    }

    #[cold]
    fn arity_failure<T>(&self, f: &Value, info: &FunctionInfo, given: usize) -> Res<T> {
        let required = usize::from(info.required);
        if given < required {
            let missing: Vec<usize> = (given..required).collect();
            self.missing_failure(f, info, &missing, false)
        } else {
            self.too_many_failure(f, info, given)
        }
    }

    fn map_of(&self, pairs: Vec<(Value, Value)>) -> Res<Value> {
        let map = self.new_list(abi::MAP, Vec::new())?;
        for (key, value) in pairs { self.raw_set(&map, key, value)?; }
        Ok(map)
    }

    pub(super) fn invoke_keywords(&self, f: &Value, args: Vec<Value>, named: &Value) -> Res<()> {
        if self.length(named)? == 0 { return self.invoke(f, args); }
        if f.table_kind() == Some(abi::CLASS) { return self.construct_pack(f, args, Some(named)); }
        if f.tag() == abi::NATIVE { return self.invoke_native_keywords(f, args, named); }
        if f.with_function(|_| ()).is_none() {
            if f.table_kind().is_some() {
                let Some(hook) = self.hook(f, Hook::Call) else { return self.raise(abi::NOT_CALLABLE) };
                let mut with_receiver = vec![f.clone()];
                with_receiver.extend(args);
                return self.invoke_keywords(&hook, with_receiver, named);
            }
            return self.not_callable(f);
        }
        let (g, positional) = self.unwrap_bound(f.clone(), args)?;
        if g.tag() == abi::NATIVE { return self.invoke_native_keywords(&g, positional, named); }
        if g.with_function(|_| ()).is_none() { return self.not_callable(&g); }
        *self.state().named.borrow_mut() = named.clone();
        let result = self.run_function(g, positional);
        drop(self.state().named.take());
        result
    }

    /// Match the arguments of a call to the parameters of `info`, by position and by the names in `named` (a map,
    /// or NIL). The one place where a call binds its arguments: ordinary calls, suspended functions and
    /// constructors all end in it. Raises what the call gets wrong, before anything runs.
    fn bind(&self, function: &Value, info: &FunctionInfo, mut args: Vec<Value>, named: &Value) -> Res<Bound> {
        let params = usize::from(info.params);
        let positional = params - usize::from(info.only_named);
        let vararg = info.flags & abi::VARARG != 0;
        let collect = info.flags & abi::COLLECT_NAMED != 0;
        let given = args.len();
        let mut surplus = if given > positional { args.split_off(positional) } else { Vec::new() };
        if !surplus.is_empty() && !vararg && self.rules().has(Rules::CHECKED_ARITY) {
            return self.too_many_failure(function, info, given);
        }
        self.try_storage(|| args.try_reserve(params - args.len()).ok())?;
        args.resize(params, Value::HOLE);
        let mut leftover = Vec::new();
        let mut matched = 0;
        if !named.is_nil() {
            let keys = self.iterate(named, 1)?;
            while let Some(key) = self.advance(&keys)? {
                let value = self.raw_get(named, &key)?.unwrap_or_default();
                let slot = info.names.iter()
                    .position(|&n| self.identical(self.constant(n), &key))
                    .filter(|&i| i >= usize::from(info.only_positional));
                match slot {
                    Some(i) if args[i].tag() != abi::HOLE => return self.name_failure(abi::ARITY, abi::MSG_NAME_REPEATED, function, &key),
                    Some(i) => { args[i] = value; matched += 1; }
                    None if collect || vararg => self.push(&mut leftover, (key, value))?,
                    None => return self.name_failure(TYPE, abi::MSG_NAME_UNKNOWN, function, &key),
                }
            }
        }
        let unmatched = if leftover.is_empty() { Value::NIL } else { self.map_of(leftover)? };
        let collected = if collect { unmatched } else {
            if !unmatched.is_nil() { surplus.push(unmatched); }
            Value::NIL
        };
        let marks = info.flags & abi::MARKS_MISSING != 0;
        let captured = if marks || info.only_named == 0 { 0 } else { function.with_function(|f| f.defaults.len()).unwrap_or(0) };
        let mut absent = Vec::new();
        let mut absent_named = Vec::new();
        for (i, value) in args.iter().enumerate() {
            if value.tag() != abi::HOLE { continue; }
            let defaulted = info.defaults.get(i).is_some_and(|&n| n != abi::NONE) || i + captured >= params;
            if i >= positional {
                if !marks && !defaulted { absent_named.push(i); }
            } else if i < usize::from(info.required) && self.rules().has(Rules::CHECKED_ARITY) {
                absent.push(i);
            }
        }
        if !absent.is_empty() { return self.missing_failure(function, info, &absent, false); }
        if !absent_named.is_empty() { return self.missing_failure(function, info, &absent_named, true); }
        if vararg {
            self.try_storage(|| args.try_reserve(surplus.len()).ok())?;
            args.extend(surplus);
        }
        Ok(Bound { values: args, collected, given: given.min(positional) + matched })
    }

    /// Raise what binding `args` would raise, for a function that runs later.
    #[cfg(feature = "aot-fiber")]
    fn check_arguments(&self, function: &Value, args: &[Value]) -> Res<()> {
        let Some(index) = function.with_function(|f| f.index) else { return Ok(()) };
        let Some(info) = self.state().module.functions.get(index as usize) else { return Ok(()) };
        let named = self.state().named.borrow().clone();
        if named.is_nil() && info.only_named == 0 { return self.check_arity(function, info, args.len()); }
        let mut copy = Vec::new();
        self.try_storage(|| copy.try_reserve(args.len()).ok())?;
        copy.extend_from_slice(args);
        self.bind(function, info, copy, &named).map(drop)
    }

    /// Call the hook `hook` found on `on` with exactly `args`. None when the
    /// hook is absent or its function returns HOLE to decline.
    pub(super) fn call_hook_with(&self, on: &Value, hook: Hook, args: Vec<Value>) -> Res<Option<Value>> {
        let Some(function) = self.hook(on, hook) else { return Ok(None) };
        let result = self.call_value(&function, args)?;
        Ok((result.tag() != abi::HOLE).then_some(result))
    }

    /// Call the hook with `on` as its first argument, then `args`.
    pub(super) fn call_hook(&self, on: &Value, hook: Hook, args: Vec<Value>) -> Res<Option<Value>> {
        let mut all = Vec::new();
        self.try_storage(|| all.try_reserve(args.len() + 1).ok())?;
        all.push(on.clone());
        all.extend(args);
        self.call_hook_with(on, hook, all)
    }

    pub(super) fn is_callable(&self, v: &Value) -> bool {
        match v.tag() {
            abi::NATIVE => true,
            abi::REF => match v.table_kind() {
                Some(abi::CLASS) => true,
                Some(_) => self.hook(v, Hook::Call).is_some(),
                None => v.with_function(|_| ()).is_some(),
            },
            _ => false,
        }
    }

    /// A new object of `kind` whose prototype is `proto`.
    pub(super) fn new_object_with(&self, kind: u32, proto: &Value) -> Res<Value> {
        let mut regs = [Value::NIL, proto.clone()];
        // SAFETY: two valid registers; the service writes register 0.
        let status = unsafe {
            lumen_d1_new_object(self as *const Context as *mut Context, regs.as_mut_ptr().cast::<Word>(), 0, 1, 0, kind)
        };
        if status != OK { return Err(status); }
        Ok(mem::take(&mut regs[0]))
    }

    /// The instance of `class` its allocator or the runtime made, and the function that initializes
    /// it, when it is an instance of the class. What the runtime made is kept for the next one.
    fn construction(&self, class: &Value, args: &[Value], named: Option<&Value>, roles: bool) -> Res<(Value, Option<Value>)> {
        let allocator = if roles {
            self.t_role(class, Hook::Construct)
        } else if self.rules().has(Rules::CONSTRUCTOR_RESULT) {
            None
        } else {
            self.hook(class, Hook::Construct)
        };
        let (object, proto) = match allocator.filter(|a| !(roles && self.t_is_allocate(a))) {
            Some(allocator) => {
                let mut all = vec![class.clone()];
                all.extend(args.iter().cloned());
                let made = self.constructing(class, &allocator, || match named {
                    Some(named) if roles => self.call_keywords(&allocator, all, named),
                    _ => self.call_value(&allocator, all),
                })?;
                if made.table_kind().is_none() || !self.instance_of(&made, class)? { return Ok((made, None)); }
                (made, None)
            }
            None => {
                let (object, proto) = self.instantiate_from(class)?;
                (object, Some(proto))
            }
        };
        let init = if roles && object.table_kind() == Some(abi::CLASS) {
            self.t_role(&self.t_holder(&object, abi::CLASS), Hook::Initialize)
        } else {
            self.hook(&object, Hook::Initialize)
        }.filter(|i| !(roles && self.t_is_ignore(i)));
        if let Some(proto) = proto { self.keep_construction(class, &object, proto, init.clone()); }
        Ok((object, init))
    }

    /// The prototype and initializer kept for constructing `class`, while nothing they came from changed.
    fn kept_construction(&self, class: &Value) -> Option<(Value, Option<Value>)> {
        self.with_kept(class, |m| (m.proto.clone(), (!m.init.is_nil()).then(|| m.init.clone())))
    }

    /// Run `f` on what is kept for constructing `class`, while nothing that came from changed. `f`
    /// must not run code of the program or keep a construction.
    fn with_kept<T>(&self, class: &Value, f: impl FnOnce(&Made) -> T) -> Option<T> {
        let changes = table::changes();
        if changes == u32::MAX { return None; }
        let at = with_notes(class, |t| (t.flags & REFUSES == 0).then(|| t.made.get()))??;
        let made = self.state().made.borrow();
        let found = made.get(at as usize).filter(|m| m.changes == changes && m.class.same(class)).map(f);
        found
    }

    /// How compiled code or the runtime enters `init` directly, when it may: an unbound function
    /// without defaults whose body takes its parameters as they are.
    fn plan(&self, init: &Value) -> Option<Plan> {
        let index = init.with_function(Function::direct_index)??;
        let info = self.state().module.functions.get(index as usize)?;
        let body = info.body.get()?;
        // A variadic method can still have an image: the compiled Callee span stops at params.
        if info.flags & GENERAL_BODY != 0 || info.only_named != 0 { return None; }
        let size = usize::from(info.registers) + SCRATCH;
        let module = &self.state().module;
        let checked = core::iter::once(&module.rules).chain(&module.sets).any(|rules| rules.has(Rules::CHECKED_ARITY));
        let (least, _) = abi::Callee::arity(
            info.flags, u32::from(info.params), u32::from(info.required), u32::from(info.only_named), !info.defaults.is_empty(), checked,
        )?;
        let (least, receives) = (least as usize, info.flags & abi::METHOD_BODY != 0);
        Some(Plan {
            body, index, size, params: usize::from(info.params), least, receives,
            extras: info.flags & abi::VARARG != 0, reads_target: info.flags & abi::READS_NEW_TARGET != 0,
        })
    }

    fn keep_construction(&self, class: &Value, object: &Value, proto: Value, init: Option<Value>) {
        if object.table_kind() == Some(abi::CLASS) || !self.t_watch_construction(class, object) { return; }
        let changes = table::changes();
        if changes == u32::MAX { return; }
        let plan = init.as_ref().and_then(|init| self.plan(init));
        let made = Made { class: class.clone(), changes, proto, init: init.unwrap_or(Value::NIL), plan, room: Cell::new(0) };
        let state = self.state();
        let mut kept = state.made.borrow_mut();
        // The place of the same class, else one that no longer holds, a new one, or the next in turn.
        let place = kept.iter().position(|m| m.class.same(class)).or_else(|| kept.iter().position(|m| m.changes != changes));
        let (at, old) = match place {
            Some(at) => {
                if kept[at].class.same(class) { made.room.set(kept[at].room.get()); }
                (at, Some(mem::replace(&mut kept[at], made)))
            }
            None if kept.len() < MADE => {
                if kept.try_reserve(1).is_err() { return; }
                kept.push(made);
                (kept.len() - 1, None)
            }
            None => {
                let at = state.made_next.get() % MADE;
                state.made_next.set(at + 1);
                (at, Some(mem::replace(&mut kept[at], made)))
            }
        };
        drop(kept);
        let note = |t: &mut Table| t.made.set(at as u32);
        match class.table_kind() {
            Some(_) => class.edit_table(note),
            None => class.with_function(|g| g.fields.edit_table(note)).flatten(),
        };
        drop(old);
    }

    /// The room for fields kept for the instances that `class` has next.
    fn kept_room(&self, class: &Value) -> usize { self.with_kept(class, |m| m.room.get() as usize).unwrap_or(0) }

    /// A new instance of `class` that inherits from `proto`, with the slots and flags the class gives.
    pub(super) fn instance_with(&self, class: &Value, proto: &Value) -> Res<Value> { self.t_born(class, proto, self.kept_room(class)) }

    /// The text `prototype`.
    pub(super) fn prototype_name(&self) -> Res<Value> {
        let state = self.state();
        let kept = state.prototype.borrow().clone();
        if !kept.is_nil() { return Ok(kept); }
        let name = self.new_text("prototype")?;
        *state.prototype.borrow_mut() = name.clone();
        Ok(name)
    }

    pub(super) fn instantiate(&self, class: &Value) -> Res<Value> {
        self.instantiate_from(class).map(|(object, _)| object)
    }

    /// A new instance of `class`, and the prototype it inherits from.
    fn instantiate_from(&self, class: &Value) -> Res<(Value, Value)> {
        if class.read_table(|t| t.flags & REFUSES != 0) == Some(true) {
            let key = self.new_text("\0refusal")?;
            let reason = self.raw_get(class, &key)?.and_then(|v| self.display(&v, false).ok()).unwrap_or_default();
            return self.detail(TYPE, &reason);
        }
        let given = if self.rules().has(Rules::PROTOTYPE_FIELD) { self.given_prototype(class)? } else { None };
        let proto = given.unwrap_or_else(|| class.clone());
        let object = self.instance_with(class, &proto)?;
        Ok((object, proto))
    }

    /// What the field of `class` for the prototype of its instances says, if it has one. Where that holds anything but
    /// an object, they inherit from the library alone, which is NIL.
    pub(super) fn given_prototype(&self, class: &Value) -> Res<Option<Value>> {
        let found = self.lookup(class, &self.prototype_name()?)?;
        Ok(found.map(|found| if self.replaces_instance(&found) { found } else { Value::NIL }))
    }

    /// Construct an instance. The result is the only value left in the pack.
    fn construct_pack(&self, class: &Value, args: Vec<Value>, named: Option<&Value>) -> Res<()> {
        if class.with_function(|f| !f.target.is_nil()) == Some(true) {
            let (class, args) = self.bound_constructor(class.clone(), args)?;
            return self.construct_raw(&class, args, named);
        }
        if class.table_kind() == Some(abi::CLASS) && self.rules().has(Rules::FIELD_ROLES) {
            let meta = self.t_holder(class, abi::CLASS);
            let custom = self.t_guard(class, abi::CLASS) & GUARD_CALL != 0;
            if let Some(call) = self.t_role(&meta, Hook::Call).filter(|_| custom) {
                let mut all = vec![class.clone()];
                all.extend(args);
                let object = match named {
                    Some(named) => self.call_keywords(&call, all, named)?,
                    None => self.call_value(&call, all)?,
                };
                self.set_pack(vec![object]);
                return Ok(());
            }
        }
        self.construct_raw(class, args, named)
    }

    /// Whether what is kept for constructing `class` decides its constructions: it is a class whose
    /// own class does not take calls of it over, or a function.
    fn constructs_plainly(&self, class: &Value) -> bool {
        match class.table_kind() {
            Some(abi::CLASS) => !(self.rules().has(Rules::FIELD_ROLES) && self.t_guard(class, abi::CLASS) & GUARD_CALL != 0),
            Some(_) => false,
            None => class.with_function(|_| ()).is_some(),
        }
    }

    /// An empty object for the function `class` to construct, which stays its own initializer while nobody gives
    /// it another prototype.
    fn function_instance(&self, class: &Value) -> Res<Value> {
        if let Some((proto, _)) = self.kept_construction(class) { return self.instance_with(class, &proto); }
        let (object, proto) = self.instantiate_from(class)?;
        if proto.table_kind().is_some() && self.plan(class).is_some_and(|plan| plan.receives) {
            self.keep_construction(class, &object, proto, Some(class.clone()));
        }
        Ok(object)
    }

    /// Whether the arguments fill the parameters of the initializer `plan` is of as they are, or it keeps those that
    /// are left over, and the stack has room for its activation.
    fn enters(&self, parts: &Parts<'_>, plan: &Plan) -> bool {
        let state = self.state();
        parts.whole().map(|count| count + 1).is_some_and(|given| {
            given >= plan.least && (given <= plan.params || plan.extras)
                && self.stack_reaches(state.top() + given.saturating_sub(plan.params) + plan.size)
        }) && state.named.borrow().is_nil()
    }

    /// Push the activation of the initializer `init` of a construction of `class` at the top of the
    /// stack, with `object` and the arguments, which [`Context::enters`] accepted, in its registers.
    /// Returns its base.
    fn push_construction(&self, parts: &Parts<'_>, class: &Value, object: &Value, init: &Value, entry: &Plan) -> Res<usize> {
        let state = self.state();
        let start = state.top();
        let given = parts.whole().unwrap_or(0) + 1;
        let extra = given.saturating_sub(entry.params);
        let base = start + extra;
        {
            let target = if entry.reads_target { class.clone() } else { Value::NIL };
            let activation = Activation {
                function: init.clone(), target, base: base as u32, varargs: extra as u32, given: given as u32, info: entry.index, site: [0, 0],
            };
            let mut activations = state.activations.borrow_mut();
            activations.push_with_retry(self, activation)?;
        }
        state.set_top(base + entry.size);
        let mut frame = Frame { ctx: self, base, start, params: entry.params, bound: given.max(entry.params), next: 0 };
        frame.push(object.clone());
        parts.each(|v| frame.push(v.clone()));
        self.clear_pack();
        Ok(base)
    }

    /// Construct an instance of `class` as a kept construction says, running its initializer as a
    /// direct call does. None when the construction needs the general path.
    pub(super) fn construct_known(&self, parts: &Parts<'_>, class: &Value) -> Option<Res<Value>> {
        if !self.constructs_plainly(class) { return None; }
        let (proto, init, plan) = self.with_kept(class, |m| (m.proto.clone(), m.init.clone(), m.plan))?;
        let entry = if init.is_nil() { None } else { Some(plan.filter(|plan| self.enters(parts, plan))?) };
        let object = match self.instance_with(class, &proto) {
            Ok(object) => object,
            Err(status) => return Some(Err(status)),
        };
        let Some(entry) = entry else { return Some(Ok(object)) };
        Some(self.run_construction(parts, class, object, &init, &entry))
    }

    /// Run the initializer `init` on `object` as a part of constructing `class`, with arguments that
    /// [`Context::enters`] accepted. Gives the object, or what takes its place.
    fn run_construction(&self, parts: &Parts<'_>, class: &Value, object: Value, init: &Value, entry: &Plan) -> Res<Value> {
        #[cfg(feature = "aot-fiber")]
        let _boundary = self.native_boundary();
        let result = self.with_native_depth(|| {
            let base = self.push_construction(parts, class, &object, init, entry)?;
            let status = self.enter_body(entry.body, base, 0);
            self.finish_direct(status, false).map(|v| v.unwrap_or_else(|| self.first_result()))
        })?;
        Ok(if self.rules().has(Rules::CONSTRUCTOR_RESULT) && self.replaces_instance(&result) { result } else { object })
    }

    /// What constructing the function `class` constructs, and with which arguments, when it is bound.
    pub(super) fn bound_constructor(&self, mut class: Value, mut args: Vec<Value>) -> Res<(Value, Vec<Value>)> {
        while let Some((target, first, last)) =
            class.with_function(|f| (!f.target.is_nil()).then(|| (f.target.clone(), f.arguments.clone(), f.trailing.clone()))).flatten() {
            self.try_storage(|| args.try_reserve(first.len() + last.len()).ok())?;
            args.splice(0..0, first);
            args.extend(last);
            class = target;
        }
        Ok((class, args))
    }

    /// Whether `class` can be constructed.
    pub(super) fn constructs(&self, class: &Value) -> bool {
        let mut class = class.clone();
        while let Some(target) = class.with_function(|f| f.target.clone()).filter(|t| !t.is_nil()) { class = target; }
        match class.table_kind() {
            Some(abi::CLASS) => true,
            Some(_) => [Hook::Construct, Hook::Call].into_iter().any(|h| self.hook(&class, h).is_some()),
            None => class.with_function(|f| f.index).is_some_and(|index| !self.only_called(index)),
        }
    }

    /// Whether nothing constructs the function `index` of the program.
    pub(super) fn only_called(&self, index: u32) -> bool {
        self.state().module.functions.get(index as usize).is_some_and(|i| i.flags & abi::ONLY_CALLED != 0)
    }

    /// Run the function `function` as the construction of `target` on `object`, and give what that makes.
    fn run_constructor(&self, function: &Value, target: &Value, object: Value, args: Vec<Value>, named: Option<&Value>) -> Res<Value> {
        let mut all = Vec::new();
        self.try_storage(|| all.try_reserve(args.len() + 1).ok())?;
        let index = function.with_function(|f| f.index);
        let method = index.and_then(|i| self.state().module.functions.get(i as usize)).is_some_and(|i| i.flags & abi::METHOD_BODY != 0);
        if method { all.push(object.clone()); }
        all.extend(args);
        let result = self.constructing(target, function, || match named {
            Some(named) => self.call_keywords(function, all, named),
            None => self.call_value(function, all),
        })?;
        Ok(if self.rules().has(Rules::CONSTRUCTOR_RESULT) && self.replaces_instance(&result) { result } else { object })
    }

    /// Construct the class or function `function` for the class `target`: its body sees that class, and an object that
    /// inherits from the prototype of that. None for anything else than something with a body for that.
    pub(super) fn construct_for(&self, function: &Value, args: &[Value], target: &Value) -> Res<Option<Value>> {
        let class = function.table_kind() == Some(abi::CLASS) && self.rules().has(Rules::CONSTRUCTOR_RESULT) && !self.rules().has(Rules::FIELD_ROLES);
        let plain = function.with_function(|f| f.target.is_nil() && f.views.is_none());
        if !class && (plain != Some(true) || !self.constructs(function)) { return Ok(None); }
        #[cfg(feature = "aot-fiber")]
        let _boundary = self.native_boundary();
        let proto = self.given_prototype(target)?.unwrap_or(Value::NIL);
        let object = self.instance_with(target, &proto)?;
        let init = if !class { Some(function.clone()) } else {
            match self.kept_construction(function) { Some((_, init)) => init, None => self.construction(function, args, None, false)?.1 }
        };
        let Some(init) = init else { return Ok(Some(object)) };
        let mut given = Vec::new();
        self.try_storage(|| given.try_reserve_exact(args.len()).ok())?;
        given.extend(args.iter().cloned());
        self.run_constructor(&init, target, object, given, None).map(Some)
    }

    /// What constructing `class` with the first of `args` makes, when that is a typed view.
    fn construct_views(&self, class: &Value, args: impl FnOnce() -> [Value; 3]) -> Option<Res<Value>> {
        #[cfg(feature = "aot-buffer")]
        {
            let views = class.with_function(|f| f.views.clone())??;
            Some(super::library::make_views(self, views, &args().map(|v| if v.tag() == abi::HOLE { Value::NIL } else { v })))
        }
        #[cfg(not(feature = "aot-buffer"))]
        {
            let _ = (class, args);
            None
        }
    }

    /// Enter the construction of `R(a)` with the `count` arguments from `a + 1` for compiled code
    /// to finish: the instance replaces the class in `R(a)`, the activation of the initializer is
    /// pushed with it and the arguments, and `R(body)` gets the address of the initializer's body.
    /// The status is UNSUPPORTED, with nothing changed, for a construction not entered so; the
    /// initializer of one inside a fiber must not suspend, which compiled code would not see.
    fn construct_enter(&self, r: &Regs, a: u32, count: u32, body: u32) -> Res<()> {
        #[cfg(feature = "aot-fiber")]
        if self.in_fiber() { return Err(crate::aot_abi::UNSUPPORTED); }
        // Nothing here runs code of the program or writes a register of the caller.
        let parts = Parts::registers(r, a + 1, count);
        let entered = r.peek(a, |class| {
            if !self.constructs_plainly(class) { return None; }
            self.with_kept(class, |made| {
                let plan = made.plan.filter(|plan| self.enters(&parts, plan))?;
                let object = match self.t_born(class, &made.proto, made.room.get() as usize) {
                    Ok(object) => object,
                    Err(status) => return Some(Err(status)),
                };
                let gone = self.t_keep_birth(class, made, &plan, &object);
                Some(self.push_construction(&parts, class, &object, &made.init, &plan).map(|_| (object, plan.body, gone)))
            }).flatten()
        });
        let Some(entered) = entered else { return Err(crate::aot_abi::UNSUPPORTED) };
        let (object, entry, gone) = entered?;
        drop(gone);
        r.set(body, Value::plain(Word { tag: abi::NIL, aux: 0, bits: entry as usize as u64 }));
        r.set(a, object);
        Ok(())
    }

    /// Enter the initializer that the class `R(class)` itself has under the constant `name` on the object `R(a)`,
    /// with the `count` arguments from `a + 1`, as a part of constructing `R(target)`. As
    /// [`Context::construct_enter`], but the address of the body goes to the header of the stack.
    fn initialize_enter(&self, r: &Regs, a: u32, count: u32, (class, target): (u32, u32), name: u32) -> Res<()> {
        const DECLINED: Res<()> = Err(crate::aot_abi::UNSUPPORTED);
        let state = self.state();
        let parts = Parts::registers(r, a + 1, count);
        let Some((init, plan)) = self.own_initializer(&parts, class, name) else { return DECLINED };
        self.push_construction(&parts, &r.get(target), &r.get(a), &init, &plan)?;
        // SAFETY: only compiled code uses the header, and none runs now.
        unsafe { (*state.activations.header()).result = plan.body as usize as u64 };
        Ok(())
    }

    /// [`Context::held_initializer`] where [`Context::enters`] accepts the arguments of `parts`.
    fn own_initializer(&self, parts: &Parts<'_>, class: u32, name: u32) -> Option<(Value, Plan)> {
        self.held_initializer(parts, class, name).filter(|(_, plan)| self.enters(parts, plan))
    }

    /// The initializer that the class `R(class)` itself has under the constant `name`. None where the general path has
    /// to call it.
    fn held_initializer(&self, parts: &Parts<'_>, class: u32, name: u32) -> Option<(Value, Plan)> {
        #[cfg(feature = "aot-fiber")]
        if self.in_fiber() { return None; }
        if self.state().constructing.get() { return None; }
        let init = parts.r.peek(class, |class| {
            if class.table_kind() != Some(abi::CLASS) { return None; }
            self.raw_get(class, self.constant(name)).ok().flatten()
        })?;
        let plan = self.plan(&init).filter(|plan| plan.receives)?;
        self.t_keep_own(&parts.r.get(class), name, &init, &plan);
        Some((init, plan))
    }

    /// [`Service::InitializeList`].
    fn initialize_list(&self, a: u32, parts: &Parts<'_>, name: u32) -> Res<()> {
        let r = parts.r;
        let known = self.held_initializer(parts, a + 1, name);
        let ran = known.is_some();
        if let Some((init, plan)) = known {
            let (object, target) = (r.get(a), r.get(a + 2));
            let object = if self.enters(parts, &plan) {
                self.run_construction(parts, &target, object, &init, &plan)?
            } else {
                self.run_constructor(&init, &target, object, parts.values(self)?, None)?
            };
            r.set(a, object);
        }
        r.set(a + 1, Value::bool(ran));
        Ok(())
    }

    /// Finish a construction [`Context::construct_enter`] entered, whose initializer's body
    /// returned `status`: pop its activation, and let what it returned replace the instance in
    /// `R(a)` where the rules say so.
    fn construct_leave(&self, r: &Regs, a: u32, status: u32) -> Res<()> {
        let result = self.finish_direct(status, false)?.unwrap_or_else(|| self.first_result());
        if self.rules().has(Rules::CONSTRUCTOR_RESULT) && self.replaces_instance(&result) { r.set(a, result); }
        Ok(())
    }

    /// Construct an instance without asking the metaclass of the class.
    pub(super) fn construct_raw(&self, class: &Value, args: Vec<Value>, named: Option<&Value>) -> Res<()> {
        let roles = self.rules().has(Rules::FIELD_ROLES);
        let object = if class.table_kind() == Some(abi::CLASS) {
            let (mut object, init) = match self.kept_construction(class) {
                Some((proto, init)) => {
                    let object = self.instance_with(class, &proto)?;
                    // A call with a rest list never reaches construct_enter.
                    // Publish the empty image here, while it has one owner.
                    // Recheck the construction after the allocation.
                    if let Some(init) = init.as_ref().filter(|_| named.is_none() && !roles) {
                        let gone = self.with_kept(class, |made| {
                            let plan = made.plan?;
                            if !plan.receives || !plan.reads_target || args.len() + 1 <= plan.params
                                || !made.init.same(init) || !made.proto.same(&proto)
                                || self.state().module.functions[plan.index as usize].flags & abi::VARARG == 0 { return None; }
                            Some(self.t_keep_birth(class, made, &plan, &object))
                        });
                        drop(gone);
                    }
                    (object, init)
                }
                None => self.construction(class, &args, named, roles)?,
            };
            if object.table_kind().is_some() {
                if let Some(init) = init {
                    let mut all = vec![object.clone()];
                    all.extend(args);
                    let result = self.constructing(class, &init, || match named {
                        Some(named) => self.call_keywords(&init, all, named),
                        None => self.call_value(&init, all),
                    })?;
                    if self.rules().has(Rules::CONSTRUCTOR_RESULT) && self.replaces_instance(&result) { object = result; }
                }
            }
            object
        } else if let Some(hook) = class.table_kind().and_then(|_| self.hook(class, Hook::Construct)) {
            let object = if hook.tag() == abi::NATIVE {
                self.call_value(&hook, args)?
            } else {
                let mut all = vec![class.clone()];
                all.extend(args);
                self.constructing(class, &hook, || self.call_value(&hook, all))?
            };
            self.set_pack(vec![object]);
            return Ok(());
        } else if let Some(made) = self.construct_views(class, || [0, 1, 2].map(|i| args.get(i).cloned().unwrap_or_default())) {
            made?
        } else if let Some(index) = class.with_function(|f| f.index) {
            if self.only_called(index) {
                return self.raise_with(abi::NOT_CALLABLE, abi::MSG_CONSTRUCT, vec![self.kind_name(class)]);
            }
            let object = self.function_instance(class)?;
            self.run_constructor(class, class, object, args, named)?
        } else if class.tag() == abi::NATIVE {
            self.call_value(class, args)?
        } else {
            return self.raise_with(abi::NOT_CALLABLE, abi::MSG_CONSTRUCT, vec![self.kind_name(class)]);
        };
        self.set_pack(vec![object]);
        Ok(())
    }

    /// Run `call` as the construction of `class`: the first activation of `function` that it makes keeps
    /// the class for `NewTarget`.
    pub(super) fn constructing<T>(&self, class: &Value, function: &Value, call: impl FnOnce() -> Res<T>) -> Res<T> {
        let state = self.state();
        let armed = function.with_function(|_| ()).is_some();
        if armed {
            *state.target.borrow_mut() = class.clone();
            state.constructing.set(true);
        }
        let result = call();
        if armed {
            state.constructing.set(false);
            drop(state.target.take());
        }
        result
    }

    /// Raise TYPE for a value that no object can have for its prototype.
    pub(super) fn can_be_inherited(&self, proto: &Value) -> Res<()> {
        if proto.tag() == abi::NULL || self.replaces_instance(proto) { return Ok(()); }
        let shown = self.display(proto, false)?;
        self.raise_with(abi::TYPE, abi::MSG_PROTOTYPE, vec![shown])
    }

    pub(super) fn replaces_instance(&self, result: &Value) -> bool {
        result.table_kind().is_some()
            || result.tag() == abi::NATIVE
            || (result.tag() == abi::REF
                && super::table::receiver_kind(result).is_some_and(|k| k != abi::ON_TEXT && k != abi::ON_SYMBOL && k != abi::ON_BIGINT))
    }

    pub(super) fn construct_value(&self, class: &Value, args: Vec<Value>) -> Res<Value> {
        #[cfg(feature = "aot-fiber")]
        let _boundary = self.native_boundary();
        self.construct_pack(class, args, None)?;
        Ok(self.take_pack().pop().unwrap_or_default())
    }

    pub(super) fn take_raised(&self) -> Value { mem::take(&mut *self.state().raised.borrow_mut()) }

    /// A failure inside error construction must not replace the error being built.
    fn quietly(&self, result: Res<()>) -> Res<()> {
        match result {
            Err(EXCEPTION) => { self.pending.set(0); drop(self.take_raised()); Ok(()) }
            other => other,
        }
    }

    /// The message of the error raised last: the module's template for its variant
    /// filled with the operands, else the generic text, behind the source position.
    /// Add what the call site knows to a failed call's message operands.
    #[cold]
    fn name_callee(&self, site: u32, receiver: Option<Value>) {
        let state = self.state();
        {
            let detail = state.detail.borrow();
            if detail.0 != abi::MSG_CALL || detail.1.len() != 1 { return; }
        }
        let spelling = site.checked_sub(1)
            .and_then(|s| state.module.callees.get(s as usize))
            .and_then(|&k| self.text_of(self.constant(k)))
            .and_then(|t| t.str().map(String::from));
        let kind = state.detail.borrow().1[0].clone();
        let method = receiver.is_some() && spelling.as_ref().is_some_and(|s| s.contains(':'));
        let receiver_kind = receiver.filter(|_| method).map(|r| self.kind_name(&r));
        let mut detail = state.detail.borrow_mut();
        match (spelling, receiver_kind) {
            (Some(name), Some(on)) if self.words_error(abi::MSG_CALL_METHOD) => {
                let short = name.rsplit(':').next().map(String::from).unwrap_or_default();
                *detail = (abi::MSG_CALL_METHOD, alloc::vec![kind, short, on]);
            }
            (Some(name), _) => detail.1.push(name.replace(':', ".")),
            (None, _) => detail.1.push(kind),
        }
    }

    /// Whether the module has a template for the error `variant`.
    pub(super) fn words_error(&self, variant: u32) -> bool {
        self.state().module.errors.iter().any(|(code, _)| *code == abi::MESSAGE | variant)
    }

    fn error_message(&self, kind: u32) -> Res<Value> {
        let state = self.state();
        let (variant, operands) = mem::take(&mut *state.detail.borrow_mut());
        let site = state.site.borrow_mut().take();
        let template = if !image_caps::enabled(image_caps::TEMPLATES) || variant == 0 { None } else {
            state.module.errors.iter().find(|(code, _)| *code == abi::MESSAGE | variant).map(|&(_, name)| name)
        };
        let mut text = match template {
            Some(name) => fill_template(&self.display(self.constant(name), false)?, &operands),
            None => String::from(error_text(kind)),
        };
        if let Some(site) = site { text.insert_str(0, &site); }
        self.new_text(&text)
    }

    /// The class name constant registered for an error code. A refinement of
    /// MISSING falls back to the registration of MISSING itself.
    pub(super) fn error_class_name(&self, kind: u32) -> Option<u32> {
        if !image_caps::enabled(image_caps::TEMPLATES) { return None; }
        let errors = &self.state().module.errors;
        let find = |code: u32| errors.iter().find(|(c, _)| *c == code).map(|&(_, name)| name);
        find(kind).or_else(|| {
            matches!(kind, abi::MISSING_KEY | abi::MISSING_FIELD | abi::MISSING_NAME | abi::UNSET_NAME).then(|| find(MISSING)).flatten()
        })
    }

    fn error_object(&self, kind: u32) -> Res<Value> {
        let state = self.state();
        let message = self.error_message(kind)?;
        let Some(name) = self.error_class_name(kind) else { return Ok(message) };
        let Some(class) = self.raw_get(&state.globals, self.constant(name))? else { return Ok(message) };
        // Building the report of an exhausted stack uses the part held back for it.
        let nested = state.overflowing.replace(kind == abi::STACK_LIMIT);
        let returned = if kind == abi::STOPPED { state.returned.take() } else { Value::NIL };
        let culprit = if kind == abi::MISSING_KEY { state.culprit.take() } else { Value::NIL };
        let built = self.construct_value(&class, if kind == abi::STOPPED {
            if returned.is_nil() { Vec::new() } else { vec![returned] }
        } else if culprit.is_nil() {
            vec![message.clone()]
        } else {
            vec![culprit]
        });
        state.overflowing.set(nested);
        let object = match built {
            Ok(object) => object,
            Err(EXCEPTION) => { self.pending.set(0); drop(self.take_raised()); return Ok(message); }
            Err(status) => return Err(status),
        };
        let key = self.new_text("message")?;
        self.quietly(self.set_field(&object, &key, message))?;
        let key = self.new_text("code")?;
        self.quietly(self.set_field(&object, &key, Value::int(i64::from(kind))))?;
        Ok(object)
    }

    /// Take the pending exception as a program value.
    pub(super) fn caught(&self) -> Res<Value> {
        let kind = self.pending.take();
        match kind {
            0 => Ok(Value::NIL),
            // A program without a class for this code can only rethrow the marker.
            abi::CANCELLED if !self.state().module.errors.iter().any(|(code, _)| *code == kind) => Ok(Value::HOLE),
            abi::THROWN_VALUE => Ok(self.take_raised()),
            kind => self.error_object(kind),
        }
    }

    /// Text for a host of the pending exception, which stays pending.
    pub(super) fn describe_pending(&self) -> Res<Option<String>> {
        let kind = self.pending.get();
        if kind == 0 { return Ok(None); }
        if kind == abi::REPORTED {
            if let Some(message) = self.state().failure.borrow().clone() { return Ok(Some(message)); }
        }
        let (value, class) = if kind == abi::THROWN_VALUE {
            (self.state().raised.borrow().clone(), None)
        } else {
            let name = self.error_class_name(kind);
            let class = match name {
                Some(n) => self.display(self.constant(n), false).ok(),
                None => None,
            };
            (self.error_message(kind)?, class)
        };
        let mut text = String::new();
        #[cfg(feature = "aot-lib-objects")]
        if value.table_kind().is_some() {
            let name = self.new_text("name")?;
            let message = self.new_text("message")?;
            let class = match self.lookup(&value, &name) {
                Ok(Some(n)) if n.is_text() => self.display(&n, false).ok(),
                _ => {
                    let proto = super::library::prototype(&value);
                    match proto.read_table(|t| t.name.clone()) {
                        Some(n) if n.is_text() => self.display(&n, false).ok(),
                        _ => class,
                    }
                }
            };
            let message = match self.lookup(&value, &message) {
                Ok(Some(m)) => self.display(&m, false)?,
                _ => self.display(&value, false)?,
            };
            if let Some(class) = class { text.push_str(&class); text.push_str(": "); }
            text.push_str(&message);
            return Ok(Some(text));
        }
        if let Some(class) = class { text.push_str(&class); text.push_str(": "); }
        text.push_str(&self.display(&value, false)?);
        Ok(Some(text))
    }

    fn vararg_count(&self) -> usize {
        self.state().activations.borrow().last().map_or(0, |a| a.varargs as usize)
    }

    fn vararg(&self, index: usize) -> Value {
        let slot = self.state().activations.borrow().last().map(|a| (a.base - a.varargs) as usize + index);
        // SAFETY: the index is below the activation's vararg count.
        slot.map_or(Value::NIL, |s| unsafe { (*self.slot(s)).clone() })
    }
}

impl Context {
    /// `chunk:line: ` of the activation `level` frames below the top (1 is the
    /// running function), when the module records positions.
    pub(super) fn position(&self, level: usize) -> Option<String> {
        if level == 0 || !self.rules().has(Rules::SOURCE_POSITIONS) { return None; }
        let state = self.state();
        let (line, chunk) = {
            let activations = state.activations.try_borrow().ok()?;
            if state.direct.get() == activations.len() { return None; }
            let caller = activations.len().checked_sub(level).map(|i| &activations[i])?;
            let registers = usize::from(state.module.functions[caller.info as usize].registers);
            // SAFETY: the position register is inside the activation's range.
            let word = unsafe { (*self.slot(caller.base as usize + registers + abi::POSITION as usize)).word() };
            (word.aux, word.bits as u32)
        };
        if line == 0 { return None; }
        let name = self.display(self.constant(chunk), false).ok()?;
        Some(alloc::format!("{name}:{line}: "))
    }
}

impl Context {
    /// An exception leaves or is caught in the function of activation `info`: remember its name.
    fn record_frame(&self, info: u32) {
        let state = self.state();
        let Some(f) = state.module.functions.get(info as usize) else { return };
        if f.flags & abi::TRACED == 0 || f.name == abi::NONE { return; }
        state.frames.borrow_mut().push(self.constant(f.name).clone());
    }

    /// A value is about to be thrown: a fresh throw starts its trace over.
    fn begin_trace(&self, exc: &Value, keeps: bool) {
        if !self.rules().has(Rules::TRACE_FRAMES) { return; }
        self.state().frames.borrow_mut().clear();
        if keeps || exc.table_kind().is_none() { return; }
        if let Ok(key) = self.new_text("$trace") { let _ = self.quietly(self.set_field(exc, &key, Value::NIL)); }
    }

    /// The frames passed since the throw join the `$trace` text of the exception just taken.
    /// `here`: a handler of the running function took it, so the function is a frame of it too.
    fn attach_trace(&self, exc: &Value, here: bool) -> Res<()> {
        if !self.rules().has(Rules::TRACE_FRAMES) || exc.table_kind().is_none() { return Ok(()); }
        let state = self.state();
        if here {
            let top = state.activations.borrow().last().map(|a| a.info);
            if let Some(info) = top {
                self.record_frame(info);
                state.activations.set_marked(state.activations.borrow().len());
            }
        }
        let frames = mem::take(&mut *state.frames.borrow_mut());
        if frames.is_empty() { return Ok(()); }
        let key = self.new_text("$trace")?;
        let mut text = match self.raw_get(exc, &key) {
            Ok(Some(t)) if t.is_text() => self.display(&t, false)?,
            _ => String::new(),
        };
        for frame in frames {
            if !text.is_empty() { text.push('\n'); }
            text.push_str(&self.display(&frame, false)?);
        }
        let value = self.new_text(&text)?;
        self.quietly(self.set_field(exc, &key, value))
    }
}

service! {
    fn lumen_d1_line(ctx, r, a, b, c, imm) {
        let state = ctx.state();
        let Some(info) = state.activations.borrow().last().map(|top| top.info) else { return Ok(()) };
        let at = usize::from(state.module.functions[info as usize].registers) + abi::POSITION as usize;
        r.set(at as u32, Value::plain(Word { tag: abi::NIL, aux: a, bits: u64::from(imm) }));
        Ok(())
    }
    fn lumen_d1_new_cell(ctx, r, a, b, c, imm) {
        let cell = ctx.object(Object::Cell(r.get(b)))?;
        r.set(a, cell);
        Ok(())
    }
    fn lumen_d1_get_cell(ctx, r, a, b, c, imm) {
        let cell = r.get(b);
        let v = if c == 0 { ctx.read_cell(&cell)? } else { cell_get(&cell).unwrap_or_default() };
        r.set(a, v);
        Ok(())
    }
    fn lumen_d1_set_cell(ctx, r, a, b, c, imm) {
        ctx.write_cell(&r.get(a), r.get(b))
    }
    fn lumen_d1_get_upvalue(ctx, r, a, b, c, imm) {
        let v = ctx.upvalue(b)?;
        r.set(a, v);
        Ok(())
    }
    fn lumen_d1_get_upvalue_cell(ctx, r, a, b, c, imm) {
        let v = ctx.read_cell(&ctx.upvalue(b)?)?;
        r.set(a, v);
        Ok(())
    }
    fn lumen_d1_set_upvalue_cell(ctx, r, a, b, c, imm) {
        ctx.write_cell(&ctx.upvalue(b)?, r.get(a))
    }
    fn lumen_d1_get_static(ctx, r, a, b, c, imm) {
        // SAFETY: the compiler only names statics of the program, and no reference to one is kept.
        let v = unsafe { (*ctx.slot(b as usize)).clone() };
        if c == 0 && v.tag() == abi::HOLE { return ctx.raise(abi::MISSING_NAME); }
        r.set(a, v);
        Ok(())
    }
    fn lumen_d1_set_static(ctx, r, a, b, c, imm) {
        // SAFETY: as above. What was there goes when the new value is in its place.
        drop(unsafe { mem::replace(&mut *ctx.slot(b as usize), r.get(a)) });
        Ok(())
    }
    fn lumen_d1_closure(ctx, r, a, b, c, imm) {
        let v = ctx.new_closure(imm)?;
        r.set(a, v);
        Ok(())
    }
    fn lumen_d1_capture(ctx, r, a, b, c, imm) {
        let cell = if imm == 0 { r.get(c) } else { ctx.upvalue(c)? };
        let outcome = r.get(a).change_function(|f| match f.upvalues.get_mut(b as usize) {
            Some(slot) => Ok(mem::replace(slot, cell)),
            None => Err(cell),
        });
        match outcome {
            Some(Ok(old)) => { drop(old); Ok(()) }
            _ => ctx.raise(abi::MALFORMED),
        }
    }
    fn lumen_d1_call(ctx, r, a, b, c, imm) { ctx.call_any(&r, a, b, c, imm) }
    fn lumen_d1_call_site(ctx, r, a, b, c, imm) {
        match ctx.call_cached(&r, a, b - 1, c, imm as usize - 1) {
            Some(done) => done.or_else(|status| ctx.call_failed(&r, a, c, status)),
            None => ctx.call_any(&r, a, b, c, 0),
        }
    }
    fn lumen_d1_call_native(ctx, r, a, b, c, imm) {
        ctx.call_any(&r, a, b, c, 0)
    }
    fn lumen_d1_leave(ctx, r, a, b, c, imm) {
        ctx.leave_direct(&r, a, c & (abi::RECEIVER - 1), imm).or_else(|status| ctx.call_failed(&r, a, c, status))
    }
    fn lumen_d1_call_list(ctx, r, a, b, c, imm) { ctx.call_parts(a, &Parts { r: &r, first: a + 1, count: b, lists: imm }, c) }
    fn lumen_d1_construct_list(ctx, r, a, b, c, imm) { ctx.construct_parts(a, &Parts { r: &r, first: a + 1, count: b, lists: imm }) }
    fn lumen_d1_initialize_list(ctx, r, a, b, c, imm) { ctx.initialize_list(a, &Parts { r: &r, first: a + 3, count: b, lists: imm }, c) }
    fn lumen_d1_expand(ctx, r, a, b, c, imm) {
        let list = match r.peek(b, |v| library::copies::copied(ctx, v)) {
            Some(copy) => copy?,
            None => ctx.new_list(abi::LIST, ctx.collect(&r.get(b))?)?,
        };
        r.set(a, list);
        Ok(())
    }
    fn lumen_d1_construct_enter(ctx, r, a, b, c, imm) {
        ctx.construct_enter(&r, a, b.saturating_sub(1), c)
    }
    fn lumen_d1_initialize_enter(ctx, r, a, b, c, imm) {
        ctx.initialize_enter(&r, a, b.saturating_sub(1), (c & 0xffff, c >> 16), imm)
    }
    fn lumen_d1_construct_leave(ctx, r, a, b, c, imm) {
        ctx.construct_leave(&r, a, imm)
    }
    fn lumen_d1_construct(ctx, r, a, b, c, imm) {
        let class = r.get(a);
        ctx.mark_site(a, 2);
        if let Some(made) = ctx.construct_known(&Parts::registers(&r, a + 1, b.saturating_sub(1)), &class) {
            r.set(a, made?);
            return Ok(());
        }
        if let Some(made) = ctx.construct_views(&class, || [1, 2, 3].map(|i| if i < b { r.get(a + i) } else { Value::NIL })) {
            r.set(a, made?);
            return Ok(());
        }
        let args = r.list(ctx, a + 1, b.saturating_sub(1))?;
        ctx.construct_pack(&class, args, None)?;
        ctx.deliver_pack(&r, a, 2);
        Ok(())
    }
    fn lumen_d1_runs(ctx, r, a, b, c, imm) {
        let same = r.peek(a, |v| v.with_function(|f| f.index == imm && f.unbound()));
        if same == Some(true) { Ok(()) } else { Err(crate::aot_abi::UNSUPPORTED) }
    }
    fn lumen_d1_return(ctx, r, a, b, c, imm) {
        let count = if b == 0 { imm.saturating_sub(a) } else { b - 1 };
        // The open values are in the pack already. One value alone returns as a fixed one does.
        if b == 0 && count == 0 {
            let mut open = ctx.take_pack();
            if open.len() != 1 { ctx.set_pack(open); return Ok(()); }
            let value = open.pop().unwrap_or(Value::NIL);
            ctx.set_pack(open);
            r.set(0, value);
            return Err(crate::aot_abi::RETURNED);
        }
        if b == 0 {
            let head = r.list(ctx, a, count)?;
            let mut open = ctx.take_pack();
            ctx.try_storage(|| open.try_reserve(head.len()).ok())?;
            open.splice(0..0, head);
            ctx.set_pack(open);
            Ok(())
        } else {
            // Nothing of the function runs after its return, so its registers give their values up.
            ctx.fill_pack(|pack| {
                ctx.try_storage(|| pack.try_reserve(count as usize).ok())?;
                pack.extend((0..count).map(|i| r.take(a + i)));
                Ok(())
            })
        }
    }
    fn lumen_d1_varargs(ctx, r, a, b, c, imm) {
        let total = ctx.vararg_count();
        if b == 0 {
            ctx.fill_pack(|pack| {
                ctx.try_storage(|| pack.try_reserve(total).ok())?;
                for i in 0..total { pack.push(ctx.vararg(i)); }
                Ok(())
            })
        } else {
            for i in 0..b - 1 {
                let v = if (i as usize) < total { ctx.vararg(i as usize) } else { Value::NIL };
                r.set(a + i, v);
            }
            Ok(())
        }
    }
    fn lumen_d1_arg_count(ctx, r, a, b, c, imm) {
        let given = ctx.state().activations.borrow().last().map_or(0, |a| a.given);
        r.set(a, Value::int(given as i64));
        Ok(())
    }
    fn lumen_d1_new_target(ctx, r, a, b, c, imm) {
        let target = ctx.state().activations.borrow().last().map_or(Value::NIL, |a| a.target.clone());
        r.set(a, target);
        Ok(())
    }
    fn lumen_d1_running(ctx, r, a, b, c, imm) {
        let function = ctx.state().activations.borrow().last().map(|a| a.function.clone());
        let Some(function) = function else { return ctx.raise(abi::MALFORMED) };
        r.set(a, function);
        Ok(())
    }
    fn lumen_d1_rest_list(ctx, r, a, b, c, imm) {
        let list = ctx.new_list_of(if imm == 0 { abi::LIST } else { abi::TUPLE }, (0..ctx.vararg_count()).map(|i| ctx.vararg(i)))?;
        r.set(a, list);
        Ok(())
    }
    fn lumen_d1_throw(ctx, r, a, b, c, imm) {
        let value = r.get(a);
        ctx.begin_trace(&value, imm & abi::THROW_KEEPS_FRAMES != 0);
        ctx.raise_value(value)
    }
    fn lumen_d1_catch(ctx, r, a, b, c, imm) {
        if b != 0 && ctx.pending.get() == abi::CANCELLED { return Err(EXCEPTION); }
        let v = ctx.caught()?;
        ctx.attach_trace(&v, true)?;
        r.set(a, v);
        Ok(())
    }
    fn lumen_d1_fail(ctx, r, a, b, c, imm) {
        ctx.raise(imm)
    }
    fn lumen_d1_unset(ctx, r, a, b, c, imm) {
        let name = ctx.display_plain(ctx.constant(imm), false)?;
        ctx.raise_with(abi::UNSET_NAME, abi::MSG_UNSET, vec![name])
    }
}

#[cfg(test)]
mod callback_tests {
    use super::*;
    use crate::managed::dynamic::image::tests::with_callback;

    unsafe extern "C" fn echo(ctx: *mut Context, base: *mut Word, _: u32) -> u32 {
        // SAFETY: with_callback supplies four registers in the active context.
        let (ctx, r) = unsafe { (&*ctx, Regs::new(base)) };
        let state = ctx.state();
        let given = if ctx.rules().has(Rules::CHECKED_ARITY) { 2 } else { 4 };
        let extra = if state.module.functions[0].flags & abi::VARARG != 0 { given - 2 } else { 0 };
        if !state.activations.borrow().last().is_some_and(|a| a.given == given && a.varargs == extra)
            || r.word(0) != Word::NIL || r.word(2) != Word::NIL { return INVALID; }
        r.set(0, r.take(1));
        if !ctx.rules().has(Rules::CHECKED_ARITY) && state.activations.borrow().len() > 1 {
            ctx.set_pack(vec![Value::int(-1)]);
        }
        crate::aot_abi::RETURNED
    }

    unsafe extern "C" fn packed(ctx: *mut Context, base: *mut Word, _: u32) -> u32 {
        // SAFETY: with_callback supplies four registers in the active context.
        let (ctx, r) = unsafe { (&*ctx, Regs::new(base)) };
        r.set(3, Value::int(42));
        match r.get(1).as_index() {
            Some(0) => ctx.set_pack(Vec::new()),
            Some(1) => ctx.set_pack(vec![Value::int(7)]),
            Some(2) => ctx.set_pack(vec![Value::int(8), Value::int(9)]),
            _ => return INVALID,
        }
        OK
    }

    unsafe extern "C" fn shown(ctx: *mut Context, base: *mut Word, _: u32) -> u32 {
        // SAFETY: with_callback supplies four registers in the active context.
        let (ctx, r) = unsafe { (&*ctx, Regs::new(base)) };
        let (given, extra) = ctx.state().activations.borrow().last().map(|a| (a.given, a.varargs)).unwrap();
        let mut seen = i64::from(given);
        // SAFETY: the arguments that no parameter takes lie below the registers.
        let more = (0..extra as usize).map(|i| unsafe { *base.sub(extra as usize - i) });
        for word in [r.word(0), r.word(1)].into_iter().chain(more) { seen = seen * 10 + if word.tag == abi::INT { word.bits as i64 } else { 9 }; }
        r.set(0, Value::int(seen));
        crate::aot_abi::RETURNED
    }

    #[test]
    fn a_method_of_the_library_takes_what_it_is_called_on_or_what_that_stands_for() {
        use crate::managed::dynamic::image::tests::with_names;
        with_names(Rules::OBJECT_PRIMITIVES.with(Rules::PROTOTYPE_FIELD), &[], |ctx| {
            let method = |id: Intrinsic| Value::native_method(id as u32);
            let object = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let wrapper = ctx.new_table(Table::wrapper(object.clone(), Value::int(7))).unwrap();
            let received = |id: Intrinsic, on: &Value| ctx.receiver_for(&method(id), on.clone());
            assert!(received(Intrinsic::ListPush, &object).unwrap().unwrap().same(&object));
            for id in [Intrinsic::ListPush, Intrinsic::ToText] {
                assert_eq!(received(id, &wrapper).unwrap().unwrap().as_index(), Some(7));
                assert_eq!(received(id, &Value::int(3)).unwrap().unwrap().as_index(), Some(3));
                for none in [Value::NIL, Value::NULL] {
                    assert_eq!(received(id, &none).err(), Some(EXCEPTION));
                    assert_eq!(ctx.pending.take(), TYPE);
                }
            }
            // The object would be asked for this very method.
            assert_eq!(received(Intrinsic::ToText, &object).err(), Some(EXCEPTION));
            assert_eq!(ctx.pending.take(), TYPE);
            assert!(ctx.receiver_for(&Value::plain(Word::native(Intrinsic::ToText as u32)), object.clone()).unwrap().is_none());
        });
        with_names(Rules::PROTOTYPE_FIELD, &[], |ctx| {
            let object = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            assert!(ctx.receiver_for(&Value::native_method(Intrinsic::ToText as u32), object.clone()).unwrap().unwrap().same(&object));
        });
    }

    #[test]
    fn a_bound_function_runs_on_what_is_bound_and_then_what_is_given() {
        for flags in [0, abi::METHOD_BODY, abi::VARARG, abi::METHOD_BODY | abi::VARARG, abi::MARKS_MISSING] {
            with_callback(Rules::default(), flags, shown, |ctx, f| {
                for (held, given) in (0..3).flat_map(|held| (0..3).map(move |given| (held, given))) {
                    let numbers = |from: i64, count: i64| (from..from + count).map(Value::int);
                    let bind: Vec<Value> = [f.clone(), Value::int(1)].into_iter().chain(numbers(2, held)).collect();
                    let bound = ctx.intrinsic(Intrinsic::BindReceiver, bind).unwrap();
                    let args: Vec<Value> = numbers(5, given).collect();
                    let direct = ctx.direct_callback(&bound, &args);
                    let params = held + given + i64::from(flags & abi::METHOD_BODY != 0);
                    assert_eq!(direct.is_some(), flags & abi::MARKS_MISSING == 0 || params >= 2, "{flags} {held} {given}");
                    let general = ctx.call_value(&bound, args.clone()).unwrap();
                    if let Some(direct) = direct { assert_eq!(direct.unwrap().word(), general.word(), "{flags} {held} {given}"); }
                    assert!(ctx.state().activations.borrow().is_empty() && ctx.state().top() == 0);
                    let twice = ctx.intrinsic(Intrinsic::BindReceiver, vec![bound.clone(), Value::int(8), Value::int(7)]).unwrap();
                    assert!(ctx.direct_callback(&twice, &args).is_none());
                    assert!(ctx.direct_callback(&bound, &[Value::HOLE]).is_none());
                }
            });
        }
    }

    fn cleared(ctx: &Context, start: usize, extra: usize) {
        assert_eq!(ctx.state().top(), start);
        for cell in &ctx.state().stack[start..start + extra + 4 + SCRATCH] {
            // SAFETY: the callee has returned and these cells are above the stack top.
            assert!(unsafe { &*cell.get() }.is_nil());
        }
    }

    #[test]
    fn callback_direct_keeps_caller_site_and_releases_varargs() {
        for flags in [abi::METHOD_BODY, abi::METHOD_BODY | abi::VARARG] {
            with_callback(Rules::default(), flags, echo, |ctx, f| {
                ctx.push_activation(f.clone(), vec![Value::NIL, Value::int(1)]).unwrap();
                let state = ctx.state();
                state.activations.borrow_mut().last_mut().unwrap().site = [2, 3];
                let top = state.top();
                let item = ctx.new_text("callback text").unwrap();
                let args = [item.clone(), Value::int(42), f.clone()];
                let slow = ctx.call_free(&f, args.to_vec()).unwrap();
                let fast = ctx.direct_callback(&f, &args).unwrap().unwrap();
                assert!(slow.same(&item) && fast.same(&item));
                assert!(state.pack.borrow().is_empty());
                assert_eq!(state.activations.borrow().len(), 1);
                assert_eq!(state.activations.borrow().last().unwrap().site, [2, 3]);
                cleared(ctx, top, if flags & abi::VARARG != 0 { 2 } else { 0 });
                ctx.pop_activation();
            });
        }
    }

    #[test]
    fn callback_direct_guards_and_checked_argument_prefix() {
        with_callback(Rules::CHECKED_ARITY, abi::METHOD_BODY, echo, |ctx, f| {
            let args = [Value::int(13), Value::int(7), Value::int(42)];
            let state = ctx.state();
            ctx.set_pack(vec![Value::int(45)]);
            assert!(ctx.direct_callback(&f, &[]).is_none());
            assert!(ctx.direct_callback(&f, &args).is_none());
            assert!(ctx.direct_callback(&f, &[Value::HOLE]).is_none());
            state.constructing.set(true);
            assert!(ctx.direct_callback(&f, &args[..1]).is_none());
            state.constructing.set(false);
            state.named.replace(Value::int(2));
            assert!(ctx.direct_callback(&f, &args[..1]).is_none());
            assert_eq!(state.named.take().word(), Word::int(2));
            assert_eq!(state.pack.borrow()[0].word(), Word::int(45));
            assert_eq!(library::call_with(ctx, &f, &args).unwrap().word(), Word::int(13));
            f.change_function(|g| g.defaults.push(Value::int(5))).unwrap();
            assert!(ctx.direct_callback(&f, &args[..1]).is_none());
            f.change_function(|g| { g.defaults.clear(); g.receiver = Value::int(3); }).unwrap();
            assert!(ctx.direct_callback(&f, &args[..1]).is_none());
            assert_eq!(state.top(), 0);
        });
    }

    #[test]
    fn callee_records_accept_what_a_direct_entry_copies_as_it_is() {
        for rules in [Rules::default(), Rules::CHECKED_ARITY] {
            for flags in [0, abi::METHOD_BODY, abi::MARKS_MISSING, abi::VARARG, abi::ASYNC_BODY, abi::COLLECT_NAMED] {
                with_callback(rules, flags, echo, |ctx, f| {
                    let module = &ctx.state().module;
                    let record = module.callee(&module.functions[0], echo);
                    for count in 0..5u32 {
                        for has_receiver in [false, true] {
                            let given = count + if has_receiver { record.passes } else { 0 };
                            let accepts = given.wrapping_sub(record.least) <= record.span;
                            let entry = ctx.direct_entry(&f, Some(1), count, has_receiver)
                                .filter(|e| e.extra == 0 && e.bound == e.given);
                            assert_eq!(accepts, entry.is_some(), "{flags:#x} {count} {has_receiver}");
                            let Some(e) = entry else { continue };
                            assert_eq!((record.body, record.size), (e.body as usize as u64, e.size as u32));
                            assert_eq!(given as usize, e.given);
                        }
                    }
                });
            }
        }
    }

    #[test]
    fn callee_records_stay_where_compiled_code_reads_them() {
        with_callback(Rules::default(), 0, echo, |ctx, _| {
            let state = ctx.state();
            let record = state.module.callee(&state.module.functions[0], echo);
            assert!(state.activations.set_callee(3, 1, record));
            // SAFETY: the table has three records and no compiled code runs.
            let at = |i: usize| unsafe { *((*state.activations.header()).callees as usize as *const abi::Callee).add(i) };
            assert_eq!([at(0), at(1), at(2)], [abi::Callee::NONE, record, abi::Callee::NONE]);
            assert!(!state.activations.set_callee(3, 3, record));
        });
    }

    #[test]
    fn callback_direct_identity_changes_with_binding_or_defaults() {
        with_callback(Rules::default(), 0, echo, |_, f| {
            let marker = || f.with_function(|g| g.captures.length).unwrap();
            let id = f.with_function(|g| abi::closure_marker(g.index, g.upvalues.len() as u16)).unwrap();
            assert_eq!(marker(), id);
            f.change_function(|g| g.receiver = Value::NIL).unwrap();
            assert_eq!(marker(), 0);
            f.change_function(|g| { g.receiver = Value::HOLE; g.arguments.push(Value::int(2)); }).unwrap();
            assert_eq!(marker(), 0);
            f.change_function(|g| { g.arguments.clear(); g.trailing.push(Value::int(3)); }).unwrap();
            assert_eq!(marker(), 0);
            f.change_function(|g| { g.trailing.clear(); g.target = Value::int(4); }).unwrap();
            assert_eq!(marker(), 0);
            f.change_function(|g| { g.target = Value::NIL; g.defaults.push(Value::int(5)); }).unwrap();
            assert_eq!(marker(), 0);
            f.change_function(|g| { g.defaults.clear(); g.fields = Value::int(8); }).unwrap();
            assert_eq!(marker(), id);
        });
    }

    #[test]
    fn callback_direct_preserves_pack_and_error_exits() {
        with_callback(Rules::default(), 0, packed, |ctx, f| {
            let item = ctx.new_text("retained argument").unwrap();
            for (count, expected) in [(0, Word::NIL), (1, Word::int(7)), (2, Word::int(8))] {
                let first = ctx.direct_callback(&f, &[item.clone(), Value::int(count)]).unwrap().unwrap();
                assert_eq!(first.word(), expected);
                assert!(ctx.state().pack.borrow().is_empty());
                if count == 1 { assert!(ctx.state().pack.borrow().capacity() >= 1); }
                cleared(ctx, 0, 0);
            }
            assert_eq!(ctx.direct_callback(&f, &[item, Value::int(-1)]).unwrap().err(), Some(INVALID));
            cleared(ctx, 0, 0);
        });
    }

    #[test]
    fn repeated_calls_give_a_method_its_receiver_and_leave_nothing() {
        unsafe extern "C" fn first(_: *mut Context, base: *mut Word, _: u32) -> u32 {
            // SAFETY: with_callback supplies four registers in the active context.
            let r = unsafe { Regs::new(base) };
            r.set(1, Value::NIL);
            crate::aot_abi::RETURNED
        }
        with_callback(Rules::default(), abi::METHOD_BODY, first, |ctx, f| {
            let this = ctx.new_text("a longer receiver").unwrap();
            for receiver in [this.clone(), Value::NIL] {
                let done = ctx.repeated(&f, &receiver, 1, |calls| {
                    for i in 0..3 { assert!(calls.call(&[&Value::int(i)])?.same(&receiver)); }
                    Ok(())
                });
                assert_eq!(done, Some(Ok(())));
                cleared(ctx, 0, 1);
            }
        });
        with_callback(Rules::default(), 0, echo, |ctx, f| {
            f.change_function(|g| g.receiver = Value::NIL).unwrap();
            assert!(ctx.repeated(&f, &Value::NIL, 1, |_| Ok(())).is_none());
        });
    }

    #[test]
    fn an_initializer_of_the_class_itself_is_entered_on_an_object() {
        use crate::managed::dynamic::image::tests::with_named_callback;
        for flags in [abi::METHOD_BODY, abi::METHOD_BODY | abi::VARARG, 0] {
            with_named_callback(Rules::default(), flags, &["start"], echo, |ctx, f| {
                let class = ctx.new_table(Table::new(abi::CLASS)).unwrap();
                let object = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
                let owners = || object.payload().unwrap().strong();
                let before = owners();
                let mut cells = [object.clone(), Value::int(23), object.clone(), class.clone(), Value::NIL];
                // SAFETY: all five registers live across the calls.
                let r = unsafe { Regs::new(cells.as_mut_ptr().cast()) };
                let enter = |count| ctx.initialize_enter(&r, 0, count, (3, 4), 0);
                assert_eq!(enter(1), Err(crate::aot_abi::UNSUPPORTED), "a class without one");
                ctx.raw_set(&class, ctx.constant(0).clone(), f).unwrap();
                if flags & abi::VARARG == 0 {
                    assert_eq!(enter(2), Err(crate::aot_abi::UNSUPPORTED), "more than it takes");
                } else {
                    enter(2).unwrap();
                    let (base, extra, given) = ctx.state().activations.borrow().last().map(|a| (a.base, a.varargs, a.given)).unwrap();
                    assert_eq!((base, extra, given), (1, 1, 3));
                    // SAFETY: the registers of the activation that was pushed, after the argument that is left over.
                    let own = unsafe { Regs::new(ctx.base_pointer(0)) };
                    assert!(own.get(0).same(&object) && own.get(1).same(&object));
                    assert_eq!(own.word(2), Word::int(23));
                    own.set(2, Value::NIL);
                    let held = owners();
                    ctx.construct_leave(&r, 0, crate::aot_abi::RETURNED).unwrap();
                    assert_eq!(held - owners(), 2);
                }
                if flags == 0 {
                    assert_eq!(enter(1), Err(crate::aot_abi::UNSUPPORTED), "it takes no object");
                } else {
                    enter(1).unwrap();
                    assert_eq!(ctx.state().activations.borrow().len(), 1);
                    // SAFETY: the registers of the activation that was pushed.
                    let own = unsafe { Regs::new(ctx.base_pointer(0)) };
                    assert!(own.get(0).same(&object));
                    assert_eq!(own.word(1), Word::int(23));
                    own.set(1, Value::NIL);
                    ctx.construct_leave(&r, 0, crate::aot_abi::RETURNED).unwrap();
                }
                assert!(r.get(0).same(&object));
                assert_eq!(ctx.state().activations.borrow().len(), 0);
                cleared(ctx, 0, 0);
                r.set(0, Value::NIL);
                r.set(2, Value::NIL);
                assert_eq!(owners(), before);
            });
        }
    }

    #[test]
    fn an_initializer_is_kept_for_compiled_code_whatever_number_of_arguments_it_got() {
        use crate::managed::dynamic::image::tests::with_named_callback;
        unsafe extern "C" fn nothing(_: *mut Context, _: *mut Word, _: u32) -> u32 { crate::aot_abi::RETURNED }
        for (flags, count, kept) in [
            (abi::METHOD_BODY, 1, true), (abi::METHOD_BODY, 2, true), (abi::METHOD_BODY | abi::VARARG, 2, true), (0, 1, false),
        ] {
            with_named_callback(Rules::default(), flags, &["start"], nothing, |ctx, f| {
                let class = ctx.new_table(Table::new(abi::CLASS)).unwrap();
                let object = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
                ctx.raw_set(&class, ctx.constant(0).clone(), f).unwrap();
                let mut cells = [object.clone(), class.clone(), class.clone(), Value::int(23), Value::int(24)];
                // SAFETY: all five registers live across the calls.
                let r = unsafe { Regs::new(cells.as_mut_ptr().cast()) };
                ctx.initialize_list(0, &Parts::registers(&r, 3, count), 0).unwrap();
                assert!(r.get(0).same(&object));
                assert!(r.get(1).same(&Value::bool(kept)));
                assert_eq!(ctx.t_keeps_own(&class, 0), kept, "{flags} {count}");
            });
        }
    }

    #[test]
    fn collecting_inside_a_call_keeps_a_detached_owner_until_exception_transfer() {
        unsafe extern "C" fn body(raw: *mut Context, base: *mut Word, _: u32) -> u32 {
            // SAFETY: the callback owns this activation until it returns.
            let (ctx, r) = unsafe { (&*raw, Regs::new(base)) };
            let held = r.take(0);
            let status = ctx.poll();
            if status != OK { return status; }
            r.set(3, held.clone());
            ctx.raise_value::<()>(held).unwrap_err()
        }

        with_callback(Rules::default(), 0, body, |ctx, f| {
            let item = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let key = Value::int(1);
            ctx.raw_set(&item, key.clone(), item.clone()).unwrap();
            let old = item.word();
            let live = ctx.heap.live_objects();
            let orphan = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            ctx.raw_set(&orphan, key.clone(), orphan.clone()).unwrap();
            drop(orphan);
            assert_eq!(ctx.run_function(f.clone(), vec![item]).err(), Some(EXCEPTION));
            assert_eq!(ctx.pending.replace(0), abi::THROWN_VALUE);
            cleared(ctx, 0, 0);
            assert_eq!(ctx.heap.live_objects(), live);
            let caught = ctx.take_raised();
            assert_eq!(caught.word(), old);
            assert_eq!(caught.payload().unwrap().strong(), 2);
            assert!(ctx.raw_get(&caught, &key).unwrap().unwrap().same(&caught));
            drop(caught);
            assert_eq!(ctx.poll(), OK);
            assert_eq!(ctx.heap.live_objects(), live - 1);
        });
    }

    #[test]
    fn recursion_to_the_stack_limit_unwinds_all_owned_arguments() {
        unsafe extern "C" fn again(raw: *mut Context, base: *mut Word, _: u32) -> u32 {
            // SAFETY: the callback is active and both arguments are present.
            let (ctx, r) = unsafe { (&*raw, Regs::new(base)) };
            let held = r.take(1);
            r.set(2, held.clone());
            ctx.run_function(r.get(0), vec![r.get(0), held]).err().unwrap_or(INVALID)
        }

        with_callback(Rules::default(), 0, again, |ctx, f| {
            let item = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let owners = item.payload().unwrap().strong();
            let stack = ctx.native_stack.replace(NativeStack::here(48 * 1024));
            let result = ctx.run_function(f.clone(), vec![f.clone(), item.clone()]);
            ctx.native_stack.set(stack);
            assert_eq!(result, Err(EXCEPTION));
            assert_eq!(ctx.pending.replace(0), abi::STACK_LIMIT);
            assert_eq!(ctx.depth.get(), 0);
            assert_eq!(ctx.state().activations.borrow().len(), 0);
            assert_eq!(item.payload().unwrap().strong(), owners);
            cleared(ctx, 0, 0);
        });
    }

    #[test]
    fn callback_direct_shares_register_call_teardown() {
        with_callback(Rules::default(), abi::METHOD_BODY, echo, |ctx, f| {
            let mut cells = [Value::NIL, f, Value::int(23), Value::int(42), Value::int(7)];
            // SAFETY: all five caller slots live across the register calls.
            let r = unsafe { Regs::new(cells.as_mut_ptr().cast()) };
            let c = abi::RECEIVER | 2;
            assert!(ctx.call_cached(&r, 1, 3, c, 0).is_none());
            ctx.call_cached(&r, 1, 3, c, 0).unwrap().unwrap();
            assert_eq!(r.word(1), Word::int(23));
            assert_eq!(r.word(2), Word::int(23));
            cleared(ctx, 0, 0);
        });
    }
}

#[cfg(test)]
mod numeric_tests {
    use super::*;
    use crate::managed::dynamic::image::tests::with_names;
    use Intrinsic as I;

    fn with_regs(rules: Rules, test: impl FnOnce(&Context, &Regs)) {
        with_names(rules, &[], |ctx| {
            let mut frame = [Value::NIL, Value::NIL, Value::NIL, Value::NIL];
            // SAFETY: this test owns all four register slots for the full call.
            let r = unsafe { Regs::new(frame.as_mut_ptr().cast()) };
            test(ctx, &r);
        });
    }

    #[test]
    fn register_conversion_revalidates_epochs_without_exhausting_identities() {
        use crate::managed::dynamic::image::tests::with_hooks;
        let rules = Rules::COERCES_TO_NUMBER.with(Rules::PROTOTYPE_FIELD);
        with_hooks(rules, &["call"], &[], &[(Hook::Call, 0)], |ctx| {
            let f = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let key = ctx.constant(0).clone();
            let native = |i: I| Value::plain(Word::native(i as u32));
            ctx.raw_set(&f, key.clone(), native(I::NumberOf)).unwrap();
            let mut frame = [f.clone(), Value::NIL];
            // SAFETY: this test owns both registers throughout the call.
            let r = unsafe { Regs::new(frame.as_mut_ptr().cast()) };
            let record = || {
                // SAFETY: no compiled code or service writes during inspection.
                unsafe { (&*ctx.state().activations.sites.get())[0] }
            };
            for _ in 0..10 {
                table::changed();
                assert!(ctx.call_cached(&r, 0, 1, 2, 0).is_none());
                let site = record();
                assert_eq!((site.body, site.spare), (f.word().bits, I::NumberOf as u32));
                assert_eq!(site.size, table::changes());
                assert_eq!(ctx.state().calls.borrow()[0].learned, 1);
            }
            ctx.raw_set(&f, key.clone(), native(I::Throw)).unwrap();
            assert!(ctx.call_cached(&r, 0, 1, 2, 0).is_none());
            assert_eq!(record().body, 0);
            ctx.raw_set(&f, key, native(I::ToNumber)).unwrap();
            assert!(ctx.call_cached(&r, 0, 1, 2, 0).is_none());
            assert_eq!(record().spare, I::ToNumber as u32);
            r.set(0, Value::NIL);
            assert!(ctx.call_cached(&r, 0, 1, 2, 0).is_none());
            assert_eq!(ctx.state().calls.borrow()[0].learned, 2);
            assert_eq!(record().body, 0);
        });
    }

    #[test]
    fn register_push_reloads_length_and_preserves_element_identity() {
        with_regs(Rules::DOUBLE_NUMBERS, |ctx, r| {
            let list = ctx.new_list(abi::LIST, vec![]).unwrap();
            let record = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            r.set(0, list.clone());
            r.set(1, record.clone());
            for n in 1..=40 {
                let value = ctx.quick_intrinsic(I::ListPush, r, &[0, 1], None).unwrap().unwrap();
                assert_eq!(value.word(), Word::num(f64::from(n)));
                assert!(ctx.get(&list, &Value::int(i64::from(n) - 1)).unwrap().same(&record));
                assert_eq!(ctx.length(&list).unwrap(), n as usize);
            }
            assert!(list.read_table(|t| t.items.iter().all(|v| v.same(&record))).unwrap());
            list.with_table(|t| t.flags |= table::WATCHED);
            let before = table::changes();
            assert_eq!(ctx.quick_intrinsic(I::ListPush, r, &[0, 1], None).unwrap().unwrap().as_index(), Some(41));
            assert_ne!(before, table::changes());
            assert_eq!(ctx.length(&list).unwrap(), 41);
            r.set(0, record);
            assert!(ctx.quick_intrinsic(I::ListPush, r, &[0, 1], None).is_none());
        });
    }

    #[test]
    fn register_map_read_borrows_inputs_and_keeps_only_the_selected_result() {
        with_regs(Rules(0), |ctx, r| {
            let map = ctx.new_table(Table::new(abi::MAP)).unwrap();
            let key = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let value = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            ctx.set(&map, key.clone(), value.clone()).unwrap();
            r.set(0, map.clone());
            r.set(1, key.clone());
            r.set(2, Value::int(901));
            let hit = ctx.quick_intrinsic(I::MapGet, r, &[0, 1], None).unwrap().unwrap();
            assert!(hit.same(&value));
            ctx.set(&map, key.clone(), Value::int(7)).unwrap();
            let get = || ctx.quick_intrinsic(I::MapGetOr, r, &[0, 1, 2], None).unwrap().unwrap();
            assert_eq!(get().word(), Word::int(7));
            ctx.remove(&map, &key).unwrap();
            assert_eq!(get().word(), Word::int(901));
            assert!(r.get(0).same(&map) && r.get(1).same(&key) && hit.same(&value));
            ctx.set(&map, map.clone(), Value::int(5)).unwrap();
            assert_eq!(ctx.quick_intrinsic(I::MapGet, r, &[0, 0], None).unwrap().unwrap().word(), Word::int(5));
            ctx.remove(&map, &map).unwrap();
        });
    }

    #[cfg(feature = "aot-bind")]
    #[test]
    fn register_bound_args_survive_reentry_and_keep_only_the_requested_range() {
        with_names(Rules(0), &[], |ctx| {
            let value = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let mut frame: [Value; QUICK_ARGS + 1] = core::array::from_fn(|_| Value::NIL);
            // SAFETY: this test owns the full frame up to the inline limit.
            let r = unsafe { Regs::new(frame.as_mut_ptr().cast()) };
            for count in 0..=QUICK_ARGS {
                r.set(0, Value::int(42));
                for i in 1..=count { r.set(i as u32, if i == 1 { value.clone() } else { Value::int(i as i64) }); }
                let length = with_quick_args(count, |i| r.get(1 + i as u32), |args| {
                    for i in 1..=count { r.set(i as u32, Value::NIL); }
                    if count != 0 { assert!(args[0].same(&value)); }
                    for (i, v) in args.iter().enumerate().skip(1) { assert_eq!(v.as_index(), Some(i as i64 + 1)); }
                    args.len()
                });
                assert_eq!(length, count);
                assert_eq!(r.word(0), Word::int(42));
            }
        });
    }

    #[test]
    fn register_math_matches_the_tagged_library_results() {
        with_regs(Rules(0), |ctx, r| {
            let check = |id, args: &[Word]| {
                for (i, &v) in args.iter().enumerate() { r.set(i as u32, Value::plain(v)); }
                let at = &[0, 1, 2][..args.len()];
                let expected = ctx.intrinsic(id, at.iter().map(|&i| r.get(i)).collect()).unwrap();
                let got = ctx.quick_intrinsic(id, r, at, None).unwrap().unwrap();
                assert_eq!(got.word(), expected.word());
            };
            for n in [-0.0, 1.25, f64::INFINITY, f64::from_bits(0x7ff8_0000_0000_0001)] {
                for id in [I::Sin, I::Cos, I::Round, I::Tanh, I::Sqrt, I::IsInteger] {
                    check(id, &[Word::num(n)]);
                }
                check(I::Min, &[Word::num(0.0), Word::num(n)]);
                check(I::MultiplyInt32, &[Word::num(n), Word::int32(-7)]);
            }
            check(I::Abs, &[Word::int32(-2)]);
            check(I::Hypot, &[Word::float32(-3.0), Word::int(4), Word::num(12.0)]);
            check(I::ToFloat32, &[Word::num(-0.0)]);
            check(I::Max, &[Word::int32(2), Word::int(2), Word::float32(2.0)]);
            check(I::Min, &[Word::int(9_007_199_254_740_993), Word::int(9_007_199_254_740_992)]);
        });
    }

    #[test]
    fn text_unit_calls_match_library_indices_tags_and_pack() {
        use crate::aot_abi::{BYTES, CODE_POINTS, FROM_END, ONE_BASED, UTF16, ZERO_BASED};
        for (policy, mode, index) in [
            (ZERO_BASED, UTF16, Word::num(-0.0)),
            (ZERO_BASED, UTF16, Word::num(2.0)),
            (ONE_BASED, CODE_POINTS, Word::int(1)),
            (FROM_END, BYTES, Word::int32(-1)),
        ] {
            let rules = Rules::new(policy, mode, abi::NumberFormat::Shortest).with(Rules::DOUBLE_NUMBERS);
            with_regs(rules, |ctx, r| {
                for s in ["aZ\0", "abcdefghij", "café"] {
                    r.set(0, ctx.new_text(s).unwrap());
                    r.set(1, Value::native_method(I::TextUnitAt as u32));
                    r.set(2, Value::plain(index));
                    let expected = ctx.intrinsic(I::TextUnitAt, vec![r.get(0), r.get(2)]).unwrap().word();
                    if mode != BYTES && !s.is_ascii() {
                        assert!(ctx.quick_intrinsic(I::TextUnitAt, r, &[0, 2], Some((1, 2))).is_none());
                        continue;
                    }
                    let value = ctx.quick_intrinsic(I::TextUnitAt, r, &[0, 2], Some((1, 2))).unwrap().unwrap();
                    assert_eq!(value.word(), expected);
                    ctx.set_pack(vec![Value::int(42)]);
                    ctx.state().spread.set(true);
                    ctx.state().native.set(I::Cos as u32);
                    let receiver = r.word(0);
                    ctx.call_any(r, 1, 2, abi::RECEIVER | 2, 0).unwrap();
                    assert_eq!(r.word(1), expected);
                    assert_eq!(r.word(0), receiver);
                    assert_eq!(r.word(2), index);
                    assert!(ctx.state().pack.borrow().is_empty());
                    assert!(!ctx.state().spread.get());
                    assert_eq!(ctx.state().native.get(), I::TextUnitAt as u32);
                }
            });
        }
    }

    #[test]
    fn surplus_identity_does_not_authorize_an_ordinary_frame_copy() {
        unsafe extern "C" fn body(_: *mut Context, _: *mut Word, _: u32) -> u32 { 0 }
        let base = Entry { body, info: 9, size: 12, params: 1, given: 1, bound: 1, extra: 0, first: 3, passes: true };
        let bits = 0x1234_5678;
        assert_eq!(base.site(bits).function, bits);
        for entry in [Entry { given: 2, ..base }, Entry { given: 2, bound: 2, extra: 1, ..base }] {
            let site = entry.site(bits);
            assert_ne!(site.function, bits);
            assert_eq!(site.function & !abi::Site::IDENTITY_ONLY, bits);
            assert_eq!((site.info, site.passes), (9, 1));
        }
    }

    #[test]
    fn text_unit_single_result_and_range_follow_module_rules() {
        use crate::aot_abi::{UTF16, ZERO_BASED};
        let common = Rules::new(ZERO_BASED, UTF16, abi::NumberFormat::Shortest);
        let single = common.with(Rules::DOUBLE_NUMBERS).with(Rules::SINGLE_TEXT_UNIT);
        for rules in [common, single] {
            with_regs(rules, |ctx, _| {
                let read = |i| ctx.dispatch(I::TextUnitAt, vec![
                    ctx.new_text("abc").unwrap(), Value::num(i), Value::int(2),
                ]).unwrap().word();
                if rules.has(Rules::SINGLE_TEXT_UNIT) {
                    assert_eq!(read(1.0), Word::num(98.0));
                    assert!(!ctx.state().spread.get());
                    assert!(ctx.state().pack.borrow().is_empty());
                    let miss = read(3.0);
                    assert_eq!(miss.tag, abi::NUM);
                    assert!(f64::from_bits(miss.bits).is_nan());
                } else {
                    assert_eq!(read(1.0), Word::int(98));
                    assert!(ctx.state().spread.get());
                    let both: Vec<_> = ctx.state().pack.borrow().iter().map(Value::word).collect();
                    assert_eq!(both, [Word::int(98), Word::int(99)]);
                    // A single-result intrinsic drains the same range.
                    let first = ctx.intrinsic(I::TextUnitAt, vec![
                        ctx.new_text("abc").unwrap(), Value::num(1.0), Value::int(2),
                    ]).unwrap();
                    assert_eq!(first.word(), Word::int(98));
                    assert!(ctx.state().pack.borrow().is_empty());
                    assert!(!ctx.state().spread.get());
                    let miss = ctx.intrinsic(I::TextUnitAt,
                        vec![ctx.new_text("abc").unwrap(), Value::int(3)]).unwrap();
                    assert!(miss.is_nil());
                }
            });
        }
    }

    #[test]
    fn text_unit_misses_preserve_state_and_general_dispatch() {
        use crate::aot_abi::{BYTES, UTF16, ZERO_BASED};
        let rules = Rules::new(ZERO_BASED, UTF16, abi::NumberFormat::Shortest).with(Rules::COERCES_TO_NUMBER);
        with_regs(rules, |ctx, r| {
            let miss = |at: &[u32], site| assert!(ctx.quick_intrinsic(I::TextUnitAt, r, at, site).is_none());
            let method = Value::native_method(I::TextUnitAt as u32);
            let site = Some((1, 2));
            ctx.set_pack(vec![Value::int(42)]);
            ctx.state().spread.set(true);
            ctx.state().native.set(I::Cos as u32);
            r.set(0, ctx.new_text("abc").unwrap());
            r.set(2, Value::int(1));
            for other in [Value::plain(Word::native(I::TextUnitAt as u32)), Value::native_method(I::Length as u32)] {
                r.set(1, other);
                miss(&[0, 2], site);
            }
            r.set(1, method.clone());
            for other in [None, Some((1, 0)), Some((1, 1)), Some((1, 3))] { miss(&[0, 2], other); }
            for at in [&[0][..], &[0, 2, 3], &[2, 3], &[0, 3]] { miss(at, site); }
            for i in [Value::int(3), Value::int(-1), Value::num(1.5), Value::num(f64::NAN), Value::NIL, Value::bool(true)] {
                r.set(2, i);
                miss(&[0, 2], site);
            }
            r.set(2, Value::int(1));
            let part = ctx.new_text(&"xy".repeat(80)).unwrap();
            let lazy = ctx.concat(&[part.clone(), part]).unwrap();
            assert_eq!(lazy.with_text(|t| t.buffer.is_cons()), Some(true));
            let symbol = text::to_symbol(ctx, &[ctx.new_text("ab").unwrap()]).unwrap();
            for v in [Value::int(12), Value::short(BYTES, b"abc").unwrap(), ctx.new_text("éa").unwrap(),
                symbol, lazy, ctx.new_text("a😀abcdefgh").unwrap()] {
                r.set(0, v);
                miss(&[0, 2], site);
            }
            assert_eq!(ctx.state().pack.borrow()[0].word(), Word::int(42));
            assert!(ctx.state().spread.get());
            assert_eq!(ctx.state().native.get(), I::Cos as u32);
            ctx.call_any(r, 1, 2, abi::RECEIVER | 2, 0).unwrap();
            assert_eq!(r.word(1), Word::int(0xd83d));
            r.set(0, ctx.new_text("abc").unwrap());
            r.set(1, method);
            r.set(2, Value::num(1.5));
            ctx.call_any(r, 1, 2, abi::RECEIVER | 2, 0).unwrap();
            assert_eq!(r.word(1), Word::int(98));
        });
    }

    #[test]
    fn numeric_misses_leave_coercions_and_iterables_to_the_library() {
        with_regs(Rules::COERCES_TO_NUMBER.with(Rules::TEXT_TO_NUMBER), |ctx, r| {
            r.set(1, Value::int(1));
            ctx.state().spread.set(true);
            ctx.state().native.set(I::Cos as u32);
            for v in [Value::NIL, Value::HOLE, Value::NULL, Value::bool(true), Value::short(0, b"0").unwrap()] {
                r.set(2, v);
                assert!(ctx.quick_intrinsic(I::Min, r, &[1, 2], None).is_none());
            }
            assert!(ctx.quick_intrinsic(I::Sin, r, &[], None).is_none());
            assert!(ctx.quick_intrinsic(I::Sin, r, &[1, 1], None).is_none());
            assert!(ctx.quick_intrinsic(I::Pow, r, &[1], None).is_none());
            assert!(ctx.quick_intrinsic(I::Modf, r, &[1], None).is_none());
            assert!(ctx.state().spread.get());
            assert_eq!(ctx.state().native.get(), I::Cos as u32);
            r.set(1, Value::plain(Word::native(I::Sin as u32)));
            ctx.call_any(r, 1, 2, 2, 0).unwrap();
            assert_eq!(r.word(1), Word::num(0.0));
            r.set(2, ctx.new_list(abi::LIST, vec![Value::int(4), Value::int(1)]).unwrap());
            assert!(ctx.quick_intrinsic(I::Min, r, &[2], None).is_none());
            assert_eq!(ctx.intrinsic(I::Min, vec![r.get(2)]).unwrap().word(), Word::int(1));
        });
    }

    #[test]
    fn numeric_calls_preserve_pack_receiver_and_domain_rules() {
        with_regs(Rules::INTEGRAL_ROUNDING.with(Rules::MATH_DOMAIN_ERRORS), |ctx, r| {
            ctx.set_pack(vec![Value::int(42)]);
            r.set(0, Value::num(-1.25));
            for want in [0, 1] {
                assert!(ctx.quick_intrinsic(I::Floor, r, &[0], Some((1, want))).is_none());
            }
            let floor = ctx.quick_intrinsic(I::Floor, r, &[0], None).unwrap().unwrap();
            assert_eq!(floor.word(), Word::int(-2));
            assert_eq!(ctx.state().pack.borrow()[0].word(), Word::int(42));
            let mut method = Word::native(I::Min as u32);
            method.bits |= abi::NATIVE_METHOD;
            r.set(1, Value::plain(method));
            r.set(2, Value::int(5));
            ctx.call_any(r, 1, 2, abi::RECEIVER | 2, 0).unwrap();
            assert_eq!(r.word(1), Word::num(-1.25));
            assert_eq!(r.word(0), Word::num(-1.25));
            assert_eq!(r.word(2), Word::int(5));
            assert!(ctx.state().pack.borrow().is_empty());
            assert_eq!(ctx.state().native.get(), I::Min as u32);

            ctx.set_pack(vec![Value::int(9)]);
            r.set(1, Value::plain(Word::native(I::Sqrt as u32)));
            r.set(2, Value::int(-1));
            assert_eq!(ctx.call_any(r, 1, 2, 2, 0), Err(EXCEPTION));
            assert_eq!(ctx.pending.get(), abi::DOMAIN);
            assert_eq!(ctx.state().pack.borrow()[0].word(), Word::int(9));
            assert_eq!(r.word(1), Word::native(I::Sqrt as u32));
        });
    }
}

/// Calls of one closure in one activation, see [`Context::repeated`].
pub(super) struct Repeated<'a> {
    ctx: &'a Context,
    f: &'a Value,
    /// What the function gets before the arguments, when it takes a receiver.
    receiver: Option<&'a Value>,
    base: usize,
    size: usize,
    bound: usize,
    body: Body,
    quick: Option<abi::QuickEntry>,
}

impl Repeated<'_> {
    /// Call it with `args`, as many as [`Context::repeated`] was told.
    pub(super) fn call(&self, args: &[&Value]) -> Res<Value> {
        let ctx = self.ctx;
        let given = || self.receiver.into_iter().chain(args.iter().copied());
        if args.iter().any(|v| v.tag() == abi::HOLE) {
            let mut all = Vec::new();
            ctx.try_storage(|| all.try_reserve(args.len() + 1).ok())?;
            all.extend(given().cloned());
            return ctx.call_value(self.f, all);
        }
        for (i, v) in given().take(self.bound).enumerate() {
            // SAFETY: a register of the activation, to which no reference points now.
            let slot = unsafe { &mut *ctx.slot(self.base + i) };
            // It can still hold the argument of the call before.
            if slot.word() != v.word() { drop(mem::replace(slot, v.clone())); }
        }
        if let Some(quick) = self.quick {
            // SAFETY: the arguments are the first registers, and the closure is in the word before them.
            let tag = unsafe { quick(ctx as *const Context as *mut core::ffi::c_void, ctx.base_pointer(self.base)) };
            if tag != abi::NO_RESULT {
                // SAFETY: only compiled code writes the header, and none runs now.
                let bits = unsafe { (*ctx.state().activations.header()).result };
                return Ok(Value::plain(Word { tag, aux: 0, bits }));
            }
        }
        ctx.clear_pack();
        match ctx.enter_body(self.body, self.base, 0) {
            crate::aot_abi::RETURNED => {
                // SAFETY: register 0 of the activation; the body cleared the others.
                let value = unsafe { mem::replace(&mut *ctx.slot(self.base), Value::NIL) };
                ctx.clear_pack();
                Ok(value)
            }
            OK => {
                for i in self.base..self.base + self.size {
                    // SAFETY: inside the activation, and no reference points into it now.
                    drop(unsafe { mem::replace(&mut *ctx.slot(i), Value::NIL) });
                }
                Ok(ctx.first_result())
            }
            status => Err(status),
        }
    }
}
