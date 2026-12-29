//! Natives that call functions of the script in which it may be paused.
//!
//! The dispatch loop cannot keep the Rust frames of a native while the script is paused. Such a native
//! holds where it is in a value of its own ([`Steps`]) and makes its calls through [`Runtime::step`]. When
//! the script has to stop in one, the native gets an error that it passes on, and [`Runtime::keep`] stores
//! what it goes on with. Once the function has returned, [`Steps::go`] runs again and finds what it gave
//! where it made the call. Nothing of this costs anything while the script is not paused.

use std::mem::replace;

use lumen_vm::bytecode::Thread;
use lumen_vm::footprint;
use lumen_vm::string::ByteStr;

use crate::error::LResult;
use crate::obj::{alloc, Obj, ObjKind};
use crate::ops;
use crate::runtime::{Runtime, Within};
use crate::value::Value;
use lumen_vm::heap::Gc;

/// What the function that a native called last gave, if the native goes on after it.
pub(crate) type Given = Option<Vec<Value>>;

/// What something keeps, for the garbage collector and the memory limit.
#[derive(Default)]
pub(crate) struct Kept<'a> {
    pub objects: Vec<&'a Gc<Obj>>,
    pub values: Vec<&'a [Value]>,
    pub texts: Vec<&'a ByteStr>,
    /// The bytes of its lists.
    pub bytes: usize,
}

impl<'a> Kept<'a> {
    pub fn each_value(&self) -> impl Iterator<Item = &'a Value> + '_ {
        self.values.iter().copied().flatten()
    }
}

/// Something that a native keeps while the script is paused in it.
pub(crate) trait Keep {
    /// Add everything that this keeps to `kept`, each handle once: one that is missing is never collected, and one
    /// that is there twice is collected while it is in use.
    fn kept<'a>(&'a self, kept: &mut Kept<'a>);
}

macro_rules! keeps_nothing {
    ($($of:ty)*) => { $(impl Keep for $of {
        fn kept<'a>(&'a self, _: &mut Kept<'a>) {}
    })* };
}

keeps_nothing! { () bool i32 f64 }

impl Keep for Gc<Obj> {
    fn kept<'a>(&'a self, kept: &mut Kept<'a>) {
        kept.objects.push(self);
    }
}

impl Keep for Value {
    fn kept<'a>(&'a self, kept: &mut Kept<'a>) {
        kept.values.push(std::slice::from_ref(self));
    }
}

impl Keep for ByteStr {
    fn kept<'a>(&'a self, kept: &mut Kept<'a>) {
        kept.texts.push(self);
    }
}

impl Keep for Vec<Value> {
    fn kept<'a>(&'a self, kept: &mut Kept<'a>) {
        kept.bytes += self.capacity() * size_of::<Value>();
        kept.values.push(self);
    }
}

impl Keep for Vec<u8> {
    fn kept<'a>(&'a self, kept: &mut Kept<'a>) {
        kept.bytes += self.capacity();
    }
}

impl Keep for String {
    fn kept<'a>(&'a self, kept: &mut Kept<'a>) {
        kept.bytes += self.capacity();
    }
}

impl Keep for Vec<(usize, ByteStr)> {
    fn kept<'a>(&'a self, kept: &mut Kept<'a>) {
        kept.bytes += self.capacity() * size_of::<(usize, ByteStr)>();
        kept.texts.extend(self.iter().map(|(_, text)| text));
    }
}

impl<K: Keep> Keep for Option<K> {
    fn kept<'a>(&'a self, kept: &mut Kept<'a>) {
        self.iter().for_each(|k| k.kept(kept));
    }
}

impl<A: Keep, B: Keep> Keep for (A, B) {
    fn kept<'a>(&'a self, kept: &mut Kept<'a>) {
        self.0.kept(kept);
        self.1.kept(kept);
    }
}

impl<A: Keep, B: Keep, C: Keep> Keep for (A, B, C) {
    fn kept<'a>(&'a self, kept: &mut Kept<'a>) {
        self.0.kept(kept);
        self.1.kept(kept);
        self.2.kept(kept);
    }
}

/// A native that can go on after a call.
pub(crate) trait Steps: Keep {
    /// Go on to the end: the results. `given` is for the first [`Runtime::step`], which must be the one that
    /// was given up, with nothing done twice that can be noticed.
    fn go(&mut self, rt: &mut Runtime, given: Given) -> LResult<Vec<Value>>;
}

/// What a native does last, with what it kept and what the function gave. It captures nothing, which the garbage
/// collector would not see.
type Then<K> = fn(&mut Runtime, K, Vec<Value>) -> LResult<Vec<Value>>;

/// A native that only has `then` left to do.
pub(crate) fn rest<K: Keep + 'static>(kept: K, then: Then<K>) -> impl Steps + 'static {
    Rest { kept: Some(kept), then }
}

struct Rest<K> {
    kept: Option<K>,
    then: Then<K>,
}

impl<K: Keep> Keep for Rest<K> {
    fn kept<'a>(&'a self, kept: &mut Kept<'a>) {
        self.kept.kept(kept);
    }
}

impl<K: Keep> Steps for Rest<K> {
    fn go(&mut self, rt: &mut Runtime, given: Given) -> LResult<Vec<Value>> {
        let kept = self.kept.take().expect("a native goes on once");
        (self.then)(rt, kept, given.unwrap_or_default())
    }
}

/// A native given up in a call, in the slot of the function it is.
pub struct Unfinished {
    native: Option<Gc<Obj>>,
    steps: Option<Box<dyn Steps>>,
}

impl Unfinished {
    pub(crate) fn kept(&self) -> Kept<'_> {
        let mut kept = Kept::default();
        self.native.kept(&mut kept);
        if let Some(steps) = &self.steps {
            kept.bytes += size_of_val(&**steps);
            steps.kept(&mut kept);
        }
        kept
    }

    pub(crate) fn clear(&mut self) {
        (self.native, self.steps) = (None, None);
    }
}

fn first(values: Vec<Value>) -> Value {
    values.into_iter().next().unwrap_or_default()
}

impl Runtime {
    /// A native that the script called starts, which can go on after a call if `steps`: what ran before it.
    #[inline(always)]
    pub(crate) fn in_native(&mut self, steps: bool) -> Within {
        // Where another native is in the way there is no instruction to go on at.
        let steps = steps && !self.in_nested_native();
        replace(&mut self.within, if steps { Within::Steps } else { Within::Native })
    }

    /// Do `run` in a native, in which nothing is left to do after the function that it calls last. When the
    /// script was paused in there, `kept` makes what `run` gives of what that function returned.
    #[inline]
    pub(crate) fn step_as<T>(
        &mut self,
        given: &mut Given,
        kept: impl FnOnce(Vec<Value>) -> T,
        run: impl FnOnce(&mut Runtime) -> LResult<T>,
    ) -> LResult<T> {
        if let Some(values) = given.take() {
            return Ok(kept(values));
        }
        if self.within != Within::Steps {
            return run(self);
        }
        let within = replace(&mut self.within, Within::Step);
        let r = run(self);
        self.within = within;
        r
    }

    /// [`Runtime::step_as`] for all that a function returned.
    pub(crate) fn step_all(&mut self, given: &mut Given, run: impl FnOnce(&mut Runtime) -> LResult<Vec<Value>>) -> LResult<Vec<Value>> {
        self.step_as(given, |values| values, run)
    }

    /// [`Runtime::step_as`] for only the first value.
    #[inline]
    pub(crate) fn step(&mut self, given: &mut Given, run: impl FnOnce(&mut Runtime) -> LResult<Value>) -> LResult<Value> {
        self.step_as(given, first, run)
    }

    /// [`Runtime::step_as`] for whether the first value counts as true.
    #[inline]
    pub(crate) fn step_test(&mut self, given: &mut Given, run: impl FnOnce(&mut Runtime) -> LResult<bool>) -> LResult<bool> {
        self.step_as(given, |values| first(values).truthy(), run)
    }

    /// The result `r` of a native, which goes on with `steps` if it had to give up.
    #[inline]
    pub(crate) fn keep<T, S: Steps + 'static>(&mut self, r: LResult<T>, steps: impl FnOnce() -> S) -> LResult<T> {
        if r.is_err() && self.thread().suspending() {
            self.unfinished = Some(Box::new(steps()));
        }
        r
    }

    /// Run a native to its end.
    pub(crate) fn run_steps(&mut self, mut steps: impl Steps + 'static) -> LResult<Vec<Value>> {
        let r = steps.go(self, None);
        self.keep(r, || steps)
    }

    /// Call `f` in a native that then does `then` with `kept` and what it returned.
    pub(crate) fn call_then<K: Keep + 'static>(
        &mut self,
        f: &Value,
        args: &[Value],
        kept: K,
        then: Then<K>,
    ) -> LResult<Vec<Value>> {
        match self.step_all(&mut None, |rt| rt.call(f, args)) {
            Ok(values) => then(self, kept, values),
            r => self.keep(r, || rest(kept, then)),
        }
    }

    /// The text that `f`, the `__tostring` of `v`, makes, for a native that only gives this text.
    pub(crate) fn text_by(&mut self, f: &Value, v: &Value) -> LResult<ByteStr> {
        match self.step(&mut None, |rt| rt.call_first(f, std::slice::from_ref(v))) {
            Ok(made) => ops::made_text(self, made),
            Err(e) => self.keep(Err(e), || {
                rest((), |rt, (), made| ops::made_text(rt, first(made)).map(|text| vec![Value::Str(text)]))
            }),
        }
    }

    /// The running native, `native`, had to give up: what it goes on with, on `th`.
    #[cold]
    pub(crate) fn give_up(&mut self, th: &mut Thread<Runtime>, native: Option<Gc<Obj>>) {
        let steps = self.unfinished.take();
        debug_assert!(steps.is_some(), "a native that cannot go on");
        let unfinished = Unfinished { native, steps };
        footprint::count_kept(footprint::block(unfinished.kept().bytes));
        th.native_left(Value::Userdata(alloc(ObjKind::Unfinished(Box::new(unfinished)))));
    }

    /// Go on with the native that left `state`, whose function gave `given`.
    pub(crate) fn go_on(&mut self, state: &Value, given: Vec<Value>) -> (Option<Gc<Obj>>, LResult<Vec<Value>>) {
        let Value::Userdata(g) = state else { unreachable!("a native that was given up") };
        let mut unfinished = {
            let mut object = g.borrow_mut();
            let ObjKind::Unfinished(state) = &mut object.kind else { unreachable!("a native that was given up") };
            Unfinished { native: state.native.take(), steps: state.steps.take() }
        };
        let mut steps = unfinished.steps.take().expect("a native goes on once");
        let prev = replace(&mut self.callee, unfinished.native.clone());
        let within = self.in_native(true);
        let r = steps.go(self, Some(given));
        if r.is_err() && self.thread().suspending() && self.unfinished.is_none() {
            self.unfinished = Some(steps);
        }
        self.within = within;
        self.callee = prev;
        (unfinished.native, r)
    }
}

/// The texts of the values a native was given, for one that starts over when it was given up: those that a
/// `__tostring` made are kept.
#[derive(Default)]
pub(crate) struct Texts {
    /// The first one, and the others.
    one: Option<(usize, ByteStr)>,
    more: Vec<(usize, ByteStr)>,
    /// Behind the last value whose `__tostring` was called.
    asked: usize,
    given: Given,
}

impl Keep for Texts {
    fn kept<'a>(&'a self, kept: &mut Kept<'a>) {
        if let Some((_, text)) = &self.one {
            text.kept(kept);
        }
        self.more.kept(kept);
        self.given.kept(kept);
    }
}

impl Texts {
    /// The text of `v`, argument `i`, for a native that keeps `bytes` of its own. It asks for them in order.
    pub(crate) fn of(&mut self, rt: &mut Runtime, i: usize, v: &Value, bytes: usize) -> LResult<ByteStr> {
        // Of those before the last one asked, some had no `__tostring` then, whatever functions did to them since.
        if i + 1 < self.asked || i < self.asked && self.given.is_none() {
            let made = self.one.iter().chain(&self.more).find(|(at, _)| *at == i);
            return Ok(made.map_or_else(|| ops::plain_text(rt, v), |(_, text)| text.clone()));
        }
        let f = if self.given.is_some() { Value::Nil } else { ops::text_metamethod(rt, v) };
        if self.given.is_none() && f.is_nil() {
            return Ok(ops::plain_text(rt, v));
        }
        self.asked = i + 1;
        let texts: usize = self.one.iter().chain(&self.more).map(|(_, text)| text.len()).sum();
        let _working = rt.working(bytes + texts);
        let made = rt.step(&mut self.given, |rt| rt.call_first(&f, std::slice::from_ref(v)))?;
        let text = ops::made_text(rt, made)?;
        match &mut self.one {
            one @ None => *one = Some((i, text.clone())),
            Some(_) => self.more.push((i, text.clone())),
        }
        Ok(text)
    }

    /// Do `run` with `kept` and these texts when the native goes on. It must have done nothing that can be noticed.
    pub(crate) fn again<K: Keep + 'static>(self, kept: K, run: Run<K>) -> impl Steps + 'static {
        Again { texts: self, kept, run }
    }
}

/// See [`Texts::again`]. It captures nothing, as [`Then`].
type Run<K> = fn(&mut Runtime, &K, &mut Texts) -> LResult<Vec<Value>>;

/// A native that starts over with the texts it already has.
struct Again<K> {
    texts: Texts,
    kept: K,
    run: Run<K>,
}

impl<K: Keep> Keep for Again<K> {
    fn kept<'a>(&'a self, kept: &mut Kept<'a>) {
        self.texts.kept(kept);
        self.kept.kept(kept);
    }
}

impl<K: Keep> Steps for Again<K> {
    fn go(&mut self, rt: &mut Runtime, given: Given) -> LResult<Vec<Value>> {
        self.texts.given = given;
        (self.run)(rt, &self.kept, &mut self.texts)
    }
}
