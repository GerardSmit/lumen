//! The base library (`lbaselib.cpp`): `print`, `type`, `typeof`, `tostring`, `tonumber`,
//! `pairs`, `ipairs`, `next`, `select`, the `raw*` functions, metatables, `assert`, `error`,
//! `unpack`, `newproxy`. `pcall`, `xpcall` and `coroutine.*` belong to the dispatch loop.

use crate::bind::{is_absent, wrong_type, AnyArg, ArgsFrom, Few, Maybe, OneOr, Stacked, TableArg};
use crate::error::{LResult, LuauError};
use crate::number::str_to_number_base;
use crate::obj::{new_table, new_userdata, table, table_mut, UTAG_PROXY};
use crate::ops;
use crate::runtime::{LuauCtx, Runtime};
use crate::steps::{Repeat, Texts};
use crate::table::Table;
use crate::value::Value;
use lumen_vm::string::ByteStr;

/// The `ipairs` step (`luaB_inext`), the generator `ipairs` returns.
#[lumen_bind::op(name = "inext", coerce, hint(luau(unnamed, number_second_first)))]
pub fn inext(t: TableArg, i: i32) -> LResult<Maybe<Few<2>>> {
    let i = i as i64 + 1;
    let v = table(&t.0).get_int(i);
    Ok(Maybe((!v.is_nil()).then(|| Few([Value::Num(i as f64), v]))))
}

fn print_line(rt: &mut Runtime, args: &[Value], texts: &mut Texts) -> LResult<()> {
    let mut line = Vec::new();
    for (i, a) in args.iter().enumerate() {
        if i > 0 {
            line.push(b'\t');
        }
        let text = texts.of(rt, i, a, line.capacity())?;
        rt.append(&mut line, text.as_bytes())?;
    }
    line.push(b'\n');
    (rt.output)(&line);
    Ok(())
}

/// The end of a `print` of the values that it keeps.
pub(crate) struct Printed;

impl Repeat for Printed {
    const NAME: &'static str = "print";
    type Kept = Vec<Value>;

    fn run(rt: &mut Runtime, args: &Vec<Value>, texts: &mut Texts) -> LResult<Vec<Value>> {
        print_line(rt, args, texts).map(|()| Vec::new())
    }
}

#[lumen_bind::module(name = "_G")]
pub mod base {
    use super::*;

    #[op(coerce, hint(luau(steps)))]
    pub fn print(rt: &mut LuauCtx, #[varargs] args: &[Value]) -> LResult<()> {
        let mut texts = Texts::default();
        let r = print_line(rt, args, &mut texts);
        rt.keep(r, || texts.again::<Printed>(args.to_vec()))
    }

    #[op(coerce, leaf, name = "type")]
    pub fn type_(rt: &mut LuauCtx, v: AnyArg) -> ByteStr {
        rt.texts.type_name(&v.0)
    }

    #[op(coerce, leaf, name = "typeof")]
    pub fn typeof_(rt: &mut LuauCtx, v: AnyArg) -> ByteStr {
        ops::own_type_name(rt, &v.0).unwrap_or_else(|| rt.texts.type_name(&v.0))
    }

    #[op(coerce, leaf, hint(luau(steps)))]
    pub fn tostring(rt: &mut LuauCtx, v: AnyArg) -> LResult<ByteStr> {
        let f = ops::text_metamethod(rt, &v.0);
        if f.is_nil() {
            return Ok(ops::plain_text(rt, &v.0));
        }
        rt.text_by(&f, &v.0)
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
        ops::raw_set(&t.0, k.0, v.0).map_err(LuauError::unpositioned)?;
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

    /// `setmetatable` for the Lua layer, which has the value already.
    pub fn setmetatable(t: TableArg, mt: Value) -> LResult<Value> {
        set_metatable(t, &mt)
    }

    #[op(coerce, name = "setmetatable")]
    pub fn set_metatable(t: TableArg, mt: &Value) -> LResult<Value> {
        let mt = match mt {
            Value::Nil if !is_absent(mt) => None,
            Value::Table(g) => Some(g.clone()),
            o => return Err(wrong_type(o, 2, Some("setmetatable"), "nil or table", o.type_name())),
        };
        let old = table(&t.0).meta.clone();
        if let Some(old) = old {
            if !table(&old).get_str(b"__metatable").is_nil() {
                return Err(LuauError::rt("cannot change a protected metatable"));
            }
        }
        let mut tb = table_mut(&t.0);
        if tb.readonly {
            return Err(LuauError::core("attempt to modify a readonly table"));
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
    pub fn assert(v: AnyArg, #[varargs] rest: &[Value]) -> LResult<ArgsFrom> {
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
        Ok(ArgsFrom(0))
    }

    #[op(coerce)]
    pub fn error(rt: &mut LuauCtx, msg: Value, #[default(1)] level: i32) -> LResult<()> {
        let msg = match msg {
            Value::Str(s) if level > 0 => {
                let w = rt.where_(level as u32);
                Value::Str(ByteStr::concat2(w.as_bytes(), s.as_bytes()))
            }
            // A number counts as a string here (`lua_isstring`).
            Value::Num(n) if level > 0 => {
                let text = crate::number::num_to_text(n, crate::number::style(rt.lua));
                Value::str(rt.where_(level as u32) + &text)
            }
            m => m,
        };
        Err(LuauError::thrown(msg))
    }

    #[op(coerce)]
    pub fn next(t: TableArg, k: Option<Value>) -> LResult<OneOr<Few<2>>> {
        let k = k.unwrap_or(Value::Nil);
        match table(&t.0).next(&k) {
            Ok(Some((k, v))) => Ok(OneOr::Other(Few([k, v]))),
            Ok(None) => Ok(OneOr::One(Value::Nil)),
            Err(()) => Err(LuauError::core("invalid key to 'next'")),
        }
    }

    #[op(coerce, leaf)]
    pub fn pairs(rt: &mut LuauCtx, t: TableArg) -> Few<3> {
        let next = table(&rt.registry).get_str(b"next");
        Few([next, Value::Table(t.0), Value::Nil])
    }

    #[op(coerce, leaf)]
    pub fn ipairs(rt: &mut LuauCtx, t: TableArg) -> Few<3> {
        let inext = table(&rt.registry).get_str(b"inext");
        Few([inext, Value::Table(t.0), Value::Num(0.0)])
    }

    #[op(coerce, leaf)]
    pub fn select(rt: &mut LuauCtx, n: &Value, #[varargs] rest: &[Value]) -> LResult<OneOr<ArgsFrom>> {
        if let Value::Str(s) = n {
            if s.first() == Some(&b'#') {
                return Ok(OneOr::One(Value::Num(rest.len() as f64)));
            }
        }
        let total = rest.len() as i64 + 1;
        let i = match ops::to_number_in(n, rt.lua) {
            Some(d) => d as i64,
            None => return Err(wrong_type(n, 1, Some("select"), "number", n.type_name())),
        };
        let i = if i < 0 { total + i } else { i.min(total) };
        if i < 1 {
            return Err(LuauError::rt("invalid argument #1 to 'select' (index out of range)"));
        }
        Ok(OneOr::Other(ArgsFrom(i as usize)))
    }

    #[op(coerce, leaf)]
    pub fn unpack(rt: &mut LuauCtx, t: TableArg, i: Option<i32>, j: Option<i32>) -> LResult<Stacked> {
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

    #[op(coerce, leaf)]
    pub fn gcinfo(rt: &mut LuauCtx) -> f64 {
        (rt.heap_bytes() / 1024) as f64
    }
}
