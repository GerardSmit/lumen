//! Operator and metamethod semantics (`lvmutils.cpp`, `ltm.cpp`) as plain functions over the
//! runtime and values, for the dispatch loop's slow paths and for natives. Error messages are
//! Luau's (`ldebug.cpp`).

use crate::error::{LResult, LuauError};
use crate::number::{num_to_text, push_num, str_to_number, str_to_number_lua, style};
use crate::obj::{own_metatable, shown_id, table, table_mut, Obj, ObjKind, UTAG_PROXY};
use crate::runtime::Runtime;
use crate::table::Tm;
use crate::value::{Value, Vec3};
use lumen_common::float::text::{push_number, NumberStyle};
use lumen_vm::heap::Gc;
use lumen_vm::string::ByteStr;

/// Limit of `__index` / `__newindex` chains (Luau's `MAXTAGLOOP`).
pub const MAX_TAG_LOOP: usize = 100;

/// The metatable of `v`: its own (tables, userdata) or its type's.
pub fn metatable(rt: &Runtime, v: &Value) -> Option<Gc<Obj>> {
    match v {
        Value::Table(_) | Value::Userdata(_) => own_metatable(v),
        Value::Class(_) | Value::Object(_) => crate::class::metatable_of(v),
        _ => rt.type_meta[v.tag() as usize].clone(),
    }
}

/// The metamethod `tm` of `v` (`nil` when absent): `luaT_gettmbyobj`.
pub fn get_tm(rt: &Runtime, v: &Value, tm: Tm) -> Value {
    match metatable(rt, v) {
        Some(mt) => table(&mt).get_tm(tm),
        None => Value::Nil,
    }
}

/// The type name errors use (`luaT_objtypename`): a userdata's `__type`, a type metatable's
/// `__type`, else `type(v)`.
pub fn type_name(rt: &Runtime, v: &Value) -> String {
    match own_type_name(rt, v) {
        Some(name) => String::from_utf8_lossy(name.as_bytes()).into_owned(),
        None => v.type_name().to_string(),
    }
}

/// The name that a metatable gives the type of `v`.
pub fn own_type_name(rt: &Runtime, v: &Value) -> Option<ByteStr> {
    let mt = match v {
        Value::Table(_) => return None,
        Value::Userdata(g) if matches!(&g.borrow().kind, ObjKind::Userdata(u) if u.tag == UTAG_PROXY) => return None,
        Value::Userdata(_) => own_metatable(v),
        _ => rt.type_meta[v.tag() as usize].clone(),
    }?;
    let name = table(&mt).get_str(b"__type");
    match name {
        Value::Str(name) => Some(name),
        _ => None,
    }
}

/// `luaV_tonumber`: a number, or a string that reads as one.
#[inline]
pub fn to_number(v: &Value) -> Option<f64> {
    match v {
        Value::Num(n) => Some(*n),
        Value::Str(s) => str_to_number(s.as_bytes()),
        _ => None,
    }
}

/// [`to_number`] for arithmetic in a runtime that follows Lua where `lua` is set.
#[inline]
pub fn to_number_in(v: &Value, lua: bool) -> Option<f64> {
    match v {
        Value::Str(s) if lua => str_to_number_lua(s.as_bytes()),
        v => to_number(v),
    }
}

/// `tostring` of a number / string without metamethods (the `..` coercion).
pub fn to_str_coerce(v: &Value) -> Option<ByteStr> {
    to_text(v, NumberStyle::Plain)
}

/// [`to_str_coerce`] with numbers in the text `style`.
pub fn to_text(v: &Value, style: NumberStyle) -> Option<ByteStr> {
    match v {
        Value::Str(s) => Some(s.clone()),
        Value::Num(n) => Some(ByteStr::from(num_to_text(*n, style))),
        _ => None,
    }
}

// ---- arithmetic ----------------------------------------------------------------------------------

#[inline]
pub fn num_mod(a: f64, b: f64) -> f64 {
    a - (a / b).floor() * b
}

#[inline]
pub fn num_idiv(a: f64, b: f64) -> f64 {
    (a / b).floor()
}

#[inline]
pub fn num_arith(op: Tm, a: f64, b: f64) -> f64 {
    match op {
        Tm::Add => a + b,
        Tm::Sub => a - b,
        Tm::Mul => a * b,
        Tm::Div => a / b,
        Tm::IDiv => num_idiv(a, b),
        Tm::Mod => num_mod(a, b),
        Tm::Pow => a.powf(b),
        Tm::Unm => -a,
        _ => unreachable!("not an arithmetic event"),
    }
}

fn vec_arith(op: Tm, a: &Value, b: &Value) -> Option<Value> {
    let idiv = |x: f32, y: f32| num_idiv(x as f64, y as f64) as f32;
    match (a, b) {
        (Value::Vector(x), Value::Vector(y)) => Some(Value::Vector(match op {
            Tm::Add => x.zip(*y, |p, q| p + q),
            Tm::Sub => x.zip(*y, |p, q| p - q),
            Tm::Mul => x.zip(*y, |p, q| p * q),
            Tm::Div => x.zip(*y, |p, q| p / q),
            Tm::IDiv => x.zip(*y, idiv),
            Tm::Unm => x.map(|p| -p),
            _ => return None,
        })),
        (Value::Vector(x), c) => {
            let n = to_number(c)? as f32;
            Some(Value::Vector(match op {
                Tm::Mul => x.map(|p| p * n),
                Tm::Div => x.map(|p| p / n),
                Tm::IDiv => x.map(|p| idiv(p, n)),
                _ => return None,
            }))
        }
        (c, Value::Vector(y)) => {
            let n = to_number(c)? as f32;
            Some(Value::Vector(match op {
                Tm::Mul => y.map(|p| n * p),
                Tm::Div => y.map(|p| n / p),
                Tm::IDiv => y.map(|p| idiv(n, p)),
                _ => return None,
            }))
        }
        _ => None,
    }
}

/// `luaV_doarith`: `a op b` for `op` in `Add..=Unm` (for `Unm` pass the operand twice).
pub fn arith(rt: &mut Runtime, op: Tm, a: &Value, b: &Value) -> LResult<Value> {
    if let (Value::Num(x), Value::Num(y)) = (a, b) {
        return Ok(Value::Num(num_arith(op, *x, *y)));
    }
    if matches!(a, Value::Vector(_)) || matches!(b, Value::Vector(_)) {
        if let Some(v) = vec_arith(op, a, b) {
            return Ok(v);
        }
    }
    if let (Some(x), Some(y)) = (to_number_in(a, rt.lua), to_number_in(b, rt.lua)) {
        return Ok(Value::Num(num_arith(op, x, y)));
    }
    let mut tm = get_tm(rt, a, op);
    if tm.is_nil() {
        tm = get_tm(rt, b, op);
    }
    if tm.is_nil() {
        return Err(arith_error(rt, op, a, b));
    }
    rt.call_first(&tm, &[a.clone(), b.clone()])
}

pub fn arith_error(rt: &Runtime, op: Tm, a: &Value, b: &Value) -> LuauError {
    let (t1, t2) = (type_name(rt, a), type_name(rt, b));
    if t1 == t2 {
        LuauError::rt(format!("attempt to perform arithmetic ({}) on {t1}", op.op_name()))
    } else {
        LuauError::rt(format!("attempt to perform arithmetic ({}) on {t1} and {t2}", op.op_name()))
    }
}

/// `-a`.
pub fn unm(rt: &mut Runtime, a: &Value) -> LResult<Value> {
    arith(rt, Tm::Unm, a, a)
}

// ---- concatenation -------------------------------------------------------------------------------

/// `a .. b`.
pub fn concat(rt: &mut Runtime, a: &Value, b: &Value) -> LResult<Value> {
    let text = style(rt.lua);
    if let (Some(x), Some(y)) = (to_text(a, text), to_text(b, text)) {
        rt.check_text(x.len() + y.len())?;
        return Ok(Value::Str(ByteStr::join(&x, &y)));
    }
    let mut tm = get_tm(rt, a, Tm::Concat);
    if tm.is_nil() {
        tm = get_tm(rt, b, Tm::Concat);
    }
    if tm.is_nil() {
        return Err(LuauError::rt(format!(
            "attempt to concatenate {} with {}",
            type_name(rt, a),
            type_name(rt, b)
        )));
    }
    rt.call_first(&tm, &[a.clone(), b.clone()])
}

/// The most bytes that the concatenation of strings and numbers has.
pub fn plain_len<'a>(vals: impl Iterator<Item = &'a Value>) -> usize {
    vals.map(|v| if let Value::Str(s) = v { s.len() } else { crate::number::MAX_LEN }).sum()
}

/// The most bytes that the buffer of [`concat_plain`] keeps: it is not in the count of what a runtime uses.
const JOINED: usize = 4 << 10;

/// The concatenation of strings and numbers, those in the text `style`, of at most `len` bytes. It is built
/// in `joined`, which is reused so that the result is the only allocation, unless it is long.
pub(crate) fn concat_plain<'a>(joined: &mut (Vec<u8>, String), len: usize, vals: impl Iterator<Item = &'a Value>, style: NumberStyle) -> ByteStr {
    crate::work::bytes(len);
    let (short, number) = joined;
    let mut long = Vec::new();
    let bytes = if len <= JOINED { short } else { &mut long };
    bytes.clear();
    bytes.reserve_exact(if len <= JOINED { JOINED } else { len });
    for v in vals {
        match v {
            Value::Str(s) => bytes.extend_from_slice(s.as_bytes()),
            Value::Num(n) => {
                number.clear();
                push_number(number, *n, style);
                bytes.extend_from_slice(number.as_bytes());
            }
            _ => unreachable!("concat_plain of a value that is no string or number"),
        }
    }
    ByteStr::from_bytes(bytes)
}

/// `v1 .. v2 .. ... .. vn` (`luaV_concat`): right to left, runs of strings / numbers joined at
/// once, `__concat` for the rest.
pub fn concat_all(rt: &mut Runtime, vals: &[Value]) -> LResult<Value> {
    if vals.iter().all(|v| matches!(v, Value::Str(_) | Value::Num(_))) {
        let len = plain_len(vals.iter());
        rt.room_for_text(len)?;
        return Ok(Value::Str(concat_plain(&mut rt.joined, len, vals.iter(), style(rt.lua))));
    }
    let Some(mut acc) = vals.last().cloned() else {
        return Ok(Value::str(""));
    };
    let mut i = vals.len() - 1;
    while i > 0 {
        let left = &vals[i - 1];
        let text = style(rt.lua);
        if let (Some(_), Some(r)) = (to_text(left, text), to_text(&acc, text)) {
            let mut j = i;
            while j > 0 && matches!(vals[j - 1], Value::Str(_) | Value::Num(_)) {
                j -= 1;
            }
            let parts: Vec<ByteStr> = vals[j..i].iter().filter_map(|v| to_text(v, text)).collect();
            let mut refs: Vec<&ByteStr> = parts.iter().collect();
            refs.push(&r);
            rt.room_for_text(refs.iter().map(|s| s.len()).sum())?;
            acc = Value::Str(ByteStr::concat_all(&refs));
            i = j;
        } else {
            let r = concat(rt, left, &acc);
            i -= 1;
            acc = rt.operator_left(i, r)?;
        }
    }
    Ok(acc)
}

// ---- comparison ----------------------------------------------------------------------------------

/// `a == b` (`luaV_equalval` after the type check): raw equality, else `__eq` when both
/// operands are tables (or both userdata) with the same `__eq`.
pub fn eq(rt: &mut Runtime, a: &Value, b: &Value) -> LResult<bool> {
    if a.tag() != b.tag() {
        return Ok(false);
    }
    if !matches!(a, Value::Table(_) | Value::Userdata(_) | Value::Object(_)) {
        return Ok(a.raw_eq(b));
    }
    // Luau runs `__eq` even for the same object (`luaV_equalval`), Lua does not.
    let raw = a.raw_eq(b);
    if raw && rt.lua {
        return Ok(true);
    }
    let (m1, m2) = (metatable(rt, a), metatable(rt, b));
    let Some(m1) = m1 else { return Ok(raw) };
    let tm1 = table(&m1).get_tm(Tm::Eq);
    if tm1.is_nil() {
        return Ok(raw);
    }
    let tm = match m2 {
        Some(m2) if Gc::ptr_eq(&m1, &m2) => tm1,
        Some(m2) => {
            let tm2 = table(&m2).get_tm(Tm::Eq);
            if tm2.is_nil() || !tm1.raw_eq(&tm2) {
                return Ok(raw);
            }
            tm1
        }
        None => return Ok(raw),
    };
    Ok(rt.call_first(&tm, &[a.clone(), b.clone()])?.truthy())
}

fn order_error(rt: &Runtime, a: &Value, b: &Value, op: &str) -> LuauError {
    LuauError::rt(format!(
        "attempt to compare {} {op} {}",
        type_name(rt, a),
        type_name(rt, b)
    ))
}

/// `call_orderTM`: `None` when the operands have no common metamethod.
fn order_tm(rt: &mut Runtime, a: &Value, b: &Value, tm: Tm) -> LResult<Option<bool>> {
    let tm1 = get_tm(rt, a, tm);
    if tm1.is_nil() {
        return Ok(None);
    }
    let tm2 = get_tm(rt, b, tm);
    if !tm1.raw_eq(&tm2) {
        return Ok(None);
    }
    Ok(Some(rt.call_first(&tm1, &[a.clone(), b.clone()])?.truthy()))
}

/// Lua 5.2's `call_orderTM`: the metamethod of `a`, else the one of `b`.
fn either_order_tm(rt: &mut Runtime, a: &Value, b: &Value, tm: Tm) -> LResult<Option<bool>> {
    let mut f = get_tm(rt, a, tm);
    if f.is_nil() {
        f = get_tm(rt, b, tm);
    }
    if f.is_nil() {
        return Ok(None);
    }
    Ok(Some(rt.call_first(&f, &[a.clone(), b.clone()])?.truthy()))
}

/// `a < b`.
pub fn lt(rt: &mut Runtime, a: &Value, b: &Value) -> LResult<bool> {
    match (a, b) {
        (Value::Num(x), Value::Num(y)) => Ok(x < y),
        (Value::Str(x), Value::Str(y)) => Ok(x < y),
        _ if rt.lua => either_order_tm(rt, a, b, Tm::Lt)?.ok_or_else(|| order_error(rt, a, b, "<")),
        _ if a.tag() != b.tag() => Err(order_error(rt, a, b, "<")),
        _ => order_tm(rt, a, b, Tm::Lt)?.ok_or_else(|| order_error(rt, a, b, "<")),
    }
}

/// What is left of a comparison when it is the opposite of what its metamethod says.
pub(crate) const NEGATED: usize = 1;

/// `a <= b` (`__le`, else `not (b < a)` through `__lt`).
pub fn le(rt: &mut Runtime, a: &Value, b: &Value) -> LResult<bool> {
    match (a, b) {
        (Value::Num(x), Value::Num(y)) => Ok(x <= y),
        (Value::Str(x), Value::Str(y)) => Ok(x <= y),
        _ if rt.lua => {
            if let Some(r) = either_order_tm(rt, a, b, Tm::Le)? {
                return Ok(r);
            }
            let r = either_order_tm(rt, b, a, Tm::Lt);
            match rt.operator_left(NEGATED, r)? {
                Some(r) => Ok(!r),
                None => Err(order_error(rt, a, b, "<=")),
            }
        }
        _ if a.tag() != b.tag() => Err(order_error(rt, a, b, "<=")),
        _ => {
            if let Some(r) = order_tm(rt, a, b, Tm::Le)? {
                return Ok(r);
            }
            let r = order_tm(rt, b, a, Tm::Lt);
            match rt.operator_left(NEGATED, r)? {
                Some(r) => Ok(!r),
                None => Err(order_error(rt, a, b, "<=")),
            }
        }
    }
}

// ---- length --------------------------------------------------------------------------------------

/// `#v`.
pub fn len(rt: &mut Runtime, v: &Value) -> LResult<Value> {
    let tm = match v {
        Value::Str(s) => return Ok(Value::Num(s.len() as f64)),
        Value::Table(g) => {
            let meta = table(g).meta.clone();
            let tm = meta.map_or(Value::Nil, |m| table(&m).get_tm(Tm::Len));
            if tm.is_nil() {
                return Ok(Value::Num(table(g).len() as f64));
            }
            tm
        }
        _ => get_tm(rt, v, Tm::Len),
    };
    if tm.is_nil() {
        return Err(LuauError::rt(format!(
            "attempt to get length of a {} value",
            type_name(rt, v)
        )));
    }
    let r = rt.call_first(&tm, &[v.clone(), Value::Nil])?;
    made_len(rt, r)
}

/// The length that a `__len` gave.
pub(crate) fn made_len(rt: &Runtime, r: Value) -> LResult<Value> {
    if !rt.lua && !matches!(r, Value::Num(_)) {
        return Err(LuauError::rt("'__len' must return a number"));
    }
    Ok(r)
}

// ---- indexing ------------------------------------------------------------------------------------

pub fn index_error(rt: &Runtime, t: &Value, k: &Value) -> LuauError {
    let t1 = type_name(rt, t);
    match k {
        Value::Str(s) if s.len() <= 64 => LuauError::rt(format!(
            "attempt to index {t1} with '{}'",
            String::from_utf8_lossy(s)
        )),
        _ => LuauError::rt(format!("attempt to index {t1} with {}", type_name(rt, k))),
    }
}

/// `t[k]` (`luaV_gettable`).
pub fn index(rt: &mut Runtime, t: &Value, k: &Value) -> LResult<Value> {
    let mut cur = t.clone();
    for _ in 0..MAX_TAG_LOOP {
        if matches!(cur, Value::Object(_) | Value::Class(_)) {
            return crate::class::index(rt, &cur, k);
        }
        let tm = if let Value::Table(g) = &cur {
            let (v, meta) = {
                let tb = table(g);
                (tb.get(k), tb.meta.clone())
            };
            if !v.is_nil() {
                return Ok(v);
            }
            match meta {
                Some(m) => {
                    let tm = table(&m).get_tm(Tm::Index);
                    if tm.is_nil() {
                        return Ok(Value::Nil);
                    }
                    tm
                }
                None => return Ok(Value::Nil),
            }
        } else {
            let tm = get_tm(rt, &cur, Tm::Index);
            if tm.is_nil() {
                return Err(index_error(rt, &cur, k));
            }
            tm
        };
        if let Value::Function(f) = &tm {
            if crate::bind::class_members(f).is_some() {
                return crate::bind::class_get(rt, f, &cur, k);
            }
            return rt.call_first(&tm, &[cur, k.clone()]);
        }
        cur = tm;
    }
    Err(LuauError::rt("'__index' chain too long; possible loop"))
}

/// `t[k] = v` (`luaV_settable`).
pub fn set_index(rt: &mut Runtime, t: &Value, k: &Value, v: Value) -> LResult<()> {
    let mut cur = t.clone();
    for _ in 0..MAX_TAG_LOOP {
        if let Value::Object(_) = cur {
            return crate::class::set_index(rt, &cur, k, v);
        }
        let tm = if let Value::Table(g) = &cur {
            let (present, meta, readonly) = {
                let tb = table(g);
                (!tb.get(k).is_nil(), tb.meta.clone(), tb.readonly)
            };
            let tm = if present {
                Value::Nil
            } else {
                meta.map_or(Value::Nil, |m| table(&m).get_tm(Tm::NewIndex))
            };
            if tm.is_nil() {
                if readonly {
                    return Err(LuauError::rt("attempt to modify a readonly table"));
                }
                return table_mut(g)
                    .set(k.clone(), v)
                    .map_err(|e| e.error());
            }
            tm
        } else {
            let tm = get_tm(rt, &cur, Tm::NewIndex);
            if tm.is_nil() {
                return Err(index_error(rt, &cur, k));
            }
            tm
        };
        if let Value::Function(f) = &tm {
            if crate::bind::sets_members(f) {
                return crate::bind::class_set(rt, f, &cur, k, &v);
            }
            return rt.call_first(&tm, &[cur, k.clone(), v]).map(|_| ());
        }
        cur = tm;
    }
    Err(LuauError::rt("'__newindex' chain too long; possible loop"))
}

/// `rawset` on a table value, honouring `readonly`.
pub fn raw_set(t: &Gc<Obj>, k: Value, v: Value) -> LResult<()> {
    let mut tb = table_mut(t);
    if tb.readonly {
        return Err(LuauError::rt("attempt to modify a readonly table"));
    }
    tb.set(k, v).map_err(|e| e.error())
}

// ---- tostring ------------------------------------------------------------------------------------

/// `tostring(v)` / `luaL_tolstring`: `__tostring` (which must return a string), else the
/// default spelling.
pub fn tostring(rt: &mut Runtime, v: &Value) -> LResult<ByteStr> {
    let f = text_metamethod(rt, v);
    if !f.is_nil() {
        let made = rt.call_first(&f, std::slice::from_ref(v))?;
        return made_text(rt, made);
    }
    Ok(plain_text(rt, v))
}

/// The text of `v`, which has no `__tostring`.
#[inline]
pub(crate) fn plain_text(rt: &mut Runtime, v: &Value) -> ByteStr {
    match v {
        Value::Str(s) => s.clone(),
        Value::Num(n) => {
            let (_, number) = &mut rt.joined;
            number.clear();
            push_number(number, *n, style(rt.lua));
            ByteStr::from_bytes(number.as_bytes())
        }
        v => ByteStr::from(default_tostring(v)),
    }
}

/// The `__tostring` of `v`, or nil.
pub(crate) fn text_metamethod(rt: &Runtime, v: &Value) -> Value {
    metatable(rt, v).map_or(Value::Nil, |mt| table(&mt).get_str(b"__tostring"))
}

/// The text that a `__tostring` gave.
pub(crate) fn made_text(rt: &Runtime, made: Value) -> LResult<ByteStr> {
    match made {
        Value::Str(s) => Ok(s),
        Value::Num(n) => Ok(ByteStr::from(num_to_text(n, style(rt.lua)))),
        _ => Err(LuauError::rt("'__tostring' must return a string")),
    }
}

/// The spelling of `v` with no `__tostring`.
pub fn default_tostring(v: &Value) -> String {
    match v {
        Value::Nil => "nil".into(),
        Value::Bool(b) => b.to_string(),
        Value::Num(n) => crate::number::num_to_string(*n),
        Value::Vector(Vec3 { x, y, z }) => {
            let mut s = String::new();
            push_num(&mut s, *x as f64);
            s.push_str(", ");
            push_num(&mut s, *y as f64);
            s.push_str(", ");
            push_num(&mut s, *z as f64);
            s
        }
        Value::Str(s) => String::from_utf8_lossy(s).into_owned(),
        v => format!("{}: 0x{:016x}", v.type_name(), v.as_obj().map_or(v.identity() as u64, shown_id)),
    }
}
