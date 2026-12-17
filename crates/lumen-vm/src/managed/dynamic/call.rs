//! Activations, calls, closures, cells and exceptions of the dynamic tier.
//!
//! A call runs on the context's register stack. [`Context::push_activation`],
//! [`Context::run_activation`] and [`Context::pop_activation`] are the
//! building blocks that `enter` composes and that a fiber uses to start,
//! park and resume a body. [`Context::deliver_results`] stores the results of
//! a call whose caller was suspended while it ran.
use super::*;
use alloc::{string::String, vec};
use core::mem;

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

/// Message of a runtime error that a program has no class for.
pub(super) fn error_text(kind: u32) -> &'static str {
    match kind {
        BOUNDS => "index out of range",
        ALLOCATION => "out of memory",
        TYPE => "type error",
        ENCODING => "invalid encoding",
        MISSING | abi::MISSING_KEY | abi::MISSING_FIELD | abi::MISSING_NAME => "missing value",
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

impl Context {
    fn slot(&self, index: usize) -> *mut Value { self.state().stack[index].get() }

    fn base_pointer(&self, base: usize) -> *mut Word { self.slot(base).cast::<Word>() }

    /// A closure of image function `index` with empty upvalues.
    pub(super) fn new_closure(&self, index: u32) -> Res<Value> {
        let Some(info) = self.state().module.functions.get(index as usize) else { return self.raise(abi::MALFORMED) };
        let count = usize::from(info.upvalues);
        let mut upvalues = Vec::new();
        if upvalues.try_reserve(count).is_err() { return self.exhausted(); }
        upvalues.resize(count, Value::NIL);
        let function = Function {
            index, upvalues, receiver: Value::HOLE, target: Value::NIL,
            arguments: Vec::new(), trailing: Vec::new(), defaults: Vec::new(), fields: Value::NIL,
        };
        self.object(Object::Function(self.boxed(function)?))
    }

    fn current_function(&self) -> Option<Value> {
        self.state().activations.borrow().last().map(|a| a.function.clone())
    }

    fn upvalue(&self, index: u32) -> Res<Value> {
        let Some(function) = self.current_function() else { return self.raise(abi::MALFORMED) };
        match function.with_function(|f| f.upvalues.get(index as usize).cloned()) {
            Some(Some(v)) => Ok(v),
            _ => self.raise(abi::MALFORMED),
        }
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

    fn with_native_depth<T>(&self, run: impl FnOnce() -> Res<T>) -> Res<T> {
        let depth = self.depth.get();
        let NativeStack { origin, bytes } = self.native_stack.get();
        let used = origin.saturating_sub(NativeStack::here(0).origin);
        let reserve = if self.state().overflowing.get() { bytes / 32 } else { bytes / 8 };
        if used > bytes - reserve { return self.raise(abi::STACK_LIMIT); }
        self.depth.set(depth + 1);
        let result = run();
        self.depth.set(depth);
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
        let params = usize::from(info.params);
        let vararg = info.flags & abi::VARARG != 0;
        let collect = info.flags & abi::COLLECT_NAMED != 0 && !vararg;
        let named = state.named.take();
        let given = args.len() - usize::from(collect && args.len() > params);
        if state.module.rules.has(Rules::CHECKED_ARITY)
            && (given < usize::from(info.required) || (given > params && !vararg))
        {
            return self.arity_failure(&function, info, given);
        }
        let extra = if vararg { given.saturating_sub(params) } else { 0 };
        let start = state.top.get();
        let base = start + extra;
        let end = base + usize::from(info.registers) + SCRATCH;
        let room = if state.overflowing.get() { 0 } else { state.stack.len() / 8 };
        if end + room > state.stack.len() { return self.raise(abi::STACK_LIMIT); }
        let keep_holes = state.module.rules.has(Rules::HOLE_PARAMETERS);
        let needs_defaults = default_count != 0
            && (given < params || (!keep_holes && args.iter().take(params).any(|a| a.tag() == abi::HOLE)));
        let defaults = if needs_defaults {
            function.with_function(|f| f.defaults.clone()).unwrap_or_default()
        } else {
            Vec::new()
        };
        {
            let mut activations = state.activations.borrow_mut();
            self.push(&mut *activations, Activation { function, info: index, base, varargs: extra, given, site: (0, 0) })?;
        }
        state.top.set(end);
        let first_default = params.saturating_sub(defaults.len());
        let default_for = |i: usize| i.checked_sub(first_default).and_then(|d| defaults.get(d)).cloned();
        for (i, value) in args.into_iter().enumerate() {
            if collect && i == params {
                if value.is_nil() || value.table_kind() == Some(abi::MAP) {
                    // SAFETY: the register after the parameters is inside the reserved range.
                    drop(unsafe { mem::replace(&mut *self.slot(base + i), value) });
                }
                break;
            }
            let target = if i < params { base + i } else if vararg { start + (i - params) } else { break };
            let value = if value.tag() == abi::HOLE && !(keep_holes && i < params) {
                default_for(i).unwrap_or(Value::NIL)
            } else {
                value
            };
            // SAFETY: inside the range reserved above; the slot holds NIL.
            drop(unsafe { mem::replace(&mut *self.slot(target), value) });
        }
        for i in given.min(params)..params {
            if let Some(value) = default_for(i) {
                // SAFETY: as above.
                drop(unsafe { mem::replace(&mut *self.slot(base + i), value) });
            }
        }
        if vararg && !named.is_nil() && info.flags & abi::COLLECT_NAMED != 0 && params < usize::from(info.registers) + SCRATCH {
            // SAFETY: inside the range reserved above.
            drop(unsafe { mem::replace(&mut *self.slot(base + params), named) });
        }
        Ok(self.base_pointer(base))
    }

    /// Run the body of the innermost activation, from `pc`: 0 for a new
    /// activation, else the continuation a suspended body asked for. Returns
    /// the body's status and leaves the activation in place.
    pub(super) fn run_activation(&self, pc: u32) -> u32 {
        let state = self.state();
        let (info, base) = match state.activations.borrow().last() {
            Some(a) => (a.info, a.base),
            None => return INVALID,
        };
        let Some(body) = state.module.functions[info as usize].body.get() else {
            return self.fail(UNSUPPORTED, abi::MALFORMED);
        };
        // SAFETY: the base addresses the registers of the innermost activation.
        unsafe { body(self as *const Context as *mut Context, self.base_pointer(base), pc) }
    }

    /// Remove the innermost activation and release its varargs and registers.
    pub(super) fn pop_activation(&self) {
        let state = self.state();
        let depth = state.activations.borrow().len();
        let Some(activation) = state.activations.borrow_mut().pop() else { return };
        if self.rules().has(Rules::TRACE_FRAMES) {
            let shown = state.here.get() == depth;
            if state.here.get() >= depth { state.here.set(0); }
            if self.pending.get() != 0 && !shown { self.record_frame(activation.info); }
        }
        let registers = usize::from(state.module.functions[activation.info as usize].registers);
        let start = activation.base - activation.varargs;
        for i in start..activation.base + registers + SCRATCH {
            // SAFETY: inside the activation's range.
            drop(unsafe { mem::replace(&mut *self.slot(i), Value::NIL) });
        }
        state.top.set(start);
    }

    /// Store the results of a call at the recorded site of the innermost
    /// activation: `want - 1` registers from the destination, or the pack when
    /// `want` is 0. Used by whoever resumes a caller that suspended in a Call.
    pub(super) fn deliver_results(&self, results: Vec<Value>) -> Res<()> {
        let state = self.state();
        let (base, (dest, want)) = match state.activations.borrow().last() {
            Some(a) => (a.base, a.site),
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
        let pack = &self.state().pack;
        for i in 0..want - 1 {
            let value = {
                let mut values = pack.borrow_mut();
                values.get_mut(i as usize).map_or(Value::NIL, mem::take)
            };
            regs.set(dest + i, value);
        }
        self.clear_pack();
    }

    /// Record where the results of the call in progress go.
    #[cfg(feature = "aot-fiber")]
    fn mark_site(&self, dest: u32, want: u32) {
        if let Some(a) = self.state().activations.borrow_mut().last_mut() { a.site = (dest, want); }
    }
    #[cfg(not(feature = "aot-fiber"))]
    fn mark_site(&self, _dest: u32, _want: u32) {}

    /// Merge a bound receiver and bound arguments into the argument list,
    /// following wrappers to the closure that runs. Other values pass unchanged.
    fn unwrap_bound(&self, mut f: Value, mut args: Vec<Value>) -> Res<(Value, Vec<Value>)> {
        for _ in 0..MAX_WRAPPERS {
            let Some((plain, target)) = f.with_function(|g| {
                (g.target.is_nil() && g.receiver.tag() == abi::HOLE && g.arguments.is_empty() && g.trailing.is_empty(), g.target.clone())
            }) else { return Ok((f, args)) };
            if plain { return Ok((f, args)); }
            let (receiver, bound, trailing) = f.with_function(|g| (g.receiver.clone(), g.arguments.clone(), g.trailing.clone())).unwrap_or_default();
            let mut merged = Vec::new();
            if merged.try_reserve(bound.len() + args.len() + trailing.len() + 1).is_err() { return self.exhausted(); }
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

    /// Run a closure to completion. Its results are left in the pack.
    fn run_function(&self, function: Value, args: Vec<Value>) -> Res<()> {
        let flags = {
            let Some(index) = function.with_function(|f| f.index) else { return self.raise(abi::NOT_CALLABLE) };
            self.state().module.functions.get(index as usize).map_or(0, |i| i.flags)
        };
        if flags & (abi::GENERATOR_BODY | abi::ASYNC_BODY) != 0 {
            #[cfg(feature = "aot-fiber")]
            {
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

    /// Call the unbound closure in register `a` with arguments that match its parameters,
    /// moving them from register to register. `None` when the call needs the general path.
    fn call_direct(&self, r: &Regs, a: u32, count: u32, has_receiver: bool, want: u32) -> Option<Res<()>> {
        const GENERAL: u32 = abi::GENERATOR_BODY | abi::ASYNC_BODY | abi::COLLECT_NAMED;
        let function = r.get(a);
        let index = function.with_function(|f| {
            (f.target.is_nil() && f.receiver.tag() == abi::HOLE && f.arguments.is_empty()
                && f.trailing.is_empty() && f.defaults.is_empty()).then_some(f.index)
        })??;
        let state = self.state();
        let info = state.module.functions.get(index as usize)?;
        let passes = has_receiver && info.flags & abi::METHOD_BODY != 0;
        let first = if passes { a - 1 } else { a + 1 };
        let given = count as usize + usize::from(passes);
        let params = usize::from(info.params);
        let vararg = info.flags & abi::VARARG != 0;
        if info.flags & GENERAL != 0 || !state.named.borrow().is_nil() { return None; }
        if state.module.rules.has(Rules::CHECKED_ARITY) && (given < usize::from(info.required) || (given > params && !vararg)) { return None; }
        let source = |i: usize| if passes && i > 0 { first + 1 + i as u32 } else { first + i as u32 };
        let bound = if vararg { given } else { given.min(params) };
        let extra = bound.saturating_sub(params);
        if (0..bound).any(|i| r.word(source(i)).tag == abi::HOLE) { return None; }
        let start = state.top.get();
        let base = start + extra;
        let end = base + usize::from(info.registers) + SCRATCH;
        let room = if state.overflowing.get() { 0 } else { state.stack.len() / 8 };
        if end + room > state.stack.len() { return None; }
        Some(self.with_native_depth(|| {
            self.mark_site(a, want);
            self.push(&mut *state.activations.borrow_mut(), Activation { function, info: index, base, varargs: extra, given, site: (0, 0) })?;
            state.top.set(end);
            for i in 0..bound {
                // SAFETY: inside the range reserved above; the slot holds NIL.
                let target = if i < params { base + i } else { start + (i - params) };
                drop(unsafe { mem::replace(&mut *self.slot(target), r.get(source(i))) });
            }
            self.run_pushed()
        }).map(|()| self.deliver_pack(r, a, want)))
    }

    fn not_callable<T>(&self, f: &Value) -> Res<T> {
        self.raise_with(abi::NOT_CALLABLE, abi::MSG_CALL, alloc::vec![self.kind_name(f)])
    }

    fn invoke_native(&self, f: &Value, args: Vec<Value>) -> Res<()> {
        let Some(id) = Intrinsic::from_id(f.word().bits as u32) else { return self.raise(abi::NOT_CALLABLE) };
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
                    if with_receiver.try_reserve(args.len() + 1).is_err() { return self.exhausted(); }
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

    pub(super) fn call_values(&self, f: &Value, args: Vec<Value>) -> Res<Vec<Value>> {
        #[cfg(feature = "aot-fiber")]
        let _boundary = self.native_boundary();
        self.invoke(f, args)?;
        Ok(self.take_pack())
    }

    /// Whether the function takes a receiver as its first argument.
    pub(super) fn wants_receiver(&self, f: &Value) -> bool {
        let Some((index, bound)) = f.with_function(|g| (g.index, !g.target.is_nil())) else { return false };
        !bound && self.state().module.functions.get(index as usize).is_some_and(|i| i.flags & abi::METHOD_BODY != 0)
            && f.with_function(|g| g.receiver.tag() == abi::HOLE) == Some(true)
    }

    /// Call a callback, which has no receiver.
    pub(super) fn call_free(&self, f: &Value, mut args: Vec<Value>) -> Res<Value> {
        if self.wants_receiver(f) {
            if args.try_reserve(1).is_err() { return self.exhausted(); }
            args.insert(0, Value::NIL);
        }
        self.call_value(f, args)
    }

    pub(super) fn call_value(&self, f: &Value, args: Vec<Value>) -> Res<Value> {
        let mut results = self.call_values(f, args)?;
        Ok(if results.is_empty() { Value::NIL } else { results.swap_remove(0) })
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
        let Some(id) = Intrinsic::from_id(f.word().bits as u32) else { return self.raise(abi::NOT_CALLABLE) };
        let keys = self.iterate(named, 1)?;
        let mut pairs = Vec::new();
        while let Some(key) = self.advance(&keys)? {
            let value = self.raw_get(named, &key)?.unwrap_or_default();
            self.push(&mut pairs, (key, value))?;
        }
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
                if args.try_reserve(target - args.len()).is_err() { return self.exhausted(); }
                args.resize(target, Value::NIL);
            }
            if !args[entry.position].is_nil() { return self.raise(abi::ARITY); }
            args[entry.position] = value;
            if let Some(flag) = entry.implies { args[flag] = Value::bool(true); }
        }
        self.invoke_native(f, args)
    }

    fn unexpected_keyword<T>(&self, callee: &Value, key: &Value) -> Res<T> {
        let name = self.display_plain(key, false).unwrap_or_default();
        let owner = self.callee_prefix(callee);
        self.detail(TYPE, &alloc::format!("{owner}got an unexpected keyword argument '{name}'"))
    }

    /// `name() ` for a language that names the callee in call errors, else nothing.
    fn callee_prefix(&self, f: &Value) -> String {
        if !self.rules().has(Rules::CHECKED_ARITY) { return String::new(); }
        match library::function_name(self, f) {
            Ok(name) if !name.is_nil() => alloc::format!("{}() ", self.display(&name, false).unwrap_or_default()),
            _ => String::new(),
        }
    }

    fn arity_failure<T>(&self, f: &Value, info: &FunctionInfo, given: usize) -> Res<T> {
        let owner = self.callee_prefix(f);
        if owner.is_empty() { return self.raise(abi::ARITY); }
        let (params, required) = (usize::from(info.params), usize::from(info.required));
        let text = if given < required {
            let quoted: Vec<String> = (given..required)
                .filter_map(|i| info.names.get(i))
                .map(|&n| alloc::format!("'{}'", self.display(self.constant(n), false).unwrap_or_default()))
                .collect();
            let listing = match quoted.as_slice() {
                [one] => one.clone(),
                [a, b] => alloc::format!("{a} and {b}"),
                [rest @ .., last] => alloc::format!("{}, and {last}", rest.join(", ")),
                [] => String::new(),
            };
            let s = if quoted.len() == 1 { "" } else { "s" };
            alloc::format!("{owner}missing {} required positional argument{s}: {listing}", quoted.len())
        } else {
            let takes = if params == required {
                alloc::format!("{params} positional argument{}", if params == 1 { "" } else { "s" })
            } else {
                alloc::format!("from {required} to {params} positional arguments")
            };
            let was = if given == 1 { "was" } else { "were" };
            alloc::format!("{owner}takes {takes} but {given} {was} given")
        };
        self.detail(abi::ARITY, &text)
    }

    fn repeated_keyword<T>(&self, callee: &Value, key: &Value) -> Res<T> {
        let name = self.display_plain(key, false).unwrap_or_default();
        let owner = self.callee_prefix(callee);
        self.detail(abi::ARITY, &alloc::format!("{owner}got multiple values for argument '{name}'"))
    }

    fn map_of(&self, pairs: Vec<(Value, Value)>) -> Res<Value> {
        let map = self.new_list(abi::MAP, Vec::new())?;
        for (key, value) in pairs { self.raw_set(&map, key, value)?; }
        Ok(map)
    }

    fn invoke_keywords(&self, f: &Value, args: Vec<Value>, named: &Value) -> Res<()> {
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
        let (g, mut positional) = self.unwrap_bound(f.clone(), args)?;
        if g.tag() == abi::NATIVE { return self.invoke_native_keywords(&g, positional, named); }
        let Some(index) = g.with_function(|x| x.index) else { return self.not_callable(&g) };
        let Some(info) = self.state().module.functions.get(index as usize) else { return self.raise(abi::MALFORMED) };
        let params = usize::from(info.params);
        let given = positional.len();
        let mut overflow = Vec::new();
        let keys = self.iterate(named, 1)?;
        while let Some(key) = self.advance(&keys)? {
            let value = self.raw_get(named, &key)?.unwrap_or_default();
            let slot = info.names.iter().position(|&n| self.identical(self.constant(n), &key)).filter(|&i| i < params);
            match slot {
                Some(i) if i < given => return self.repeated_keyword(&g, &key),
                Some(i) => {
                    if positional.len() <= i {
                        if positional.try_reserve(i + 1 - positional.len()).is_err() { return self.exhausted(); }
                        positional.resize(i + 1, Value::HOLE);
                    }
                    if positional[i].tag() != abi::HOLE { return self.repeated_keyword(&g, &key); }
                    positional[i] = value;
                }
                None if info.flags & (abi::VARARG | abi::COLLECT_NAMED) != 0 => self.push(&mut overflow, (key, value))?,
                None => return self.unexpected_keyword(&g, &key),
            }
        }
        let collect = info.flags & abi::COLLECT_NAMED != 0 && info.flags & abi::VARARG == 0;
        if collect && positional.len() > params { return self.arity_failure(&g, info, positional.len()); }
        if (!overflow.is_empty() || collect) && positional.len() < params {
            positional.resize(params, Value::HOLE);
        }
        if collect {
            let map = if overflow.is_empty() { Value::NIL } else { self.map_of(overflow)? };
            self.push(&mut positional, map)?;
        } else if !overflow.is_empty() && info.flags & abi::COLLECT_NAMED != 0 {
            let map = self.map_of(overflow)?;
            *self.state().named.borrow_mut() = map;
            let result = self.run_function(g, positional);
            drop(self.state().named.take());
            return result;
        } else if !overflow.is_empty() {
            let map = self.map_of(overflow)?;
            self.push(&mut positional, map)?;
        }
        self.run_function(g, positional)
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
        if all.try_reserve(args.len() + 1).is_err() { return self.exhausted(); }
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

    pub(super) fn instantiate(&self, class: &Value) -> Res<Value> {
        if class.with_table(|t| t.flags & REFUSES != 0) == Some(true) {
            let key = self.new_text("\0refusal")?;
            let reason = self.raw_get(class, &key)?.and_then(|v| self.display(&v, false).ok()).unwrap_or_default();
            return self.detail(TYPE, &reason);
        }
        let mut proto = class.clone();
        if self.rules().has(Rules::PROTOTYPE_FIELD) {
            let key = self.new_text("prototype")?;
            if let Some(found) = self.lookup(class, &key)? {
                if found.table_kind().is_some() { proto = found; }
            }
        }
        let object = self.new_object_with(abi::OBJECT, &proto)?;
        if let Some(inherited) = class.with_table(|t| t.flags & (CLOSED | BOXED)) {
            if inherited != 0 { object.with_table(|t| t.flags |= inherited); }
        }
        Ok(object)
    }

    /// Construct an instance. The result is the only value left in the pack.
    fn construct_pack(&self, class: &Value, args: Vec<Value>, named: Option<&Value>) -> Res<()> {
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

    /// Construct an instance without asking the metaclass of the class.
    pub(super) fn construct_raw(&self, class: &Value, args: Vec<Value>, named: Option<&Value>) -> Res<()> {
        let roles = self.rules().has(Rules::FIELD_ROLES);
        let object = if class.table_kind() == Some(abi::CLASS) {
            let allocator = if roles {
                self.t_role(class, Hook::Construct)
            } else if self.rules().has(Rules::CONSTRUCTOR_RESULT) {
                None
            } else {
                self.hook(class, Hook::Construct)
            };
            let (object, made_here) = match allocator.filter(|a| !(roles && self.t_is_allocate(a))) {
                Some(allocator) => {
                    let mut all = vec![class.clone()];
                    all.extend(args.iter().cloned());
                    let made = match named {
                        Some(named) if roles => self.call_keywords(&allocator, all, named)?,
                        _ => self.call_value(&allocator, all)?,
                    };
                    (made, false)
                }
                None => (self.instantiate(class)?, true),
            };
            let mut object = object;
            if object.table_kind().is_some() && (made_here || self.instance_of(&object, class)?) {
                let init = if roles && object.table_kind() == Some(abi::CLASS) {
                    self.t_role(&self.t_holder(&object, abi::CLASS), Hook::Initialize)
                } else {
                    self.hook(&object, Hook::Initialize)
                }.filter(|i| !(roles && self.t_is_ignore(i)));
                if let Some(init) = init {
                    let mut all = vec![object.clone()];
                    all.extend(args);
                    let result = match named {
                        Some(named) => self.call_keywords(&init, all, named)?,
                        None => self.call_value(&init, all)?,
                    };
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
                self.call_value(&hook, all)?
            };
            self.set_pack(vec![object]);
            return Ok(());
        } else if let Some(index) = class.with_function(|f| f.index) {
            let method = self.state().module.functions.get(index as usize).is_some_and(|i| i.flags & abi::METHOD_BODY != 0);
            let object = self.instantiate(class)?;
            let mut all = Vec::new();
            if all.try_reserve(args.len() + 1).is_err() { return self.exhausted(); }
            if method { all.push(object.clone()); }
            all.extend(args);
            let result = match named {
                Some(named) => self.call_keywords(class, all, named)?,
                None => self.call_value(class, all)?,
            };
            if self.rules().has(Rules::CONSTRUCTOR_RESULT) && self.replaces_instance(&result) { result } else { object }
        } else if class.tag() == abi::NATIVE {
            self.call_value(class, args)?
        } else {
            return self.raise(abi::NOT_CALLABLE);
        };
        self.set_pack(vec![object]);
        Ok(())
    }

    fn replaces_instance(&self, result: &Value) -> bool {
        result.table_kind().is_some()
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
        let has_template = |variant: u32| state.module.errors.iter().any(|(code, _)| *code == abi::MESSAGE | variant);
        let mut detail = state.detail.borrow_mut();
        match (spelling, receiver_kind) {
            (Some(name), Some(on)) if has_template(abi::MSG_CALL_METHOD) => {
                let short = name.rsplit(':').next().map(String::from).unwrap_or_default();
                *detail = (abi::MSG_CALL_METHOD, alloc::vec![kind, short, on]);
            }
            (Some(name), _) => detail.1.push(name.replace(':', ".")),
            (None, _) => detail.1.push(kind),
        }
    }

    fn error_message(&self, kind: u32) -> Res<Value> {
        let state = self.state();
        let (variant, operands) = mem::take(&mut *state.detail.borrow_mut());
        let site = state.site.borrow_mut().take();
        let template = if variant == 0 { None } else {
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
        let errors = &self.state().module.errors;
        let find = |code: u32| errors.iter().find(|(c, _)| *c == code).map(|&(_, name)| name);
        find(kind).or_else(|| {
            matches!(kind, abi::MISSING_KEY | abi::MISSING_FIELD | abi::MISSING_NAME).then(|| find(MISSING)).flatten()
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
        if value.table_kind().is_some() {
            let name = self.new_text("name")?;
            let message = self.new_text("message")?;
            let class = match self.lookup(&value, &name) {
                Ok(Some(n)) if n.is_text() => self.display(&n, false).ok(),
                _ => {
                    let proto = super::library::prototype(&value);
                    match proto.with_table(|t| t.name.clone()) {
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
        } else {
            if let Some(class) = class { text.push_str(&class); text.push_str(": "); }
            text.push_str(&self.display(&value, false)?);
        }
        Ok(Some(text))
    }

    fn vararg_count(&self) -> usize {
        self.state().activations.borrow().last().map_or(0, |a| a.varargs)
    }

    fn vararg(&self, index: usize) -> Value {
        let slot = self.state().activations.borrow().last().map(|a| a.base - a.varargs + index);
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
            let word = unsafe { (*self.slot(caller.base + registers + abi::POSITION as usize)).word() };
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
                state.here.set(state.activations.borrow().len());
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
    fn lumen_d1_closure(ctx, r, a, b, c, imm) {
        let v = ctx.new_closure(imm)?;
        r.set(a, v);
        Ok(())
    }
    fn lumen_d1_capture(ctx, r, a, b, c, imm) {
        let cell = if imm == 0 { r.get(c) } else { ctx.upvalue(c)? };
        let outcome = r.get(a).with_function(|f| match f.upvalues.get_mut(b as usize) {
            Some(slot) => Ok(mem::replace(slot, cell)),
            None => Err(cell),
        });
        match outcome {
            Some(Ok(old)) => { drop(old); Ok(()) }
            _ => ctx.raise(abi::MALFORMED),
        }
    }
    fn lumen_d1_call(ctx, r, a, b, c, imm) {
        let want = c & (abi::RECEIVER - 1);
        let has_receiver = c & abi::RECEIVER != 0;
        let failed = |status| {
            let receiver = if has_receiver { r.get(a - 1) } else { r.get(a + 1) };
            ctx.name_callee(c >> abi::SITE_SHIFT, Some(receiver));
            Err(status)
        };
        let native = r.word(a);
        // Where the receiver of a library method is.
        let at = if b != 0 && imm != 0 { imm - 1 } else { a.wrapping_sub(1) };
        let passes = (has_receiver || b != 0 && imm != 0) && native.tag == abi::NATIVE && native.bits & abi::NATIVE_METHOD != 0;
        if native.tag == abi::NATIVE && b != 0 && matches!(want, 1 | 2) {
            let first = if passes { [at, a + 1, a + 2] } else { [a + 1, a + 2, a + 3] };
            let count = b as usize - usize::from(!passes);
            if let Some(id) = first.get(..count).and_then(|_| Intrinsic::from_id(native.bits as u32)) {
                if let Some(done) = ctx.quick_intrinsic(id, &r, &first[..count]) {
                    let value = match done { Ok(v) => v, Err(status) => return failed(status) };
                    if at != a.wrapping_sub(1) { r.set(at, Value::NIL); }
                    r.set(a, if want == 2 { value } else { Value::NIL });
                    return Ok(());
                }
            }
        }
        if b != 0 {
            if let Some(done) = ctx.call_direct(&r, a, b - 1, has_receiver, want) { return done.or_else(failed); }
        }
        let f = r.get(a);
        let mut args = if b == 0 { r.list(ctx, a + 1, imm.saturating_sub(a + 1))? } else { r.list(ctx, a + 1, b - 1)? };
        if b == 0 {
            let open = ctx.take_pack();
            if args.try_reserve(open.len()).is_err() { return ctx.exhausted(); }
            args.extend(open);
        }
        if passes || has_receiver && ctx.wants_receiver(&f) {
            if args.try_reserve(1).is_err() { return ctx.exhausted(); }
            args.insert(0, if !passes { r.get(a - 1) } else if has_receiver { r.get(at) } else { r.take(at) });
        }
        ctx.mark_site(a, want);
        if let Err(status) = ctx.invoke(&f, args) { return failed(status); }
        ctx.deliver_pack(&r, a, want);
        Ok(())
    }
    fn lumen_d1_call_list(ctx, r, a, b, c, imm) {
        let f = r.get(b);
        let args = ctx.collect(&r.get(c))?;
        ctx.mark_site(a, 2);
        if imm != 0 { ctx.invoke_keywords(&f, args, &r.get(imm - 1))?; } else { ctx.invoke(&f, args)?; }
        ctx.deliver_pack(&r, a, 2);
        Ok(())
    }
    fn lumen_d1_construct(ctx, r, a, b, c, imm) {
        let class = r.get(a);
        let args = r.list(ctx, a + 1, b.saturating_sub(1))?;
        ctx.mark_site(a, 2);
        ctx.construct_pack(&class, args, None)?;
        ctx.deliver_pack(&r, a, 2);
        Ok(())
    }
    fn lumen_d1_runs(ctx, r, a, b, c, imm) {
        let same = r.peek(a, |v| v.with_function(|f| f.index == imm && f.receiver.tag() == abi::HOLE
            && f.target.is_nil() && f.arguments.is_empty() && f.trailing.is_empty()));
        if same == Some(true) { Ok(()) } else { Err(crate::aot_abi::UNSUPPORTED) }
    }
    fn lumen_d1_return(ctx, r, a, b, c, imm) {
        let count = if b == 0 { imm.saturating_sub(a) } else { b - 1 };
        if b == 0 {
            let head = r.list(ctx, a, count)?;
            let mut open = ctx.take_pack();
            if open.try_reserve(head.len()).is_err() { return ctx.exhausted(); }
            open.splice(0..0, head);
            ctx.set_pack(open);
            Ok(())
        } else {
            ctx.fill_pack(|pack| {
                if pack.try_reserve(count as usize).is_err() { return ctx.exhausted(); }
                pack.extend((0..count).map(|i| r.get(a + i)));
                Ok(())
            })
        }
    }
    fn lumen_d1_varargs(ctx, r, a, b, c, imm) {
        let total = ctx.vararg_count();
        if b == 0 {
            ctx.fill_pack(|pack| {
                if pack.try_reserve(total).is_err() { return ctx.exhausted(); }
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
    fn lumen_d1_rest_list(ctx, r, a, b, c, imm) {
        let total = ctx.vararg_count();
        let mut items = Vec::new();
        if items.try_reserve(total).is_err() { return ctx.exhausted(); }
        for i in 0..total { items.push(ctx.vararg(i)); }
        let list = ctx.new_list(if imm == 0 { abi::LIST } else { abi::TUPLE }, items)?;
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
}
