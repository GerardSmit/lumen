//! What [`Runtime::open_lua`] adds: the functions Lua has and Luau left out, and versions of the
//! library functions that follow Lua where Luau differs. The ones that call back into the script
//! are in `lua.luau`.

use crate::bind::{Luau, Multi, TableArg};
use crate::error::{LResult, LuauError};
use crate::lang::{frames_of, new_function};
use crate::obj::{new_native, new_table, table, table_mut, Obj, ObjKind};
use crate::ops;
use crate::runtime::{LuauCtx, Runtime, VmThread};
use crate::stdlib::string::{ByteStrArg, MAX_STRING};
use crate::table::{Table, Tm};
use crate::value::Value;
use lumen_bind::{Host, Module};
use lumen_vm::bytecode::{Lang, Proto};
use lumen_vm::heap::Gc;
use lumen_vm::string::ByteStr;
use std::rc::Rc;

const PRELUDE: &str = include_str!("lua.luau");
/// Registry keys.
const INEXT_META: &str = "_LUA_INEXT";
const REGISTRY: &str = "_LUA_REGISTRY";
/// The names `load` was given, by the form positions show them in.
const SOURCES: &str = "_LUA_SOURCES";
/// How many of those are kept before they are all forgotten.
const MAX_SOURCES: usize = 256;

impl Runtime {
    /// Adds what Lua has and Luau left out, and makes the library follow Lua where they differ:
    /// `load`, `__pairs`, `__index` in `ipairs`, metamethods in the `table` functions, yields
    /// across `table.sort`, `string.gsub` and `__tostring`, more of `string`, `math`, `utf8`,
    /// `coroutine` and `debug`, and the statements of Lua that Luau reports as errors.
    ///
    /// Nothing of this is there without the call. Upstream Luau left the `debug` functions out on
    /// purpose, so that untrusted scripts sharing a runtime cannot reach each other: do not call
    /// this for such a runtime.
    ///
    /// Once a chunk that names `debug.getlocal` is loaded, everything runs in the interpreter: native code
    /// does not keep every local where the function finds it.
    ///
    /// Call it after the libraries are open, and before [`Runtime::sandbox`] and before loading
    /// the chunks that are to see it.
    pub fn open_lua(&mut self) {
        if let Err(e) = open(self) {
            panic!("opening the Lua functions failed: {e}");
        }
    }
}

/// The library table `name`, made when the runtime has none.
fn library(rt: &mut Runtime, name: &str) -> Gc<Obj> {
    if let Value::Table(t) = rt.get_global(name) {
        return t;
    }
    let t = new_table(Table::new());
    rt.set_global(name, t.clone());
    t.as_table().cloned().expect("a table")
}

fn set(t: &Gc<Obj>, name: &str, v: Value) {
    table_mut(t).set_str(name, v);
}

fn field(t: &Gc<Obj>, name: &str) -> Value {
    table(t).get_str(name.as_bytes())
}

/// Put the functions of module `M` into library `name`, or into the globals.
fn extend<M: Module<Luau>>(rt: &mut Runtime, name: Option<&str>) -> LResult<()> {
    let module = Luau::module_object::<M>(rt)?;
    let into = match name {
        Some(name) => library(rt, name),
        None => rt.globals.clone(),
    };
    if let Value::Table(m) = &module {
        let entries = table(m).entries();
        for (k, v) in entries {
            table_mut(&into).set(k, v).map_err(|e| e.error())?;
        }
    }
    Ok(())
}

fn open(rt: &mut Runtime) -> LResult<()> {
    extend::<globals::Module>(rt, None)?;
    extend::<table_ext::Module>(rt, Some("table"))?;
    extend::<string_ext::Module>(rt, Some("string"))?;
    extend::<math_ext::Module>(rt, Some("math"))?;
    extend::<utf8_ext::Module>(rt, Some("utf8"))?;
    extend::<coroutine_ext::Module>(rt, Some("coroutine"))?;
    extend::<debug_ext::Module>(rt, Some("debug"))?;

    let (tables, strings, math) = (library(rt, "table"), library(rt, "string"), library(rt, "math"));
    rt.set_global("unpack", field(&tables, "unpack"));
    set(&strings, "gfind", field(&strings, "gmatch"));
    set(&math, "mod", field(&math, "fmod"));

    let inext = new_native("inext", Luau::entry::<inext_index::Op>().call, Vec::new());
    set(&rt.registry.clone(), INEXT_META, inext);
    set(&rt.registry.clone(), REGISTRY, new_table(Table::new()));
    set(&rt.registry.clone(), SOURCES, new_table(Table::new()));

    let body = crate::parser::parse(PRELUDE.as_bytes(), "=[Lua]").map_err(|e| LuauError::rt(e.msg))?;
    let mut proto = crate::lang::compile_body(body, "=[Lua]", &crate::compile::Options::default())
        .map_err(|e| LuauError::rt(e.msg))?;
    mark_builtin(&mut proto);
    let prelude = new_function(proto, Vec::new(), Some(rt.globals.clone()));
    let metamethod = new_native(
        "tostring_metamethod",
        Luau::entry::<tostring_metamethod::Op>().call,
        Vec::new(),
    );
    let args = [
        field(&tables, "sort"),
        field(&strings, "gsub"),
        rt.get_global("tostring"),
        rt.get_global("print"),
        metamethod,
        rt.get_global("type"),
        rt.get_global("error"),
        rt.get_global("select"),
        field(&strings, "find"),
        field(&strings, "sub"),
        field(&strings, "byte"),
        field(&math, "floor"),
        field(&tables, "concat"),
        field(&tables, "pack"),
        field(&tables, "unpack"),
        field(&tables, "isfrozen"),
    ];
    let made = rt.call(&prelude, &args)?;
    let Some(Value::Table(made)) = made.first() else {
        return Err(LuauError::rt("the prelude returned no table"));
    };
    rt.set_global("tostring", field(made, "tostring"));
    rt.set_global("print", field(made, "print"));
    set(&tables, "sort", field(made, "sort"));
    set(&strings, "gsub", field(made, "gsub"));
    rt.compile_opts.lua_syntax = true;
    Ok(())
}

/// Make the functions of `p` count as built-ins: they are C functions to positions, traces and
/// `debug`, as their upstream counterparts are.
fn mark_builtin(p: &mut Rc<Proto<Runtime>>) {
    let p = Rc::get_mut(p).expect("a prototype just compiled has one owner");
    p.data.builtin = true;
    for child in p.protos.iter_mut() {
        mark_builtin(child);
    }
}

/// The `__tostring` of a value, or nil.
#[lumen_bind::op(name = "tostring_metamethod")]
pub fn tostring_metamethod(rt: &mut LuauCtx, v: Value) -> Value {
    ops::metatable(rt, &v).map_or(Value::Nil, |mt| field(&mt, "__tostring"))
}

/// The `ipairs` step for a table with `__index`.
#[lumen_bind::op(name = "inext")]
pub fn inext_index(rt: &mut LuauCtx, t: TableArg, i: i32) -> LResult<Multi> {
    let i = f64::from(i) + 1.0;
    let v = ops::index(rt, &Value::Table(t.0), &Value::Num(i))?;
    Ok(Multi(if v.is_nil() { Vec::new() } else { vec![Value::Num(i), v] }))
}

fn has_meta(t: &Gc<Obj>) -> bool {
    table(t).meta.is_some()
}

fn length(rt: &mut Runtime, t: &Gc<Obj>) -> LResult<i64> {
    match ops::len(rt, &Value::Table(t.clone()))? {
        Value::Num(n) if n <= f64::from(i32::MAX) => Ok(n as i64),
        _ => Err(LuauError::rt("object length is not an integer in range")),
    }
}

fn get(rt: &mut Runtime, t: &Gc<Obj>, i: i64) -> LResult<Value> {
    rt.poll_limits()?;
    ops::index(rt, &Value::Table(t.clone()), &Value::Num(i as f64))
}

fn put(rt: &mut Runtime, t: &Gc<Obj>, i: i64, v: Value) -> LResult<()> {
    rt.poll_limits()?;
    ops::set_index(rt, &Value::Table(t.clone()), &Value::Num(i as f64), v)
}

/// The elements `i..=j` of `t`, read through its metamethods, in a table without any.
fn snapshot(rt: &mut Runtime, t: &Gc<Obj>, i: i64, j: i64) -> LResult<Gc<Obj>> {
    let copy = new_table(Table::new()).as_table().cloned().expect("a table");
    for k in i..=j {
        let v = get(rt, t, k)?;
        if !v.is_nil() {
            table_mut(&copy).set(Value::Num(k as f64), v).map_err(|e| e.error())?;
        }
    }
    Ok(copy)
}

/// Keeps a name that `load` was given, for the `source` that `debug.getinfo` tells.
fn remember_source(rt: &Runtime, name: &str) {
    let Value::Table(sources) = field(&rt.registry, SOURCES) else { return };
    let id = crate::lang::chunk_id(name);
    let full = field(&sources, &id).is_nil() && table(&sources).entries().len() >= MAX_SOURCES;
    if full {
        table_mut(&sources).clear();
    }
    set(&sources, &id, Value::str(name));
}

#[lumen_bind::module(name = "_G")]
pub mod globals {
    use super::*;

    #[op(coerce)]
    pub fn load(
        rt: &mut LuauCtx,
        chunk: Value,
        chunkname: Option<String>,
        mode: Option<String>,
        #[varargs] env: &[Value],
    ) -> LResult<Multi> {
        let fail = |message: Value| Ok(Multi(vec![Value::Nil, message]));
        let given = chunkname.clone();
        let (source, name) = match &chunk {
            Value::Function(_) => {
                let mut source = Vec::new();
                loop {
                    rt.poll_limits()?;
                    let piece = match rt.call(&chunk, &[]) {
                        Ok(values) => values.into_iter().next().unwrap_or_default(),
                        Err(e) => return fail(e.value),
                    };
                    match ops::to_str_coerce(&piece) {
                        Some(s) if s.is_empty() => break,
                        Some(s) if s.len() <= MAX_STRING - source.len() => {
                            if let Err(e) = rt.append(&mut source, &s) {
                                return fail(e.value);
                            }
                        }
                        Some(_) => return fail(Value::str("resulting string too large")),
                        None if piece.is_nil() => break,
                        None => return fail(Value::str("reader function must return a string")),
                    }
                }
                (source, chunkname.unwrap_or_else(|| "=(load)".into()))
            }
            other => {
                let Some(s) = ops::to_str_coerce(other) else {
                    return Err(LuauError::rt(format!(
                        "invalid argument #1 to 'load' (function expected, got {})",
                        ops::type_name(rt, other)
                    )));
                };
                let name = chunkname.unwrap_or_else(|| String::from_utf8_lossy(&s).into_owned());
                (s.to_vec(), name)
            }
        };
        let mode = mode.unwrap_or_else(|| "bt".into());
        if !mode.contains('t') {
            return fail(Value::str(format!("attempt to load a text chunk (mode is '{mode}')")));
        }
        let loaded = match env.first() {
            None => rt.load(&source, &name),
            Some(env) => {
                // A value that is no table cannot be a function's environment: globals then
                // read as nil and cannot be assigned.
                let globals = match env {
                    Value::Table(g) => g.clone(),
                    _ => {
                        let empty = new_table(Table::new()).as_table().cloned().expect("a table");
                        table_mut(&empty).readonly = true;
                        empty
                    }
                };
                rt.unsafe_env(&globals);
                let outer = std::mem::replace(&mut rt.globals, globals);
                let loaded = rt.load(&source, &name);
                rt.globals = outer;
                loaded
            }
        };
        let f = match loaded {
            Ok(f) => f,
            Err(e) => return fail(e.value),
        };
        if let (Some(env), Some(variable)) = (env.first(), crate::stdlib::env::env_variable(&f)) {
            Runtime::cell_set(&variable, env.clone());
        }
        if let Some(name) = given {
            remember_source(rt, &name);
        }
        Ok(Multi(vec![f]))
    }

    #[op(coerce)]
    pub fn pairs(rt: &mut LuauCtx, t: Value) -> LResult<Multi> {
        let metamethod = ops::metatable(rt, &t).map_or(Value::Nil, |mt| field(&mt, "__pairs"));
        if !metamethod.is_nil() {
            let mut values = rt.call(&metamethod, std::slice::from_ref(&t))?;
            values.resize(3, Value::Nil);
            return Ok(Multi(values));
        }
        match t {
            Value::Table(g) => Ok(crate::stdlib::base::base::pairs(rt, TableArg(g))),
            other => Err(LuauError::rt(format!(
                "invalid argument #1 to 'pairs' (table expected, got {})",
                ops::type_name(rt, &other)
            ))),
        }
    }

    #[op(coerce)]
    pub fn ipairs(rt: &mut LuauCtx, t: TableArg) -> Multi {
        let meta = table(&t.0).meta.clone();
        if meta.is_some_and(|mt| !table(&mt).get_tm(Tm::Index).is_nil()) {
            let inext = field(&rt.registry, INEXT_META);
            return Multi(vec![inext, Value::Table(t.0), Value::Num(0.0)]);
        }
        crate::stdlib::base::base::ipairs(rt, t)
    }
}

#[lumen_bind::module(name = "table")]
pub mod table_ext {
    use super::*;
    use crate::stdlib::table::table_lib;

    #[op(coerce)]
    pub fn insert(rt: &mut LuauCtx, t: TableArg, #[varargs] args: &[Value]) -> LResult<()> {
        if !has_meta(&t.0) {
            return table_lib::insert(t, args);
        }
        let n = length(rt, &t.0)?;
        let (pos, v) = match args {
            [v] => (n + 1, v.clone()),
            [p, v] => {
                let pos = ops::to_number(p).ok_or_else(|| {
                    LuauError::rt(format!(
                        "invalid argument #2 to 'insert' (number expected, got {})",
                        p.type_name()
                    ))
                })? as i32 as i64;
                if 1 <= pos && pos <= n {
                    for i in (pos..=n).rev() {
                        let moved = get(rt, &t.0, i)?;
                        put(rt, &t.0, i + 1, moved)?;
                    }
                }
                (pos, v.clone())
            }
            _ => return Err(LuauError::rt("wrong number of arguments to 'insert'")),
        };
        put(rt, &t.0, pos, v)
    }

    #[op(coerce)]
    pub fn remove(rt: &mut LuauCtx, t: TableArg, pos: Option<i32>) -> LResult<Multi> {
        if !has_meta(&t.0) {
            return table_lib::remove(t, pos);
        }
        let n = length(rt, &t.0)?;
        let pos = pos.map_or(n, i64::from);
        if !(1 <= pos && pos <= n) {
            return Ok(Multi(Vec::new()));
        }
        let v = get(rt, &t.0, pos)?;
        for i in pos..n {
            let moved = get(rt, &t.0, i + 1)?;
            put(rt, &t.0, i, moved)?;
        }
        put(rt, &t.0, n, Value::Nil)?;
        Ok(Multi(vec![v]))
    }

    #[op(coerce)]
    pub fn concat(
        rt: &mut LuauCtx,
        t: TableArg,
        sep: Option<&[u8]>,
        i: Option<i32>,
        j: Option<i32>,
    ) -> LResult<ByteStr> {
        if !has_meta(&t.0) {
            return table_lib::concat(rt, t, sep, i, j);
        }
        let first = i.unwrap_or(1);
        let last = match j {
            Some(j) => j,
            None => length(rt, &t.0)? as i32,
        };
        let copy = snapshot(rt, &t.0, i64::from(first), i64::from(last))?;
        table_lib::concat(rt, TableArg(copy), sep, Some(first), Some(last))
    }

    #[op(coerce)]
    pub fn unpack(rt: &mut LuauCtx, t: TableArg, i: Option<i32>, j: Option<i32>) -> LResult<Multi> {
        if !has_meta(&t.0) {
            return table_lib::unpack(rt, t, i, j);
        }
        let first = i.map_or(1, i64::from);
        let last = match j {
            Some(j) => i64::from(j),
            None => length(rt, &t.0)?,
        };
        if last - first >= 7999 {
            return Err(LuauError::rt("too many results to unpack"));
        }
        let values = (first..=last).map(|k| get(rt, &t.0, k)).collect::<LResult<Vec<_>>>()?;
        Ok(Multi(values))
    }

    #[op(coerce, name = "move")]
    pub fn move_(
        rt: &mut LuauCtx,
        a1: TableArg,
        f: i32,
        e: i32,
        t: i32,
        a2: Option<Value>,
    ) -> LResult<Value> {
        let other = match &a2 {
            Some(Value::Table(g)) => Some(g.clone()),
            _ => None,
        };
        let meta = has_meta(&a1.0) || other.as_ref().is_some_and(has_meta);
        if !meta || (a2.is_some() && other.is_none()) {
            return table_lib::move_(a1, f, e, t, a2);
        }
        let dst = other.unwrap_or_else(|| a1.0.clone());
        let (f, e, t) = (i64::from(f), i64::from(e), i64::from(t));
        if e >= f {
            if !(f > 0 || e < i64::from(i32::MAX) + f) {
                return Err(LuauError::rt("invalid argument #3 to 'move' (too many elements to move)"));
            }
            let n = e - f + 1;
            if t > i64::from(i32::MAX) - n + 1 {
                return Err(LuauError::rt("invalid argument #4 to 'move' (destination wrap around)"));
            }
            let forward = t > e || t <= f || !Gc::ptr_eq(&a1.0, &dst);
            for k in 0..n {
                let i = if forward { k } else { n - 1 - k };
                let v = get(rt, &a1.0, f + i)?;
                put(rt, &dst, t + i, v)?;
            }
        }
        Ok(Value::Table(dst))
    }

    #[op(coerce)]
    pub fn sort(rt: &mut LuauCtx, t: TableArg, comp: Option<Value>) -> LResult<()> {
        if !has_meta(&t.0) {
            return table_lib::sort(rt, t, comp);
        }
        let n = length(rt, &t.0)?;
        let copy = snapshot(rt, &t.0, 1, n)?;
        table_lib::sort(rt, TableArg(copy.clone()), comp)?;
        for i in 1..=n {
            let v = table(&copy).get_int(i);
            put(rt, &t.0, i, v)?;
        }
        Ok(())
    }
}

#[lumen_bind::module(name = "string")]
pub mod string_ext {
    use super::*;

    #[op(coerce, leaf)]
    pub fn rep(rt: &mut LuauCtx, s: &[u8], n: i32, sep: Option<&[u8]>) -> LResult<ByteStr> {
        let sep = sep.unwrap_or(b"");
        if n <= 0 || (s.is_empty() && sep.is_empty()) {
            return Ok(ByteStr::from(""));
        }
        let n = n as usize;
        if s.len() + sep.len() > MAX_STRING / n {
            return Err(LuauError::rt("resulting string too large"));
        }
        rt.room_for_text((s.len() + sep.len()) * n)?;
        let mut out = Vec::with_capacity((s.len() + sep.len()) * n);
        out.extend_from_slice(s);
        for _ in 1..n {
            out.extend_from_slice(sep);
            out.extend_from_slice(s);
        }
        rt.text(&out)
    }

    #[op(coerce)]
    pub fn format(rt: &mut LuauCtx, fmt: ByteStrArg, #[varargs] args: &[Value]) -> LResult<ByteStr> {
        crate::stdlib::string::format_with(rt, &fmt.0, args, true)
    }
}

#[lumen_bind::module(name = "math")]
pub mod math_ext {
    #[op(coerce)]
    pub fn atan(y: f64, x: Option<f64>) -> f64 {
        y.atan2(x.unwrap_or(1.0))
    }
}

#[lumen_bind::module(name = "utf8")]
pub mod utf8_ext {
    use super::*;

    #[op(coerce)]
    pub fn offset(s: &[u8], n: i32, i: Option<i32>) -> LResult<Multi> {
        let Value::Num(start) = crate::stdlib::utf8::utf8::offset(s, n, i)? else {
            return Ok(Multi(vec![Value::Nil]));
        };
        let first = start as usize - 1;
        let mut end = first;
        if s.get(first).is_some_and(|b| b & 0x80 != 0) {
            if s[first] & 0xC0 == 0x80 {
                return Err(LuauError::rt("initial position is a continuation byte"));
            }
            while s.get(end + 1).is_some_and(|b| b & 0xC0 == 0x80) {
                end += 1;
            }
        }
        Ok(Multi(vec![Value::Num(start), Value::Num((end + 1) as f64)]))
    }
}

#[lumen_bind::module(name = "coroutine")]
pub mod coroutine_ext {
    use super::*;

    #[op(coerce)]
    pub fn running(rt: &mut LuauCtx) -> (Value, bool) {
        let main = rt.main_co.as_ref();
        match rt.co_stack.last() {
            Some(g) => (Value::Thread(g.clone()), main.is_some_and(|m| Gc::ptr_eq(m, g))),
            None => (Value::Nil, true),
        }
    }
}

// ---- debug ---------------------------------------------------------------------------------------

/// A frame of a thread as `debug` sees it.
struct Frame {
    func: Value,
    proto: Rc<Proto<Runtime>>,
    line: u32,
    pc: usize,
    base: usize,
    nvarargs: usize,
}

impl Frame {
    /// The locals in scope; a built-in has none to show.
    fn locals(&self) -> Vec<(Rc<str>, usize, bool)> {
        if self.proto.data.builtin {
            return Vec::new();
        }
        self.proto
            .locals_at(self.pc)
            .map(|l| (l.name.clone(), self.base + l.reg as usize, l.cell))
            .collect()
    }
}

/// The frames of `th`, innermost first.
fn frames(th: &VmThread) -> Vec<Frame> {
    // The innermost frame of a running thread is past its call, not at it.
    let innermost = th.running().then(|| frames_of(th).first().map(|f| (f.pc, f.line()))).flatten();
    th.debug_frames()
        .iter()
        .enumerate()
        .filter_map(|(i, f)| {
            let func = th.slot(f.func).clone();
            let (pc, line) = match innermost {
                Some(at) if i == 0 => at,
                _ => (f.pc, f.line),
            };
            Some(Frame {
                proto: crate::debugger::proto_of(&func)?,
                func,
                line,
                pc,
                base: f.base,
                nvarargs: f.nvarargs,
            })
        })
        .collect()
}

/// `f` on the thread of `co` (the running one without it). `None` for a coroutine that is dead or
/// resuming another: its frames are out of reach.
fn on_thread<R>(rt: &mut Runtime, co: Option<&Gc<Obj>>, f: impl FnOnce(&mut VmThread) -> R) -> Option<R> {
    match co {
        Some(co) if !rt.co_stack.last().is_some_and(|c| Gc::ptr_eq(c, co)) => {
            crate::debugger::with_thread(co, f)
        }
        _ => Some(f(rt.thread_mut())),
    }
}

/// The optional leading thread of a `debug` function, and the other arguments.
fn thread_first(args: &[Value]) -> (Option<Gc<Obj>>, &[Value]) {
    match args.first() {
        Some(Value::Thread(g)) => (Some(g.clone()), &args[1..]),
        _ => (None, args),
    }
}

fn argument_error(n: usize, function: &str, message: &str) -> LuauError {
    LuauError::rt(format!("invalid argument #{n} to '{function}' ({message})"))
}

fn integer(args: &[Value], at: usize, function: &str) -> LResult<i64> {
    args.get(at)
        .and_then(ops::to_number)
        .map(|n| n as i64)
        .ok_or_else(|| argument_error(at + 1, function, "number expected"))
}

/// The prototype of a function written in Lua (`None` for natives and built-ins).
fn lua_proto(f: &Value) -> Option<Rc<Proto<Runtime>>> {
    crate::debugger::proto_of(f).filter(|p| !p.data.builtin)
}

/// The 0-based index of the upvalue that the second argument `n` names, when `f` has it.
fn upvalue_index(f: &Value, n: Option<Value>, function: &str) -> LResult<Option<usize>> {
    if !matches!(f, Value::Function(_)) {
        return Err(argument_error(1, function, "function expected"));
    }
    let n = n
        .as_ref()
        .and_then(ops::to_number)
        .ok_or_else(|| argument_error(2, function, "number expected"))? as i64;
    let count = lua_proto(f).map_or(0, |p| usize::from(p.nupvals));
    Ok(usize::try_from(n).ok().and_then(|n| n.checked_sub(1)).filter(|&i| i < count))
}

/// Upvalue `i` of the Lua function `f`, as captured, and whether that is a cell.
fn captured(f: &Value, i: usize) -> (Value, bool) {
    let Value::Function(g) = f else { return (Value::Nil, false) };
    match &g.borrow().kind {
        ObjKind::Closure(c) => (
            c.cl.upvals.get(i).cloned().unwrap_or_default(),
            c.cl.proto.debug.upvals.get(i).is_some_and(|u| u.cell),
        ),
        _ => (Value::Nil, false),
    }
}

/// What `getinfo` can tell about a function.
struct Subject {
    func: Value,
    proto: Option<Rc<Proto<Runtime>>>,
    line: i64,
    name: Option<Rc<str>>,
    namewhat: &'static str,
}

fn native_subject(func: Value, name: Option<&str>) -> Subject {
    Subject { func, proto: None, line: -1, name: name.map(Rc::from), namewhat: "" }
}

/// The last line with code in `p` or a function in it.
fn last_line(p: &Proto<Runtime>) -> u32 {
    let own = p.lines.iter().map(|&(_, line)| line).max().unwrap_or(p.data.line);
    p.protos.iter().map(|child| last_line(child)).fold(own, u32::max)
}

fn describe(rt: &Runtime, subject: &Subject, what: &[u8]) -> LResult<Value> {
    let info = new_table(Table::new()).as_table().cloned().expect("a table");
    let put = |name: &str, v: Value| set(&info, name, v);
    let number = |v: i64| Value::Num(v as f64);
    let proto = subject.proto.as_deref().filter(|p| !p.data.builtin);
    for &option in what {
        match option {
            b'S' => match proto {
                Some(p) => {
                    let src: &str = &p.data.src;
                    let known = match field(&rt.registry, SOURCES) {
                        Value::Table(sources) => field(&sources, src),
                        _ => Value::Nil,
                    };
                    put("what", Value::str(if p.data.main { "main" } else { "Lua" }));
                    put("source", match known {
                        Value::Nil if src.starts_with("[string ") => Value::str(src),
                        // The chunk of a `load` from a function that was given no name.
                        Value::Nil if src == "(load)" => Value::str("=(load)"),
                        Value::Nil => Value::str(format!("@{src}")),
                        name => name,
                    });
                    put("short_src", Value::str(src));
                    put("linedefined", number(i64::from(p.data.line)));
                    let last = if p.data.main { 0 } else { last_line(p) };
                    put("lastlinedefined", number(i64::from(last)));
                }
                None => {
                    put("what", Value::str("C"));
                    put("source", Value::str("=[C]"));
                    put("short_src", Value::str("[C]"));
                    put("linedefined", number(-1));
                    put("lastlinedefined", number(-1));
                }
            },
            b'l' => put("currentline", number(if proto.is_some() { subject.line } else { -1 })),
            b'u' => {
                put("nups", number(proto.map_or(0, |p| i64::from(p.nupvals))));
                put("nparams", number(proto.map_or(0, |p| i64::from(p.nparams))));
                put("isvararg", Value::Bool(proto.is_none_or(|p| p.vararg)));
            }
            b'n' => {
                if let Some(name) = &subject.name {
                    put("name", Value::str(&**name));
                }
                put("namewhat", Value::str(subject.namewhat));
            }
            b'f' => put("func", subject.func.clone()),
            b'L' => {
                if let Some(p) = proto {
                    let lines = new_table(Table::new());
                    if let Value::Table(t) = &lines {
                        for &(_, line) in p.lines.iter().filter(|l| l.1 > 0) {
                            table_mut(t)
                                .set(Value::Num(f64::from(line)), Value::Bool(true))
                                .map_err(|e| e.error())?;
                        }
                    }
                    put("activelines", lines);
                }
            }
            b't' => put("istailcall", Value::Bool(false)),
            _ => return Err(argument_error(2, "getinfo", "invalid option")),
        }
    }
    Ok(Value::Table(info))
}

#[lumen_bind::module(name = "debug")]
pub mod debug_ext {
    use super::*;

    #[op(coerce)]
    pub fn getinfo(rt: &mut LuauCtx, #[varargs] args: &[Value]) -> LResult<Value> {
        let (co, rest) = thread_first(args);
        let what = match rest.get(1) {
            None | Some(Value::Nil) => b"flnStu".to_vec(),
            Some(v) => ops::to_str_coerce(v)
                .ok_or_else(|| argument_error(2, "getinfo", "string expected"))?
                .to_vec(),
        };
        if what.iter().any(|c| !b"SlunfLt".contains(c)) {
            return Err(argument_error(2, "getinfo", "invalid option"));
        }
        let subject = match rest.first() {
            Some(f @ Value::Function(_)) => match lua_proto(f) {
                Some(p) => Subject { func: f.clone(), proto: Some(p), line: -1, name: None, namewhat: "" },
                None => native_subject(f.clone(), None),
            },
            Some(v) => {
                let level = ops::to_number(v)
                    .ok_or_else(|| argument_error(1, "getinfo", "function or level expected"))?;
                if level < 0.0 {
                    return Ok(Value::Nil);
                }
                if level < 1.0 {
                    let (func, name) = if co.is_some() {
                        (Value::Nil, None)
                    } else {
                        (rt.callee.clone().map_or(Value::Nil, Value::Function), Some("getinfo"))
                    };
                    native_subject(func, name)
                } else {
                    let found = on_thread(rt, co.as_ref(), |th| frames(th).into_iter().nth(level as usize - 1));
                    let Some(frame) = found.flatten() else {
                        return Ok(Value::Nil);
                    };
                    let p = frame.proto;
                    let name = (!p.name.is_empty() && !p.data.main).then(|| p.name.clone());
                    let namewhat = match &name {
                        Some(n) if rt.get_global(n).raw_eq(&frame.func) => "global",
                        Some(_) => "local",
                        None => "",
                    };
                    Subject { func: frame.func, line: i64::from(frame.line), name, namewhat, proto: Some(p) }
                }
            }
            None => return Err(argument_error(1, "getinfo", "function or level expected")),
        };
        describe(rt, &subject, &what)
    }

    #[op(coerce)]
    pub fn getlocal(rt: &mut LuauCtx, #[varargs] args: &[Value]) -> LResult<Multi> {
        let (co, rest) = thread_first(args);
        let n = integer(rest, 1, "getlocal")?;
        if let Some(f @ Value::Function(_)) = rest.first() {
            let name = lua_proto(f).and_then(|p| {
                let i = usize::try_from(n).ok()?.checked_sub(1)?;
                (i < usize::from(p.nparams)).then(|| p.debug.locals.get(i).map(|l| l.name.clone()))?
            });
            return Ok(Multi(vec![name.map_or(Value::Nil, |n| Value::str(&*n))]));
        }
        let level = integer(rest, 0, "getlocal")?;
        if level == 0 {
            return Ok(Multi(vec![Value::Nil]));
        }
        let found = on_thread(rt, co.as_ref(), |th| {
            let frame = frames(th).into_iter().nth(usize::try_from(level).ok()?.checked_sub(1)?)?;
            Some(if n > 0 {
                frame.locals().into_iter().nth(n as usize - 1).map(|(name, slot, cell)| {
                    let v = th.slot(slot).clone();
                    let v = if cell { Runtime::cell_get(&v) } else { v };
                    (Value::str(&*name), v)
                })
            } else {
                let k = n.unsigned_abs() as usize;
                let argument = usize::from(frame.proto.nparams) + k;
                (k >= 1 && k <= frame.nvarargs)
                    .then(|| th.getargument(level as usize - 1, argument))
                    .flatten()
                    .map(|v| (Value::str("(vararg)"), v))
            })
        });
        match found.flatten() {
            Some(Some((name, v))) => Ok(Multi(vec![name, v])),
            Some(None) => Ok(Multi(vec![Value::Nil])),
            None => Err(argument_error(1, "getlocal", "level out of range")),
        }
    }

    #[op(coerce)]
    pub fn getupvalue(f: Option<Value>, n: Option<Value>) -> LResult<Multi> {
        let f = f.unwrap_or_default();
        let Some(i) = upvalue_index(&f, n, "getupvalue")? else {
            return Ok(Multi(Vec::new()));
        };
        Ok(Multi(match crate::debugger::getupvalue(&f, i + 1) {
            Some((name, v)) => vec![Value::str(&*name), v],
            None => Vec::new(),
        }))
    }

    #[op(coerce)]
    pub fn setupvalue(f: Option<Value>, n: Option<Value>, v: Option<Value>) -> LResult<Multi> {
        let f = f.unwrap_or_default();
        let Some(i) = upvalue_index(&f, n, "setupvalue")? else {
            return Ok(Multi(Vec::new()));
        };
        let Some((name, _)) = crate::debugger::getupvalue(&f, i + 1) else {
            return Ok(Multi(Vec::new()));
        };
        if !crate::debugger::setupvalue(&f, i + 1, v.unwrap_or_default()) {
            return Err(LuauError::rt(format!("cannot set upvalue '{name}': nothing assigns that variable")));
        }
        Ok(Multi(vec![Value::str(&*name)]))
    }

    #[op(coerce)]
    pub fn upvalueid(f: Option<Value>, n: Option<Value>) -> LResult<Value> {
        let f = f.unwrap_or_default();
        let i = upvalue_index(&f, n, "upvalueid")?
            .ok_or_else(|| argument_error(2, "upvalueid", "invalid upvalue index"))?;
        let (cell, shared) = captured(&f, i);
        Ok(if shared {
            Value::LightUserdata(0, cell.identity())
        } else {
            Value::LightUserdata(1, f.identity().wrapping_add(i))
        })
    }

    #[op(coerce)]
    pub fn getmetatable(rt: &mut LuauCtx, v: Value) -> Value {
        ops::metatable(rt, &v).map_or(Value::Nil, Value::Table)
    }

    #[op(coerce)]
    pub fn setmetatable(rt: &mut LuauCtx, v: Value, mt: Option<Value>) -> LResult<Value> {
        let mt = match mt {
            None | Some(Value::Nil) => None,
            Some(Value::Table(g)) => Some(g),
            Some(_) => return Err(argument_error(2, "setmetatable", "nil or table expected")),
        };
        let old = match &v {
            Value::Table(g) => {
                let mut t = table_mut(g);
                if t.readonly {
                    return Err(LuauError::rt("attempt to modify a readonly table"));
                }
                std::mem::replace(&mut t.meta, mt)
            }
            Value::Userdata(g) => {
                match &mut g.borrow_mut().kind {
                    ObjKind::Userdata(u) => std::mem::replace(&mut u.meta, mt),
                    _ => None,
                }
            }
            Value::Class(_) | Value::Object(_) => {
                return Err(argument_error(1, "setmetatable", "cannot change the metatable of this value"))
            }
            other => std::mem::replace(&mut rt.type_meta[other.tag() as usize], mt),
        };
        drop(old);
        Ok(v)
    }

    #[op(coerce)]
    pub fn getregistry(rt: &mut LuauCtx) -> Value {
        field(&rt.registry, REGISTRY)
    }
}
