//! The runtime state natives and the dispatch loop's slow paths run against: globals, the
//! per-type metatables, the call protocol for natives and the hook through which the loop runs
//! Luau closures.

use crate::error::{LResult, LuauError};
use crate::obj::{new_table, table, table_mut, Obj, ObjKind};
use crate::ops::{get_tm, type_name};
use crate::table::{Table, Tm};
use crate::value::Value;
use lumen_vm::heap::Gc;
use std::any::TypeId;
use std::collections::HashMap;

/// Runs a Luau closure (installed by the dispatch loop): the callee, its arguments, and the
/// vector its results go to.
pub type CallHook = fn(&mut Runtime, &Value, &[Value], &mut Vec<Value>) -> LResult<()>;

/// `luaL_where(level)`: the `chunk:line: ` prefix for `error(msg, level)` (installed by the
/// dispatch loop; empty without one).
pub type WhereHook = fn(&Runtime, u32) -> String;

/// Nesting of native calls before "C stack overflow" (Luau's `LUAI_MAXCCALLS`).
pub const MAX_NATIVE_DEPTH: u32 = 200;

/// The runtime state (`lua_State` plus its global state). Natives take it as `&mut LuauCtx`.
pub struct Runtime {
    pub globals: Gc<Obj>,
    pub registry: Gc<Obj>,
    /// Metatables of the types without their own (`string` has one), by `Value` tag.
    pub type_meta: [Option<Gc<Obj>>; 11],
    pub call_hook: Option<CallHook>,
    pub where_hook: Option<WhereHook>,
    /// Where `print` writes.
    pub output: Box<dyn FnMut(&[u8])>,
    /// The native function being called (its upvalues hold per-closure state).
    pub callee: Option<Gc<Obj>>,
    /// Multiple results of bound natives in flight (see `bind`).
    pub(crate) tuples: Vec<Vec<Value>>,
    /// Metatables of `#[class]` types exposed to Luau.
    pub(crate) class_meta: HashMap<TypeId, Gc<Obj>>,
    /// `math.random`'s PCG32 state and stream.
    pub rng: (u64, u64),
    depth: u32,
}

/// The name natives use for the runtime (`lumen_bind` recognizes `&mut ...Ctx` parameters).
pub type LuauCtx = Runtime;

fn empty_table() -> Gc<Obj> {
    match new_table(Table::new()) {
        Value::Table(g) => g,
        _ => unreachable!(),
    }
}

impl Default for Runtime {
    fn default() -> Self {
        Runtime::bare()
    }
}

impl Runtime {
    /// A runtime with empty globals and no libraries.
    pub fn bare() -> Runtime {
        let mut rt = Runtime {
            globals: empty_table(),
            registry: empty_table(),
            type_meta: Default::default(),
            call_hook: None,
            where_hook: None,
            output: Box::new(|b| {
                use std::io::Write;
                let _ = std::io::stdout().write_all(b);
            }),
            callee: None,
            tuples: Vec::new(),
            class_meta: HashMap::new(),
            rng: (0, 0),
            depth: 0,
        };
        crate::stdlib::math::seed(&mut rt, 0);
        rt
    }

    /// A runtime with the standard library opened.
    pub fn new() -> Runtime {
        let mut rt = Runtime::bare();
        crate::stdlib::open_all(&mut rt);
        rt
    }

    pub fn get_global(&self, name: &str) -> Value {
        table(&self.globals).get_str(name.as_bytes())
    }

    pub fn set_global(&mut self, name: &str, v: Value) {
        table_mut(&self.globals).set_str(name, v);
    }

    /// `f(args...)`, results in `out` (cleared first): natives directly, Luau closures through
    /// the call hook, other values through `__call`.
    pub fn call_into(&mut self, f: &Value, args: &[Value], out: &mut Vec<Value>) -> LResult<()> {
        out.clear();
        if let Value::Function(g) = f {
            let native = match &g.borrow().kind {
                ObjKind::Native(n) => Some(n.f),
                _ => None,
            };
            return match native {
                Some(nf) => {
                    if self.depth >= MAX_NATIVE_DEPTH {
                        return Err(LuauError::rt("C stack overflow"));
                    }
                    self.depth += 1;
                    let prev = self.callee.replace(g.clone());
                    let r = nf(self, args, out);
                    self.callee = prev;
                    self.depth -= 1;
                    r
                }
                None => match self.call_hook {
                    Some(h) => h(self, f, args, out),
                    None => Err(LuauError::rt(
                        "attempt to call a Luau function with no interpreter installed",
                    )),
                },
            };
        }
        let tm = get_tm(self, f, Tm::Call);
        if tm.is_nil() {
            return Err(LuauError::rt(format!(
                "attempt to call a {} value",
                type_name(self, f)
            )));
        }
        let mut a = Vec::with_capacity(args.len() + 1);
        a.push(f.clone());
        a.extend_from_slice(args);
        self.call_into(&tm, &a, out)
    }

    /// `f(args...)` with its results.
    pub fn call(&mut self, f: &Value, args: &[Value]) -> LResult<Vec<Value>> {
        let mut out = Vec::new();
        self.call_into(f, args, &mut out)?;
        Ok(out)
    }

    /// The upvalues of the native being called.
    pub fn callee_upvals(&self) -> Vec<Value> {
        match self.callee.as_ref().map(|g| g.borrow()) {
            Some(o) => match &o.kind {
                ObjKind::Native(n) => n.upvals.clone(),
                _ => Vec::new(),
            },
            None => Vec::new(),
        }
    }

    /// Replace upvalue `i` of the native being called.
    pub fn set_callee_upval(&self, i: usize, v: Value) {
        if let Some(g) = &self.callee {
            if let ObjKind::Native(n) = &mut g.borrow_mut().kind {
                if let Some(slot) = n.upvals.get_mut(i) {
                    *slot = v;
                }
            }
        }
    }

    /// `luaL_where(level)`.
    pub fn where_(&self, level: u32) -> String {
        self.where_hook.map_or(String::new(), |h| h(self, level))
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        // Break the usual cycles (`_G._G`, library tables reachable from metatables) so the
        // runtime's objects die by refcount; anything else waits for a collection.
        self.type_meta = Default::default();
        self.class_meta.clear();
        table_mut(&self.registry).clear();
        let g = table(&self.globals).entries();
        table_mut(&self.globals).clear();
        for (_, v) in g {
            if let Value::Table(t) = v {
                if let Ok(mut tb) = t.try_borrow_mut() {
                    if let ObjKind::Table(tb) = &mut tb.kind {
                        tb.meta = None;
                    }
                }
            }
        }
    }
}
