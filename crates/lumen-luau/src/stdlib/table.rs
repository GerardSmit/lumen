//! The `table` library (`ltablib.cpp`).

use crate::bind::{AnyArg, FuncArg, Maybe, Multi, Stacked, TableArg};
use crate::error::{LResult, LuauError};
use crate::obj::{new_table, table, table_mut, Obj};
use crate::ops;
use crate::runtime::{LuauCtx, Runtime, MAX_STACK_SLOTS};
use crate::saved::{Loader, Reader, Saver, Writer};
use crate::steps::{keeps, Given, Keep, Kept, Steps};
use crate::table::Table;
use crate::value::Value;
use crate::work;
use lumen_vm::heap::Gc;
use lumen_vm::string::ByteStr;

fn readonly_error() -> LuauError {
    LuauError::core("attempt to modify a readonly table")
}

fn len(t: &Gc<Obj>) -> i64 {
    table(t).len() as i64
}

fn geti(t: &Gc<Obj>, i: i64) -> Value {
    table(t).get_int(i)
}

fn seti(t: &Gc<Obj>, i: i64, v: Value) -> LResult<()> {
    let mut t = table_mut(t);
    if t.readonly {
        return Err(readonly_error());
    }
    t.put_int(i, v).map_err(|e| e.error().unpositioned())
}

/// `unpack(t, i, j)` (shared by the global `unpack`).
pub fn unpack_range(rt: &mut Runtime, t: &Gc<Obj>, i: Option<i32>, e: Option<i32>) -> LResult<Stacked> {
    let i = i.unwrap_or(1) as i64;
    let e = e.map_or_else(|| len(t), |e| e as i64);
    let start = rt.tuples.len();
    if i > e {
        return Ok(Stacked(start));
    }
    let n = (e - i) as u64;
    // `lua_checkstack`: at most `LUAI_MAXCSTACK` results, and room on the thread's stack.
    if n >= i32::MAX as u64 || n + 1 >= 8000 || rt.thread().top() + n as usize + 1 > MAX_STACK_SLOTS {
        return Err(LuauError::rt("too many results to unpack"));
    }
    work::values(n as usize + 1);
    let tb = table(t);
    rt.tuples.extend((i..=e).map(|k| tb.get_int(k)));
    Ok(Stacked(start))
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
    if Gc::ptr_eq(src, dst) && table_mut(dst).copy_in_array(f, t, n) {
        work::bytes(n as usize * size_of::<Value>());
        return Ok(());
    }
    work::values(n as usize);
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
        Value::Num(n) => out.extend_from_slice(crate::number::num_to_text(n, crate::number::style(rt.lua)).as_bytes()),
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

impl Pred {
    fn of(comp: Option<Value>) -> LResult<Self> {
        match comp {
            None => Ok(Pred::Lt),
            Some(f @ Value::Function(_)) => Ok(Pred::Func(f)),
            Some(o) => Err(LuauError::rt(format!("invalid argument #2 to 'sort' (function expected, got {})", o.type_name()))),
        }
    }
}

/// What a sort does next.
#[derive(Clone, Copy, PartialEq)]
enum Next {
    /// Order the first and the last element of the range.
    Ends,
    /// Put the middle one between them.
    Middle,
    Last,
    /// Find an element from the front, then one from the back, that are on the wrong side.
    Up,
    Down,
    /// Make a heap of the range, then take the greatest of it one by one.
    Heap,
    /// Go on with another range.
    Range,
}

const NEXT: [Next; 7] = [Next::Ends, Next::Middle, Next::Last, Next::Up, Next::Down, Next::Heap, Next::Range];

/// A sort with the comparisons that upstream makes, in its order: an inconsistent `less` shows them. When
/// a comparison fails, it can be made again to go on from there.
struct Sorter {
    /// Ranges still to sort, with how often each can be split before that goes on too long.
    ranges: Vec<(usize, usize, usize)>,
    range: (usize, usize, usize),
    next: Next,
    i: usize,
    j: usize,
    sift: Sift,
}

/// Where an element goes down in a heap.
#[derive(Default)]
struct Sift {
    /// How many elements the heap has, and the one that goes down.
    count: usize,
    root: usize,
    /// The greatest one so far, once the left child was looked at.
    greatest: Option<usize>,
}

impl Sift {
    /// Go on in the heap that starts at `l`.
    fn run<T>(&mut self, a: &mut [T], l: usize, less: &mut impl FnMut(&T, &T) -> LResult<bool>) -> LResult<()> {
        loop {
            let (left, right) = (self.root * 2 + 1, self.root * 2 + 2);
            if right >= self.count {
                if left == self.count - 1 && less(&a[l + self.root], &a[l + left])? {
                    a.swap(l + self.root, l + left);
                }
                return Ok(());
            }
            let greatest = match self.greatest {
                Some(greatest) => greatest,
                None if less(&a[l + self.root], &a[l + left])? => left,
                None => self.root,
            };
            self.greatest = Some(greatest);
            let greatest = if less(&a[l + greatest], &a[l + right])? { right } else { greatest };
            self.greatest = None;
            if greatest == self.root {
                return Ok(());
            }
            a.swap(l + self.root, l + greatest);
            self.root = greatest;
        }
    }
}

impl Sorter {
    fn new(n: usize) -> Sorter {
        let mut sorter =
            Sorter { ranges: Vec::new(), range: (0, 0, 0), next: Next::Range, i: 0, j: 0, sift: Sift::default() };
        if n > 1 {
            sorter.enter((0, n - 1, n));
        }
        sorter
    }

    /// Start with `range`, which has more than one element.
    fn enter(&mut self, range: (usize, usize, usize)) {
        let (l, u, limit) = range;
        self.range = range;
        self.next = if limit == 0 { Next::Heap } else { Next::Ends };
        if limit == 0 {
            let count = u - l + 1;
            (self.i, self.j) = (count / 2, count);
            self.sift = Sift::default();
        }
    }

    fn run<T>(&mut self, a: &mut [T], mut less: impl FnMut(&T, &T) -> LResult<bool>) -> LResult<()> {
        let invalid = || LuauError::rt("invalid order function for sorting");
        loop {
            let (l, u, limit) = self.range;
            match self.next {
                Next::Range => {
                    let Some(range) = self.ranges.pop() else { return Ok(()) };
                    self.enter(range);
                }
                Next::Ends => {
                    if less(&a[u], &a[l])? {
                        a.swap(u, l);
                    }
                    self.next = if u - l == 1 { Next::Range } else { Next::Middle };
                }
                Next::Middle | Next::Last => {
                    let m = l + ((u - l) >> 1);
                    if matches!(self.next, Next::Middle) && less(&a[m], &a[l])? {
                        a.swap(m, l);
                    } else {
                        self.next = Next::Last;
                        if less(&a[u], &a[m])? {
                            a.swap(m, u);
                        }
                    }
                    self.next = Next::Range;
                    if u - l > 2 {
                        a.swap(m, u - 1);
                        (self.i, self.j) = (l + 1, u - 1);
                        self.next = Next::Up;
                    }
                }
                Next::Up => {
                    let (mut i, p) = (self.i, u - 1);
                    loop {
                        match less(&a[i], &a[p]) {
                            Ok(false) => break,
                            Ok(true) if i >= u => return Err(invalid()),
                            Ok(true) => i += 1,
                            Err(e) => {
                                self.i = i;
                                return Err(e);
                            }
                        }
                    }
                    self.i = i;
                    self.j -= 1;
                    self.next = Next::Down;
                }
                Next::Down => {
                    let (i, mut j, p) = (self.i, self.j, u - 1);
                    loop {
                        match less(&a[p], &a[j]) {
                            Ok(false) => break,
                            Ok(true) if j <= l => return Err(invalid()),
                            Ok(true) => j -= 1,
                            Err(e) => {
                                self.j = j;
                                return Err(e);
                            }
                        }
                    }
                    self.j = j;
                    if j >= i {
                        a.swap(i, j);
                        self.i = i + 1;
                        self.next = Next::Up;
                        continue;
                    }
                    a.swap(p, i);
                    let limit = (limit >> 1) + (limit >> 2);
                    // The shorter side first.
                    let (before, after) = ((l, i - 1, limit), (i + 1, u, limit));
                    let (first, second) = if i - l < u - i { (before, after) } else { (after, before) };
                    if first.0 < first.1 {
                        self.ranges.push(second);
                        self.enter(first);
                    } else if second.0 < second.1 {
                        self.enter(second);
                    } else {
                        self.next = Next::Range;
                    }
                }
                Next::Heap => {
                    if self.sift.count != 0 {
                        self.sift.run(a, l, &mut less)?;
                    }
                    if self.i > 0 {
                        self.i -= 1;
                        self.sift = Sift { count: u - l + 1, root: self.i, greatest: None };
                    } else if self.j > 1 {
                        self.j -= 1;
                        a.swap(l, l + self.j);
                        self.sift = Sift { count: self.j, root: 0, greatest: None };
                    } else {
                        self.next = Next::Range;
                    }
                }
            }
        }
    }
}

/// `table.sort` of the elements that were in the table.
pub(crate) struct Sorting {
    t: Gc<Obj>,
    a: Vec<Value>,
    pred: Pred,
    sorter: Sorter,
}

keeps! {
    Sorting { t, a, pred, sorter }
    Sorter { ranges, range, next, i, j, sift }
    Sift { count, root, greatest }
}

impl Keep for Pred {
    fn kept<'a>(&'a self, kept: &mut Kept<'a>) {
        if let Pred::Func(f) = self {
            f.kept(kept);
        }
    }

    fn save(&self, to: &mut Saver<'_>, w: &mut Writer) -> Result<(), String> {
        let f = match self {
            Pred::Lt => &Value::Nil,
            Pred::Func(f) => f,
        };
        to.value(w, f);
        Ok(())
    }

    fn load(from: &mut Loader<'_>, r: &mut Reader<'_>) -> Result<Self, String> {
        Ok(match from.value(r)? {
            Value::Nil => Pred::Lt,
            f => Pred::Func(f),
        })
    }
}

impl Keep for Next {
    fn kept<'a>(&'a self, _: &mut Kept<'a>) {}

    fn save(&self, _: &mut Saver<'_>, w: &mut Writer) -> Result<(), String> {
        w.usize(NEXT.iter().position(|next| next == self).expect("one of all"));
        Ok(())
    }

    fn load(_: &mut Loader<'_>, r: &mut Reader<'_>) -> Result<Self, String> {
        NEXT.get(r.usize()?).copied().ok_or_else(|| "an unknown step of a sort".into())
    }
}

impl Steps for Sorting {
    const NAME: &'static str = "sort";

    fn go(&mut self, rt: &mut Runtime, mut given: Given) -> LResult<Vec<Value>> {
        let given = &mut given;
        let bytes = self.a.capacity() * size_of::<Value>();
        rt.make_room(bytes)?;
        let _working = rt.working(bytes);
        match &self.pred {
            Pred::Lt => self.sorter.run(&mut self.a, |x, y| {
                rt.step_test(given, |rt| ops::lt(rt, x, y)).map_err(LuauError::unpositioned)
            })?,
            Pred::Func(f) => self.sorter.run(&mut self.a, |x, y| {
                rt.step_test(given, |rt| Ok(rt.call_first(f, &[x.clone(), y.clone()])?.truthy()))
            })?,
        }
        sorted(&self.t, std::mem::take(&mut self.a))?;
        Ok(Vec::new())
    }
}

/// Put the elements `a` of `t` back in their new order.
fn sorted(t: &Gc<Obj>, a: Vec<Value>) -> LResult<()> {
    if len(t) != a.len() as i64 {
        return Err(LuauError::rt("table modified during sorting"));
    }
    let mut t = table_mut(t);
    for (i, v) in (1..).zip(a) {
        t.set_int(i, v);
    }
    Ok(())
}

/// `table.foreachi` at element `i`.
pub(crate) struct Foreachi {
    t: Gc<Obj>,
    f: Value,
    i: i64,
    n: i64,
}

keeps! { Foreachi { t, f, i, n } }

impl Steps for Foreachi {
    const NAME: &'static str = "foreachi";

    fn go(&mut self, rt: &mut Runtime, mut given: Given) -> LResult<Vec<Value>> {
        while self.i <= self.n {
            let r = rt.step(&mut given, |rt| rt.call_first(&self.f, &[Value::Num(self.i as f64), geti(&self.t, self.i)]))?;
            if !r.is_nil() {
                return Ok(vec![r]);
            }
            self.i += 1;
        }
        Ok(Vec::new())
    }
}

/// `table.foreach` after key `k`, or in the call with it.
pub(crate) struct Foreach {
    t: Gc<Obj>,
    f: Value,
    k: Value,
}

keeps! { Foreach { t, f, k } }

impl Steps for Foreach {
    const NAME: &'static str = "foreach";

    fn go(&mut self, rt: &mut Runtime, mut given: Given) -> LResult<Vec<Value>> {
        loop {
            let mut v = Value::Nil;
            if given.is_none() {
                let next = table(&self.t).next(&self.k).map_err(|()| LuauError::core("invalid key to 'next'"))?;
                let Some(next) = next else { return Ok(Vec::new()) };
                (self.k, v) = next;
            }
            let r = rt.step(&mut given, |rt| rt.call_first(&self.f, &[self.k.clone(), v]))?;
            if !r.is_nil() {
                return Ok(vec![r]);
            }
        }
    }
}

/// `table.find` of a `needle` with an `__eq`, at element `i`.
pub(crate) struct Finding {
    t: Gc<Obj>,
    needle: Value,
    from: i64,
    i: i64,
}

keeps! { Finding { t, needle, from, i } }

impl Steps for Finding {
    const NAME: &'static str = "find";

    fn go(&mut self, rt: &mut Runtime, mut given: Given) -> LResult<Vec<Value>> {
        loop {
            let e = geti(&self.t, self.i);
            let ends = e.is_nil() && given.is_none();
            if ends || rt.step_test(&mut given, |rt| ops::eq(rt, &self.needle, &e))? {
                work::values((self.i - self.from) as usize);
                return Ok(vec![if ends { Value::Nil } else { Value::Num(self.i as f64) }]);
            }
            self.i += 1;
        }
    }
}

fn protected(t: &Gc<Obj>) -> bool {
    table(t)
        .meta
        .as_ref()
        .is_some_and(|m| !table(m).get_str(b"__metatable").is_nil())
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

    #[op(coerce, hint(luau(steps)))]
    pub fn foreachi(rt: &mut LuauCtx, t: TableArg, f: FuncArg) -> LResult<Multi> {
        let n = len(&t.0);
        rt.run_steps(Foreachi { t: t.0, f: f.0, i: 1, n }).map(Multi)
    }

    #[op(coerce, hint(luau(steps)))]
    pub fn foreach(rt: &mut LuauCtx, t: TableArg, f: FuncArg) -> LResult<Multi> {
        rt.run_steps(Foreach { t: t.0, f: f.0, k: Value::Nil }).map(Multi)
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
        if let [v] = args {
            let mut t = table_mut(&t.0);
            if t.readonly {
                return Err(readonly_error());
            }
            return t.append(v.clone()).map_err(|e| e.error().unpositioned());
        }
        let n = len(&t.0);
        let (pos, v) = match args {
            [p, v] => {
                let pos = ops::to_number(p).ok_or_else(|| {
                    LuauError::rt(format!(
                        "invalid argument #2 to 'insert' (number expected, got {})",
                        p.type_name()
                    ))
                })? as i32 as i64;
                if 1 <= pos && pos <= n {
                    move_elements(&t.0, &t.0, pos, n, pos + 1)?;
                }
                (pos, v.clone())
            }
            _ => return Err(LuauError::rt("wrong number of arguments to 'insert'")),
        };
        seti(&t.0, pos, v)
    }

    #[op(coerce)]
    pub fn remove(t: TableArg, pos: Option<i32>) -> LResult<Maybe<Value>> {
        let n = len(&t.0);
        let pos = pos.map_or(n, |p| p as i64);
        if !(1 <= pos && pos <= n) {
            return Ok(Maybe(None));
        }
        let v = geti(&t.0, pos);
        move_elements(&t.0, &t.0, pos + 1, n, pos)?;
        seti(&t.0, n, Value::Nil)?;
        Ok(Maybe(Some(v)))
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
                return Err(LuauError::core("table overflow"));
            }
            move_elements(&a1.0, &dst, f, e, t)?;
        }
        Ok(Value::Table(dst))
    }

    #[op(coerce, leaf, hint(luau(string_second_first)))]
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
        let from = i;
        let mut out = Vec::new();
        while i < last {
            add_field(rt, &mut out, &t.0, i)?;
            rt.append(&mut out, sep)?;
            i += 1;
        }
        if i == last {
            add_field(rt, &mut out, &t.0, i)?;
        }
        work::values((i - from).max(0) as usize);
        rt.text(&out)
    }

    #[op(coerce)]
    pub fn pack(#[varargs] args: &[Value]) -> Value {
        let mut t = Table::from_array(args.to_vec());
        work::values(args.len());
        t.set_str("n", Value::Num(args.len() as f64));
        new_table(t)
    }

    #[op(coerce, leaf)]
    pub fn unpack(rt: &mut LuauCtx, t: TableArg, i: Option<i32>, j: Option<i32>) -> LResult<Stacked> {
        unpack_range(rt, &t.0, i, j)
    }

    #[op(coerce, leaf, hint(luau(steps)))]
    pub fn sort(rt: &mut LuauCtx, t: TableArg, comp: Option<Value>) -> LResult<()> {
        let n = len(&t.0);
        if table(&t.0).readonly {
            return Err(readonly_error());
        }
        if comp.is_some() {
            rt.runs_script()?;
        }
        let pred = Pred::of(comp)?;
        if n <= 0 {
            return Ok(());
        }
        let mut a: Vec<Value> = (1..=n).map(|i| geti(&t.0, i)).collect();
        let plain = matches!(pred, Pred::Lt);
        let numbers = a.iter().map(|v| if let (true, Value::Num(n)) = (plain, v) { Some(*n) } else { None });
        let numbers = numbers.collect::<Option<Vec<f64>>>();
        let texts = plain && a.iter().all(|v| matches!(v, Value::Str(_)));
        if numbers.is_none() && !texts {
            rt.runs_script()?;
        }
        work::values(a.len());
        if plain {
            work::sort(a.len());
        }
        if let Some(mut numbers) = numbers {
            // Without these there is only one order.
            if numbers.iter().any(|n| n.is_nan() || n.to_bits() == (-0.0f64).to_bits()) {
                Sorter::new(numbers.len()).run(&mut numbers, |x, y| Ok(x < y))?;
            } else {
                numbers.sort_unstable_by(f64::total_cmp);
            }
            return sorted(&t.0, numbers.into_iter().map(Value::Num).collect());
        }
        if texts {
            a.sort_unstable_by(|x, y| match (x, y) {
                (Value::Str(x), Value::Str(y)) => x.as_bytes().cmp(y.as_bytes()),
                _ => unreachable!("only texts"),
            });
            return sorted(&t.0, a);
        }
        rt.run_steps(Sorting { t: t.0, sorter: Sorter::new(a.len()), a, pred }).map(|_| ())
    }

    #[op(coerce, leaf)]
    pub fn create(rt: &mut LuauCtx, size: i32, v: Option<Value>) -> LResult<Value> {
        if size < 0 {
            return Err(LuauError::rt("invalid argument #1 to 'create' (size out of range)"));
        }
        rt.check_alloc((size as usize).saturating_mul(std::mem::size_of::<Value>()))?;
        let table = rt.script_table(size as usize, 0, &v.unwrap_or(Value::Nil))?;
        rt.gc_check();
        Ok(table)
    }

    #[op(coerce, leaf, hint(luau(steps)))]
    pub fn find(rt: &mut LuauCtx, t: TableArg, needle: AnyArg, init: Option<i32>) -> LResult<Value> {
        let init = init.unwrap_or(1) as i64;
        if init < 1 {
            return Err(LuauError::rt("invalid argument #3 to 'find' (index out of range)"));
        }
        let needle = needle.0;
        let plain = needle.as_obj().is_none() || ops::get_tm(rt, &needle, crate::table::Tm::Eq).is_nil();
        if !plain {
            let found = rt.run_steps(Finding { t: t.0, needle, from: init, i: init })?;
            return Ok(found.into_iter().next().unwrap_or_default());
        }
        let mut i = init;
        let found = loop {
            let e = geti(&t.0, i);
            if e.is_nil() {
                break Value::Nil;
            }
            if needle.raw_eq(&e) {
                break Value::Num(i as f64);
            }
            i += 1;
        };
        work::values((i - init) as usize);
        Ok(found)
    }

    #[op(coerce)]
    pub fn clear(t: TableArg) -> LResult<()> {
        let mut tb = table_mut(&t.0);
        if tb.readonly {
            return Err(readonly_error());
        }
        work::bytes(tb.bytes());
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
