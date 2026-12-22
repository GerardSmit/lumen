//! Base functions that need the dispatch loop: function environments (`getfenv` / `setfenv`),
//! `loadstring`, `require` and `collectgarbage`.

use crate::bind::{Multi, TableArg};
use crate::error::{LResult, LuauError};
use crate::lang::FrameRef;
use crate::obj::{new_table, table, table_mut, Obj, ObjKind};
use crate::runtime::{LuauCtx, Runtime};
use crate::table::Table;
use crate::value::Value;
use lumen_os::fs::{S_IFMT, S_IFREG};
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

fn gc_option(rt: &mut Runtime, o: &str, arg: f64) -> LResult<Value> {
    Ok(match o {
        "collect" => {
            rt.thread_mut().clear_above_top();
            rt.collect_gc()?;
            Value::Num(0.0)
        }
        "count" => Value::Num(rt.heap_bytes() as f64 / 1024.0),
        "step" => {
            rt.thread_mut().clear_above_top();
            let work = rt.gc_step_work((arg as usize).max(1));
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
        "setgoal" => Value::Num(rt.set_gc_goal(arg as usize) as f64),
        "setstepmul" => Value::Num(rt.set_gc_step_mul(arg as usize) as f64),
        "setstepsize" => Value::Num(rt.set_gc_step_size(arg as usize) as f64),
        o => {
            return Err(LuauError::rt(format!(
                "invalid argument #1 to 'collectgarbage' (invalid option '{o}')"
            )));
        }
    })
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

#[lumen_bind::module(name = "_G")]
pub mod env {
    use super::*;

    #[op(coerce)]
    pub fn getfenv(rt: &mut LuauCtx, f: Option<Value>) -> LResult<Value> {
        let env = match target(rt, f, "getfenv")? {
            Target::Thread => rt.globals.clone(),
            Target::Func(f) => match env_of(&f) {
                Some(Some(e)) => e,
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
                if let Value::Function(g) = &f {
                    let old = match &mut g.borrow_mut().kind {
                        ObjKind::Closure(c) => c.env.replace(t.0),
                        _ => None,
                    };
                    drop(old);
                }
                Ok(f)
            }
        }
    }

    #[op(coerce)]
    pub fn loadstring(rt: &mut LuauCtx, s: &[u8], chunkname: Option<String>) -> Multi {
        let name = chunkname.unwrap_or_else(|| String::from_utf8_lossy(s).into_owned());
        Multi(match rt.load(s, &name) {
            Ok(f) => vec![f],
            Err(e) => vec![Value::Nil, e.value],
        })
    }

    #[op(coerce)]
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
        let f = rt.load(&src, &format!("@{key}"))?;
        let r = rt.call(&f, &[])?;
        if r.len() != 1 {
            return Err(LuauError::rt("module must return a single value"));
        }
        let v = r.into_iter().next().unwrap_or_default();
        table_mut(&loaded).set_str(&key, v.clone());
        Ok(v)
    }

    #[op(coerce)]
    pub fn collectgarbage(rt: &mut LuauCtx, opt: Option<String>, arg: Option<f64>) -> LResult<Value> {
        gc_option(rt, opt.as_deref().unwrap_or("collect"), arg.unwrap_or(0.0))
    }
}
