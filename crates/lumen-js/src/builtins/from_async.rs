//! `Array.fromAsync(source, mapFn?, thisArg?)`: an array of the values of an async or sync iterable or
//! an array-like, each awaited. Written as the steps between its awaits, so it needs no stack of its own.
use super::{ab, arg, cdp_or_throw, set_length_throw, to_object_arg, well_known_key};
use crate::coroutine::{Coroutine, Resume, Steps, Suspend};
use crate::interpreter::Interp;
use crate::value::Value;

enum From {
    Iterator { iterator: Value, next: Value, is_async: bool },
    Items { object: Value, count: u64 },
}

/// What the next step starts with.
enum Awaits {
    Start,
    /// The answer of an async iterator.
    Answer,
    Element,
    Mapped,
    /// The end of an async iterator that is closed for this error.
    Closed(Value),
}

pub(crate) struct FromAsync {
    constructor: Option<Value>,
    source: Value,
    map: Option<Value>,
    this_arg: Value,
    from: From,
    out: Value,
    at: u64,
    awaits: Awaits,
}

pub(super) fn array_from_async(i: &mut Interp, this: Value, a: &[Value]) -> Result<Value, Value> {
    let promise = i.new_promise();
    let work = FromAsync {
        constructor: Some(this).filter(|c| i.value_is_constructor(c)),
        source: arg(a, 0),
        map: Some(arg(a, 1)).filter(|f| !matches!(f, Value::Undefined)),
        this_arg: arg(a, 2),
        from: From::Items { object: Value::Undefined, count: 0 },
        out: Value::Undefined,
        at: 0,
        awaits: Awaits::Start,
    };
    i.park_async_coro(&promise, Coroutine::steps(work));
    i.drive_async(promise.clone(), Resume::Next(Value::Undefined));
    Ok(promise)
}

impl Steps for FromAsync {
    fn step(&mut self, i: &mut Interp, signal: Resume) -> Suspend {
        let settled = match signal {
            Resume::Next(v) | Resume::Return(v) => Ok(v),
            Resume::Throw(e) => Err(e),
        };
        let next = match (std::mem::replace(&mut self.awaits, Awaits::Start), settled) {
            (Awaits::Start, _) => self.open(i).and_then(|()| self.advance(i)),
            (Awaits::Closed(e), _) | (Awaits::Answer, Err(e)) => Err(e),
            (Awaits::Answer, Ok(answer)) => self.read(i, answer),
            (Awaits::Element, Ok(v)) => self.map(i, v),
            (Awaits::Mapped, Ok(v)) => self.store(i, v),
            (Awaits::Element | Awaits::Mapped, Err(e)) => self.fail(i, e),
        };
        next.unwrap_or_else(Suspend::Throw)
    }

    #[cfg(all(feature = "compiler", feature = "embed"))]
    fn save(&self, s: &mut crate::saved::Saver<'_>, w: &mut crate::saved::Writer) -> Result<(), String> {
        let (state, error) = match &self.awaits {
            Awaits::Start => (0, None),
            Awaits::Answer => (1, None),
            Awaits::Element => (2, None),
            Awaits::Mapped => (3, None),
            Awaits::Closed(error) => (4, Some(error)),
        };
        w.u8(state);
        for v in [error, self.constructor.as_ref(), self.map.as_ref()] {
            s.some_value(w, v);
        }
        for v in [&self.source, &self.this_arg, &self.out] {
            s.value(w, v);
        }
        w.uv(self.at);
        w.bool(matches!(self.from, From::Items { .. }));
        match &self.from {
            From::Iterator { iterator, next, is_async } => {
                s.value(w, iterator);
                s.value(w, next);
                w.bool(*is_async);
            }
            From::Items { object, count } => {
                s.value(w, object);
                w.uv(*count);
            }
        }
        Ok(())
    }
}

impl FromAsync {
    #[cfg(all(feature = "compiler", feature = "embed"))]
    pub(crate) fn load(l: &mut crate::saved::Loader<'_>, r: &mut crate::saved::Reader<'_>) -> Result<FromAsync, String> {
        let (state, error) = (r.u8()?, l.some_value(r)?);
        let awaits = match (state, error) {
            (0, None) => Awaits::Start,
            (1, None) => Awaits::Answer,
            (2, None) => Awaits::Element,
            (3, None) => Awaits::Mapped,
            (4, Some(error)) => Awaits::Closed(error),
            _ => return Err("a wait of an unknown kind".into()),
        };
        let (constructor, map) = (l.some_value(r)?, l.some_value(r)?);
        let (source, this_arg, out) = (l.value(r)?, l.value(r)?, l.value(r)?);
        let at = r.uv()?;
        let from = match r.bool()? {
            false => From::Iterator { iterator: l.value(r)?, next: l.value(r)?, is_async: r.bool()? },
            true => From::Items { object: l.value(r)?, count: r.uv()? },
        };
        Ok(FromAsync { constructor, source, map, this_arg, from, out, at, awaits })
    }

    fn wait(&mut self, awaits: Awaits, on: Value) -> Result<Suspend, Value> {
        self.awaits = awaits;
        Ok(Suspend::Await(on))
    }

    fn open(&mut self, i: &mut Interp) -> Result<(), Value> {
        if self.map.as_ref().is_some_and(|f| !f.is_callable()) {
            return Err(i.make_error("TypeError", "Array.fromAsync: mapFn is not callable"));
        }
        let mut method = None;
        for (symbol, is_async) in [("asyncIterator", true), ("iterator", false)] {
            let key = well_known_key(i, symbol).filter(|_| !matches!(self.source, Value::Undefined | Value::Null));
            let Some(key) = key else { continue };
            let found = ab(i.get_member(&self.source, &key))?;
            if matches!(found, Value::Undefined | Value::Null) {
                continue;
            }
            if !found.is_callable() {
                return Err(i.make_error("TypeError", "iterator method is not callable"));
            }
            method = Some((found, is_async));
            break;
        }
        if let Some((method, is_async)) = method {
            self.out = match self.constructor.clone() {
                Some(c) => ab(i.construct(c, &[]))?,
                None => i.make_array(Vec::new()),
            };
            let iterator = ab(i.call(method, self.source.clone(), &[]))?;
            let next = ab(i.get_member(&iterator, "next"))?;
            self.from = From::Iterator { iterator, next, is_async };
            return Ok(());
        }
        // ToObject wraps a primitive, which has no `length`; null and undefined throw.
        let object = to_object_arg(i, self.source.clone(), "Array.fromAsync")?;
        let count = ab(i.to_length(&object))?;
        self.out = match self.constructor.clone() {
            Some(c) => ab(i.construct(c, &[Value::Num(count as f64)]))?,
            None if count > u64::from(u32::MAX) => return Err(i.make_error("RangeError", "Invalid array length")),
            None => i.make_array(Vec::new()),
        };
        self.from = From::Items { object: Value::Obj(object), count };
        Ok(())
    }

    /// Ask for the next value. A failure here is the end of the iterator, which is not closed.
    fn advance(&mut self, i: &mut Interp) -> Result<Suspend, Value> {
        match &self.from {
            From::Iterator { iterator, next, is_async } => {
                let is_async = *is_async;
                let answer = ab(i.call(next.clone(), iterator.clone(), &[]))?;
                if is_async { self.wait(Awaits::Answer, answer) } else { self.read(i, answer) }
            }
            From::Items { count, .. } if self.at >= *count => self.finish(i),
            From::Items { object, .. } => {
                let element = ab(i.get_member(object, &self.at.to_string()))?;
                self.wait(Awaits::Element, element)
            }
        }
    }

    fn read(&mut self, i: &mut Interp, answer: Value) -> Result<Suspend, Value> {
        if !matches!(answer, Value::Obj(_)) {
            return Err(i.make_error("TypeError", "iterator result is not an object"));
        }
        let done = ab(i.get_member(&answer, "done"))?;
        if i.to_boolean(&done) {
            return self.finish(i);
        }
        let value = ab(i.get_member(&answer, "value"))?;
        match self.from {
            From::Iterator { is_async: true, .. } => self.map(i, value),
            _ => self.wait(Awaits::Element, value),
        }
    }

    fn map(&mut self, i: &mut Interp, value: Value) -> Result<Suspend, Value> {
        let Some(map) = self.map.clone() else { return self.store(i, value) };
        match ab(i.call(map, self.this_arg.clone(), &[value, Value::Num(self.at as f64)])) {
            Ok(mapped) => self.wait(Awaits::Mapped, mapped),
            Err(e) => self.fail(i, e),
        }
    }

    fn store(&mut self, i: &mut Interp, value: Value) -> Result<Suspend, Value> {
        if let Err(e) = cdp_or_throw(i, &self.out, &self.at.to_string(), value) {
            return self.fail(i, e);
        }
        self.at += 1;
        self.advance(i)
    }

    /// Close the iterator for `error`, which replaces whatever goes wrong meanwhile.
    fn fail(&mut self, i: &mut Interp, error: Value) -> Result<Suspend, Value> {
        let From::Iterator { iterator, is_async, .. } = &self.from else { return Err(error) };
        let iterator = iterator.clone();
        if !*is_async {
            i.iterator_close(&iterator);
            return Err(error);
        }
        match i.get_member(&iterator, "return") {
            Ok(close) if close.is_callable() => match i.call(close, iterator, &[]) {
                Ok(closing) => self.wait(Awaits::Closed(error), closing),
                Err(_) => Err(error),
            },
            _ => Err(error),
        }
    }

    fn finish(&mut self, i: &mut Interp) -> Result<Suspend, Value> {
        set_length_throw(i, &self.out, self.at as f64)?;
        Ok(Suspend::Done(self.out.clone()))
    }
}
