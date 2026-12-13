//! Event delivery for `sys.monitoring` (PEP 669) and, on top of the same events, `sys.settrace`
//! and `sys.setprofile`, as CPython 3.12 builds them: the old functions are the two reserved
//! tools (6 and 7) of the monitoring machinery.
//!
//! The loop checks one flag ([`Monitor::active`]); everything else here runs only while some
//! tool listens. The events fire from the trap twins of the shared loop (`crate::shared::trace`),
//! which deliver them through [`Interp::fire`].

use crate::bytecode::Code;
use crate::object::*;
use crate::vm::*;
use std::collections::HashSet;
use std::rc::Rc;

/// The event bits of `sys.monitoring.events`.
pub mod ev {
    pub const PY_START: u32 = 1 << 0;
    pub const PY_RESUME: u32 = 1 << 1;
    pub const PY_RETURN: u32 = 1 << 2;
    pub const PY_YIELD: u32 = 1 << 3;
    pub const CALL: u32 = 1 << 4;
    pub const LINE: u32 = 1 << 5;
    pub const INSTRUCTION: u32 = 1 << 6;
    pub const JUMP: u32 = 1 << 7;
    pub const BRANCH_LEFT: u32 = 1 << 8;
    pub const BRANCH_RIGHT: u32 = 1 << 9;
    pub const STOP_ITERATION: u32 = 1 << 10;
    pub const RAISE: u32 = 1 << 11;
    pub const EXCEPTION_HANDLED: u32 = 1 << 12;
    pub const PY_UNWIND: u32 = 1 << 13;
    pub const PY_THROW: u32 = 1 << 14;
    pub const RERAISE: u32 = 1 << 15;
    pub const C_RETURN: u32 = 1 << 16;
    pub const C_RAISE: u32 = 1 << 17;
}

/// The event names in bit order (`sys.monitoring.events` attributes).
pub const EVENT_NAMES: [&str; 18] = [
    "PY_START",
    "PY_RESUME",
    "PY_RETURN",
    "PY_YIELD",
    "CALL",
    "LINE",
    "INSTRUCTION",
    "JUMP",
    "BRANCH_LEFT",
    "BRANCH_RIGHT",
    "STOP_ITERATION",
    "RAISE",
    "EXCEPTION_HANDLED",
    "PY_UNWIND",
    "PY_THROW",
    "RERAISE",
    "C_RETURN",
    "C_RAISE",
];

pub const EVENT_COUNT: usize = EVENT_NAMES.len();
/// The deprecated `sys.monitoring.events.BRANCH`: both branch events.
pub const BRANCH_ALIAS: u32 = 1 << EVENT_COUNT;
/// Events a code object can enable locally (`set_local_events`) and a callback can `DISABLE`.
pub const LOCAL_EVENTS: u32 = (1 << 11) - 1;
pub const C_RETURN_EVENTS: u32 = ev::C_RETURN | ev::C_RAISE;
pub const TOOLS: usize = 8;
/// The tool ids `sys.setprofile` and `sys.settrace` occupy.
pub const PROFILE_TOOL: usize = 6;
pub const TRACE_TOOL: usize = 7;
/// Tool ids available to `use_tool_id`.
pub const USER_TOOLS: usize = 6;


const TRACE_EVENTS: u32 =
    ev::PY_START | ev::PY_RESUME | ev::PY_RETURN | ev::PY_YIELD | ev::PY_UNWIND | ev::PY_THROW | ev::RAISE | ev::RERAISE | ev::LINE;
const PROFILE_EVENTS: u32 =
    ev::PY_START | ev::PY_RESUME | ev::PY_RETURN | ev::PY_YIELD | ev::PY_UNWIND | ev::PY_THROW | ev::CALL | ev::C_RETURN | ev::C_RAISE;

pub struct ToolState {
    /// The name given to `use_tool_id`; `None` while the tool is free.
    pub name: Option<Rc<str>>,
    /// The events enabled for every code object.
    pub events: u32,
    /// The callback registered for each event bit (`None` when unset).
    pub callbacks: [Value; EVENT_COUNT],
}

impl ToolState {
    fn new() -> ToolState {
        ToolState { name: None, events: 0, callbacks: std::array::from_fn(|_| Value::None) }
    }
}

/// The events enabled for one code object by each tool.
pub struct LocalEvents {
    pub code: Rc<Code>,
    pub events: [u32; TOOLS],
}

pub struct Monitor {
    /// Some tool listens to some event: the one flag the dispatch loop tests.
    pub active: bool,
    /// A callback is running; nothing fires meanwhile (CPython's `tstate->tracing`).
    pub in_callback: bool,
    /// The event whose callback is running (`0` outside callbacks).
    pub cur_event: u32,
    pub tools: [ToolState; TOOLS],
    pub locals: Vec<LocalEvents>,
    /// The union of every tool's global events.
    pub union: u32,
    /// `(tool, code, instruction offset, event)` whose callback returned `DISABLE`.
    pub disabled: HashSet<(u8, usize, u32, u32)>,
    /// Keeps the codes in `disabled` and `locals` alive so their addresses stay unique.
    pub pinned: Vec<Rc<Code>>,
    pub trace_func: Value,
    pub profile_func: Value,
    /// Some frame asked for opcode events (`f_trace_opcodes`).
    pub trace_opcodes: bool,
    /// `(DISABLE, MISSING)`, created on first use.
    pub sentinels: Option<(Value, Value)>,
}

impl Monitor {
    pub fn new() -> Monitor {
        Monitor {
            active: false,
            in_callback: false,
            cur_event: 0,
            tools: std::array::from_fn(|_| ToolState::new()),
            locals: Vec::new(),
            union: 0,
            disabled: HashSet::new(),
            pinned: Vec::new(),
            trace_func: Value::None,
            profile_func: Value::None,
            trace_opcodes: false,
            sentinels: None,
        }
    }

    /// The events `tool` has enabled for `code`, globally or locally.
    pub fn tool_events(&self, tool: usize, code: &Rc<Code>) -> u32 {
        let mut ev = self.tools[tool].events;
        if !self.locals.is_empty() {
            if let Some(l) = self.locals.iter().find(|l| Rc::ptr_eq(&l.code, code)) {
                ev |= l.events[tool];
            }
        }
        ev
    }

    pub fn local_slot(&mut self, code: &Rc<Code>) -> &mut LocalEvents {
        let at = match self.locals.iter().position(|l| Rc::ptr_eq(&l.code, code)) {
            Some(i) => i,
            None => {
                self.locals.push(LocalEvents { code: code.clone(), events: [0; TOOLS] });
                self.locals.len() - 1
            }
        };
        &mut self.locals[at]
    }

    pub fn pin(&mut self, code: &Rc<Code>) {
        if !self.pinned.iter().any(|c| Rc::ptr_eq(c, code)) {
            self.pinned.push(code.clone());
        }
    }

    /// Recomputes `union` and `active` after any tool's events changed.
    pub fn refresh(&mut self) {
        self.union = self.tools.iter().fold(0, |a, t| a | t.events);
        self.locals.retain(|l| l.events.iter().any(|&e| e != 0));
        self.active = self.union != 0 || !self.locals.is_empty();
        crate::shared::note_monitoring(self.active);
    }
}

impl Default for Monitor {
    fn default() -> Monitor {
        Monitor::new()
    }
}

/// The event bits as the 3.12 `sys.monitoring` reports them: `CALL` implies its two ancillary
/// events.
pub fn expand_call(events: u32) -> u32 {
    if events & ev::CALL != 0 {
        events | C_RETURN_EVENTS
    } else {
        events & !C_RETURN_EVENTS
    }
}

impl Interp {
    /// `(DISABLE, MISSING)`, the two sentinel objects of `sys.monitoring`.
    pub fn monitoring_sentinels(&mut self) -> (Value, Value) {
        if let Some(s) = &self.mon.sentinels {
            return s.clone();
        }
        let object = self.types.object.clone();
        let disable = Value::Obj(Object::with_cls(object.clone(), Kind::Instance));
        let missing = Value::Obj(Object::with_cls(object, Kind::Instance));
        self.mon.sentinels = Some((disable.clone(), missing.clone()));
        (disable, missing)
    }

    /// Every event enabled for `code` by any tool.
    pub(crate) fn events_for(&self, code: &Rc<Code>) -> u32 {
        let mut events = self.mon.union;
        if !self.mon.locals.is_empty() {
            if let Some(l) = self.mon.locals.iter().find(|l| Rc::ptr_eq(&l.code, code)) {
                events |= l.events.iter().fold(0, |a, e| a | e);
            }
        }
        events
    }

    pub fn set_trace_func(&mut self, f: Value) {
        let on = !f.is_none();
        self.mon.trace_func = f;
        let mut events = if on { TRACE_EVENTS } else { 0 };
        if on && self.mon.trace_opcodes {
            events |= ev::INSTRUCTION;
        }
        self.mon.tools[TRACE_TOOL].events = events;
        self.mon.refresh();
    }

    pub fn set_profile_func(&mut self, f: Value) {
        let on = !f.is_none();
        self.mon.profile_func = f;
        self.mon.tools[PROFILE_TOOL].events = if on { PROFILE_EVENTS } else { 0 };
        self.mon.refresh();
    }

    /// A frame turned `f_trace_opcodes` on: opcode events join the trace function's events.
    pub(crate) fn want_opcode_events(&mut self) {
        self.mon.trace_opcodes = true;
        if !self.mon.trace_func.is_none() {
            self.mon.tools[TRACE_TOOL].events |= ev::INSTRUCTION;
            self.mon.refresh();
        }
    }

    // ---- delivery -------------------------------------------------------------------------

    /// Calls the callback of every tool that listens to `event` for `code`. `args` follow the
    /// code object in the callback's arguments.
    pub(crate) fn fire(&mut self, event: u32, code: &Rc<Code>, offset: usize, args: Vec<Value>) -> R<()> {
        if self.mon.in_callback {
            return Ok(());
        }
        for tool in 0..TOOLS {
            if self.mon.tool_events(tool, code) & event == 0 {
                continue;
            }
            let key = (tool as u8, Rc::as_ptr(code) as usize, offset as u32, event);
            if !self.mon.disabled.is_empty() && self.mon.disabled.contains(&key) {
                continue;
            }
            let outer = std::mem::replace(&mut self.mon.cur_event, event);
            self.mon.in_callback = true;
            let r = self.deliver(tool, event, code, &args);
            self.mon.in_callback = false;
            self.mon.cur_event = outer;
            if r? {
                self.mon.pin(code);
                self.mon.disabled.insert(key);
            }
        }
        Ok(())
    }

    /// Runs tool `tool`'s handler for `event`; `true` asks to disable the event at this location.
    fn deliver(&mut self, tool: usize, event: u32, code: &Rc<Code>, args: &[Value]) -> R<bool> {
        match tool {
            TRACE_TOOL => self.legacy_trace(event, args).map(|_| false),
            PROFILE_TOOL => self.legacy_profile(event, args).map(|_| false),
            _ => {
                let idx = event.trailing_zeros() as usize;
                let cb = self.mon.tools[tool].callbacks[idx].clone();
                if cb.is_none() {
                    return Ok(false);
                }
                let mut a = Vec::with_capacity(args.len() + 1);
                a.push(Value::Obj(Code::object(code)));
                a.extend(args.iter().cloned());
                let r = self.call(&cb, a, Vec::new())?;
                let disable = matches!(&self.mon.sentinels, Some((d, _)) if d.is(&r));
                if !disable {
                    return Ok(false);
                }
                if event & LOCAL_EVENTS != 0 {
                    return Ok(true);
                }
                self.mon.tools[tool].callbacks[idx] = Value::None;
                let msg = format!("Cannot disable {} events. Callback removed.", EVENT_NAMES[idx]);
                Err(self.value_error(&msg))
            }
        }
    }

    // ---- sys.settrace -----------------------------------------------------------------------

    fn top_frame_value(&mut self) -> Value {
        self.cur_trace_frame().unwrap_or(Value::None)
    }

    /// `f_trace_lines` (`f_trace_opcodes` with `opcodes`) of the frame events are delivered for.
    fn cur_trace_flag(&mut self, opcodes: bool) -> bool {
        self.cur_trace_state().is_some_and(|s| if opcodes { s.opcodes } else { s.lines })
    }

    /// `f_trace` of the frame events are delivered for.
    fn cur_f_trace(&mut self) -> Option<Value> {
        self.cur_trace_state().and_then(|s| s.trace.clone())
    }

    fn set_cur_f_trace(&mut self, v: Option<Value>) {
        if let Some(s) = self.cur_trace_state() {
            s.trace = v;
        }
    }

    fn legacy_trace(&mut self, event: u32, args: &[Value]) -> R<()> {
        match event {
            ev::PY_START | ev::PY_RESUME | ev::PY_THROW => self.trace_call("call", Value::None),
            ev::PY_RETURN | ev::PY_YIELD => self.trace_call("return", args.get(1).cloned().unwrap_or(Value::None)),
            ev::PY_UNWIND => self.trace_call("return", Value::None),
            ev::RAISE | ev::RERAISE => {
                let Some(Value::Obj(e)) = args.get(1) else { return Ok(()) };
                let ty = Value::Obj(self.type_of_obj(e));
                let tb = match &e.kind {
                    Kind::Exception(d) => self.exc_tb(d),
                    _ => Value::None,
                };
                self.trace_call("exception", Value::tuple(vec![ty, Value::Obj(e.clone()), tb]))
            }
            ev::LINE => {
                if self.cur_trace_flag(false) {
                    self.trace_call("line", Value::None)?;
                }
                Ok(())
            }
            ev::INSTRUCTION => {
                if self.cur_trace_flag(true) {
                    self.trace_call("opcode", Value::None)?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// CPython's `trace_trampoline`: the global trace function takes `call` events, the frame's
    /// `f_trace` all others; a result other than `None` becomes the frame's `f_trace`, an error
    /// turns tracing off.
    fn trace_call(&mut self, what: &str, arg: Value) -> R<()> {
        let callback = if what == "call" { self.mon.trace_func.clone() } else { self.cur_f_trace().unwrap_or(Value::None) };
        if callback.is_none() {
            return Ok(());
        }
        let frame = self.top_frame_value();
        match self.call(&callback, vec![frame, Value::str(what), arg], Vec::new()) {
            Err(e) => {
                self.set_trace_func(Value::None);
                self.set_cur_f_trace(None);
                Err(e)
            }
            Ok(v) => {
                if !v.is_none() {
                    self.set_cur_f_trace(Some(v));
                }
                Ok(())
            }
        }
    }

    // ---- sys.setprofile ---------------------------------------------------------------------

    /// The `arg` of a profile call event for `callable`, when it is a built-in function.
    fn profile_c_function(callable: &Value) -> bool {
        match callable {
            Value::Obj(o) => match &o.kind {
                Kind::Native(_) => true,
                Kind::Method(Value::Obj(func), _) => matches!(func.kind, Kind::Native(_)),
                _ => false,
            },
            _ => false,
        }
    }

    fn legacy_profile(&mut self, event: u32, args: &[Value]) -> R<()> {
        match event {
            ev::PY_START | ev::PY_RESUME | ev::PY_THROW => self.profile_call("call", Value::None),
            ev::PY_RETURN | ev::PY_YIELD => self.profile_call("return", args.get(1).cloned().unwrap_or(Value::None)),
            ev::PY_UNWIND => self.profile_call("return", Value::None),
            ev::CALL | ev::C_RETURN | ev::C_RAISE => {
                let callable = args.get(1).cloned().unwrap_or(Value::None);
                if !Self::profile_c_function(&callable) {
                    return Ok(());
                }
                let what = match event {
                    ev::CALL => "c_call",
                    ev::C_RETURN => "c_return",
                    _ => "c_exception",
                };
                self.profile_call(what, callable)
            }
            _ => Ok(()),
        }
    }

    fn profile_call(&mut self, what: &str, arg: Value) -> R<()> {
        let callback = self.mon.profile_func.clone();
        if callback.is_none() {
            return Ok(());
        }
        let frame = self.top_frame_value();
        match self.call(&callback, vec![frame, Value::str(what), arg], Vec::new()) {
            Ok(_) => Ok(()),
            Err(e) => {
                self.set_profile_func(Value::None);
                Err(e)
            }
        }
    }

    /// `sys.call_tracing(func, args)`: calls `func(*args)` with tracing enabled.
    pub fn call_tracing(&mut self, func: &Value, args: Vec<Value>) -> R<Value> {
        let saved = std::mem::replace(&mut self.mon.in_callback, false);
        let r = self.call(func, args, Vec::new());
        self.mon.in_callback = saved;
        r
    }
}
