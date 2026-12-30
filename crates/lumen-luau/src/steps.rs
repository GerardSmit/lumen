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
use crate::saved::{Loader, Reader, Saver, Writer};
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
pub(crate) trait Keep: Sized {
    /// Add everything that this keeps to `kept`, each handle once: one that is missing is never collected, and one
    /// that is there twice is collected while it is in use.
    fn kept<'a>(&'a self, kept: &mut Kept<'a>);

    /// [`Keep::kept`] of all in `list`.
    fn list_kept<'a>(list: &'a [Self], kept: &mut Kept<'a>) {
        list.iter().for_each(|k| k.kept(kept));
    }

    /// Write this for [`Keep::load`].
    fn save(&self, to: &mut Saver<'_>, w: &mut Writer) -> Result<(), String>;
    fn load(from: &mut Loader<'_>, r: &mut Reader<'_>) -> Result<Self, String>;
}

macro_rules! keeps_nothing {
    ($($of:ty { $w:ident, $v:ident => $save:expr; $r:ident => $load:expr })*) => { $(impl Keep for $of {
        fn kept<'a>(&'a self, _: &mut Kept<'a>) {}
        fn save(&self, _: &mut Saver<'_>, $w: &mut Writer) -> Result<(), String> {
            let $v = self;
            $save;
            Ok(())
        }
        fn load(_: &mut Loader<'_>, $r: &mut Reader<'_>) -> Result<Self, String> {
            Ok($load)
        }
    })* };
}

keeps_nothing! {
    () { _w, _v => (); _r => () }
    bool { w, v => w.bool(*v); r => r.bool()? }
    f64 { w, v => w.f64(*v); r => r.f64()? }
    i32 { w, v => w.iv((*v).into()); r => r.iv()?.try_into().map_err(|_| "a number out of range")? }
    i64 { w, v => w.iv(*v); r => r.iv()? }
    u32 { w, v => w.uv((*v).into()); r => r.u32()? }
    usize { w, v => w.usize(*v); r => r.usize()? }
}

/// [`Keep`] for a struct that keeps what is in its fields.
macro_rules! keeps {
    ($($of:ty { $($field:ident),* })*) => { $(impl $crate::steps::Keep for $of {
        fn kept<'a>(&'a self, kept: &mut $crate::steps::Kept<'a>) {
            $($crate::steps::Keep::kept(&self.$field, kept);)*
        }
        fn save(&self, to: &mut $crate::saved::Saver<'_>, w: &mut $crate::saved::Writer) -> Result<(), String> {
            $($crate::steps::Keep::save(&self.$field, to, w)?;)*
            Ok(())
        }
        fn load(from: &mut $crate::saved::Loader<'_>, r: &mut $crate::saved::Reader<'_>) -> Result<Self, String> {
            Ok(Self { $($field: $crate::steps::Keep::load(from, r)?),* })
        }
    })* };
}
pub(crate) use keeps;

impl Keep for Gc<Obj> {
    fn kept<'a>(&'a self, kept: &mut Kept<'a>) {
        kept.objects.push(self);
    }

    fn save(&self, to: &mut Saver<'_>, w: &mut Writer) -> Result<(), String> {
        to.object(w, self);
        Ok(())
    }

    fn load(from: &mut Loader<'_>, r: &mut Reader<'_>) -> Result<Self, String> {
        from.object(r)
    }
}

impl Keep for Value {
    fn kept<'a>(&'a self, kept: &mut Kept<'a>) {
        kept.values.push(std::slice::from_ref(self));
    }

    fn list_kept<'a>(list: &'a [Self], kept: &mut Kept<'a>) {
        kept.values.push(list);
    }

    fn save(&self, to: &mut Saver<'_>, w: &mut Writer) -> Result<(), String> {
        to.value(w, self);
        Ok(())
    }

    fn load(from: &mut Loader<'_>, r: &mut Reader<'_>) -> Result<Self, String> {
        from.value(r)
    }
}

impl Keep for ByteStr {
    fn kept<'a>(&'a self, kept: &mut Kept<'a>) {
        kept.texts.push(self);
    }

    fn save(&self, to: &mut Saver<'_>, w: &mut Writer) -> Result<(), String> {
        to.text(w, self);
        Ok(())
    }

    fn load(from: &mut Loader<'_>, r: &mut Reader<'_>) -> Result<Self, String> {
        from.text(r)
    }
}

impl Keep for Vec<u8> {
    fn kept<'a>(&'a self, kept: &mut Kept<'a>) {
        kept.bytes += self.capacity();
    }

    fn save(&self, _: &mut Saver<'_>, w: &mut Writer) -> Result<(), String> {
        w.bytes(self);
        Ok(())
    }

    fn load(_: &mut Loader<'_>, r: &mut Reader<'_>) -> Result<Self, String> {
        Ok(r.bytes()?.to_vec())
    }
}

impl Keep for String {
    fn kept<'a>(&'a self, kept: &mut Kept<'a>) {
        kept.bytes += self.capacity();
    }

    fn save(&self, _: &mut Saver<'_>, w: &mut Writer) -> Result<(), String> {
        w.str(self);
        Ok(())
    }

    fn load(_: &mut Loader<'_>, r: &mut Reader<'_>) -> Result<Self, String> {
        Ok(r.str()?.to_owned())
    }
}

impl<K: Keep> Keep for Vec<K> {
    fn kept<'a>(&'a self, kept: &mut Kept<'a>) {
        kept.bytes += self.capacity() * size_of::<K>();
        K::list_kept(self, kept);
    }

    fn save(&self, to: &mut Saver<'_>, w: &mut Writer) -> Result<(), String> {
        w.usize(self.len());
        self.iter().try_for_each(|k| k.save(to, w))
    }

    fn load(from: &mut Loader<'_>, r: &mut Reader<'_>) -> Result<Self, String> {
        (0..r.count()?).map(|_| K::load(from, r)).collect()
    }
}

impl<K: Keep> Keep for Option<K> {
    fn kept<'a>(&'a self, kept: &mut Kept<'a>) {
        self.iter().for_each(|k| k.kept(kept));
    }

    fn save(&self, to: &mut Saver<'_>, w: &mut Writer) -> Result<(), String> {
        w.bool(self.is_some());
        self.iter().try_for_each(|k| k.save(to, w))
    }

    fn load(from: &mut Loader<'_>, r: &mut Reader<'_>) -> Result<Self, String> {
        r.bool()?.then(|| K::load(from, r)).transpose()
    }
}

macro_rules! keeps_each {
    ($($of:ident $i:tt)*) => {
        impl<$($of: Keep),*> Keep for ($($of,)*) {
            fn kept<'a>(&'a self, kept: &mut Kept<'a>) {
                $(self.$i.kept(kept);)*
            }

            fn save(&self, to: &mut Saver<'_>, w: &mut Writer) -> Result<(), String> {
                $(self.$i.save(to, w)?;)*
                Ok(())
            }

            fn load(from: &mut Loader<'_>, r: &mut Reader<'_>) -> Result<Self, String> {
                Ok(($($of::load(from, r)?,)*))
            }
        }
    };
}

keeps_each! { A 0 B 1 }
keeps_each! { A 0 B 1 C 2 }

/// A native that can go on after a call.
pub(crate) trait Steps: Keep + 'static {
    /// What saved states call it: no other one in [`KINDS`] has this name.
    const NAME: &'static str;

    /// Go on to the end: the results. `given` is for the first [`Runtime::step`], which must be the one that
    /// was given up, with nothing done twice that can be noticed.
    fn go(&mut self, rt: &mut Runtime, given: Given) -> LResult<Vec<Value>>;
}

/// [`Steps`] of any kind.
pub(crate) trait AnySteps {
    fn name(&self) -> &'static str;
    fn kept<'a>(&'a self, kept: &mut Kept<'a>);
    fn save(&self, to: &mut Saver<'_>, w: &mut Writer) -> Result<(), String>;
    fn go(&mut self, rt: &mut Runtime, given: Given) -> LResult<Vec<Value>>;
}

impl<S: Steps> AnySteps for S {
    fn name(&self) -> &'static str {
        S::NAME
    }

    fn kept<'a>(&'a self, kept: &mut Kept<'a>) {
        Keep::kept(self, kept);
    }

    fn save(&self, to: &mut Saver<'_>, w: &mut Writer) -> Result<(), String> {
        Keep::save(self, to, w)
    }

    fn go(&mut self, rt: &mut Runtime, given: Given) -> LResult<Vec<Value>> {
        Steps::go(self, rt, given)
    }
}

/// How to read a kind of [`Steps`].
struct Kind {
    name: &'static str,
    load: fn(&mut Loader<'_>, &mut Reader<'_>) -> Result<Box<dyn AnySteps>, String>,
}

const fn kind<S: Steps>() -> Kind {
    Kind { name: S::NAME, load: |from, r| Ok(Box::new(S::load(from, r)?)) }
}

/// All kinds of [`Steps`], which a saved state may have.
const KINDS: &[Kind] = &[
    kind::<Rest<TextMade>>(),
    kind::<Again<crate::stdlib::base::Printed>>(),
    kind::<Rest<crate::stdlib::env::Required>>(),
    kind::<(crate::stdlib::string::Gsub, Vec<u8>)>(),
    kind::<Again<crate::stdlib::string::Formatted>>(),
    kind::<crate::stdlib::table::Sorting>(),
    kind::<crate::stdlib::table::Foreachi>(),
    kind::<crate::stdlib::table::Foreach>(),
    kind::<crate::stdlib::table::Finding>(),
    kind::<Rest<crate::stdlib::lua::NextIndex>>(),
    kind::<Rest<crate::stdlib::lua::ThreeValues>>(),
    kind::<Rest<crate::stdlib::lua::AllValues>>(),
    kind::<Rest<crate::stdlib::lua::Joined>>(),
    kind::<Rest<crate::stdlib::lua::Moved>>(),
    kind::<crate::stdlib::lua::Loading>(),
    kind::<Rest<crate::class::Constructed>>(),
    kind::<crate::class::Filling>(),
];

/// What a native does last, with what it kept and what the function gave.
pub(crate) trait Last: 'static {
    /// As [`Steps::NAME`].
    const NAME: &'static str;
    type Kept: Keep + 'static;
    fn then(rt: &mut Runtime, kept: Self::Kept, values: Vec<Value>) -> LResult<Vec<Value>>;
}

/// A native that only has this [`Last`] left to do.
pub(crate) struct Rest<L: Last>(Option<L::Kept>);

impl<L: Last> Rest<L> {
    pub(crate) fn with(kept: L::Kept) -> Self {
        Rest(Some(kept))
    }
}

impl<L: Last> Keep for Rest<L> {
    fn kept<'a>(&'a self, kept: &mut Kept<'a>) {
        self.0.kept(kept);
    }

    fn save(&self, to: &mut Saver<'_>, w: &mut Writer) -> Result<(), String> {
        self.0.save(to, w)
    }

    fn load(from: &mut Loader<'_>, r: &mut Reader<'_>) -> Result<Self, String> {
        Ok(Rest(Keep::load(from, r)?))
    }
}

impl<L: Last> Steps for Rest<L> {
    const NAME: &'static str = L::NAME;

    fn go(&mut self, rt: &mut Runtime, given: Given) -> LResult<Vec<Value>> {
        let kept = self.0.take().expect("a native goes on once");
        L::then(rt, kept, given.unwrap_or_default())
    }
}

/// Only gives the text that a `__tostring` made.
struct TextMade;

impl Last for TextMade {
    const NAME: &'static str = "tostring";
    type Kept = ();

    fn then(rt: &mut Runtime, (): (), made: Vec<Value>) -> LResult<Vec<Value>> {
        ops::made_text(rt, first(made)).map(|text| vec![Value::Str(text)])
    }
}

/// A native given up in a call, in the slot of the function it is.
pub struct Unfinished {
    native: Option<Gc<Obj>>,
    steps: Option<Box<dyn AnySteps>>,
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

    pub(crate) fn save(&self, to: &mut Saver<'_>, w: &mut Writer) -> Result<(), String> {
        self.native.save(to, w)?;
        w.str(self.steps.as_ref().map_or("", |steps| steps.name()));
        self.steps.iter().try_for_each(|steps| steps.save(to, w))
    }

    pub(crate) fn load(from: &mut Loader<'_>, r: &mut Reader<'_>) -> Result<Self, String> {
        let native = Keep::load(from, r)?;
        let steps = match r.str()? {
            "" => None,
            name => {
                let kind = KINDS.iter().find(|kind| kind.name == name).ok_or_else(|| format!("no native goes on as '{name}'"))?;
                Some((kind.load)(from, r)?)
            }
        };
        Ok(Unfinished { native, steps })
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
    pub(crate) fn keep<T, S: Steps>(&mut self, r: LResult<T>, steps: impl FnOnce() -> S) -> LResult<T> {
        if r.is_err() && self.thread().suspending() {
            self.unfinished = Some(Box::new(steps()));
        }
        r
    }

    /// Run a native to its end.
    pub(crate) fn run_steps(&mut self, mut steps: impl Steps) -> LResult<Vec<Value>> {
        let r = steps.go(self, None);
        self.keep(r, || steps)
    }

    /// Call `f` in a native that then does [`Last::then`] with `kept` and what it returned.
    pub(crate) fn call_then<L: Last>(&mut self, f: &Value, args: &[Value], kept: L::Kept) -> LResult<Vec<Value>> {
        match self.step_all(&mut None, |rt| rt.call(f, args)) {
            Ok(values) => L::then(self, kept, values),
            r => self.keep(r, || Rest::<L>::with(kept)),
        }
    }

    /// The text that `f`, the `__tostring` of `v`, makes, for a native that only gives this text.
    pub(crate) fn text_by(&mut self, f: &Value, v: &Value) -> LResult<ByteStr> {
        match self.step(&mut None, |rt| rt.call_first(f, std::slice::from_ref(v))) {
            Ok(made) => ops::made_text(self, made),
            Err(e) => self.keep(Err(e), || Rest::<TextMade>::with(())),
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

keeps! { Texts { one, more, asked, given } }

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

    /// Do it with `kept` and these texts when the native goes on.
    pub(crate) fn again<R: Repeat>(self, kept: R::Kept) -> impl Steps {
        Again::<R> { texts: self, kept }
    }
}

/// What a native does that starts over with the texts it already has. It must have done nothing that can be noticed.
pub(crate) trait Repeat: 'static {
    /// As [`Steps::NAME`].
    const NAME: &'static str;
    type Kept: Keep + 'static;
    fn run(rt: &mut Runtime, kept: &Self::Kept, texts: &mut Texts) -> LResult<Vec<Value>>;
}

struct Again<R: Repeat> {
    texts: Texts,
    kept: R::Kept,
}

impl<R: Repeat> Keep for Again<R> {
    fn kept<'a>(&'a self, kept: &mut Kept<'a>) {
        self.texts.kept(kept);
        self.kept.kept(kept);
    }

    fn save(&self, to: &mut Saver<'_>, w: &mut Writer) -> Result<(), String> {
        self.texts.save(to, w)?;
        self.kept.save(to, w)
    }

    fn load(from: &mut Loader<'_>, r: &mut Reader<'_>) -> Result<Self, String> {
        Ok(Again { texts: Keep::load(from, r)?, kept: Keep::load(from, r)? })
    }
}

impl<R: Repeat> Steps for Again<R> {
    const NAME: &'static str = R::NAME;

    fn go(&mut self, rt: &mut Runtime, given: Given) -> LResult<Vec<Value>> {
        self.texts.given = given;
        R::run(rt, &self.kept, &mut self.texts)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_kind_has_a_name_of_its_own() {
        let mut names: Vec<_> = super::KINDS.iter().map(|kind| kind.name).collect();
        names.sort_unstable();
        let all = names.len();
        names.dedup();
        assert_eq!(names.len(), all);
    }
}
