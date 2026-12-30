//! The runtime: globals, the environment scripts are compiled against, loaded programs and the
//! calls into them. The runtime is also the dispatch loop's language (`lang`).

use std::any::TypeId;
use std::collections::HashMap;
use std::rc::Rc;

use lumen_bind::{IntoRet, Module};
use lumen_common::mt19937::Mt19937;
use lumen_vm::heap::Gc;

use crate::bind::Pas;
use crate::env::Env;
use crate::error::CompileError;
use crate::obj::{alloc, ExcObj, ObjKind};
use crate::ops::{self, exc::*, R};
use crate::source::Loader;
use crate::types::Sig;
use crate::value::Value;

pub type VmThread = lumen_vm::bytecode::Thread<Runtime>;

/// The name natives use for the runtime (`lumen_bind` recognizes `&mut ...Ctx` parameters).
pub type PasCtx = Runtime;

/// The most nested calls before `erOutOfStackRange`.
pub const MAX_DEPTH: u32 = 2000;

/// The text of the error a script stopped by [`Runtime::set_interrupt`] fails with.
pub const INTERRUPTED: &str = "interrupted";

pub struct Options {
    /// Where `Writeln` and friends write (a line without its newline).
    pub output: Box<dyn FnMut(&str)>,
    /// Reads the source of a unit by name; `None` when it does not exist.
    pub unit_loader: Option<Loader>,
    /// Reads the file an `{$I name}` directive names.
    pub include_loader: Option<Loader>,
    /// The symbols `{$IFDEF}` finds defined.
    pub defines: Vec<String>,
    /// What scripts may reach outside the language: nothing, unless this says otherwise.
    pub access: lumen_os::access::Access,
}

impl Default for Options {
    fn default() -> Self {
        Options { output: Box::new(|s| println!("{s}")), unit_loader: None, include_loader: None, defines: Vec::new(), access: Default::default() }
    }
}

pub struct Runtime {
    pub env: Env,
    pub globals: Vec<Value>,
    pub output: Box<dyn FnMut(&str)>,
    pub unit_loader: Option<Loader>,
    pub include_loader: Option<Loader>,
    pub defines: Vec<String>,
    /// See [`Options::access`].
    pub access: lumen_os::access::Access,
    /// Host classes by Rust type: the index in `env.classes`.
    pub host_classes: HashMap<TypeId, u32>,
    /// By Rust type: makes the data of an instance of a host class from the boxed value.
    pub(crate) host_boxes: HashMap<TypeId, crate::bind::HostBox>,
    /// The programs that are loaded, for [`Runtime::program`].
    pub(crate) programs: Vec<Program>,
    /// The names of the global variables and procedures of the programs, by slot.
    pub(crate) global_names: HashMap<u32, Rc<str>>,
    /// What states refer to by name ([`Runtime::set_permanent`]).
    pub(crate) permanent: lumen_vm::saved::Permanent<Value>,
    /// What `Random` draws from; seeded when it is first used.
    pub(crate) rng: Option<Mt19937>,
    /// The exception the running handler received.
    pub current_exc: Option<Value>,
    pub formats: crate::system::Formats,
    /// The shared loop's debugger slot.
    pub debug: lumen_vm::bytecode::debug::DebugSlot<Runtime>,
    /// The thread the loop runs on now.
    pub(crate) th: *mut VmThread,
    main_th: *mut VmThread,
    interrupt: Option<lumen_common::limits::InterruptHandle>,
    pub(crate) ticks: Option<lumen_common::limits::TickBudget>,
}

impl Default for Runtime {
    fn default() -> Self {
        Runtime::new()
    }
}

#[derive(Clone, Debug)]
pub struct ProcInfo {
    pub name: Rc<str>,
    pub sig: Rc<Sig>,
    /// The global holding the function value.
    pub slot: u32,
}

/// A compiled script.
#[derive(Clone, Debug)]
pub struct Program {
    pub name: Rc<str>,
    /// By lower-case name.
    pub procs: HashMap<String, ProcInfo>,
    /// The main block (after the initialization of the units it uses).
    pub main: Value,
    pub first_global: u32,
    pub globals: u32,
    /// Variables that others refer to are lists of a key and a container (see `ops::pair_ref`).
    pub pairs: bool,
}

/// What a call of a script procedure gave back.
#[derive(Debug)]
pub struct Outcome {
    pub ret: Value,
    /// The final values of the `var` and `out` arguments: `(index, value)`.
    pub vars: Vec<(usize, Value)>,
}

/// Arguments of [`Runtime::fire`].
pub trait IntoArgs {
    fn into_args(self, rt: &mut Runtime) -> R<Vec<Value>>;
}

impl IntoArgs for () {
    fn into_args(self, _: &mut Runtime) -> R<Vec<Value>> {
        Ok(Vec::new())
    }
}

macro_rules! tuple_args {
    ($($t:ident $i:tt),+) => {
        impl<$($t: IntoRet<Pas>),+> IntoArgs for ($($t,)+) {
            fn into_args(self, rt: &mut Runtime) -> R<Vec<Value>> {
                Ok(vec![$(self.$i.into_ret(rt)?),+])
            }
        }
    };
}

tuple_args!(A 0);
tuple_args!(A 0, B 1);
tuple_args!(A 0, B 1, C 2);
tuple_args!(A 0, B 1, C 2, D 3);
tuple_args!(A 0, B 1, C 2, D 3, E 4);
tuple_args!(A 0, B 1, C 2, D 3, E 4, F 5);
tuple_args!(A 0, B 1, C 2, D 3, E 4, F 5, G 6);
tuple_args!(A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7);
tuple_args!(A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7, I 8);
tuple_args!(A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7, I 8, J 9);

impl Runtime {
    /// A runtime with the library of the language installed.
    pub fn new() -> Runtime {
        Runtime::with_options(Options::default())
    }

    pub fn with_options(o: Options) -> Runtime {
        let mut main = Box::new(VmThread::new());
        main.set_max_depth(MAX_DEPTH);
        let main = Box::into_raw(main);
        let mut rt = Runtime {
            env: Env::new(),
            globals: Vec::new(),
            output: o.output,
            unit_loader: o.unit_loader,
            include_loader: o.include_loader,
            access: o.access,
            defines: o.defines,
            host_classes: HashMap::new(),
            host_boxes: HashMap::new(),
            programs: Vec::new(),
            global_names: HashMap::new(),
            permanent: Default::default(),
            rng: None,
            current_exc: None,
            formats: Default::default(),
            debug: Default::default(),
            th: main,
            main_th: main,
            interrupt: None,
            ticks: None,
        };
        crate::system::install(&mut rt);
        rt
    }

    /// The thread natives run on.
    pub fn thread(&mut self) -> &mut VmThread {
        // SAFETY: `th` points at the main thread, which lives as long as the runtime.
        unsafe { &mut *self.th }
    }

    pub(crate) fn main_thread(&mut self) -> &mut VmThread {
        // SAFETY: the main thread lives as long as the runtime.
        unsafe { &mut *self.main_th }
    }

    pub fn add_module<M: Module<Pas>>(&mut self) -> Result<(), String> {
        crate::bind::install_module::<M>(self)
    }

    /// Declare an event: a script procedure of this name must have this heading
    /// (`procedure OnTick(Count: Integer);`).
    pub fn declare_event(&mut self, heading: &str) -> Result<(), CompileError> {
        let (name, sig) = crate::parser::parse_heading(heading)?;
        let sig = crate::compile::resolve_sig(&mut self.env, &sig)?;
        self.env.events.insert(name.key(), (name.name.clone(), sig));
        Ok(())
    }

    pub fn load(&mut self, name: &str, src: &str) -> Result<Program, CompileError> {
        let program = crate::ir::bytecode(self, name, src)?;
        self.programs.push(program.clone());
        Ok(program)
    }

    /// The program that was loaded last under `name` and not unloaded, also one that
    /// [`Runtime::restore_state`] brought.
    pub fn program(&self, name: &str) -> Option<Program> {
        self.programs.iter().rev().find(|p| &*p.name == name).cloned()
    }

    pub fn run_main(&mut self, p: &Program) -> R<()> {
        self.call_fn(&p.main, &[]).map(drop)
    }

    pub fn has_proc(&self, p: &Program, name: &str) -> bool {
        p.procs.contains_key(&name.to_ascii_lowercase())
    }

    /// Call procedure `name`; `var` and `out` arguments are passed in fresh cells and come back in
    /// [`Outcome::vars`].
    pub fn call(&mut self, p: &Program, name: &str, args: &[Value]) -> R<Outcome> {
        let Some(info) = p.procs.get(&name.to_ascii_lowercase()) else {
            return Err(ops::throw(COULD_NOT_CALL_PROC, name));
        };
        let sig = info.sig.clone();
        if sig.params.len() != args.len() {
            return Err(ops::throw(COULD_NOT_CALL_PROC, &format!("{name}: wrong number of arguments")));
        }
        let f = self.globals.get(info.slot as usize).cloned().unwrap_or_default();
        let mut cells = Vec::new();
        let full: Vec<Value> = sig
            .params
            .iter()
            .zip(args)
            .enumerate()
            .map(|(i, (param, a))| {
                if param.by_ref() {
                    let c = if p.pairs { ops::new_pair_cell(a.clone()) } else { ops::new_cell(a.clone()) };
                    cells.push((i, c.clone()));
                    c
                } else {
                    a.clone()
                }
            })
            .collect();
        let ret = self.call_fn(&f, &full)?;
        let vars = cells.into_iter().map(|(i, c)| (i, if p.pairs { ops::pair_cell_get(self, &c) } else { ops::cell_get(&c) })).collect();
        Ok(Outcome { ret, vars })
    }

    /// Call an event handler if the script has one.
    pub fn fire(&mut self, p: &Program, name: &str, args: impl IntoArgs) -> R<Option<Outcome>> {
        if !self.has_proc(p, name) {
            return Ok(None);
        }
        let args = args.into_args(self)?;
        self.call(p, name, &args).map(Some)
    }

    /// Release the globals of a program.
    pub fn unload(&mut self, p: Program) {
        let main = p.main.as_obj();
        self.programs.retain(|q| !matches!((q.main.as_obj(), main), (Some(a), Some(b)) if Gc::ptr_eq(a, b)));
        let first = p.first_global as usize;
        let end = (first + p.globals as usize).min(self.globals.len());
        for i in first..end {
            let old = std::mem::take(&mut self.globals[i]);
            drop(old);
        }
    }

    /// Call a function value (script procedure or native).
    pub fn call_fn(&mut self, f: &Value, args: &[Value]) -> R<Value> {
        let th = self.th;
        // SAFETY: the thread outlives the call; natives hold no other reference to it.
        lumen_vm::bytecode::call1(self, unsafe { &mut *th }, f.clone(), args)
    }

    /// The first of `n` new global slots.
    pub fn alloc_globals(&mut self, n: u32) -> u32 {
        let first = self.globals.len() as u32;
        self.globals.resize(self.globals.len() + n as usize, Value::Nil);
        first
    }

    /// The text of an uncaught error: `[proc] (line:col): text`.
    pub fn error_text(&self, e: &Value) -> String {
        let Some(x) = ops::exc(e) else {
            return ops::variant_text(e).unwrap_or_else(|_| ops::kind_name(e).to_string());
        };
        let text = ops::exc_text(x.kind, &x.param);
        let place = if x.pos.line > 0 { format!("({}:{}): ", x.pos.line, x.pos.col) } else { String::new() };
        if x.proc.is_empty() {
            format!("{place}{text}")
        } else {
            format!("[{}] {place}{text}", x.proc)
        }
    }

    // ---- interrupts -----------------------------------------------------------------------------

    /// Stop the running script when `handle` is interrupted (from any thread): the calls on the
    /// stack end with an uncatchable error whose text is [`INTERRUPTED`]. The flag is polled at
    /// loop backedges.
    pub fn set_interrupt(&mut self, handle: lumen_common::limits::InterruptHandle) {
        self.interrupt = Some(handle);
    }

    /// Count the loop turns and calls that scripts run, and hold them to `budget`. Set it before the
    /// first script runs: what was compiled to native code before counts only some of them.
    ///
    /// Scripts cannot be paused: with [`WhenSpent::Pause`](lumen_common::limits::WhenSpent::Pause) they
    /// fail when out of ticks, with `Wait` their thread sleeps until another one refills the budget.
    pub fn set_tick_budget(&mut self, budget: Option<lumen_common::limits::TickBudget>) {
        self.ticks = budget;
    }

    pub fn interrupt_handle(&self) -> Option<lumen_common::limits::InterruptHandle> {
        self.interrupt.clone()
    }

    #[inline]
    pub fn interrupted(&self) -> bool {
        self.interrupt.as_ref().is_some_and(|h| h.is_interrupted())
    }

    #[inline]
    pub fn poll_interrupt(&self) -> R<()> {
        if self.interrupted() {
            return Err(Value::Exc(alloc(ObjKind::Exc(ExcObj {
                kind: CUSTOM_ERROR,
                param: Rc::from(INTERRUPTED),
                pos: Default::default(),
                proc: Rc::from(""),
                fatal: true,
            }))));
        }
        Ok(())
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        #[cfg(feature = "jit")]
        lumen_vm::bytecode::jit::forget_waiting();
        // SAFETY: the main thread was boxed by `with_options` and is not running.
        unsafe { drop(Box::from_raw(self.main_th)) };
    }
}
