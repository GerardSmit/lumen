//! What [`Runtime::open_lua`] adds: the functions Lua has and Luau left out, and versions of the
//! library functions that follow Lua where Luau differs. The ones that call back into the script
//! are in `lua.luau`.

use crate::bind::{wrong_type, AnyArg, ArgsFrom, Few, Luau, Maybe, Multi, OneOr, Stacked, TableArg};
use crate::error::{LResult, LuauError};
use crate::extops;
use crate::lang::{frames_of, new_function};
use crate::number::{num_to_text, str_to_integer_lua, str_to_number_lua, style};
use crate::obj::{new_entry, new_steps_native, new_table, shown_id, table, table_mut, Obj, ObjKind};
use crate::ops;
use crate::runtime::{LuauCtx, Runtime, VmThread};
use crate::stdlib::string::{ByteStrArg, MAX_STRING};
use crate::steps::{keeps, Given, Last, Rest, Steps};
use crate::table::{Table, Tm};
use crate::value::Value;
use lumen_bind::{Host, Module};
use lumen_vm::bytecode::insn::{in_tail, Insn};
use lumen_vm::bytecode::{Lang, Op, Proto};
use lumen_vm::heap::Gc;
use lumen_vm::string::ByteStr;
use std::rc::Rc;

const PRELUDE: &str = include_str!("lua.luau");
/// Registry keys.
const INEXT_META: &str = "_LUA_INEXT";
const REGISTRY: &str = "_LUA_REGISTRY";
/// The functions of the prelude for tables with a metatable.
const THROUGH: &str = "_LUA_THROUGH_METAMETHODS";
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
    rt.set_global("_VERSION", Value::str("Lua 5.2"));
    rt.set_global("loadstring", rt.get_global("load"));
    // The `ipairs` step returns one nil at the end.
    let step = new_entry("inext", Luau::entry::<inext_plain::Op>(), Vec::new());
    rt.inext_fn = step.as_obj().cloned();
    set(&rt.registry.clone(), "inext", step);
    set(&strings, "gfind", field(&strings, "gmatch"));
    set(&math, "mod", field(&math, "fmod"));

    let inext = new_steps_native("inext", Luau::entry::<inext_index::Op>(), Vec::new());
    set(&rt.registry.clone(), INEXT_META, inext);
    set(&rt.registry.clone(), REGISTRY, new_table(Table::new()));
    set(&rt.registry.clone(), SOURCES, new_table(Table::new()));

    let body = crate::parser::parse(PRELUDE.as_bytes(), "=[Lua]").map_err(|e| LuauError::rt(e.msg))?;
    let mut proto = crate::lang::compile_body(body, "=[Lua]", &crate::compile::Options::default())
        .map_err(|e| LuauError::rt(e.msg))?;
    mark_builtin(&mut proto);
    let prelude = new_function(proto, Vec::new(), Some(rt.globals.clone()));
    let metamethod = new_entry(
        "tostring_metamethod",
        Luau::entry::<tostring_metamethod::Op>(),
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
        rt.get_global("xpcall"),
    ];
    let made = rt.call(&prelude, &args)?;
    let Some(Value::Table(made)) = made.first() else {
        return Err(LuauError::rt("the prelude returned no table"));
    };
    rt.set_global("tostring", field(made, "tostring"));
    rt.set_global("print", field(made, "print"));
    set(&tables, "sort", field(made, "sort"));
    set(&strings, "gsub", field(made, "gsub"));
    rt.set_global("xpcall", field(made, "xpcall"));
    set(&rt.registry.clone(), THROUGH, field(made, "through_metamethods"));
    rt.compile_opts.lua_syntax = true;
    rt.compile_opts.tail_calls = true;
    rt.lua = true;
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
    ops::text_metamethod(rt, &v)
}

/// The `ipairs` step for a table without `__index`.
#[lumen_bind::op(name = "inext")]
pub fn inext_plain(t: TableArg, i: i32) -> OneOr<Few<2>> {
    let i = i64::from(i) + 1;
    let v = table(&t.0).get_int(i);
    if v.is_nil() { OneOr::One(v) } else { OneOr::Other(Few([Value::Num(i as f64), v])) }
}

/// The `ipairs` step for a table with `__index`.
#[lumen_bind::op(name = "inext", hint(luau(steps)))]
pub fn inext_index(rt: &mut LuauCtx, t: TableArg, i: i32) -> LResult<OneOr<Few<2>>> {
    let i = f64::from(i) + 1.0;
    let r = rt.step(&mut None, |rt| ops::index(rt, &Value::Table(t.0), &Value::Num(i)));
    let v = rt.keep(r, || Rest::<NextIndex>::with(i))?;
    Ok(if v.is_nil() { OneOr::One(v) } else { OneOr::Other(Few([Value::Num(i), v])) })
}

/// The index and the value that `__index` had for it, or nil at the end.
pub(crate) struct NextIndex;

impl Last for NextIndex {
    const NAME: &'static str = "inext";
    type Kept = f64;

    fn then(_: &mut Runtime, i: f64, mut values: Vec<Value>) -> LResult<Vec<Value>> {
        values.resize(1, Value::Nil);
        if !values[0].is_nil() {
            values.insert(0, Value::Num(i));
        }
        Ok(values)
    }
}

/// The first three values.
pub(crate) struct ThreeValues;

impl Last for ThreeValues {
    const NAME: &'static str = "three values";
    type Kept = ();

    fn then(_: &mut Runtime, (): (), mut values: Vec<Value>) -> LResult<Vec<Value>> {
        values.resize(3, Value::Nil);
        Ok(values)
    }
}

pub(crate) struct AllValues;

impl Last for AllValues {
    const NAME: &'static str = "all values";
    type Kept = ();

    fn then(_: &mut Runtime, (): (), values: Vec<Value>) -> LResult<Vec<Value>> {
        Ok(values)
    }
}

/// The text of what the prelude read for `table.concat`, with the separator and the first index.
pub(crate) struct Joined;

impl Last for Joined {
    const NAME: &'static str = "concat";
    type Kept = (Option<Vec<u8>>, i32);

    fn then(rt: &mut Runtime, (sep, first): Self::Kept, values: Vec<Value>) -> LResult<Vec<Value>> {
        let [Value::Table(texts), Value::Num(last)] = &values[..] else { unreachable!("what the prelude gives") };
        let joined = crate::stdlib::table::table_lib::concat(rt, TableArg(texts.clone()), sep.as_deref(), Some(first), Some(*last as i32))?;
        Ok(vec![Value::Str(joined)])
    }
}

/// The table that `table.move` filled.
pub(crate) struct Moved;

impl Last for Moved {
    const NAME: &'static str = "move";
    type Kept = Gc<Obj>;

    fn then(_: &mut Runtime, moved: Gc<Obj>, _: Vec<Value>) -> LResult<Vec<Value>> {
        Ok(vec![Value::Table(moved)])
    }
}

/// What the metamethod `name` of `v` answers, as the three values of a generic `for`.
fn iterator_of(rt: &mut Runtime, v: &Value, name: &str) -> LResult<Option<Few<3>>> {
    let metamethod = ops::metatable(rt, v).map_or(Value::Nil, |mt| field(&mt, name));
    if metamethod.is_nil() {
        return Ok(None);
    }
    let values = rt.call_then::<ThreeValues>(&metamethod, std::slice::from_ref(v), ())?;
    let mut values = values.into_iter();
    Ok(Some(Few(std::array::from_fn(|_| values.next().unwrap_or_default()))))
}

fn has_meta(t: &Gc<Obj>) -> bool {
    table(t).meta.is_some()
}

/// The function `name` of the prelude, which does something of `table` through the metamethods of the table.
fn through(rt: &Runtime, name: &str) -> Value {
    let Value::Table(functions) = field(&rt.registry, THROUGH) else { unreachable!("the prelude is there") };
    field(&functions, name)
}

/// Have the function `name` of the prelude do what the running native is to do.
fn through_metamethods(rt: &mut Runtime, name: &str, args: &[Value]) -> LResult<Multi> {
    rt.call_then::<AllValues>(&through(rt, name), args, ()).map(Multi)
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

/// How `load` is to load a chunk.
struct Options {
    name: Option<String>,
    mode: Option<String>,
    env: Option<Value>,
}

impl Options {
    /// The function that `source` makes, or nil and why there is none.
    fn load(&self, rt: &mut Runtime, source: &[u8], default_name: &str) -> Vec<Value> {
        let mode = self.mode.as_deref().unwrap_or("bt");
        if !mode.contains('t') {
            return failed(Value::str(format!("attempt to load a text chunk (mode is '{mode}')")));
        }
        let name = self.name.as_deref().unwrap_or(default_name);
        let loaded = match &self.env {
            None => rt.load_for_script(source, name),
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
                let loaded = rt.load_for_script(source, name);
                rt.globals = outer;
                loaded
            }
        };
        let f = match loaded {
            Ok(f) => f,
            Err(e) => return failed(e.value),
        };
        if let (Some(env), Some(variable)) = (&self.env, crate::stdlib::env::env_variable(&f)) {
            Runtime::cell_set(&variable, env.clone());
        }
        if let Some(name) = &self.name {
            remember_source(rt, name);
        }
        vec![f]
    }
}

fn failed(message: Value) -> Vec<Value> {
    vec![Value::Nil, message]
}

/// `load` with a function that gives the source, piece by piece.
pub(crate) struct Loading {
    reader: Value,
    source: Vec<u8>,
    options: Options,
}

keeps! {
    Loading { reader, source, options }
    Options { name, mode, env }
}

impl Steps for Loading {
    const NAME: &'static str = "load";

    fn go(&mut self, rt: &mut Runtime, mut given: Given) -> LResult<Vec<Value>> {
        // An error of the reader is one that `load` returns.
        let pcall = new_function(rt.lib.as_ref().expect("built-ins").pcall.clone(), Vec::new(), None);
        loop {
            rt.work(1)?;
            let _working = rt.working(self.source.capacity());
            let read = rt.step_all(&mut given, |rt| rt.call(&pcall, std::slice::from_ref(&self.reader)))?;
            let mut read = read.into_iter();
            let ok = read.next().unwrap_or_default().truthy();
            let piece = read.next().unwrap_or_default();
            if !ok {
                return Ok(failed(piece));
            }
            match ops::to_str_coerce(&piece) {
                Some(s) if s.is_empty() => break,
                Some(s) if s.len() <= MAX_STRING - self.source.len() => {
                    if let Err(e) = rt.append(&mut self.source, &s) {
                        return Ok(failed(e.value));
                    }
                }
                Some(_) => return Ok(failed(Value::str("resulting string too large"))),
                None if piece.is_nil() => break,
                None => return Ok(failed(Value::str("reader function must return a string"))),
            }
        }
        Ok(self.options.load(rt, &self.source, "=(load)"))
    }
}

#[lumen_bind::module(name = "_G")]
pub mod globals {
    use super::*;

    #[op(coerce, leaf)]
    pub fn tonumber(rt: &mut LuauCtx, v: AnyArg, base: Option<i32>) -> LResult<Value> {
        let number = |n: Option<f64>| Ok(n.map_or(Value::Nil, Value::Num));
        let Some(base) = base else {
            return number(match &v.0 {
                Value::Num(n) => Some(*n),
                Value::Str(s) => str_to_number_lua(s.as_bytes()),
                _ => None,
            });
        };
        let Some(s) = ops::to_text(&v.0, style(rt.lua)) else {
            return Err(LuauError::rt(format!(
                "invalid argument #1 to 'tonumber' (string expected, got {})",
                v.0.type_name()
            )));
        };
        if !(2..=36).contains(&base) {
            return Err(LuauError::rt("invalid argument #2 to 'tonumber' (base out of range)"));
        }
        number(str_to_integer_lua(&s, base as u32))
    }

    #[op(coerce, leaf)]
    pub fn assert(rt: &mut LuauCtx, v: AnyArg, #[varargs] rest: &[Value]) -> LResult<ArgsFrom> {
        if let (false, Some(Value::Num(n))) = (v.0.truthy(), rest.first()) {
            return Err(LuauError::rt(num_to_text(*n, style(rt.lua))));
        }
        crate::stdlib::base::base::assert(v, rest)
    }

    #[op(coerce)]
    pub fn setmetatable(t: TableArg, #[varargs] rest: &[Value]) -> LResult<Value> {
        let Some(mt) = rest.first() else {
            return Err(LuauError::rt("invalid argument #2 to 'setmetatable' (nil or table expected)"));
        };
        crate::stdlib::base::base::setmetatable(t, mt.clone())
    }

    #[op(coerce)]
    pub fn collectgarbage(rt: &mut LuauCtx, opt: Option<String>, arg: Option<f64>) -> LResult<Value> {
        match opt.as_deref() {
            Some("generational" | "incremental") => Ok(Value::Num(0.0)),
            Some("setpause") => Ok(Value::Num(rt.set_gc_goal(arg.unwrap_or(0.0) as usize) as f64)),
            // There is no major collection to set: the answer is Lua's default.
            Some("setmajorinc") => Ok(Value::Num(200.0)),
            _ => crate::stdlib::env::env::collectgarbage(rt, opt, arg),
        }
    }

    #[op(coerce, hint(luau(steps)))]
    pub fn load(
        rt: &mut LuauCtx,
        chunk: Value,
        chunkname: Option<String>,
        mode: Option<String>,
        #[varargs] env: &[Value],
    ) -> LResult<Multi> {
        let options = Options { name: chunkname, mode, env: env.first().cloned() };
        if let Value::Function(_) = &chunk {
            return rt.run_steps(Loading { reader: chunk, source: Vec::new(), options }).map(Multi);
        }
        let Some(source) = ops::to_str_coerce(&chunk) else {
            return Err(LuauError::rt(format!(
                "invalid argument #1 to 'load' (function expected, got {})",
                ops::type_name(rt, &chunk)
            )));
        };
        Ok(Multi(options.load(rt, &source, &String::from_utf8_lossy(&source))))
    }

    #[op(coerce, leaf, hint(luau(steps)))]
    pub fn pairs(rt: &mut LuauCtx, t: Value) -> LResult<Few<3>> {
        if let Some(values) = iterator_of(rt, &t, "__pairs")? {
            return Ok(values);
        }
        match t {
            Value::Table(g) => Ok(crate::stdlib::base::base::pairs(rt, TableArg(g))),
            other => Err(LuauError::rt(format!(
                "invalid argument #1 to 'pairs' (table expected, got {})",
                ops::type_name(rt, &other)
            ))),
        }
    }

    #[op(coerce, leaf, hint(luau(steps)))]
    pub fn ipairs(rt: &mut LuauCtx, t: &Value) -> LResult<Few<3>> {
        if let Some(values) = iterator_of(rt, t, "__ipairs")? {
            return Ok(values);
        }
        let Value::Table(g) = t else {
            return Err(wrong_type(t, 1, Some("ipairs"), "table", &ops::type_name(rt, t)));
        };
        let meta = table(g).meta.clone();
        if meta.is_some_and(|mt| !table(&mt).get_tm(Tm::Index).is_nil()) {
            let inext = field(&rt.registry, INEXT_META);
            return Ok(Few([inext, t.clone(), Value::Num(0.0)]));
        }
        Ok(crate::stdlib::base::base::ipairs(rt, TableArg(g.clone())))
    }
}

#[lumen_bind::module(name = "table")]
pub mod table_ext {
    use super::*;
    use crate::stdlib::table::{span, table_lib};

    #[op(coerce, leaf, hint(luau(steps)))]
    pub fn insert(rt: &mut LuauCtx, t: TableArg, #[varargs] args: &[Value]) -> LResult<()> {
        let pos = match args {
            [p, _] => match ops::to_number_in(p, true) {
                Some(p) => Some(i64::from(p as i32)),
                None => {
                    return Err(LuauError::rt(format!(
                        "invalid argument #2 to 'insert' (number expected, got {})",
                        p.type_name()
                    )))
                }
            },
            _ => None,
        };
        if has_meta(&t.0) {
            let Some(v) = args.last().filter(|_| args.len() <= 2) else {
                return Err(LuauError::rt("wrong number of arguments to 'insert'"));
            };
            let args = [Value::Table(t.0), v.clone(), pos.map_or(Value::Nil, |p| Value::Num(p as f64))];
            return through_metamethods(rt, "insert", &args).map(|_| ());
        }
        if pos.is_some_and(|p| !(1..=table(&t.0).len() as i64 + 1).contains(&p)) {
            return Err(LuauError::rt("invalid argument #2 to 'insert' (position out of bounds)"));
        }
        table_lib::insert(t, args)
    }

    #[op(coerce, leaf, hint(luau(steps)))]
    pub fn remove(rt: &mut LuauCtx, t: TableArg, pos: Option<i32>) -> LResult<Maybe<Value>> {
        if has_meta(&t.0) {
            let pos = pos.map_or(Value::Nil, |p| Value::Num(f64::from(p)));
            let removed = through_metamethods(rt, "remove", &[Value::Table(t.0), pos])?;
            return Ok(Maybe(removed.0.into_iter().next()));
        }
        let n = table(&t.0).len() as i64;
        let at = pos.map_or(n, i64::from);
        if at != n && !(1..=n + 1).contains(&at) {
            return Err(LuauError::rt("invalid argument #1 to 'remove' (position out of bounds)"));
        }
        if (1..=n).contains(&at) {
            return table_lib::remove(t, pos);
        }
        // Lua also takes the element just past the end, and the one at 0 of an empty list.
        let v = table(&t.0).get_int(at);
        if !v.is_nil() {
            ops::set_index(rt, &Value::Table(t.0), &Value::Num(at as f64), Value::Nil)?;
        }
        Ok(Maybe(Some(v)))
    }

    #[op(coerce, leaf, hint(luau(steps)))]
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
        let sep = sep.map(<[u8]>::to_vec);
        let args = [Value::Table(t.0), Value::Num(f64::from(first)), j.map_or(Value::Nil, |j| Value::Num(f64::from(j)))];
        let joined = rt.call_then::<Joined>(&through(rt, "texts"), &args, (sep, first))?;
        match joined.into_iter().next() {
            Some(Value::Str(joined)) => Ok(joined),
            _ => unreachable!("a text"),
        }
    }

    #[op(coerce, leaf, hint(luau(steps)))]
    pub fn unpack(rt: &mut LuauCtx, t: TableArg, i: Option<i32>, j: Option<i32>) -> LResult<Stacked> {
        if !has_meta(&t.0) {
            return table_lib::unpack(rt, t, i, j);
        }
        let [i, j] = [i, j].map(|n| n.map_or(Value::Nil, |n| Value::Num(f64::from(n))));
        let values = through_metamethods(rt, "unpack", &[Value::Table(t.0), i, j])?.0;
        let start = rt.tuples.len();
        rt.tuples.extend(values);
        Ok(Stacked(start))
    }

    #[op(coerce, leaf, name = "move", hint(luau(steps)))]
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
        if let Some((f, e, t)) = span(f, e, t)? {
            let forward = t > e || t <= f || !Gc::ptr_eq(&a1.0, &dst);
            let [f, e, t] = [f, e, t].map(|n| Value::Num(n as f64));
            let args = [Value::Table(a1.0), Value::Table(dst.clone()), f, e, t, Value::Bool(forward)];
            rt.call_then::<Moved>(&through(rt, "move"), &args, dst.clone())?;
        }
        Ok(Value::Table(dst))
    }

    #[op(coerce, leaf, hint(luau(steps)))]
    pub fn sort(rt: &mut LuauCtx, t: TableArg, comp: Option<Value>) -> LResult<()> {
        if !has_meta(&t.0) || comp.is_some() {
            return table_lib::sort(rt, t, comp);
        }
        through_metamethods(rt, "sort", &[Value::Table(t.0)]).map(|_| ())
    }
}

#[lumen_bind::module(name = "string")]
pub mod string_ext {
    use super::*;

    #[op(coerce, leaf)]
    pub fn rep(rt: &mut LuauCtx, s: ByteStrArg, n: i32, sep: Option<&[u8]>) -> LResult<ByteStr> {
        crate::stdlib::string::repeated(rt, &s.0, n, sep.unwrap_or(b""))
    }

    #[op(coerce, leaf, hint(luau(steps)))]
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
    pub fn offset(s: ByteStrArg, n: i32, i: Option<i32>) -> LResult<Multi> {
        let Value::Num(start) = crate::stdlib::utf8::utf8::offset(ByteStrArg(s.0.clone()), n, i)? else {
            return Ok(Multi(vec![Value::Nil]));
        };
        let s = s.0;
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

    #[op(coerce, leaf)]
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
    /// Where the function itself is on the stack.
    slot: usize,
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

/// Asking about a frame takes about as long as so many calls.
const ASKING: usize = 20;

/// The frames of `th`, innermost first.
fn frames(th: &VmThread) -> Vec<Frame> {
    // The innermost frame of a running thread is past its call, not at it.
    crate::work::calls(ASKING + th.depth());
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
                slot: f.func,
                nvarargs: f.nvarargs,
            })
        })
        .collect()
}

/// A name of a function and what kind of name it is (`name` and `namewhat` of `getinfo`).
type CallName = (Rc<str>, &'static str);

/// The name that the call in `caller` gives the function of the frame `callee`, read off the
/// instruction that loaded the function, as Lua's `getfuncname` does. None for a call from a
/// built-in or a native.
fn call_name(caller: &Frame, callee: &Frame) -> Option<CallName> {
    let p = &*caller.proto;
    if p.data.builtin {
        return None;
    }
    let call = p.insn(caller.pc)?;
    let at = caller.base + call.a();
    match call.op()? {
        Op::Call | Op::CallWide if callee.slot == at => register_name(p, caller.pc, call.a()),
        Op::ForGenCall if callee.slot == at + 3 => Some((Rc::from("for iterator"), "for iterator")),
        _ => None,
    }
}

/// Whether `frame` is in a call that is the last thing it does.
fn calls_last(frame: &Frame) -> bool {
    let code = &frame.proto.code;
    !frame.proto.data.builtin && code.get(frame.pc + 1).is_some_and(|&next| in_tail(code[frame.pc], next))
}

/// Whether `i` puts a value in register `reg`.
fn loads(i: &Insn, reg: usize) -> bool {
    let writes = match i.op() {
        None => matches!(
            i.opcode(),
            extops::GET_IMPORT | extops::NEW_TABLE | extops::TO_STRING | extops::GET_ENV | extops::GET_UDATA_FIELD
        ),
        Some(Op::MoveTo) => return i.aux as usize == reg,
        Some(op) => !matches!(
            op,
            Op::Nop | Op::Capture | Op::SetUpvalCell | Op::SetCell | Op::SetGlobal | Op::SetIndex | Op::SetField
        ) && !op.has(lumen_vm::bytecode::op::flags::JUMP),
    };
    writes && i.a() == reg
}

fn constant_name(p: &Proto<Runtime>, k: usize) -> Option<Rc<str>> {
    match p.consts.get(k)? {
        Value::Str(s) => Some(Rc::from(&*String::from_utf8_lossy(s.as_bytes()))),
        _ => None,
    }
}

/// The name of the local in register `reg` at `pc`, unless the compiler made it.
fn local_name(p: &Proto<Runtime>, pc: usize, reg: usize) -> Option<Rc<str>> {
    p.locals_at(pc).find(|l| usize::from(l.reg) == reg && !l.name.starts_with('(')).map(|l| l.name.clone())
}

/// Where a value in a register comes from.
enum Origin {
    Local(Rc<str>),
    /// The instruction that made it.
    Made(usize, Insn),
}

/// Where what is in register `reg` when the instruction at `pc` runs comes from.
fn origin(p: &Proto<Runtime>, mut pc: usize, mut reg: usize) -> Option<Origin> {
    loop {
        if let Some(name) = local_name(p, pc, reg) {
            return Some(Origin::Local(name));
        }
        let (at, i) = p.insns().take_while(|&(at, _)| at < pc).filter(|(_, i)| loads(i, reg)).last()?;
        (pc, reg) = match i.op() {
            Some(Op::Move | Op::GetCell) => (at, i.b()),
            Some(Op::MoveFrom) => (at, i.aux as usize),
            _ => return Some(Origin::Made(at, i)),
        };
    }
}

/// Whether what is in register `reg` when the instruction at `pc` runs is called `_ENV`.
fn holds_environment(p: &Proto<Runtime>, pc: usize, reg: usize) -> bool {
    let name = match origin(p, pc, reg) {
        Some(Origin::Local(name)) => Some(name),
        Some(Origin::Made(_, i)) => match i.op() {
            None => return i.opcode() == extops::GET_ENV,
            Some(Op::GetUpval | Op::GetUpvalCell) => p.debug.upvals.get(i.b()).map(|u| u.name.clone()),
            Some(Op::GetField) => constant_name(p, i.k()),
            _ => None,
        },
        None => None,
    };
    name.is_some_and(|name| &*name == "_ENV")
}

/// The name of what is in register `reg` when the instruction at `pc` runs.
fn register_name(p: &Proto<Runtime>, pc: usize, reg: usize) -> Option<CallName> {
    let (at, i) = match origin(p, pc, reg)? {
        Origin::Local(name) => return Some((name, "local")),
        Origin::Made(at, i) => (at, i),
    };
    let upvalue = |n: usize| p.debug.upvals.get(n).map(|u| u.name.clone());
    let Some(op) = i.op() else {
        match i.opcode() {
            extops::GET_IMPORT => {}
            extops::GET_ENV => return Some((Rc::from("_ENV"), "global")),
            _ => return None,
        }
        // The names of the path follow the constant that keeps the value.
        let (first, count) = (i.aux as usize + 1, i.c());
        let global = count == 1 || (count == 2 && constant_name(p, first).is_some_and(|n| &*n == "_ENV"));
        let name = constant_name(p, (first + count).checked_sub(1)?)?;
        return Some((name, if global { "global" } else { "field" }));
    };
    match op {
        Op::GetGlobal => Some((constant_name(p, i.k())?, "global")),
        Op::GetUpval | Op::GetUpvalCell => Some((upvalue(i.b())?, "upvalue")),
        Op::GetField => {
            let global = holds_environment(p, at, i.b());
            Some((constant_name(p, i.k())?, if global { "global" } else { "field" }))
        }
        Op::Method => Some((constant_name(p, i.k())?, "method")),
        Op::GetIndex => Some((Rc::from("?"), "field")),
        _ => None,
    }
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
        .and_then(|v| ops::to_number_in(v, true))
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
        .and_then(|v| ops::to_number_in(v, true))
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
#[derive(Default)]
struct Subject {
    func: Value,
    proto: Option<Rc<Proto<Runtime>>>,
    line: i64,
    name: Option<Rc<str>>,
    namewhat: &'static str,
    tail: bool,
}

fn native_subject(func: Value, name: Option<&str>) -> Subject {
    Subject { func, line: -1, name: name.map(Rc::from), ..Subject::default() }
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
                        lumen_common::work::values(p.lines.len());
                        for &(_, line) in p.lines.iter().filter(|l| l.1 > 0) {
                            table_mut(t)
                                .set(Value::Num(f64::from(line)), Value::Bool(true))
                                .map_err(|e| e.error())?;
                        }
                    }
                    put("activelines", lines);
                }
            }
            b't' => put("istailcall", Value::Bool(subject.tail)),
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
                Some(p) => Subject { func: f.clone(), proto: Some(p), line: -1, ..Subject::default() },
                None => native_subject(f.clone(), None),
            },
            Some(v) => {
                let level = ops::to_number_in(v, true)
                    .ok_or_else(|| argument_error(1, "getinfo", "function or level expected"))?;
                if level < 0.0 {
                    return Ok(Value::Nil);
                }
                if level.is_nan() || level < 1.0 {
                    let (func, name) = if co.is_some() {
                        (Value::Nil, None)
                    } else {
                        (rt.callee.clone().map_or(Value::Nil, Value::Function), Some("getinfo"))
                    };
                    native_subject(func, name)
                } else {
                    let found = on_thread(rt, co.as_ref(), |th| {
                        let mut above = frames(th).into_iter().skip(level as usize - 1);
                        let frame = above.next()?;
                        let caller = above.next();
                        let tail = caller.as_ref().is_some_and(calls_last);
                        let called = caller.filter(|_| !tail).and_then(|caller| call_name(&caller, &frame));
                        Some((frame, called, tail))
                    });
                    let Some((frame, called, tail)) = found.flatten() else {
                        return Ok(Value::Nil);
                    };
                    let (name, namewhat) = called.map_or((None, ""), |(name, what)| (Some(name), what));
                    Subject {
                        func: frame.func,
                        line: i64::from(frame.line),
                        name,
                        namewhat,
                        proto: Some(frame.proto),
                        tail,
                    }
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
                    .map(|v| (Value::str("(*vararg)"), v))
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
            Value::LightUserdata(0, cell.as_obj().map_or(0, shown_id) as usize)
        } else {
            Value::LightUserdata(1, (f.as_obj().map_or(0, shown_id) as usize).wrapping_add(i))
        })
    }

    #[op(coerce)]
    pub fn getmetatable(rt: &mut LuauCtx, #[varargs] args: &[Value]) -> LResult<Value> {
        let Some(v) = args.first() else {
            return Err(argument_error(1, "getmetatable", "value expected"));
        };
        Ok(ops::metatable(rt, v).map_or(Value::Nil, Value::Table))
    }

    #[op(coerce)]
    pub fn setmetatable(rt: &mut LuauCtx, v: Value, #[varargs] rest: &[Value]) -> LResult<Value> {
        let mt = match rest.first() {
            Some(Value::Nil) => None,
            Some(Value::Table(g)) => Some(g.clone()),
            _ => return Err(argument_error(2, "setmetatable", "nil or table expected")),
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
