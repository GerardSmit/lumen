//! The base library (`lbaselib.cpp`): `print`, `type`, `typeof`, `tostring`, `tonumber`,
//! `pairs`, `ipairs`, `next`, `select`, the `raw*` functions, metatables, `assert`, `error`,
//! `unpack`, `newproxy`. `pcall`, `xpcall` and `coroutine.*` belong to the dispatch loop.

use crate::bind::{AnyArg, Multi, TableArg};
use crate::error::{LResult, LuauError};
use crate::number::str_to_number_base;
use crate::obj::{new_table, new_userdata, table, table_mut, UTAG_PROXY};
use crate::ops;
use crate::runtime::LuauCtx;
use crate::table::Table;
use crate::value::Value;
use lumen_vm::string::ByteStr;

/// The `ipairs` step (`luaB_inext`), the generator `ipairs` returns.
#[lumen_bind::op(name = "inext")]
pub fn inext(t: TableArg, i: i32) -> LResult<Multi> {
    let i = i as i64 + 1;
    let v = table(&t.0).get_int(i);
    Ok(Multi(if v.is_nil() {
        Vec::new()
    } else {
        vec![Value::Num(i as f64), v]
    }))
}

#[lumen_bind::module(name = "_G")]
pub mod base {
    use super::*;

    #[op(coerce)]
    pub fn print(rt: &mut LuauCtx, #[varargs] args: &[Value]) -> LResult<()> {
        let mut line = Vec::new();
        for (i, a) in args.iter().enumerate() {
            if i > 0 {
                line.push(b'\t');
            }
            line.extend_from_slice(ops::tostring(rt, a)?.as_bytes());
        }
        line.push(b'\n');
        (rt.output)(&line);
        Ok(())
    }

    #[op(coerce, leaf, name = "type")]
    pub fn type_(rt: &mut LuauCtx, v: AnyArg) -> ByteStr {
        rt.texts.type_name(&v.0)
    }

    #[op(coerce, leaf, name = "typeof")]
    pub fn typeof_(rt: &mut LuauCtx, v: AnyArg) -> ByteStr {
        ops::own_type_name(rt, &v.0).unwrap_or_else(|| rt.texts.type_name(&v.0))
    }

    #[op(coerce)]
    pub fn tostring(rt: &mut LuauCtx, v: AnyArg) -> LResult<ByteStr> {
        ops::tostring(rt, &v.0)
    }

    #[op(coerce)]
    pub fn tonumber(v: AnyArg, #[default(10)] base: i32) -> LResult<Value> {
        if base == 10 {
            return Ok(ops::to_number(&v.0).map_or(Value::Nil, Value::Num));
        }
        let s = match &v.0 {
            Value::Str(s) => s.as_bytes().to_vec(),
            Value::Num(n) => crate::number::num_to_string(*n).into_bytes(),
            o => {
                return Err(LuauError::rt(format!(
                    "invalid argument #1 to 'tonumber' (string expected, got {})",
                    o.type_name()
                )))
            }
        };
        if !(2..=36).contains(&base) {
            return Err(LuauError::rt("invalid argument #2 to 'tonumber' (base out of range)"));
        }
        Ok(str_to_number_base(&s, base as u32).map_or(Value::Nil, Value::Num))
    }

    #[op(coerce)]
    pub fn rawget(t: TableArg, k: AnyArg) -> Value {
        table(&t.0).get(&k.0)
    }

    #[op(coerce)]
    pub fn rawset(t: TableArg, k: AnyArg, v: AnyArg) -> LResult<Value> {
        ops::raw_set(&t.0, k.0, v.0)?;
        Ok(Value::Table(t.0))
    }

    #[op(coerce)]
    pub fn rawequal(a: AnyArg, b: AnyArg) -> bool {
        a.0.raw_eq(&b.0)
    }

    #[op(coerce)]
    pub fn rawlen(v: Value) -> LResult<f64> {
        match &v {
            Value::Table(g) => Ok(table(g).len() as f64),
            Value::Str(s) => Ok(s.len() as f64),
            _ => Err(LuauError::rt("invalid argument #1 to 'rawlen' (table or string expected)")),
        }
    }

    #[op(coerce)]
    pub fn setmetatable(t: TableArg, mt: Value) -> LResult<Value> {
        let mt = match mt {
            Value::Nil => None,
            Value::Table(g) => Some(g),
            o => {
                return Err(LuauError::rt(format!(
                    "invalid argument #2 to 'setmetatable' (nil or table expected, got {})",
                    o.type_name()
                )))
            }
        };
        let old = table(&t.0).meta.clone();
        if let Some(old) = old {
            if !table(&old).get_str(b"__metatable").is_nil() {
                return Err(LuauError::rt("cannot change a protected metatable"));
            }
        }
        let mut tb = table_mut(&t.0);
        if tb.readonly {
            return Err(LuauError::rt("attempt to modify a readonly table"));
        }
        tb.meta = mt;
        drop(tb);
        Ok(Value::Table(t.0))
    }

    #[op(coerce, leaf)]
    pub fn getmetatable(rt: &mut LuauCtx, v: AnyArg) -> Value {
        match ops::metatable(rt, &v.0) {
            None => Value::Nil,
            Some(mt) => {
                let guard = table(&mt).get_str(b"__metatable");
                if guard.is_nil() {
                    Value::Table(mt)
                } else {
                    guard
                }
            }
        }
    }

    #[op(coerce)]
    pub fn assert(v: AnyArg, #[varargs] rest: &[Value]) -> LResult<Multi> {
        if !v.0.truthy() {
            return Err(match rest.first() {
                None | Some(Value::Nil) => LuauError::rt("assertion failed!"),
                Some(Value::Str(s)) => LuauError::rt(s.as_bytes()),
                Some(Value::Num(n)) => LuauError::rt(crate::number::num_to_string(*n)),
                Some(o) => LuauError::rt(format!(
                    "invalid argument #2 to 'assert' (string expected, got {})",
                    o.type_name()
                )),
            });
        }
        let mut out = vec![v.0];
        out.extend_from_slice(rest);
        Ok(Multi(out))
    }

    #[op(coerce)]
    pub fn error(rt: &mut LuauCtx, msg: Value, #[default(1)] level: i32) -> LResult<()> {
        let msg = match msg {
            Value::Str(s) if level > 0 => {
                let w = rt.where_(level as u32);
                Value::Str(ByteStr::concat2(w.as_bytes(), s.as_bytes()))
            }
            m => m,
        };
        Err(LuauError::thrown(msg))
    }

    #[op(coerce)]
    pub fn next(t: TableArg, k: Option<Value>) -> LResult<Multi> {
        let k = k.unwrap_or(Value::Nil);
        match table(&t.0).next(&k) {
            Ok(Some((k, v))) => Ok(Multi(vec![k, v])),
            Ok(None) => Ok(Multi(vec![Value::Nil])),
            Err(()) => Err(LuauError::rt("invalid key to 'next'")),
        }
    }

    #[op(coerce)]
    pub fn pairs(rt: &mut LuauCtx, t: TableArg) -> Multi {
        let next = table(&rt.registry).get_str(b"next");
        Multi(vec![next, Value::Table(t.0), Value::Nil])
    }

    #[op(coerce)]
    pub fn ipairs(rt: &mut LuauCtx, t: TableArg) -> Multi {
        let inext = table(&rt.registry).get_str(b"inext");
        Multi(vec![inext, Value::Table(t.0), Value::Num(0.0)])
    }

    #[op(coerce)]
    pub fn select(n: Value, #[varargs] rest: &[Value]) -> LResult<Multi> {
        if let Value::Str(s) = &n {
            if s.first() == Some(&b'#') {
                return Ok(Multi(vec![Value::Num(rest.len() as f64)]));
            }
        }
        let total = rest.len() as i64 + 1;
        let i = match ops::to_number(&n) {
            Some(d) => d as i64,
            None => {
                return Err(LuauError::rt(format!(
                    "invalid argument #1 to 'select' (number expected, got {})",
                    n.type_name()
                )))
            }
        };
        let i = if i < 0 { total + i } else { i.min(total) };
        if i < 1 {
            return Err(LuauError::rt("invalid argument #1 to 'select' (index out of range)"));
        }
        Ok(Multi(rest[(i as usize - 1).min(rest.len())..].to_vec()))
    }

    #[op(coerce)]
    pub fn unpack(rt: &mut LuauCtx, t: TableArg, i: Option<i32>, j: Option<i32>) -> LResult<Multi> {
        crate::stdlib::table::unpack_range(rt, &t.0, i, j)
    }

    #[op(coerce)]
    pub fn newproxy(v: Value) -> LResult<Value> {
        let needs_mt = match v {
            Value::Nil => false,
            Value::Bool(b) => b,
            o => {
                return Err(LuauError::rt(format!(
                    "invalid argument #1 to 'newproxy' (nil or boolean expected, got {})",
                    o.type_name()
                )))
            }
        };
        let mt = needs_mt.then(|| match new_table(Table::new()) {
            Value::Table(g) => g,
            _ => unreachable!(),
        });
        Ok(new_userdata(UTAG_PROXY, mt, Box::new(())))
    }

    #[op(coerce)]
    pub fn gcinfo(rt: &mut LuauCtx) -> f64 {
        (rt.heap_bytes() / 1024) as f64
    }
}
