//! Base functions that need the dispatch loop: function environments (`getfenv` / `setfenv`),
//! `loadstring`, `require` and `collectgarbage`.

use crate::bind::{wrong_type, Multi, TableArg};
use crate::error::{LResult, LuauError};
use crate::lang::FrameRef;
use crate::obj::{new_table, table, table_mut, Obj, ObjKind};
use crate::runtime::{LuauCtx, Runtime};
use crate::steps::Last;
use crate::table::Table;
use crate::value::Value;
use lumen_os::fs::{S_IFMT, S_IFREG};
use lumen_vm::bytecode::{Lang, Proto};
use lumen_vm::heap::Gc;

/// What a `getfenv` / `setfenv` argument names.
enum Target {
    /// Level 0: the running thread's globals.
    Thread,
    /// A function value, or the function at a stack level.
    Func(Value),
}

fn target(rt: &Runtime, f: Option<Value>, fname: &str) -> LResult<Target> {
    let level = match f {
        None => 1.0,
        Some(Value::Num(n)) => n,
        Some(v @ Value::Function(_)) => return Ok(Target::Func(v)),
        Some(v) => {
            return Err(LuauError::rt(format!(
                "invalid argument #1 to '{fname}' (number expected, got {})",
                crate::ops::type_name(rt, &v)
            )))
        }
    };
    if level < 0.0 {
        return Err(LuauError::rt(format!(
            "invalid argument #1 to '{fname}' (level must be non-negative)"
        )));
    }
    let level = level as usize;
    if level == 0 {
        return Ok(Target::Thread);
    }
    let frames: Vec<FrameRef<'_>> = rt.frames();
    match frames.get(level - 1) {
        Some(fr) => Ok(Target::Func(fr.func.clone())),
        None => Err(LuauError::rt(format!("invalid argument #1 to '{fname}' (invalid level)"))),
    }
}

/// The environment of a Luau function (`None` for natives and built-ins).
fn env_of(f: &Value) -> Option<Option<Gc<Obj>>> {
    let Value::Function(g) = f else { return None };
    match &g.borrow().kind {
        ObjKind::Closure(c) if !c.cl.proto.data.builtin => Some(c.env.clone()),
        _ => None,
    }
}

/// The variable `_ENV` that the names in the function `f` are fields of, if the source has one.
pub(crate) fn env_variable(f: &Value) -> Option<Value> {
    let Value::Function(g) = f else { return None };
    let ObjKind::Closure(c) = &g.borrow().kind else { return None };
    c.cl.upvals.get(env_upvalue(&c.cl.proto)?).cloned()
}

fn env_upvalue(proto: &Proto<Runtime>) -> Option<usize> {
    proto.debug.upvals.iter().position(|u| &*u.name == "_ENV")
}

/// Makes `env` the environment of the function `f` alone: a variable `_ENV` that it shares with
/// other functions stays theirs, and `f` gets one of its own.
fn set_env(rt: &mut Runtime, f: &Value, env: Gc<Obj>) {
    let Value::Function(g) = f else { return };
    let has_variable = env_variable(f).is_some();
    let cell = has_variable.then(|| rt.new_cell(Value::Table(env.clone())));
    let mut o = g.borrow_mut();
    let ObjKind::Closure(c) = &mut o.kind else { return };
    c.cl.proto.data.shared.end();
    let old_cell = match (cell, env_upvalue(&c.cl.proto)) {
        (Some(cell), Some(at)) => {
            // Native code made for the only closure of a prototype has what it captured for
            // constants: this counts one more, which ends that.
            c.cl.proto.note_function();
            c.cl.upvals.get_mut(at).map(|slot| std::mem::replace(slot, cell))
        }
        _ => None,
    };
    let old_env = if has_variable { None } else { c.env.replace(env) };
    drop(o);
    drop((old_cell, old_env));
}

/// The number that the options Luau itself does not have take.
fn gc_argument(arg: Option<&Value>) -> LResult<f64> {
    match arg {
        None | Some(Value::Nil) => Ok(0.0),
        Some(v) => crate::ops::to_number(v)
            .ok_or_else(|| wrong_type(v, 2, Some("collectgarbage"), "number", v.type_name())),
    }
}

/// `collectgarbage`: Luau has `count` and `collect`; the others are for hosts and their scripts.
fn gc_option(rt: &mut Runtime, o: &str, arg: Option<&Value>) -> LResult<Option<Value>> {
    Ok(Some(match o {
        "collect" => {
            rt.thread_mut().clear_above_top();
            crate::work::values(crate::obj::live_objects().max(0) as usize);
            rt.collect_gc()?;
            // Lua 5.2 returns a number, Luau nothing.
            return Ok(rt.lua.then_some(Value::Num(0.0)));
        }
        "count" => Value::Num(rt.heap_bytes() as f64 / 1024.0),
        "step" => {
            rt.thread_mut().clear_above_top();
            let work = rt.gc_step_work((gc_argument(arg)? as usize).max(1));
            Value::Bool(rt.step_gc(work)?.is_some())
        }
        "isrunning" => Value::Bool(!rt.gc_stopped),
        "stop" => {
            rt.gc_stopped = true;
            Value::Num(0.0)
        }
        "restart" => {
            rt.gc_stopped = false;
            Value::Num(0.0)
        }
        "setgoal" => Value::Num(rt.set_gc_goal(gc_argument(arg)? as usize) as f64),
        "setstepmul" => Value::Num(rt.set_gc_step_mul(gc_argument(arg)? as usize) as f64),
        "setstepsize" => Value::Num(rt.set_gc_step_size(gc_argument(arg)? as usize) as f64),
        o if rt.lua => {
            return Err(LuauError::rt(format!(
                "invalid argument #1 to 'collectgarbage' (invalid option '{o}')"
            )));
        }
        _ => return Err(LuauError::rt("collectgarbage must be called with 'count' or 'collect'")),
    }))
}

/// Where `require` looks for `name`.
fn resolve(rt: &Runtime, name: &str) -> Option<std::path::PathBuf> {
    let base = rt.script_dir.clone().unwrap_or_else(|| std::path::PathBuf::from("."));
    let p = base.join(name);
    let candidates = [
        p.with_extension("luau"),
        p.with_extension("lua"),
        p.join("init.luau"),
        p.join("init.lua"),
        p.clone(),
    ];
    let files = rt.access.files();
    candidates.into_iter().find(|c| {
        files.stat(&c.to_string_lossy(), true).is_ok_and(|s| s.mode & S_IFMT == S_IFREG)
    })
}

/// The value of a module, for the table and the key it was loaded for.
pub(crate) struct Required;

impl Last for Required {
    const NAME: &'static str = "require";
    type Kept = (Gc<Obj>, String);

    fn then(_: &mut Runtime, (loaded, key): Self::Kept, values: Vec<Value>) -> LResult<Vec<Value>> {
        let [v] = &values[..] else {
            return Err(LuauError::rt("module must return a single value"));
        };
        table_mut(&loaded).set_str(&key, v.clone());
        Ok(values)
    }
}

#[lumen_bind::module(name = "_G")]
pub mod env {
    use super::*;

    #[op(coerce)]
    pub fn getfenv(rt: &mut LuauCtx, f: Option<Value>) -> LResult<Value> {
        let env = match target(rt, f, "getfenv")? {
            Target::Thread => rt.globals.clone(),
            Target::Func(f) => match (env_variable(&f).map(|v| Runtime::cell_get(&v)), env_of(&f)) {
                (Some(Value::Table(e)), _) | (_, Some(Some(e))) => e,
                _ => rt.globals.clone(),
            },
        };
        rt.unsafe_env(&env);
        Ok(Value::Table(env))
    }

    #[op(coerce)]
    pub fn setfenv(rt: &mut LuauCtx, f: Value, t: TableArg) -> LResult<Value> {
        rt.unsafe_env(&t.0);
        match target(rt, Some(f), "setfenv")? {
            Target::Thread => {
                rt.globals = t.0;
                Ok(Value::Nil)
            }
            Target::Func(f) => {
                if env_of(&f).is_none() {
                    return Err(LuauError::rt("'setfenv' cannot change environment of given object"));
                }
                set_env(rt, &f, t.0);
                Ok(f)
            }
        }
    }

    #[op(coerce)]
    pub fn loadstring(rt: &mut LuauCtx, s: &[u8], chunkname: Option<String>) -> Multi {
        let name = chunkname.unwrap_or_else(|| String::from_utf8_lossy(s).into_owned());
        Multi(match rt.load_for_script(s, &name) {
            Ok(f) => vec![f],
            Err(e) => vec![Value::Nil, e.value],
        })
    }

    #[op(coerce, hint(luau(steps)))]
    pub fn require(rt: &mut LuauCtx, name: String) -> LResult<Value> {
        if let Some(m) = crate::bind::native_module(rt, &name) {
            return Ok(m);
        }
        let Some(path) = resolve(rt, &name) else {
            return Err(LuauError::rt(format!("error requiring module '{name}': not found")));
        };
        let key = path.to_string_lossy().into_owned();
        let loaded = table(&rt.registry).get_str(b"_LOADED");
        let loaded = match loaded {
            Value::Table(g) => g,
            _ => {
                let t = new_table(Table::new());
                table_mut(&rt.registry).set_str("_LOADED", t.clone());
                t.as_table().cloned().expect("table")
            }
        };
        let cached = table(&loaded).get_str(key.as_bytes());
        if !cached.is_nil() {
            return Ok(cached);
        }
        let src = rt.access.files().read_file(&key, 0).map_err(|e| {
            LuauError::rt(format!("error requiring module '{name}': {}", lumen_os::errno::message(e.code())))
        })?;
        let f = rt.load_for_script(crate::lexer::skip_shebang(&src), &format!("@{key}"))?;
        let r = rt.call_then::<Required>(&f, &[], (loaded, key))?;
        Ok(r.into_iter().next().unwrap_or_default())
    }

    /// `collectgarbage` for the Lua layer, where every option answers with a value.
    pub fn collectgarbage(rt: &mut LuauCtx, opt: Option<String>, arg: Option<f64>) -> LResult<Value> {
        let arg = arg.map(Value::Num);
        let result = gc_option(rt, opt.as_deref().unwrap_or("collect"), arg.as_ref())?;
        Ok(result.unwrap_or_default())
    }

    #[op(coerce, name = "collectgarbage")]
    pub fn collect_garbage(rt: &mut LuauCtx, opt: Option<String>, arg: Option<Value>) -> LResult<Multi> {
        let result = gc_option(rt, opt.as_deref().unwrap_or("collect"), arg.as_ref())?;
        Ok(Multi(result.into_iter().collect()))
    }
}
