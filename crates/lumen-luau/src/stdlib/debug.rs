//! The debug library (`ldblib.cpp`): `traceback` and `info` over the dispatch loop's frames.

use crate::bind::{argument_error, wrong_type, Multi};
use crate::error::{LResult, LuauError};
use crate::lang::{frames_of, trace_line};
use crate::ops;
use crate::obj::{Obj, ObjKind};
use lumen_vm::heap::Gc;
use crate::runtime::LuauCtx;
use crate::value::Value;

/// `luaL_traceback` from `level` over `(function, line)` frames, innermost first (C frames are
/// left out).
fn traceback_of(frames: &[(Value, u32)], msg: Option<&[u8]>, level: usize) -> Vec<u8> {
    let mut out = Vec::new();
    if let Some(m) = msg {
        out.extend_from_slice(m);
        out.push(b'\n');
    }
    for (f, line) in frames.iter().skip(level.saturating_sub(1)) {
        let Value::Function(g) = f else { continue };
        if let ObjKind::Closure(c) = &g.borrow().kind {
            if !c.cl.proto.data.builtin {
                out.extend_from_slice(trace_line(&c.cl.proto, *line).as_bytes());
                out.push(b'\n');
            }
        }
    }
    out
}

/// The frames of coroutine `g`: its parked stack (under the native that yielded, a C frame
/// shown as `nil`), or those an error killed it with.
fn co_frames(g: &Gc<Obj>) -> Vec<(Value, u32)> {
    match &g.borrow().kind {
        ObjKind::Thread(t) => match &t.th {
            Some(th) => std::iter::once((Value::Nil, 0))
                .chain(frames_of(th).iter().map(|f| (f.func.clone(), f.line())))
                .collect(),
            None => t.dead_frames.clone(),
        },
        _ => Vec::new(),
    }
}

/// What `debug.info` reports about a function.
struct FnFacts {
    src: String,
    line: i64,
    name: Option<String>,
    arity: (f64, bool),
    func: Value,
}

fn facts_of_value(f: &Value) -> Option<FnFacts> {
    let Value::Function(g) = f else { return None };
    Some(match &g.borrow().kind {
        ObjKind::Closure(c) if !c.cl.proto.data.builtin => {
            let p = &c.cl.proto;
            FnFacts {
                src: p.data.src.to_string(),
                line: p.data.line as i64,
                name: (!p.name.is_empty() && !p.data.main).then(|| p.name.to_string()),
                arity: (p.nparams as f64, p.vararg),
                func: f.clone(),
            }
        }
        ObjKind::Closure(c) => FnFacts {
            src: "[C]".into(),
            line: -1,
            name: Some(c.cl.proto.name.to_string()),
            arity: (0.0, true),
            func: f.clone(),
        },
        ObjKind::Native(n) => FnFacts {
            src: "[C]".into(),
            line: -1,
            name: Some(n.name.to_string()),
            arity: (0.0, true),
            func: f.clone(),
        },
        _ => return None,
    })
}

#[lumen_bind::module(name = "debug")]
pub mod debug {
    use super::*;

    #[op(coerce)]
    pub fn traceback(rt: &mut LuauCtx, #[varargs] args: &[Value]) -> LResult<Value> {
        let (co, rest) = match args.first() {
            Some(Value::Thread(g)) => (Some(g.clone()), &args[1..]),
            _ => (None, args),
        };
        let narg = u32::from(co.is_some());
        let msg = match rest.first() {
            None | Some(Value::Nil) => None,
            Some(Value::Str(s)) => Some(s.as_bytes().to_vec()),
            Some(Value::Num(n)) => Some(crate::number::num_to_text(*n, crate::number::style(rt.lua)).into_bytes()),
            // Lua 5.2 returns a message that is no string as it is.
            Some(v) if rt.lua => return Ok(v.clone()),
            Some(v) => return Err(wrong_type(v, narg + 1, Some("traceback"), "string", &ops::type_name(rt, v))),
        };
        let level = match rest.get(1) {
            None | Some(Value::Nil) => usize::from(co.is_none()),
            Some(v) => match ops::to_number_in(v, rt.lua) {
                Some(n) if n < 0.0 => {
                    return Err(argument_error(narg + 2, Some("traceback"), "level can't be negative"))
                }
                Some(n) => n as usize,
                None => {
                    return Err(wrong_type(v, narg + 2, Some("traceback"), "number", &ops::type_name(rt, v)))
                }
            },
        };
        let out = match co {
            None => {
                let frames: Vec<(Value, u32)> = rt.frames().iter().map(|f| (f.func.clone(), f.line())).collect();
                traceback_of(&frames, msg.as_deref(), level)
            }
            Some(g) => traceback_of(&co_frames(&g), msg.as_deref(), level + 1),
        };
        Ok(Value::str(out))
    }

    #[op(coerce)]
    pub fn info(rt: &mut LuauCtx, #[varargs] args: &[Value]) -> LResult<Multi> {
        let (args, co) = match args.first() {
            Some(Value::Thread(g)) => (&args[1..], Some(g.clone())),
            _ => (args, None),
        };
        let narg = u32::from(co.is_some());
        let argerr = |n: u32, msg: &str| argument_error(narg + n, Some("info"), msg);
        let level = match args.first().map(|v| (v, ops::to_number(v))) {
            Some((_, Some(n))) if n < 0.0 => return Err(argerr(1, "level can't be negative")),
            Some((_, Some(n))) => Some(n as usize),
            Some((Value::Function(_), None)) if co.is_none() => None,
            _ => return Err(argerr(1, "function or level expected")),
        };
        let second = args.get(1).unwrap_or_else(|| <crate::bind::Luau as lumen_bind::Host>::absent());
        let opts: Vec<u8> = match second {
            Value::Str(s) => s.as_bytes().to_vec(),
            Value::Num(n) => crate::number::num_to_string(*n).into_bytes(),
            v => return Err(wrong_type(v, narg + 2, Some("info"), "string", &ops::type_name(rt, v))),
        };
        let facts = match level {
            Some(level) => {
                let frames = match &co {
                    Some(g) => co_frames(g),
                    None => {
                        let mut v: Vec<(Value, u32)> = rt.frames().iter().map(|f| (f.func.clone(), f.line())).collect();
                        if level == 0 {
                            v.insert(0, (Value::Nil, 0));
                        }
                        v
                    }
                };
                let idx = if co.is_some() { level } else { level.max(1) - 1 };
                let Some((f, line)) = frames.get(if co.is_none() && level == 0 { 0 } else { idx }).cloned() else {
                    return Ok(Multi(Vec::new()));
                };
                if f.is_nil() && co.is_some() {
                    // The native that a suspended coroutine stopped in.
                    FnFacts {
                        src: "[C]".into(),
                        line: -1,
                        name: Some("yield".into()),
                        arity: (0.0, true),
                        func: Value::Nil,
                    }
                } else if f.is_nil() {
                    FnFacts {
                        src: "[C]".into(),
                        line: -1,
                        name: Some("info".into()),
                        arity: (0.0, true),
                        func: rt.callee.clone().map_or(Value::Nil, Value::Function),
                    }
                } else {
                    let mut x = facts_of_value(&f).ok_or_else(|| LuauError::rt("invalid level"))?;
                    if x.line >= 0 {
                        x.line = line as i64;
                    }
                    x
                }
            }
            None => facts_of_value(&args[0]).expect("function"),
        };
        let mut out = Vec::new();
        let mut seen = [false; 26];
        for &c in &opts {
            if c.is_ascii_lowercase() {
                if seen[(c - b'a') as usize] {
                    return Err(argerr(2, "duplicate option"));
                }
                seen[(c - b'a') as usize] = true;
            }
            match c {
                b's' => out.push(Value::str(&facts.src)),
                b'l' => out.push(Value::Num(facts.line as f64)),
                b'n' => out.push(Value::str(facts.name.as_deref().unwrap_or(""))),
                b'a' => {
                    out.push(Value::Num(facts.arity.0));
                    out.push(Value::Bool(facts.arity.1));
                }
                b'f' => out.push(facts.func.clone()),
                _ => return Err(argerr(2, "invalid option")),
            }
        }
        Ok(Multi(out))
    }
}
