//! A Debug Adapter Protocol server for the languages on the shared bytecode loop.
//!
//! The protocol side is language-neutral: it drives `lumen_vm::bytecode::debug` (breakpoints,
//! stepping, pause, inspection) and renders values through `Lang::debug_repr` /
//! `Lang::debug_children`. A language plugs in with an [`Adapter`]: preparing and running the
//! program, mapping prototypes to source files, and evaluating expressions.
//!
//! The program runs on the thread that calls [`serve`]; a reader thread parses requests. When
//! the program stops, the debugger hook answers requests (stack, scopes, variables, evaluate,
//! breakpoints) until one resumes it. `pause` is answered by the reader thread through the
//! debugger's [`PauseHandle`].

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};

use lumen_vm::bytecode::debug::{self, Action, Debugger, Event, PauseHandle};
use lumen_vm::bytecode::{Lang, Proto, Thread};
use serde_json::{json, Value as Json};

#[cfg(feature = "luau")]
pub mod luau;
#[cfg(feature = "python")]
pub mod python;

// ---- framing --------------------------------------------------------------------------------

/// Read one message (`Content-Length` header, blank line, JSON body); `None` at end of input.
pub fn read_message(r: &mut impl BufRead) -> io::Result<Option<Json>> {
    let mut len = None;
    loop {
        let mut line = String::new();
        if r.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        let line = line.trim_end();
        if line.is_empty() {
            if len.is_some() {
                break;
            }
            continue;
        }
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                len = v.trim().parse::<usize>().ok();
            }
        }
    }
    let mut body = vec![0; len.unwrap_or(0)];
    r.read_exact(&mut body)?;
    serde_json::from_slice(&body).map(Some).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// Write one message with its `Content-Length` header.
pub fn write_message(w: &mut impl Write, msg: &Json) -> io::Result<()> {
    let body = serde_json::to_vec(msg)?;
    write!(w, "Content-Length: {}\r\n\r\n", body.len())?;
    w.write_all(&body)?;
    w.flush()
}

/// The client end: responses and events, numbered, from any thread.
#[derive(Clone)]
pub struct Client {
    w: Arc<Mutex<Box<dyn Write + Send>>>,
    seq: Arc<AtomicI64>,
}

impl Client {
    fn new(w: Box<dyn Write + Send>) -> Client {
        Client {
            w: Arc::new(Mutex::new(w)),
            seq: Arc::new(AtomicI64::new(0)),
        }
    }

    fn send(&self, mut msg: Json) {
        let mut w = self.w.lock().unwrap_or_else(|e| e.into_inner());
        msg["seq"] = json!(self.seq.fetch_add(1, Ordering::Relaxed) + 1);
        let _ = write_message(&mut *w, &msg);
    }

    pub fn event(&self, event: &str, body: Json) {
        self.send(json!({ "type": "event", "event": event, "body": body }));
    }

    fn respond(&self, req: &Json, body: Result<Json, String>) {
        let mut m = json!({
            "type": "response",
            "request_seq": req["seq"],
            "command": req["command"],
            "success": body.is_ok(),
        });
        match body {
            Ok(b) => m["body"] = b,
            Err(e) => m["message"] = json!(e),
        }
        self.send(m);
    }
}

/// Where the program's output goes: `output` events.
#[derive(Clone)]
pub struct Output(Client);

impl Output {
    /// `category`: `stdout`, `stderr` or `console`.
    pub fn write(&self, category: &str, text: &[u8]) {
        self.0
            .event("output", json!({ "category": category, "output": String::from_utf8_lossy(text) }));
    }
}

// ---- the language side ----------------------------------------------------------------------

type V<A> = <<A as Adapter>::L as Lang>::Value;

/// What a language provides to be debugged.
pub trait Adapter: 'static {
    type L: Lang;

    /// Prepare the program the `launch` request's arguments name (`program`, `args`, `cwd`);
    /// nothing runs yet. Its output goes to `out`.
    fn launch(&mut self, args: &Json, out: Output) -> Result<(), String>;

    /// The language state (valid after [`Adapter::launch`]).
    fn lang(&mut self) -> &mut Self::L;

    /// Load and run the program: its exit status. Debugger stops happen inside.
    fn run(&mut self) -> Result<i32, String>;

    /// The source file a prototype was compiled from.
    fn source(p: &Proto<Self::L>) -> Option<String>;

    /// The name a frame of `p` shows.
    fn frame_name(p: &Proto<Self::L>) -> String {
        if p.name.is_empty() { "(anonymous)".into() } else { p.name.to_string() }
    }

    /// Frames of prototypes the user should not see (built-ins written in bytecode).
    fn hidden(p: &Proto<Self::L>) -> bool {
        let _ = p;
        false
    }

    /// Evaluate `expr` with `scope` visible (later entries shadow earlier ones).
    fn evaluate(lang: &mut Self::L, scope: &[(Rc<str>, V<Self>)], expr: &str) -> Result<V<Self>, String>;

    /// Whether a breakpoint condition's value holds.
    fn truthy(v: &V<Self>) -> bool;
}

// ---- breakpoints ----------------------------------------------------------------------------

struct Bp {
    id: i64,
    line: u32,
    cond: Option<String>,
    hit: Option<String>,
    hits: u32,
    verified: bool,
}

impl Bp {
    fn json(&self) -> Json {
        json!({ "id": self.id, "verified": self.verified, "line": self.line })
    }

    /// Count a hit; whether the hit condition holds.
    fn count(&mut self) -> bool {
        self.hits += 1;
        let Some(h) = self.hit.as_deref().map(str::trim) else { return true };
        let (op, n) = if let Some(n) = h.strip_prefix(">=") {
            (">=", n)
        } else if let Some(n) = h.strip_prefix("==") {
            ("==", n)
        } else if let Some(n) = h.strip_prefix('>') {
            (">", n)
        } else if let Some(n) = h.strip_prefix('%') {
            ("%", n)
        } else {
            ("==", h)
        };
        let Ok(n) = n.trim().parse::<u32>() else { return true };
        match op {
            ">=" => self.hits >= n,
            ">" => self.hits > n,
            "%" => n != 0 && self.hits.is_multiple_of(n),
            _ => self.hits == n,
        }
    }
}

/// Paths compare with `/` separators (and case-insensitively on Windows).
fn norm(path: &str) -> String {
    let p = path.trim_start_matches(r"\\?\").replace('\\', "/");
    if cfg!(windows) {
        p.to_lowercase()
    } else {
        p
    }
}

struct Shared {
    client: Client,
    rx: Receiver<Json>,
    bps: HashMap<String, (String, Vec<Bp>)>,
    next_id: i64,
    exc_all: bool,
    exc_uncaught: bool,
    abort: Arc<AtomicBool>,
    /// A `disconnect` / `terminate` that stopped the program, answered once it has ended.
    ending: Option<Json>,
}

/// Set the breakpoints of `path` in every loaded chunk compiled from it.
fn apply_bps<A: Adapter>(lang: &mut A::L, sh: &mut Shared, path: &str) {
    let roots: Vec<Rc<Proto<A::L>>> = lang.debug_slot().map(|s| s.roots().to_vec()).unwrap_or_default();
    let Some((_, bps)) = sh.bps.get_mut(path) else { return };
    for root in roots.iter().filter(|r| A::source(r).is_some_and(|s| norm(&s) == path)) {
        debug::walk(root, &mut |p| debug::clear_breakpoints(p));
        for bp in bps.iter_mut() {
            if !debug::line_breakpoint(root, bp.line, true).is_empty() {
                bp.verified = true;
            }
        }
    }
}

fn set_breakpoints<A: Adapter>(lang: Option<&mut A::L>, sh: &mut Shared, args: &Json) -> Json {
    let raw = args["source"]["path"].as_str().unwrap_or_default().to_string();
    let path = norm(&raw);
    let mut list = Vec::new();
    for b in args["breakpoints"].as_array().into_iter().flatten() {
        sh.next_id += 1;
        list.push(Bp {
            id: sh.next_id,
            line: b["line"].as_u64().unwrap_or(0) as u32,
            cond: b["condition"].as_str().filter(|s| !s.trim().is_empty()).map(String::from),
            hit: b["hitCondition"].as_str().filter(|s| !s.trim().is_empty()).map(String::from),
            hits: 0,
            verified: false,
        });
    }
    sh.bps.insert(path.clone(), (raw, list));
    if let Some(lang) = lang {
        apply_bps::<A>(lang, sh, &path);
    }
    let bps: Vec<Json> = sh.bps[&path].1.iter().map(Bp::json).collect();
    json!({ "breakpoints": bps })
}

fn set_exception_breakpoints<L: Lang>(lang: Option<&mut L>, sh: &mut Shared, args: &Json) {
    let filters: Vec<&str> = args["filters"].as_array().into_iter().flatten().filter_map(Json::as_str).collect();
    sh.exc_all = filters.contains(&"all");
    sh.exc_uncaught = filters.contains(&"uncaught");
    if let Some(slot) = lang.and_then(|l| l.debug_slot()) {
        if sh.exc_all || sh.exc_uncaught {
            slot.trace |= debug::trace::EXCEPTION;
        } else {
            slot.trace &= !debug::trace::EXCEPTION;
        }
    }
}

// ---- the debugger hook ----------------------------------------------------------------------

enum Container<V> {
    Locals(usize),
    Upvalues(usize),
    Children(V),
}

struct Hook<A: Adapter> {
    sh: Rc<RefCell<Shared>>,
    refs: Vec<Container<V<A>>>,
    _a: PhantomData<A>,
}

fn frames_json<A: Adapter>(th: &Thread<A::L>, args: &Json) -> Json {
    let frames = th.debug_frames();
    let visible: Vec<_> = frames.iter().filter(|f| !A::hidden(f.proto)).collect();
    let start = args["startFrame"].as_u64().unwrap_or(0) as usize;
    let levels = args["levels"].as_u64().filter(|&n| n > 0).map_or(usize::MAX, |n| n as usize);
    let out: Vec<Json> = visible
        .iter()
        .skip(start)
        .take(levels)
        .map(|f| {
            let name = A::frame_name(f.proto);
            let mut j = json!({ "id": f.level + 1, "name": name, "line": f.line, "column": 1 });
            if let Some(src) = A::source(f.proto) {
                let short = src.rsplit(['/', '\\']).next().unwrap_or(&src).to_string();
                j["source"] = json!({ "name": short, "path": src });
            }
            j
        })
        .collect();
    json!({ "stackFrames": out, "totalFrames": visible.len() })
}

fn scope_of<L: Lang>(th: &Thread<L>, level: usize) -> Vec<(Rc<str>, L::Value)> {
    let mut out = Vec::new();
    if let Some(f) = th.debug_frames().get(level) {
        out.extend(debug::upvalues(f.closure));
    }
    out.extend(th.frame_locals(level).into_iter().map(|l| (l.name, l.value)));
    out
}

impl<A: Adapter> Hook<A> {
    fn var_ref(&mut self, lang: &mut A::L, v: &V<A>) -> usize {
        if lang.debug_children(v).is_empty() {
            0
        } else {
            self.refs.push(Container::Children(v.clone()));
            self.refs.len()
        }
    }

    fn variable(&mut self, lang: &mut A::L, name: &str, v: &V<A>) -> Json {
        let value = lang.debug_repr(v);
        let r = self.var_ref(lang, v);
        json!({ "name": name, "value": value, "variablesReference": r })
    }

    fn level(args: &Json) -> usize {
        args["frameId"].as_u64().map_or(0, |id| id.saturating_sub(1) as usize)
    }

    /// Requests answered while stopped (other than the ones that resume).
    fn request(&mut self, lang: &mut A::L, th: &mut Thread<A::L>, req: &Json) -> Result<Json, String> {
        let args = &req["arguments"];
        match req["command"].as_str().unwrap_or_default() {
            "threads" => Ok(threads()),
            "stackTrace" => Ok(frames_json::<A>(th, args)),
            "scopes" => {
                let level = Self::level(args);
                self.refs.push(Container::Locals(level));
                let locals = self.refs.len();
                let mut scopes = vec![json!({
                    "name": "Locals", "presentationHint": "locals",
                    "variablesReference": locals, "expensive": false,
                })];
                if th.debug_frames().get(level).is_some_and(|f| !f.closure.upvals.is_empty()) {
                    self.refs.push(Container::Upvalues(level));
                    scopes.push(json!({
                        "name": "Upvalues", "variablesReference": self.refs.len(), "expensive": false,
                    }));
                }
                Ok(json!({ "scopes": scopes }))
            }
            "variables" => {
                let r = args["variablesReference"].as_u64().unwrap_or(0) as usize;
                let vars: Vec<(String, V<A>)> = match r.checked_sub(1).and_then(|i| self.refs.get(i)) {
                    Some(Container::Locals(level)) => {
                        th.frame_locals(*level).into_iter().map(|l| (l.name.to_string(), l.value)).collect()
                    }
                    Some(Container::Upvalues(level)) => th
                        .debug_frames()
                        .get(*level)
                        .map(|f| debug::upvalues(f.closure).into_iter().map(|(n, v)| (n.to_string(), v)).collect())
                        .unwrap_or_default(),
                    Some(Container::Children(v)) => {
                        let v = v.clone();
                        lang.debug_children(&v)
                    }
                    None => return Err("unknown variables reference".into()),
                };
                let out: Vec<Json> = vars.iter().map(|(n, v)| self.variable(lang, n, v)).collect();
                Ok(json!({ "variables": out }))
            }
            "evaluate" => {
                let level = Self::level(args);
                let scope = scope_of(th, level);
                let expr = args["expression"].as_str().unwrap_or_default();
                let v = A::evaluate(lang, &scope, expr)?;
                let result = lang.debug_repr(&v);
                let r = self.var_ref(lang, &v);
                Ok(json!({ "result": result, "variablesReference": r }))
            }
            "setVariable" => {
                let r = args["variablesReference"].as_u64().unwrap_or(0) as usize;
                let name = args["name"].as_str().unwrap_or_default();
                let text = args["value"].as_str().unwrap_or_default();
                let level = match r.checked_sub(1).and_then(|i| self.refs.get(i)) {
                    Some(Container::Locals(l) | Container::Upvalues(l)) => *l,
                    _ => return Err("only locals and upvalues can be set".into()),
                };
                let is_local = matches!(self.refs[r - 1], Container::Locals(_));
                let v = A::evaluate(lang, &scope_of(th, level), text)?;
                if is_local {
                    let local = th.frame_locals(level).into_iter().rev().find(|l| &*l.name == name);
                    let Some(local) = local else { return Err(format!("no local {name}")) };
                    th.write_local(&local, v.clone());
                } else {
                    let frames = th.debug_frames();
                    let Some(f) = frames.get(level) else { return Err("no frame".into()) };
                    let i = debug::upvalues(f.closure).iter().position(|(n, _)| &**n == name);
                    if !i.is_some_and(|i| debug::set_upvalue(f.closure, i, v.clone())) {
                        return Err(format!("no upvalue {name}"));
                    }
                }
                let value = lang.debug_repr(&v);
                let r = self.var_ref(lang, &v);
                Ok(json!({ "value": value, "variablesReference": r }))
            }
            "setBreakpoints" => Ok(set_breakpoints::<A>(Some(lang), &mut self.sh.borrow_mut(), args)),
            "setExceptionBreakpoints" => {
                set_exception_breakpoints(Some(lang), &mut self.sh.borrow_mut(), args);
                Ok(json!({}))
            }
            "configurationDone" | "setFunctionBreakpoints" => Ok(json!({})),
            c => Err(format!("{c} is not supported")),
        }
    }

    /// Whether a breakpoint stop at the innermost frame should be reported.
    fn breakpoint_holds(&mut self, lang: &mut A::L, th: &Thread<A::L>) -> bool {
        let (line, src) = match th.debug_frames().first() {
            Some(f) => (f.line, A::source(f.proto)),
            None => return true,
        };
        let cond = {
            let mut sh = self.sh.borrow_mut();
            let Some((_, bps)) = src.and_then(|s| sh.bps.get_mut(&norm(&s))) else { return true };
            let Some(bp) = bps.iter_mut().find(|b| b.line == line) else { return true };
            if !bp.count() {
                return false;
            }
            bp.cond.clone()
        };
        let Some(cond) = cond else { return true };
        match A::evaluate(lang, &scope_of(th, 0), &cond) {
            Ok(v) => A::truthy(&v),
            Err(e) => {
                let msg = format!("breakpoint condition `{cond}`: {e}\n");
                Output(self.sh.borrow().client.clone()).write("stderr", msg.as_bytes());
                true
            }
        }
    }
}

fn threads() -> Json {
    json!({ "threads": [{ "id": 1, "name": "main" }] })
}

impl<A: Adapter> Debugger<A::L> for Hook<A> {
    fn event(&mut self, lang: &mut A::L, th: &mut Thread<A::L>, ev: Event<'_, V<A>>) -> Action {
        if self.sh.borrow().abort.load(Ordering::Relaxed) {
            return Action::Suspend;
        }
        let (reason, text) = match ev {
            Event::Breakpoint => {
                if !self.breakpoint_holds(lang, th) {
                    return Action::Continue;
                }
                ("breakpoint", None)
            }
            Event::Step => ("step", None),
            Event::Pause => ("pause", None),
            Event::Trap => ("breakpoint", Some("debugger statement".to_string())),
            Event::Exception { value, uncaught } => {
                let sh = self.sh.borrow();
                if !(sh.exc_all || (sh.exc_uncaught && uncaught)) {
                    return Action::Continue;
                }
                drop(sh);
                ("exception", Some(lang.debug_repr(value)))
            }
            Event::Call | Event::Line | Event::Return => return Action::Continue,
        };
        self.refs.clear();
        let client = self.sh.borrow().client.clone();
        let mut body = json!({ "reason": reason, "threadId": 1, "allThreadsStopped": true });
        if let Some(t) = text {
            body["description"] = json!(t);
            body["text"] = json!(t);
        }
        client.event("stopped", body);
        loop {
            let req = self.sh.borrow().rx.recv();
            let Ok(req) = req else {
                self.sh.borrow().abort.store(true, Ordering::Relaxed);
                return Action::Suspend;
            };
            let action = match req["command"].as_str().unwrap_or_default() {
                "continue" => Some(Action::Continue),
                "next" => Some(Action::StepOver),
                "stepIn" => Some(Action::StepIn),
                "stepOut" => Some(Action::StepOut),
                "disconnect" | "terminate" => {
                    let mut sh = self.sh.borrow_mut();
                    sh.abort.store(true, Ordering::Relaxed);
                    sh.ending = Some(req);
                    return Action::Suspend;
                }
                _ => None,
            };
            if let Some(a) = action {
                let body = if a == Action::Continue { json!({ "allThreadsContinued": true }) } else { json!({}) };
                client.respond(&req, Ok(body));
                self.refs.clear();
                return a;
            }
            let r = self.request(lang, th, &req);
            client.respond(&req, r);
        }
    }

    fn loaded(&mut self, lang: &mut A::L, proto: &Rc<Proto<A::L>>) {
        let Some(path) = A::source(proto).map(|s| norm(&s)) else { return };
        let mut sh = self.sh.borrow_mut();
        if !sh.bps.contains_key(&path) {
            return;
        }
        apply_bps::<A>(lang, &mut sh, &path);
        let (raw, bps) = &sh.bps[&path];
        for bp in bps {
            let mut b = bp.json();
            b["source"] = json!({ "path": raw });
            sh.client.event("breakpoint", json!({ "reason": "changed", "breakpoint": b }));
        }
    }
}

// ---- the server -----------------------------------------------------------------------------

fn capabilities() -> Json {
    json!({
        "supportsConfigurationDoneRequest": true,
        "supportsConditionalBreakpoints": true,
        "supportsHitConditionalBreakpoints": true,
        "supportsEvaluateForHovers": true,
        "supportsSetVariable": true,
        "supportsTerminateRequest": true,
        "exceptionBreakpointFilters": [
            { "filter": "uncaught", "label": "Uncaught Exceptions", "default": false },
            { "filter": "all", "label": "All Exceptions", "default": false },
        ],
    })
}

/// Serve one debug session: requests from `input`, responses and events to `output`. Returns
/// once the client disconnects (or `input` ends).
pub fn serve<A: Adapter>(mut adapter: A, input: impl Read + Send + 'static, output: impl Write + Send + 'static) -> io::Result<()> {
    let client = Client::new(Box::new(output));
    let (tx, rx) = mpsc::channel::<Json>();
    let abort = Arc::new(AtomicBool::new(false));
    let pause: Arc<Mutex<Option<PauseHandle>>> = Arc::default();
    {
        let (client, abort, pause) = (client.clone(), abort.clone(), pause.clone());
        std::thread::Builder::new().name("dap-reader".into()).spawn(move || {
            let mut r = BufReader::new(input);
            while let Ok(Some(m)) = read_message(&mut r) {
                let p = pause.lock().unwrap_or_else(|e| e.into_inner()).clone();
                match m["command"].as_str() {
                    Some("pause") => {
                        if let Some(p) = p {
                            p.pause();
                        }
                        client.respond(&m, Ok(json!({})));
                        continue;
                    }
                    Some("disconnect" | "terminate") => {
                        abort.store(true, Ordering::Relaxed);
                        if let Some(p) = p {
                            p.pause();
                        }
                    }
                    _ => {}
                }
                if tx.send(m).is_err() {
                    break;
                }
            }
        })?;
    }
    let sh = Rc::new(RefCell::new(Shared {
        client: client.clone(),
        rx,
        bps: HashMap::new(),
        next_id: 0,
        exc_all: false,
        exc_uncaught: false,
        abort: abort.clone(),
        ending: None,
    }));
    let (mut launched, mut configured, mut ran) = (false, false, false);
    loop {
        let req = sh.borrow().rx.recv();
        let Ok(req) = req else { return Ok(()) };
        let args = &req["arguments"];
        let r = match req["command"].as_str().unwrap_or_default() {
            "initialize" => {
                client.respond(&req, Ok(capabilities()));
                client.event("initialized", json!({}));
                continue;
            }
            "launch" if launched => Err("already launched".to_string()),
            "launch" => match adapter.launch(args, Output(client.clone())) {
                Ok(()) => {
                    launched = true;
                    let hook = Hook::<A> {
                        sh: sh.clone(),
                        refs: Vec::new(),
                        _a: PhantomData,
                    };
                    let lang = adapter.lang();
                    let mut s = sh.borrow_mut();
                    let filters = json!({ "filters": [
                        if s.exc_all { "all" } else { "" },
                        if s.exc_uncaught { "uncaught" } else { "" },
                    ]});
                    set_exception_breakpoints(Some(&mut *lang), &mut s, &filters);
                    drop(s);
                    match lang.debug_slot() {
                        Some(slot) => {
                            slot.attach(Box::new(hook));
                            let handle = slot.pause_handle();
                            if args["stopOnEntry"].as_bool() == Some(true) {
                                handle.pause();
                                debug::enable_twins(lang);
                            }
                            *pause.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
                            Ok(json!({}))
                        }
                        None => Err("this language has no debugger".to_string()),
                    }
                }
                Err(e) => Err(e),
            },
            "attach" => Err("attach is not supported: use launch".to_string()),
            "setBreakpoints" => Ok(set_breakpoints::<A>(launched.then(|| adapter.lang()), &mut sh.borrow_mut(), args)),
            "setExceptionBreakpoints" => {
                set_exception_breakpoints(launched.then(|| adapter.lang()), &mut sh.borrow_mut(), args);
                Ok(json!({}))
            }
            "setFunctionBreakpoints" => Ok(json!({ "breakpoints": [] })),
            "configurationDone" => {
                configured = true;
                Ok(json!({}))
            }
            "threads" => Ok(threads()),
            "disconnect" => {
                client.respond(&req, Ok(json!({})));
                return Ok(());
            }
            "terminate" => {
                if !ran {
                    client.event("terminated", json!({}));
                }
                Ok(json!({}))
            }
            c => Err(format!("{c}: the program is not stopped")),
        };
        client.respond(&req, r);
        if launched && configured && !ran {
            ran = true;
            let code = match adapter.run() {
                Ok(c) => c,
                Err(e) => {
                    if !abort.load(Ordering::Relaxed) {
                        Output(client.clone()).write("stderr", format!("{e}\n").as_bytes());
                    }
                    1
                }
            };
            client.event("exited", json!({ "exitCode": code }));
            client.event("terminated", json!({}));
            let ending = sh.borrow_mut().ending.take();
            if let Some(req) = ending {
                client.respond(&req, Ok(json!({})));
                if req["command"] == "disconnect" {
                    return Ok(());
                }
            }
        }
    }
}

/// [`serve`] over this process's stdin and stdout.
pub fn serve_stdio<A: Adapter>(adapter: A) -> io::Result<()> {
    serve(adapter, io::stdin(), io::stdout())
}

/// [`serve`] for one client connecting to `addr` (`host:port`).
pub fn serve_tcp<A: Adapter>(adapter: A, addr: &str) -> io::Result<()> {
    let listener = std::net::TcpListener::bind(addr)?;
    let (stream, _) = listener.accept()?;
    serve(adapter, stream.try_clone()?, stream)
}
