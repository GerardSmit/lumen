//! The `table` library (`ltablib.cpp`).

use crate::bind::{AnyArg, FuncArg, Multi, TableArg};
use crate::error::{LResult, LuauError};
use crate::obj::{new_table, table, table_mut, Obj};
use crate::ops;
use crate::runtime::{LuauCtx, Runtime, MAX_STACK_SLOTS};
use crate::table::Table;
use crate::value::Value;
use lumen_vm::heap::Gc;
use lumen_vm::string::ByteStr;

fn readonly_error() -> LuauError {
    LuauError::rt("attempt to modify a readonly table")
}

fn len(t: &Gc<Obj>) -> i64 {
    table(t).len() as i64
}

fn geti(t: &Gc<Obj>, i: i64) -> Value {
    table(t).get_int(i)
}

fn seti(t: &Gc<Obj>, i: i64, v: Value) -> LResult<()> {
    ops::raw_set(t, Value::Num(i as f64), v)
}

/// `unpack(t, i, j)` (shared by the global `unpack`).
pub fn unpack_range(rt: &Runtime, t: &Gc<Obj>, i: Option<i32>, e: Option<i32>) -> LResult<Multi> {
    let i = i.unwrap_or(1) as i64;
    let e = e.map_or_else(|| len(t), |e| e as i64);
    if i > e {
        return Ok(Multi(Vec::new()));
    }
    let n = (e - i) as u64;
    // `lua_checkstack`: at most `LUAI_MAXCSTACK` results, and room on the thread's stack.
    if n >= i32::MAX as u64 || n + 1 >= 8000 || rt.thread().top() + n as usize + 1 > MAX_STACK_SLOTS {
        return Err(LuauError::rt("too many results to unpack"));
    }
    let tb = table(t);
    Ok(Multi((i..=e).map(|k| tb.get_int(k)).collect()))
}

/// `moveelements` (the array fast path and the generic path give the same result here).
fn move_elements(src: &Gc<Obj>, dst: &Gc<Obj>, f: i64, e: i64, t: i64) -> LResult<()> {
    if table(dst).readonly {
        return Err(readonly_error());
    }
    let n = e - f + 1;
    let (slen, dlen) = {
        let (s, d) = (table(src), table(dst));
        (s.array_len() + s.hash_len(), d.array_len() + d.hash_len())
    };
    if n > 32 && (n / 2) as usize > slen.max(dlen) {
        // A range much larger than the tables: move only the keys present (`shouldsparsemove`).
        // Raw moves in the right direction copy as from a snapshot, so this is equivalent.
        let int_key = |k: &Value, lo: i64| match *k {
            Value::Num(x) if x.fract() == 0.0 && x >= lo as f64 && x < (lo + n) as f64 => Some(x as i64 - lo),
            _ => None,
        };
        let moved: Vec<(i64, Value)> =
            table(src).entries().into_iter().filter_map(|(k, v)| int_key(&k, f).map(|i| (i, v))).collect();
        let cleared: Vec<i64> = table(dst).entries().iter().filter_map(|(k, _)| int_key(k, t)).collect();
        for i in cleared {
            seti(dst, t + i, Value::Nil)?;
        }
        for (i, v) in moved {
            seti(dst, t + i, v)?;
        }
        return Ok(());
    }
    if t > e || t <= f || !Gc::ptr_eq(src, dst) {
        for i in 0..n {
            let v = geti(src, f + i);
            seti(dst, t + i, v)?;
        }
    } else {
        for i in (0..n).rev() {
            let v = geti(src, f + i);
            seti(dst, t + i, v)?;
        }
    }
    Ok(())
}

fn add_field(rt: &mut Runtime, out: &mut Vec<u8>, t: &Gc<Obj>, i: i64) -> LResult<()> {
    match geti(t, i) {
        Value::Str(s) => rt.append(out, &s)?,
        Value::Num(n) => out.extend_from_slice(crate::number::num_to_string(n).as_bytes()),
        v => {
            return Err(LuauError::rt(format!(
                "invalid value ({}) at index {i} in table for 'concat'",
                ops::type_name(rt, &v)
            )))
        }
    }
    Ok(())
}

enum Pred {
    Lt,
    Func(Value),
}

struct Sorter<'a> {
    rt: &'a mut Runtime,
    a: Vec<Value>,
    pred: Pred,
}

impl Sorter<'_> {
    fn less(&mut self, i: usize, j: usize) -> LResult<bool> {
        let (l, r) = (self.a[i].clone(), self.a[j].clone());
        match &self.pred {
            Pred::Lt => ops::lt(self.rt, &l, &r),
            Pred::Func(f) => {
                let f = f.clone();
                let out = self.rt.call(&f, &[l, r])?;
                Ok(out.first().is_some_and(Value::truthy))
            }
        }
    }

    fn sift(&mut self, l: usize, u: usize, mut root: usize) -> LResult<()> {
        let count = u - l + 1;
        while root * 2 + 2 < count {
            let (left, right) = (root * 2 + 1, root * 2 + 2);
            let mut next = root;
            if self.less(l + next, l + left)? {
                next = left;
            }
            if self.less(l + next, l + right)? {
                next = right;
            }
            if next == root {
                break;
            }
            self.a.swap(l + root, l + next);
            root = next;
        }
        let last_left = root * 2 + 1;
        if last_left == count - 1 && self.less(l + root, l + last_left)? {
            self.a.swap(l + root, l + last_left);
        }
        Ok(())
    }

    fn heap(&mut self, l: usize, u: usize) -> LResult<()> {
        let count = u - l + 1;
        for i in (0..count / 2).rev() {
            self.sift(l, u, i)?;
        }
        for i in (1..count).rev() {
            self.a.swap(l, l + i);
            self.sift(l, l + i - 1, 0)?;
        }
        Ok(())
    }

    fn sort(&mut self, mut l: i64, mut u: i64, mut limit: i64) -> LResult<()> {
        let invalid = || LuauError::rt("invalid order function for sorting");
        while l < u {
            if limit == 0 {
                return self.heap(l as usize, u as usize);
            }
            let (lu, uu) = (l as usize, u as usize);
            if self.less(uu, lu)? {
                self.a.swap(uu, lu);
            }
            if u - l == 1 {
                break;
            }
            let m = (l + ((u - l) >> 1)) as usize;
            if self.less(m, lu)? {
                self.a.swap(m, lu);
            } else if self.less(uu, m)? {
                self.a.swap(m, uu);
            }
            if u - l == 2 {
                break;
            }
            let p = uu - 1;
            self.a.swap(m, uu - 1);
            let mut i = l;
            let mut j = u - 1;
            loop {
                loop {
                    i += 1;
                    if !self.less(i as usize, p)? {
                        break;
                    }
                    if i >= u {
                        return Err(invalid());
                    }
                }
                loop {
                    j -= 1;
                    if !self.less(p, j as usize)? {
                        break;
                    }
                    if j <= l {
                        return Err(invalid());
                    }
                }
                if j < i {
                    break;
                }
                self.a.swap(i as usize, j as usize);
            }
            self.a.swap(p, i as usize);
            limit = (limit >> 1) + (limit >> 2);
            if i - l < u - i {
                self.sort(l, i - 1, limit)?;
                l = i + 1;
            } else {
                self.sort(i + 1, u, limit)?;
                u = i - 1;
            }
        }
        Ok(())
    }
}

fn protected(t: &Gc<Obj>) -> bool {
    table(t)
        .meta
        .as_ref()
        .is_some_and(|m| !table(m).get_str(b"__metatable").is_nil())
}

/// What `insert` puts where in a list of `n` elements, after `open` made room at a position among them.
pub(crate) fn insertion(n: i64, args: &[Value], open: impl FnOnce(i64) -> LResult<()>) -> LResult<(i64, Value)> {
    match args {
        [v] => Ok((n + 1, v.clone())),
        [p, v] => {
            let pos = ops::to_number(p).ok_or_else(|| {
                LuauError::rt(format!("invalid argument #2 to 'insert' (number expected, got {})", p.type_name()))
            })? as i32 as i64;
            if 1 <= pos && pos <= n {
                open(pos)?;
            }
            Ok((pos, v.clone()))
        }
        _ => Err(LuauError::rt("wrong number of arguments to 'insert'")),
    }
}

/// The checked bounds of `move`, None when it moves nothing.
pub(crate) fn span(f: i32, e: i32, t: i32) -> LResult<Option<(i64, i64, i64)>> {
    let (f, e, t) = (i64::from(f), i64::from(e), i64::from(t));
    if e < f {
        return Ok(None);
    }
    if !(f > 0 || e < i64::from(i32::MAX) + f) {
        return Err(LuauError::rt("invalid argument #3 to 'move' (too many elements to move)"));
    }
    if t > i64::from(i32::MAX) - (e - f + 1) + 1 {
        return Err(LuauError::rt("invalid argument #4 to 'move' (destination wrap around)"));
    }
    Ok(Some((f, e, t)))
}

#[lumen_bind::module(name = "table")]
pub mod table_lib {
    use super::*;

    #[op(coerce)]
    pub fn foreachi(rt: &mut LuauCtx, t: TableArg, f: FuncArg) -> LResult<Value> {
        let n = len(&t.0);
        for i in 1..=n {
            let v = geti(&t.0, i);
            let r = rt.call(&f.0, &[Value::Num(i as f64), v])?;
            let r = r.into_iter().next().unwrap_or(Value::Nil);
            if !r.is_nil() {
                return Ok(r);
            }
        }
        Ok(Value::Nil)
    }

    #[op(coerce)]
    pub fn foreach(rt: &mut LuauCtx, t: TableArg, f: FuncArg) -> LResult<Value> {
        let mut k = Value::Nil;
        loop {
            let next = table(&t.0).next(&k).map_err(|()| LuauError::rt("invalid key to 'next'"))?;
            let Some((nk, v)) = next else {
                return Ok(Value::Nil);
            };
            let r = rt.call(&f.0, &[nk.clone(), v])?;
            let r = r.into_iter().next().unwrap_or(Value::Nil);
            if !r.is_nil() {
                return Ok(r);
            }
            k = nk;
        }
    }

    #[op(coerce)]
    pub fn getn(t: TableArg) -> f64 {
        len(&t.0) as f64
    }

    #[op(coerce)]
    pub fn maxn(t: TableArg) -> f64 {
        let mut max = 0.0f64;
        for (k, v) in table(&t.0).entries() {
            if let (Value::Num(n), false) = (k, v.is_nil()) {
                if n > max {
                    max = n;
                }
            }
        }
        max
    }

    #[op(coerce)]
    pub fn insert(t: TableArg, #[varargs] args: &[Value]) -> LResult<()> {
        let n = len(&t.0);
        let (pos, v) = insertion(n, args, |pos| move_elements(&t.0, &t.0, pos, n, pos + 1))?;
        seti(&t.0, pos, v)
    }

    #[op(coerce)]
    pub fn remove(t: TableArg, pos: Option<i32>) -> LResult<Multi> {
        let n = len(&t.0);
        let pos = pos.map_or(n, |p| p as i64);
        if !(1 <= pos && pos <= n) {
            return Ok(Multi(Vec::new()));
        }
        let v = geti(&t.0, pos);
        move_elements(&t.0, &t.0, pos + 1, n, pos)?;
        seti(&t.0, n, Value::Nil)?;
        Ok(Multi(vec![v]))
    }

    #[op(coerce, name = "move")]
    pub fn move_(a1: TableArg, f: i32, e: i32, t: i32, a2: Option<Value>) -> LResult<Value> {
        let dst = match a2 {
            None => a1.0.clone(),
            Some(Value::Table(g)) => g,
            Some(o) => {
                return Err(LuauError::rt(format!(
                    "invalid argument #5 to 'move' (table expected, got {})",
                    o.type_name()
                )))
            }
        };
        if let Some((f, e, t)) = span(f, e, t)? {
            let n = e - f + 1;
            if table(&dst).readonly {
                return Err(readonly_error());
            }
            let alen = table(&dst).array_len() as i64;
            // Upstream grows the destination's array part first; past `MAXSIZE` that fails.
            if t > 0 && t - 1 <= alen && t - 1 + n > alen && t - 1 + n > 1 << 26 {
                return Err(LuauError::rt("table overflow"));
            }
            move_elements(&a1.0, &dst, f, e, t)?;
        }
        Ok(Value::Table(dst))
    }

    #[op(coerce)]
    pub fn concat(
        rt: &mut LuauCtx,
        t: TableArg,
        sep: Option<&[u8]>,
        i: Option<i32>,
        j: Option<i32>,
    ) -> LResult<ByteStr> {
        let sep = sep.unwrap_or(b"");
        let mut i = i.unwrap_or(1) as i64;
        let last = j.map_or_else(|| len(&t.0), |j| j as i64);
        let mut out = Vec::new();
        while i < last {
            add_field(rt, &mut out, &t.0, i)?;
            rt.append(&mut out, sep)?;
            i += 1;
        }
        if i == last {
            add_field(rt, &mut out, &t.0, i)?;
        }
        rt.text(&out)
    }

    #[op(coerce)]
    pub fn pack(#[varargs] args: &[Value]) -> Value {
        let mut t = Table::from_array(args.to_vec());
        t.set_str("n", Value::Num(args.len() as f64));
        new_table(t)
    }

    #[op(coerce)]
    pub fn unpack(rt: &mut LuauCtx, t: TableArg, i: Option<i32>, j: Option<i32>) -> LResult<Multi> {
        unpack_range(rt, &t.0, i, j)
    }

    #[op(coerce)]
    pub fn sort(rt: &mut LuauCtx, t: TableArg, comp: Option<Value>) -> LResult<()> {
        let n = len(&t.0);
        if table(&t.0).readonly {
            return Err(readonly_error());
        }
        let pred = match comp {
            None => Pred::Lt,
            Some(f @ Value::Function(_)) => Pred::Func(f),
            Some(o) => {
                return Err(LuauError::rt(format!(
                    "invalid argument #2 to 'sort' (function expected, got {})",
                    o.type_name()
                )))
            }
        };
        if n <= 0 {
            return Ok(());
        }
        let a: Vec<Value> = (1..=n).map(|i| geti(&t.0, i)).collect();
        let mut s = Sorter { rt, a, pred };
        s.sort(0, n - 1, n)?;
        if len(&t.0) != n {
            return Err(LuauError::rt("table modified during sorting"));
        }
        let mut tb = table_mut(&t.0);
        for (i, v) in s.a.into_iter().enumerate() {
            tb.set_int(i as i64 + 1, v);
        }
        Ok(())
    }

    #[op(coerce)]
    pub fn create(rt: &mut LuauCtx, size: i32, v: Option<Value>) -> LResult<Value> {
        if size < 0 {
            return Err(LuauError::rt("invalid argument #1 to 'create' (size out of range)"));
        }
        rt.check_alloc((size as usize).saturating_mul(std::mem::size_of::<Value>()))?;
        let table = rt.script_table(size as usize, 0, &v.unwrap_or(Value::Nil))?;
        rt.gc_check();
        Ok(table)
    }

    #[op(coerce)]
    pub fn find(rt: &mut LuauCtx, t: TableArg, needle: AnyArg, init: Option<i32>) -> LResult<Value> {
        let init = init.unwrap_or(1) as i64;
        if init < 1 {
            return Err(LuauError::rt("invalid argument #3 to 'find' (index out of range)"));
        }
        let needle = needle.0;
        let plain = needle.as_obj().is_none() || ops::get_tm(rt, &needle, crate::table::Tm::Eq).is_nil();
        let mut i = init;
        loop {
            let e = geti(&t.0, i);
            if e.is_nil() {
                return Ok(Value::Nil);
            }
            let hit = if plain { needle.raw_eq(&e) } else { ops::eq(rt, &needle, &e)? };
            if hit {
                return Ok(Value::Num(i as f64));
            }
            i += 1;
        }
    }

    #[op(coerce)]
    pub fn clear(t: TableArg) -> LResult<()> {
        let mut tb = table_mut(&t.0);
        if tb.readonly {
            return Err(readonly_error());
        }
        tb.clear();
        Ok(())
    }

    #[op(coerce)]
    pub fn freeze(t: TableArg) -> LResult<Value> {
        if table(&t.0).readonly {
            return Err(LuauError::rt("invalid argument #1 to 'freeze' (table is already frozen)"));
        }
        if protected(&t.0) {
            return Err(LuauError::rt("invalid argument #1 to 'freeze' (table has a protected metatable)"));
        }
        table_mut(&t.0).readonly = true;
        Ok(Value::Table(t.0))
    }

    #[op(coerce)]
    pub fn isfrozen(t: TableArg) -> bool {
        table(&t.0).readonly
    }

    #[op(coerce)]
    pub fn clone(t: TableArg) -> LResult<Value> {
        if protected(&t.0) {
            return Err(LuauError::rt("invalid argument #1 to 'clone' (table has a protected metatable)"));
        }
        let c = table(&t.0).shallow_clone();
        Ok(new_table(c))
    }
}
