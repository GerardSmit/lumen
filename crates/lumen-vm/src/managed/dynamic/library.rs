//! Library functions of the dynamic tier: [`Intrinsic`] and its service.
//!
//! Shared archives look up the operation at run time. A closed archive
//! instantiates the same dispatcher with each reachable constant ID, so
//! inlining removes the other operations before linking.
//!
//! # Results
//! A function with one result returns it. A function with several results
//! (protected calls, `DivMod`, `Modf`, `Frexp`, `Select`, `ListUnpack`,
//! `MapTryGet`, `NextEntry`) stores all of them in `state().pack`, replacing
//! its previous contents, and returns the first. A single-result function never
//! touches the pack.
//!
//! # Arguments
//! Optional trailing arguments are absent from the slice. A NIL in an optional
//! position counts as absent. Indices follow the module's index policy.
use super::*;
use alloc::string::String;
use core::mem::MaybeUninit;

#[cfg(feature = "aot-lib-math")]
mod bits;
#[cfg(feature = "aot-lib-classes")]
mod classes;
#[cfg(feature = "aot-lib-extra")]
mod extra;
#[cfg(feature = "aot-lib-output")]
mod output;
#[cfg(feature = "aot-lib-display")]
mod inspect;
#[cfg(feature = "aot-lib-codec")]
mod codec;
#[cfg(feature = "aot-lib-collections")]
mod collections;
pub(super) mod copies;
mod iteration;
#[cfg(feature = "aot-json")]
mod json;
pub(super) mod lists;
mod maps;
#[cfg(feature = "aot-lib-math")]
pub(super) mod math;
#[cfg(feature = "aot-lib-numeric")]
mod numeric;
pub(super) mod objects;
pub(super) use objects::implied_key;
#[cfg(feature = "aot-lib-rng")]
mod random;
#[cfg(feature = "aot-lib-scalar")]
mod scalar;
#[cfg(feature = "aot-lib-sort")]
mod sorts;
#[cfg(feature = "aot-lib-times")]
mod times;
#[cfg(feature = "aot-lib-braces")]
mod braces;
#[cfg(feature = "aot-lib-value")]
mod value;
#[cfg(feature = "aot-buffer")]
mod buffer;
#[cfg(feature = "aot-buffer")]
mod bytes_ops;
#[cfg(feature = "aot-decimal")]
mod decimal_ops;
#[cfg(feature = "aot-buffer")]
mod typed_ops;
#[cfg(feature = "aot-buffer")]
pub(super) use typed_ops::make_views;
#[cfg(feature = "aot-buffer")]
mod memory_ops;
#[cfg(feature = "aot-regex")]
pub(super) mod regex;
#[cfg(feature = "aot-regex")]
mod patterns;

pub(super) const ARITH_SUB: u32 = 1;
pub(super) const ARITH_DIV: u32 = 3;
pub(super) const ARITH_IDIV: u32 = 4;
pub(super) const ARITH_MOD: u32 = 5;
pub(super) const CMP_LT: u32 = 2;
pub(super) const CMP_GT: u32 = 4;

service! {
    fn lumen_d1_intrinsic(ctx, r, a, b, c, imm) {
        let id = if cfg!(feature = "aot-lib-objects") && enabled(Intrinsic::ObjectEntries)
            && imm == abi::PRIVATE_ENTRIES && c == 1 {
            // Only plain fields can be copied without invoking a getter that
            // might replace iteration before the loop starts.
            if ctx.steps_as_declared() && !keyed_sequences(ctx) && ctx.rules().item_values(3) {
                if let Some(fields) = ctx.t_plain_fields(&r.get(b)) {
                    let it = new_cursor(ctx, super::table::Cursor::Pairs { items: fields?, next: 0 })?;
                    r.set(a, it);
                    return Ok(());
                }
            }
            Intrinsic::ObjectEntries
        } else {
            let Some(id) = Intrinsic::from_id(imm) else { return ctx.raise(abi::MALFORMED) };
            id
        };
        if c <= 3 {
            if let Some(value) = ctx.quick_intrinsic(id, &r, &[b, b + 1, b + 2][..c as usize], None) {
                r.set(a, value?);
                return Ok(());
            }
        }
        let value = if c as usize <= super::call::QUICK_ARGS && !takes_list(id) {
            super::call::with_quick_args(c as usize, |i| r.get(b + i as u32), |args| ctx.intrinsic_with(id, args))?
        } else {
            let args = r.list(ctx, b, c)?;
            ctx.intrinsic(id, args)?
        };
        r.set(a, value);
        Ok(())
    }
}

/// Whether an intrinsic keeps the list of its arguments: those of fibers do.
pub(super) fn takes_list(id: Intrinsic) -> bool {
    cfg!(feature = "aot-fiber") && id.takes_list()
}

/// A named argument of an intrinsic: its position among the arguments, and
/// an optional flag argument that supplying the name turns on.
pub(super) struct NamedArg {
    pub name: &'static str,
    pub position: usize,
    pub implies: Option<usize>,
}

const fn named(name: &'static str, position: usize) -> NamedArg { NamedArg { name, position, implies: None } }

const SORT_NAMES: &[NamedArg] = &[named("cmp", 1), named("key", 2), named("reverse", 3)];
const SPLIT_NAMES: &[NamedArg] = &[
    named("sep", 1),
    NamedArg { name: "maxsplit", position: 2, implies: Some(3) },
];
const SPLIT_MAX_NAMES: &[NamedArg] = &[named("sep", 1), named("maxsplit", 2)];
const START_NAMES: &[NamedArg] = &[named("start", 1)];

/// The names an intrinsic accepts in a named call, with their positions.
pub(super) fn named_arguments(id: Intrinsic) -> &'static [NamedArg] {
    use Intrinsic as I;
    match id {
        I::ListSort | I::ListSorted | I::Sorted => SORT_NAMES,
        I::TextSplit => SPLIT_NAMES,
        I::TextSplitMax => SPLIT_MAX_NAMES,
        I::Sum | I::ListSum | I::Enumerate => START_NAMES,
        _ => &[],
    }
}

impl Context {
    /// The first result of an intrinsic.
    pub(super) fn intrinsic(&self, id: Intrinsic, args: Vec<Value>) -> Res<Value> {
        self.state().spread.set(false);
        let value = self.dispatch(id, args)?;
        if self.state().spread.take() { self.clear_pack(); }
        Ok(value)
    }

    /// [`Context::intrinsic`] on borrowed arguments, for one that does not take a list
    /// (see [`takes_list`]).
    pub(super) fn intrinsic_with(&self, id: Intrinsic, args: &[Value]) -> Res<Value> {
        self.state().spread.set(false);
        let value = self.dispatch_with(id, args)?;
        if self.state().spread.take() { self.clear_pack(); }
        Ok(value)
    }

    /// Reserve before reading an argument or changing any slot. A retry
    /// reborrows the receiver after collection. The edit runs once, without
    /// callbacks, and publishes the element view before the borrow ends.
    #[inline]
    pub(super) fn edit_list<T>(&self, r: &Regs, on: u32, more: usize, mut edit: impl FnMut(&mut table::Items) -> T) -> Option<Res<T>> {
        self.try_storage(|| r.peek(on, |v| v.edit_table(|t| {
            if t.kind != abi::LIST || t.frozen() { return Some(None); }
            if more > t.items.capacity() - t.items.len() { t.items.try_reserve(more).ok()?; }
            let result = edit(&mut t.items);
            t.expose_items();
            t.note_write();
            Some(Some(result))
        }).unwrap_or(Some(None)))).transpose()
    }

    #[inline]
    pub(super) fn push_register(&self, r: &Regs, on: u32, item: u32) -> Option<Res<usize>> {
        self.edit_list(r, on, 1, |items| {
            items.push(r.get(item));
            items.len()
        })
    }

    /// What the method `id` of the library does with the value `args[0]`, one of `kinds`, where that runs no code of the
    /// program. The ids for lists are those for texts, see [`Intrinsic::for_lists`]. None with nothing done when the
    /// general call has to look.
    pub(super) fn method(&self, id: Intrinsic, kinds: crate::kind::Kinds, args: &[Value]) -> Option<Res<Value>> {
        let (on, rest) = args.split_first()?;
        match on.tag() {
            #[cfg(feature = "aot-regex")]
            abi::REF if kinds.has(abi::ON_REGEX) => regex::method(self, id, on, rest.first()?),
            abi::SHORT | abi::TEXT if kinds.has(abi::ON_TEXT) => super::text::method(self, id, args),
            abi::REF if kinds.has(abi::ON_LIST) && self.t_only_elements(on) => self.list_method(id.for_lists(), on, [rest.first(), rest.get(1)]),
            abi::INT | abi::INT32 | abi::NUM | abi::FLOAT32 if kinds.has(abi::ON_NUMBER) => super::text::number_method(self, id, args),
            _ => None,
        }
    }

    /// What the method `id` of the library does with a list, where that runs no code of the program. None with nothing
    /// done when the general function has to look.
    pub(super) fn list_method(&self, id: Intrinsic, list: &Value, args: [Option<&Value>; 2]) -> Option<Res<Value>> {
        use Intrinsic as I;
        if keyed_sequences(self) { return None; }
        match (id, args) {
            (I::ListSlice, args) => {
                let place = |v: Option<&Value>| match v {
                    None => Some(None),
                    Some(v) if v.is_nil() => Some(None),
                    Some(v) => v.as_index().map(Some),
                };
                copies::part(self, list, place(args[0])?, place(args[1])?)
            }
            (I::ListConcat, [Some(more), None]) => {
                read_items(list, |_| ())?;
                Some(copies::moved(self, abi::LIST, |f| for v in [list, more] { f(copies::Source::of(v)) }))
            }
            (I::ListReverse, [None, None]) => {
                list.permute(<[Value]>::reverse)?;
                Some(Ok(if self.rules().has(Rules::NIL_MUTATORS) { Value::NIL } else { list.clone() }))
            }
            (I::ListShift, [None, None]) => list.take_item(0).map(|v| Ok(unhole(v))),
            (I::TextJoin, [sep, None]) => super::text::join_with(self, list, sep.filter(|v| !v.is_nil())),
            (I::ListAt, [Some(at), None]) => {
                let at = at.as_index()?;
                read_items(list, |items| {
                    let at = if at < 0 { at + items.len() as i64 } else { at };
                    Ok(usize::try_from(at).ok().and_then(|at| items.get(at)).map_or(Value::NIL, |v| unhole(v.clone())))
                })
            }
            _ => None,
        }
    }

    #[cfg(not(feature = "aot-lib-quick"))]
    #[inline]
    pub(super) fn quick_intrinsic(&self, _: Intrinsic, _: &Regs, _: &[u32], _: Option<(u32, u32)>) -> Option<Res<Value>> {
        None
    }

    #[cfg(feature = "aot-lib-quick")]
    /// A register call that can skip building an argument vector. A native
    /// call supplies its destination and result count, unlike an intrinsic op.
    pub(super) fn quick_intrinsic(&self, id: Intrinsic, r: &Regs, at: &[u32], site: Option<(u32, u32)>) -> Option<Res<Value>> {
        use Intrinsic as I;
        let (&on, rest) = at.split_first()?;
        if id == I::ToText && rest.is_empty() {
            // Text and numbers, which no hook of the program displays.
            let v = r.peek(on, |v| (v.is_text() || v.as_num().is_some()).then(|| v.clone()))?;
            return Some(text_of(self, &[v], false));
        }
        if let (I::HasAttribute | I::HasOwn, &[key]) = (id, rest) {
            let has = r.peek(on, |v| r.peek(key, |k| self.t_quickly_has(v, k, id == I::HasOwn)))?;
            return Some(self.scalar_intrinsic(id, site, || Ok(Value::bool(has))));
        }
        if site.is_none() {
            match (id, rest) {
                (I::GetOwn, &[key]) => return Some(objects::get_own(self, &r.get(on), &r.get(key))),
                (I::SetOwn, &[key, value]) => return Some(objects::set_own(self, &r.get(on), &r.get(key), r.get(value))),
                (I::CopyProperties, &[source]) => {
                    let done = r.peek(on, |target| r.peek(source, |source| self.t_spread_slots(target, source) || self.t_join(target, source, false)));
                    return done.then(|| Ok(r.get(on)));
                }
                #[cfg(all(feature = "aot-regex", target_pointer_width = "64"))]
                (I::RegexCompile, &[flags]) => return r.peek(on, |source| r.peek(flags, |flags| regex::made_again(self, source, flags))).map(Ok),
                (I::AllKeys, &[]) if !keyed_sequences(self) => return r.peek(on, |v| self.t_enumerated(v)),
                (I::ObjectKeys | I::ObjectValues | I::ObjectEntries, &[]) if !keyed_sequences(self) => {
                    let mode = match id { I::ObjectKeys => 1, I::ObjectValues => 0, _ => 2 };
                    return r.peek(on, |v| self.t_few_fields(v, mode));
                }
                _ => {}
            }
        }
        let kind = match id {
            I::TextUnitAt => {
                let (dest, 2) = site? else { return None };
                let &[index] = rest else { return None };
                // Only call_any with a passed receiver supplies [dest - 1, dest + 1].
                // Recheck the selected callee after evaluation of the argument.
                if dest.checked_sub(1) != Some(on) || dest.checked_add(1) != Some(index)
                    || r.word(dest) != Value::native_method(id as u32).word() { return None; }
                let i = r.peek(index, Value::as_index)?;
                let value = r.peek(on, |v| text::flat_unit_at(self, v, i))?;
                return Some(self.scalar_intrinsic(id, site, || Ok(value)));
            }
            I::ListPush if rest.len() == 1 && !self.rules().has(Rules::NIL_REMOVES) => {
                return Some(self.push_register(r, on, rest[0])?.map(|length| {
                    if self.rules().has(Rules::NIL_MUTATORS) { Value::NIL } else { int_out(self, length as i64) }
                }));
            }
            // Where a missing element throws, the general function does.
            I::ListPop | I::ListShift if rest.is_empty() && !self.rules().has(Rules::MISSING_THROWS) => {
                let removed = self.edit_list(r, on, 0, |items| {
                    if id == I::ListPop { items.pop() } else { (!items.is_empty()).then(|| items.remove(0)) }
                })?;
                return Some(removed.map(|v| v.map_or(Value::NIL, unhole)));
            }
            I::ListSlice | I::ListReverse | I::ListShift if rest.len() <= 2 => {
                let given = |n: usize| rest.get(n).copied();
                return r.peek(on, |list| r.peek(given(0).unwrap_or(on), |a| r.peek(given(1).unwrap_or(on), |b| {
                    self.list_method(id, list, [given(0).map(|_| a), given(1).map(|_| b)])
                })));
            }
            I::ListConcat if !keyed_sequences(self) && r.peek(on, |v| read_items(v, |_| ()).is_some()) => {
                return Some(copies::moved(self, abi::LIST, |f| for &reg in at { r.peek(reg, |v| f(copies::Source::of(v))) }));
            }
            I::ListFrom if rest.is_empty() && self.rules().has(Rules::ARRAY_LIKE_INPUTS) && !keyed_sequences(self) => {
                return r.peek(on, |v| copies::copied(self, v));
            }
            I::ListContains | I::ListIndexOf if rest.len() == 1 => {
                let at = r.peek(on, |list| r.peek(rest[0], |v| lists::place(self, list, v, false, id == I::ListContains)))?;
                self.state().native.set(id as u32);
                return Some(if id == I::ListContains { Ok(Value::bool(at.is_some())) } else { lists::found(self, at) });
            }
            I::TextContains | I::TextStartsWith | I::TextEndsWith | I::TextFind | I::TextCollate if rest.len() == 1 => {
                return r.peek(on, |v| r.peek(rest[0], |needle| text::search_texts(self, id, v, needle))).map(Ok);
            }
            I::Length | I::IsList | I::SetMetatable => None,
            I::MapGet | I::MapGetOr => {
                if let [key] | [key, _] = rest {
                    // A plain key cannot run a hash, conversion or getter.
                    // Take the result's owner before releasing the register
                    // borrows. Anything else may run guest code.
                    match r.peek(on, |map| r.peek(*key, |k| self.t_quick_entry(map, k, |v| v.cloned()))) {
                        Some(Some(v)) => return Some(Ok(unhole(v))),
                        Some(None) => return Some(Ok(rest.get(1).map_or(Value::NIL, |other| r.get(*other)))),
                        None => {}
                    }
                }
                Some(abi::MAP)
            }
            I::MapHas => {
                if let [key] = rest {
                    let found = r.peek(on, |map| r.peek(*key, |k| self.t_quick_has(map, k)));
                    if let Some(found) = found { return Some(Ok(Value::bool(found))); }
                }
                Some(abi::MAP)
            }
            I::MapSet => {
                if let [key, value] = rest {
                    let old = r.peek(on, |map| r.peek(*key, |k| r.peek(*value, |v| self.t_quick_set(map, k, v))));
                    // Letting go of what was there may run guest code, so no register is borrowed here.
                    if let Some(old) = old {
                        let map = r.get(on);
                        drop(old);
                        return Some(Ok(map));
                    }
                }
                Some(abi::MAP)
            }
            I::SetAdd => {
                let [item] = rest else { return None };
                r.peek(on, |set| r.peek(*item, |v| self.t_quick_store(set, v, &Value::bool(true))))?;
                return Some(Ok(if self.rules().has(Rules::NIL_MUTATORS) { Value::NIL } else { r.get(on) }));
            }
            I::MapDelete => {
                let [key] = rest else { return None };
                let found = r.peek(on, |map| r.peek(*key, |k| self.t_quick_remove(map, k)))?;
                return Some(Ok(if self.rules().has(Rules::NIL_MUTATORS) { Value::NIL } else { Value::bool(found) }));
            }
            I::MapSize => Some(abi::MAP),
            _ => return self.quick_numeric(id, r, at, site),
        };
        let found = r.peek(on, Value::table_kind)?;
        if kind.is_some_and(|k| k != found) { return None; }
        Some(match (id, rest) {
            (I::IsList, []) => Ok(Value::bool(found == abi::LIST)),
            (I::Length, []) if found == abi::LIST => Ok(int_out(self, r.peek(on, |v| v.read_table(|t| t.items.len()))? as i64)),
            (I::MapGet | I::MapGetOr, [key]) => self.raw_get(&r.get(on), &r.get(*key)).map(|v| v.map_or(Value::NIL, unhole)),
            (I::MapGet | I::MapGetOr, [key, other]) => self.raw_get(&r.get(on), &r.get(*key)).map(|v| v.map_or_else(|| r.get(*other), unhole)),
            (I::MapHas, [key]) => self.contains(&r.get(on), &r.get(*key)).map(Value::bool),
            (I::MapSet, [key, value]) => {
                let map = r.get(on);
                maps::assign(self, &map, r.get(*key), r.get(*value)).map(|()| map)
            }
            (I::MapSize, []) => self.length(&r.get(on)).map(|n| int_out(self, n as i64)),
            (I::SetMetatable, [meta]) => {
                let subject = r.get(on);
                self.t_set_prototype(&subject, r.get(*meta)).map(|()| subject)
            }
            _ => return None,
        })
    }

    #[cfg(all(feature = "aot-lib-quick", not(feature = "aot-lib-math")))]
    fn quick_numeric(&self, _: Intrinsic, _: &Regs, _: &[u32], _: Option<(u32, u32)>) -> Option<Res<Value>> { None }

    #[cfg(all(feature = "aot-lib-quick", feature = "aot-lib-math"))]
    /// Only single-result numeric calls. Keep the original tagged values so
    /// the library applies the module's integer, rounding and domain rules.
    fn quick_numeric(&self, id: Intrinsic, r: &Regs, at: &[u32], site: Option<(u32, u32)>) -> Option<Res<Value>> {
        use Intrinsic as I;
        if site.is_some_and(|(_, want)| want != 2) { return None; }
        let bit_op = match (id, at.len()) {
            (I::Sin | I::Cos | I::Tan | I::Asin | I::Acos | I::Atan | I::Sinh | I::Cosh | I::Tanh
            | I::Sqrt | I::Cbrt | I::Exp | I::Log | I::Log2 | I::Log10 | I::Abs | I::Sign
            | I::Floor | I::Ceil | I::Truncate | I::Round | I::RoundEven | I::RoundAway
            | I::IsNan | I::IsFinite | I::IsInfinite | I::IsInteger | I::IsSafeInteger, 1)
            | (I::Pow | I::Atan2 | I::Fmod, 2)
            | (I::Clamp | I::Lerp, 3)
            | (I::Min | I::Max | I::Hypot, 1..=3) => false,
            (I::MultiplyInt32, 2) | (I::BitCountLeadingZeros32 | I::ToFloat32, 1) => true,
            _ => return None,
        };
        let mut args = [Value::NIL, Value::NIL, Value::NIL];
        for (slot, &reg) in args.iter_mut().zip(at) {
            let word = r.word(reg);
            if !matches!(word.tag, abi::NUM | abi::INT | abi::INT32 | abi::FLOAT32) { return None; }
            *slot = Value::plain(word);
        }
        let args = &args[..at.len()];
        Some(self.scalar_intrinsic(id, site, || {
            if bit_op { bits::call(self, id, args) } else { math::call(self, id, args) }
        }))
    }

    pub(super) fn scalar_intrinsic(&self, id: Intrinsic, site: Option<(u32, u32)>, call: impl FnOnce() -> Res<Value>) -> Res<Value> {
        // No register borrows or changes to the call state before the last guard.
        if let Some((dest, want)) = site { self.mark_site(dest, want); }
        self.state().spread.set(false);
        self.state().native.set(id as u32);
        let result = call();
        if site.is_some() && result.is_ok() { self.clear_pack(); }
        result
    }

    /// Run an intrinsic. With `spread` set on return, the pack holds all its
    /// results. Otherwise the value is the only one.
    pub(super) fn dispatch(&self, id: Intrinsic, args: Vec<Value>) -> Res<Value> {
        #[cfg(feature = "aot-fiber")]
        if takes_list(id) {
            self.state().native.set(id as u32);
            #[cfg(feature = "aot-specialize")]
            if SELECTION.is_some() {
                return abi::dispatch_selected!(self, id, args, dispatch_owned, true);
            }
            return self.fiber_intrinsic(id, args);
        }
        self.dispatch_with(id, &args)
    }

    /// [`Context::dispatch`] on borrowed arguments, for an intrinsic that does not take a list.
    fn dispatch_with(&self, id: Intrinsic, args: &[Value]) -> Res<Value> {
        use Intrinsic as I;
        #[cfg(any(feature = "aot-lib-lists", feature = "aot-lib-sort", feature = "aot-lib-text"))]
        if let Some((on, rest)) = args.split_first() {
            // The library goes over maps and sets with the function for lists.
            let container = matches!(on.table_kind(), Some(abi::MAP | abi::SET)) && !matches!(id, I::ListKeys | I::ListValues | I::ListEntries);
            let like_a_list = container || on.is_object() || (abi::BOOL..=abi::FLOAT32).contains(&on.tag()) || id == I::ListConcat && (on.is_text() || self.is_view(on));
            if like_a_list && self.rules().has(Rules::ARRAY_LIKE_INPUTS) {
                if self.state().module.of_lists.get(id as usize / 64).is_some_and(|ids| ids >> (id as usize % 64) & 1 != 0) { return self.on_like_a_list(id, on, rest); }
                if id == I::ListConcat {
                    let mut all = Vec::new();
                    reserve(self, &mut all, args.len() + 1)?;
                    all.push(self.new_list(abi::LIST, Vec::new())?);
                    all.extend(args.iter().cloned());
                    return self.dispatch_plain(id, &all);
                }
            }
        }
        #[cfg(feature = "aot-buffer")]
        if let Some(done) = typed_ops::via_list(self, id, args) { return done; }
        let silent = matches!(
            id,
            I::ListPush | I::ListInsert | I::ListExtend | I::ListReverse | I::ListClear | I::ListRemoveValue
                | I::MapClear | I::MapUpdate | I::SetAdd | I::MapDelete
        );
        if silent && self.rules().has(Rules::NIL_MUTATORS) {
            self.dispatch_plain(id, args)?;
            return Ok(Value::NIL);
        }
        self.dispatch_plain(id, args)
    }

    #[cfg(any(feature = "aot-lib-lists", feature = "aot-lib-sort", feature = "aot-lib-text"))]
    /// A method of lists on an object that has elements and a length. It runs on a list with the same elements, and the
    /// object gets what it changed there.
    #[inline(never)]
    fn on_like_a_list(&self, id: Intrinsic, on: &Value, rest: &[Value]) -> Res<Value> {
        let length = lists::indexed_length(self, on, false)?.unwrap_or(0);
        let resize = |length: usize| self.set(on, self.new_text("length")?, int_out(self, length as i64));
        match id {
            Intrinsic::ListPush => {
                for (i, v) in rest.iter().enumerate() { self.set(on, index_out(self, length.saturating_add(i)), v.clone())?; }
                let length = length.saturating_add(rest.len());
                resize(length)?;
                return Ok(int_out(self, length as i64));
            }
            Intrinsic::ListPop if rest.is_empty() => {
                let last = length.checked_sub(1).map(|i| index_out(self, i));
                let value = last.as_ref().map(|key| self.lookup(on, key)).transpose()?.flatten();
                if let Some(key) = &last { self.t_delete_with(on, key, true)?; }
                resize(length.saturating_sub(1))?;
                return Ok(value.unwrap_or(Value::NIL));
            }
            _ => {}
        }
        let mut given = Vec::new();
        reserve(self, &mut given, length)?;
        for i in 0..length { given.push(self.lookup(on, &index_out(self, i))?.unwrap_or(Value::HOLE)); }
        let list = self.new_list(abi::LIST, cloned(self, &given)?)?;
        let mut args = Vec::new();
        reserve(self, &mut args, rest.len() + 1)?;
        args.push(list.clone());
        args.extend(rest.iter().cloned());
        let result = self.dispatch_with(id, &args)?;
        let left = read_items(&list, |items| cloned(self, items)).unwrap_or_else(|| self.elements(&list))?;
        for i in 0..left.len().max(length) {
            let (old, new) = (given.get(i), left.get(i).filter(|v| v.tag() != abi::HOLE));
            if old.filter(|v| v.tag() != abi::HOLE).map(Value::word) == new.map(Value::word) { continue; }
            let key = index_out(self, i);
            match new { Some(new) => self.set(on, key, new.clone())?, None => drop(self.t_delete_with(on, &key, true)?) }
        }
        if left.len() != length { resize(left.len())?; }
        Ok(if result.same(&list) { on.clone() } else { result })
    }

    pub(super) fn dispatch_plain(&self, id: Intrinsic, args: &[Value]) -> Res<Value> {
        self.state().native.set(id as u32);
        #[cfg(feature = "aot-specialize")]
        if SELECTION.is_some() {
            return abi::dispatch_selected!(self, id, args, dispatch_one, false);
        }
        self.dispatch_area(id, args, AREAS.get(id as usize).copied().unwrap_or(Area::Absent))
    }

    // One instantiation per reachable operation. The same implementations
    // service shared archives, where the operation is only known at run time.
    #[cfg(feature = "aot-specialize")]
    #[inline(never)]
    fn dispatch_one<const ID: u32>(&self, args: &[Value]) -> Res<Value> {
        let id = const { Intrinsic::from_id(ID).unwrap() };
        self.dispatch_area(id, args, const { area(ID) })
    }

    #[cfg(all(feature = "aot-specialize", feature = "aot-fiber"))]
    #[inline(never)]
    fn dispatch_owned<const ID: u32>(&self, args: Vec<Value>) -> Res<Value> {
        self.fiber_intrinsic(const { Intrinsic::from_id(ID).unwrap() }, args)
    }

    #[inline(always)]
    fn dispatch_area(&self, id: Intrinsic, args: &[Value], area: Area) -> Res<Value> {
        match area {
            #[cfg(feature = "aot-lib-sort")]
            Area::Sorts => sorts::call(self, id, args),
            #[cfg(feature = "aot-regex")]
            Area::Patterns => patterns::call(self, id, args),
            #[cfg(feature = "aot-lib-objects")]
            Area::Objects => objects::call(self, id, args),
            #[cfg(feature = "aot-lib-text")]
            Area::Concat => self.concat(args),
            #[cfg(feature = "aot-lib-lists")]
            Area::Lists => lists::call(self, id, args),
            #[cfg(feature = "aot-lib-extra")]
            Area::Extra => extra::call(self, id, args),
            #[cfg(feature = "aot-lib-collections")]
            Area::Collections => collections::call(self, id, args),
            #[cfg(feature = "aot-lib-rng")]
            Area::Random => random::call(self, id, args),
            #[cfg(feature = "aot-lib-scalar")]
            Area::Scalar => scalar::call(self, id, args),
            #[cfg(feature = "aot-lib-braces")]
            Area::Braces => braces::call(self, id, args),
            #[cfg(feature = "aot-lib-math")]
            Area::Math => math::call(self, id, args),
            #[cfg(any(feature = "aot-buffer", feature = "aot-digest"))]
            Area::BytesOps => bytes_ops::call(self, id, args),
            #[cfg(feature = "aot-decimal")]
            Area::DecimalOps => decimal_ops::call(self, id, args),
            #[cfg(feature = "aot-bigint")]
            Area::Big => self.big_intrinsic(id, args),
            #[cfg(feature = "aot-lib-text")]
            Area::Text => super::text::text_intrinsic(self, id, args).unwrap_or_else(|| self.raise(UNSUPPORTED)),
            #[cfg(feature = "aot-lib-maps")]
            Area::Maps => maps::call(self, id, args),
            #[cfg(feature = "aot-lib-iteration")]
            Area::Iteration => iteration::call(self, id, args),
            #[cfg(feature = "aot-lib-math")]
            Area::Bits => bits::call(self, id, args),
            #[cfg(feature = "aot-lib-codec")]
            Area::Codec => codec::call(self, id, args),
            #[cfg(feature = "aot-json")]
            Area::Json => json::call(self, id, args),
            #[cfg(feature = "aot-regex")]
            Area::Regex => regex::call(self, id, args),
            #[cfg(feature = "aot-buffer")]
            Area::MemoryOps => memory_ops::call(self, id, args),
            #[cfg(feature = "aot-buffer")]
            Area::TypedOps => typed_ops::call(self, id, args),
            #[cfg(feature = "aot-buffer")]
            Area::Buffer => buffer::call(self, id, args),
            #[cfg(feature = "aot-lib-value")]
            Area::Value => value::call(self, id, args),
            #[cfg(feature = "aot-lib-classes")]
            Area::Classes => classes::call(self, id, args),
            #[cfg(feature = "aot-lib-output")]
            Area::Output => output::call(self, id, args),
            #[cfg(feature = "aot-lib-basic")]
            Area::Basic => basic(self, id, args),
            #[cfg(feature = "aot-lib-numeric")]
            Area::Numeric => numeric::call(self, id, args),
            #[cfg(not(feature = "aot-bind"))]
            Area::BindModule | Area::BindFunction => Ok(Value::NIL),
            Area::Nothing => Ok(Value::NIL),
            #[cfg(feature = "aot-lib-clock")]
            Area::Clock => Ok(Value::num(self.read_clock(u32::from(id == Intrinsic::ClockEpoch)))),
            #[cfg(feature = "aot-lib-times")]
            Area::Times => times::call(self, id, args),
            #[cfg(feature = "aot-lib-basic")]
            Area::Number => Ok(Value::num(self.to_num(&arg(args, 0))?)),
            #[cfg(feature = "aot-bind")]
            Area::BindModule => super::bind::module(self, args),
            #[cfg(feature = "aot-bind")]
            Area::BindFunction => super::bind::function(self, args),
            _ => self.raise(UNSUPPORTED),
        }
    }
}

use abi::{area, Area};

const LAST_ID: usize = Intrinsic::BreakIntoDebugger as usize;

// Cargo tracks option_env! changes, so sequential builds in the same target
// directory cannot silently reuse the preceding program's dispatcher.
#[cfg(feature = "aot-specialize")]
const SELECTION: Option<&str> = option_env!("LUMEN_AOT_INTRINSICS");

#[cfg(feature = "aot-specialize")]
const SELECTED: [bool; LAST_ID + 1] = selected(SELECTION);

#[cfg(feature = "aot-specialize")]
const fn selected(input: Option<&str>) -> [bool; LAST_ID + 1] {
    let mut ids = [false; LAST_ID + 1];
    let Some(input) = input else { return ids };
    let bytes = input.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        let mut id = 0;
        while at < bytes.len() && bytes[at] != b',' {
            let digit = bytes[at].wrapping_sub(b'0');
            assert!(digit < 10, "invalid LUMEN_AOT_INTRINSICS");
            id = id * 10 + digit as usize;
            assert!(id <= LAST_ID, "intrinsic outside the ABI");
            at += 1;
        }
        assert!(Intrinsic::from_id(id as u32).is_some(), "unknown intrinsic");
        ids[id] = true;
        at += 1;
    }
    ids
}

const fn enabled(_id: Intrinsic) -> bool {
    #[cfg(feature = "aot-specialize")]
    if SELECTION.is_some() { return SELECTED[_id as usize]; }
    true
}

#[cfg(all(test, feature = "aot-specialize"))]
#[test]
fn selection_is_per_intrinsic_and_accepts_empty_programs() {
    assert!(!selected(Some("")).iter().any(|&v| v));
    let ids = selected(Some("1,41,41"));
    assert!(ids[Intrinsic::Print as usize] && ids[Intrinsic::Sin as usize]);
    assert!(!ids[Intrinsic::PrintTabs as usize] && !ids[Intrinsic::Cos as usize]);
}

/// The part of every intrinsic by its number. The ranges of these overlap, and a look here costs less than to compare.
static AREAS: [Area; LAST_ID + 1] = {
    let mut areas = [Area::Absent; LAST_ID + 1];
    let mut id = 0;
    while id <= LAST_ID {
        areas[id] = area(id as u32);
        id += 1;
    }
    areas
};

/// The argument or NIL.
pub(super) fn arg(args: &[Value], i: usize) -> Value {
    args.get(i).cloned().unwrap_or(Value::NIL)
}

/// The argument unless it is absent or NIL.
pub(super) fn opt(args: &[Value], i: usize) -> Option<&Value> {
    args.get(i).filter(|v| !v.is_nil())
}

pub(super) fn int_arg(ctx: &Context, args: &[Value], i: usize) -> Res<i64> {
    ctx.to_int(&arg(args, i))
}

pub(super) fn opt_int(ctx: &Context, args: &[Value], i: usize) -> Res<Option<i64>> {
    opt(args, i).map(|v| ctx.to_int(v)).transpose()
}

pub(super) fn num_arg(ctx: &Context, args: &[Value], i: usize) -> Res<f64> {
    ctx.to_num(&arg(args, i))
}

/// Store every result in the pack and return the first.
pub(super) fn give(ctx: &Context, values: Vec<Value>) -> Res<Value> {
    let first = values.first().cloned().unwrap_or(Value::NIL);
    let old = core::mem::replace(&mut *ctx.state().pack.borrow_mut(), values);
    drop(old);
    ctx.state().spread.set(true);
    Ok(first)
}

pub(super) fn give_all<const N: usize>(ctx: &Context, items: [Value; N]) -> Res<Value> {
    let mut out = Vec::new();
    reserve(ctx, &mut out, N)?;
    out.extend(items);
    give(ctx, out)
}

pub(super) fn cloned(ctx: &Context, items: &[Value]) -> Res<Vec<Value>> {
    let mut out = Vec::new();
    append_copies(ctx, &mut out, items, false)?;
    Ok(out)
}

fn append_copies(ctx: &Context, out: &mut Vec<Value>, items: &[Value], fill_holes: bool) -> Res<()> {
    reserve(ctx, out, items.len())?;
    append_reserved(out, items, fill_holes);
    Ok(())
}

/// Native stores can change a slot without visiting the library. Keep a
/// proof that the words own nothing only for the duration of this borrow.
struct Copies<'a> {
    items: &'a [Value],
    flat: bool,
    fill_holes: bool,
}

impl<'a> Copies<'a> {
    fn new(items: &'a [Value], fill_holes: bool) -> Self {
        let plain = |v: &Value| !abi::counted(v.tag()) & !(fill_holes && v.tag() == abi::HOLE);
        let flat = items.len() >= 16 && plain(&items[0]) && items.iter().fold(true, |all, v| all & plain(v));
        Self { items, flat, fill_holes }
    }

    fn iterated(items: &'a [Value], sparse: bool) -> Option<Self> {
        if !sparse { return Some(Self::new(items, true)); }
        // A hole may read through the prototype and run code. Check for
        // owners in the same pass, even when only the last slot has one.
        let (dense, flat) = items.iter().fold((true, true), |(dense, flat), v| {
            (dense & (v.tag() != abi::HOLE), flat & !abi::counted(v.tag()))
        });
        dense.then_some(Self { items, flat, fill_holes: false })
    }

    /// Write the copies to the start of `to`, which has room for them.
    fn write(self, to: &mut [MaybeUninit<Value>]) {
        let items = self.items;
        let to = &mut to[..items.len()];
        if self.flat {
            // SAFETY: both are as long, `to` is borrowed uniquely, and the copies need no counts.
            unsafe { core::ptr::copy_nonoverlapping(items.as_ptr(), to.as_mut_ptr().cast(), items.len()) };
            return;
        }
        for (to, v) in to.iter_mut().zip(items) { to.write(if self.fill_holes && v.tag() == abi::HOLE { Value::NIL } else { v.clone() }); }
    }

    fn append(self, out: &mut Vec<Value>) {
        let count = self.items.len();
        self.write(out.spare_capacity_mut());
        // SAFETY: these elements were written just now.
        unsafe { out.set_len(out.len() + count) }
    }

    fn try_append(self, out: &mut Vec<Value>) -> Option<()> {
        out.try_reserve(self.items.len()).ok()?;
        self.append(out);
        Some(())
    }
}

/// Append copies of `run` to `out`, which has room for them. With `fill_holes` a hole reads as NIL.
pub(super) fn copy_in(out: &mut table::Items, run: &[Value], fill_holes: bool) {
    Copies::new(run, fill_holes).write(out.spare());
    // SAFETY: these elements were written just now.
    unsafe { out.grew(run.len()) }
}

/// Copy into already reserved space.
pub(super) fn append_reserved(out: &mut Vec<Value>, items: &[Value], fill_holes: bool) {
    Copies::new(items, fill_holes).append(out);
}

/// Decline inherited positions before touching the destination. All
/// borrows end before a retry, which rechecks holes after weak sweeping.
fn copy_iterated<T>(
    ctx: &Context, source: &Value, from: usize, sparse: bool, mut copy: impl FnMut(Copies<'_>) -> Option<T>,
) -> Res<Option<T>> {
    ctx.try_storage(|| read_items(source, |items| {
        let Some(copies) = Copies::iterated(items.get(from..).unwrap_or_default(), sparse) else { return Some(None) };
        copy(copies).map(Some)
    }).unwrap_or(Some(None)))
}

/// Copy a list or tuple directly into a distinct mutable list, without the elements before `from`. A self
/// extension still takes a snapshot.
pub(super) fn extend_items(ctx: &Context, list: &Value, source: &Value, from: usize, sparse: bool) -> Res<bool> {
    if list.same(source) { return Ok(false); }
    if copies::fill(ctx, list, source, from)? { return Ok(true); }
    let append = |items: &mut table::Items, copies: Copies<'_>| {
        let count = copies.items.len();
        items.settle();
        items.try_reserve(count).ok()?;
        copies.write(items.spare());
        // SAFETY: these elements were written just now.
        unsafe { items.grew(count) };
        Some(true)
    };
    let done = copy_iterated(ctx, source, from, sparse, |copies| {
        if list.plain_kind() == Some((abi::LIST, false)) { return list.change_plain(|items| append(items, copies)).flatten(); }
        list.edit_table(|t| {
            if t.kind != abi::LIST || t.frozen() { return Some(false); }
            append(&mut t.items, copies)?;
            t.expose_items();
            t.note_write();
            Some(true)
        }).unwrap_or(Some(false))
    })?;
    Ok(done.unwrap_or(false))
}

/// All the elements from `from` on when the source iterates by position.
pub(super) fn iterated_items(ctx: &Context, source: &Value, from: usize, sparse: bool) -> Res<Option<Vec<Value>>> {
    copy_iterated(ctx, source, from, sparse, |copies| {
        let mut out = Vec::new();
        copies.try_append(&mut out)?;
        Some(out)
    })
}

/// A spread into an empty list can transfer the collected buffer itself.
pub(super) fn append_owned(ctx: &Context, out: &mut Vec<Value>, values: Vec<Value>) -> Res<()> {
    if out.is_empty() && out.capacity() < values.len() {
        *out = values;
    } else {
        reserve(ctx, out, values.len())?;
        out.extend(values);
    }
    Ok(())
}

/// Reserve before moving any owners. The replacement reuses the slots it removes,
/// including when the vector is exactly full.
pub(super) fn splice_values(
    ctx: &Context, items: &mut Vec<Value>, range: core::ops::Range<usize>, more: impl ExactSizeIterator<Item = Value>,
) -> Res<Vec<Value>> {
    let mut removed = Vec::new();
    reserve(ctx, &mut removed, range.len())?;
    if more.len() > range.len() { reserve(ctx, items, more.len() - range.len())?; }
    removed.extend(items.splice(range, more));
    Ok(removed)
}

#[inline]
pub(super) fn reserve<T>(ctx: &Context, to: &mut Vec<T>, more: usize) -> Res<()> {
    if to.try_reserve(more).is_ok() { return Ok(()); }
    ctx.retry_storage(|| to.try_reserve(more).ok())
}

pub(super) fn append(ctx: &Context, to: &mut String, s: &str) -> Res<()> {
    ctx.try_storage(|| to.try_reserve(s.len()).ok())?;
    to.push_str(s);
    Ok(())
}

/// An integer result, a double where every number is one.
pub(super) fn int_out(ctx: &Context, n: i64) -> Value {
    if ctx.rules().has(Rules::DOUBLE_NUMBERS) { Value::num(n as f64) } else { Value::int(n) }
}

/// A language index for a zero based position.
pub(super) fn index_out(ctx: &Context, position: usize) -> Value {
    let base = i64::from(ctx.rules().index() == crate::aot_abi::ONE_BASED);
    int_out(ctx, position as i64 + base)
}

/// The position of a language index inside `0..len`.
pub(super) fn position(ctx: &Context, index: i64, len: usize) -> Option<usize> {
    let len = len as i64;
    let policy = ctx.rules().index();
    let pos = if policy == crate::aot_abi::ONE_BASED {
        let from_end = index < 0;
        if from_end { len.checked_add(index)? } else { index.checked_sub(1)? }
    } else if policy == crate::aot_abi::FROM_END && index < 0 {
        len.checked_add(index)?
    } else {
        index
    };
    (0..len).contains(&pos).then_some(pos as usize)
}

/// The half open positions selected by language indices. A one based
/// convention selects an inclusive range. Out of range ends are clamped.
pub(super) fn span(ctx: &Context, len: usize, from: Option<i64>, to: Option<i64>) -> (usize, usize) {
    span_in(ctx, len, from, to, ctx.rules().has(Rules::RANGES_FROM_END))
}

fn span_in(ctx: &Context, len: usize, from: Option<i64>, to: Option<i64>, ranges: bool) -> (usize, usize) {
    let len = len as i64;
    let policy = ctx.rules().index();
    let one = policy == crate::aot_abi::ONE_BASED;
    let wrap = one || policy == crate::aot_abi::FROM_END || ranges;
    let start = match from {
        None => 0,
        Some(i) if i < 0 => if wrap { len.saturating_add(i + i64::from(one)) } else { 0 },
        Some(i) => i.saturating_sub(i64::from(one)),
    };
    let end = match to {
        None => len,
        Some(i) if i < 0 => if wrap { len.saturating_add(i + i64::from(one)) } else { 0 },
        Some(i) => i,
    };
    let start = start.clamp(0, len);
    let end = end.clamp(start, len);
    (start as usize, end as usize)
}

/// Like `span` for a position where an element is inserted.
pub(super) fn gap(ctx: &Context, len: usize, index: i64) -> usize {
    span_in(ctx, len, Some(index), None, false).0
}

/// Equality as list searches see it: strict where the language has loose
/// equality, the language's own otherwise.
pub(super) fn same(ctx: &Context, a: &Value, b: &Value) -> Res<bool> {
    if ctx.rules().has(Rules::LOOSE_EQUALITY) { ctx.compare(abi::CMP_STRICT, a, b) } else { ctx.equal(a, b) }
}

pub(super) fn unhole(v: Value) -> Value {
    if v.tag() == abi::HOLE { Value::NIL } else { v }
}

/// How many of `wanted` leading arguments the function takes.
pub(super) fn accepted(ctx: &Context, f: &Value, wanted: usize) -> usize {
    if !ctx.rules().has(Rules::CHECKED_ARITY) { return wanted; }
    let mut f = f.clone();
    let mut bound = 0usize;
    for _ in 0..16 {
        let Some((index, target, given)) = f.with_function(|g| (g.index, g.target.clone(), g.arguments.len()))
            else { return wanted.min(1) };
        if target.handle().is_some() {
            bound += given;
            f = target;
            continue;
        }
        let Some(info) = ctx.state().module.functions.get(index as usize) else { return wanted.min(1) };
        if info.flags & abi::VARARG != 0 { return wanted; }
        let receiver = usize::from(info.flags & abi::METHOD_BODY != 0);
        return wanted.min(usize::from(info.params).saturating_sub(receiver).saturating_sub(bound));
    }
    wanted.min(1)
}

/// Call with the leading arguments of `all` the function accepts.
pub(super) fn call_with(ctx: &Context, f: &Value, all: &[Value]) -> Res<Value> {
    let n = accepted(ctx, f, all.len());
    if let Some(result) = ctx.direct_callback(f, &all[..n]) { return result; }
    let mut args = Vec::new();
    reserve(ctx, &mut args, n)?;
    args.extend(all[..n].iter().cloned());
    ctx.call_free(f, args)
}

/// Whether the language's sequences are maps keyed by one based integers.
pub(super) fn keyed_sequences(ctx: &Context) -> bool {
    let rules = ctx.rules();
    rules.has(Rules::FIELDS_ARE_KEYS) && rules.index() == crate::aot_abi::ONE_BASED
}

/// A map that stands for a sequence.
pub(super) fn is_keyed(ctx: &Context, v: &Value) -> bool {
    v.table_kind() == Some(abi::MAP) && keyed_sequences(ctx)
}

fn present(ctx: &Context, map: &Value, n: usize) -> Res<bool> {
    Ok(ctx.raw_get(map, &Value::int(n as i64))?.is_some_and(|v| !v.is_empty()))
}

/// A count `n` such that keys `1..=n` hold values and `n + 1` does not.
pub(super) fn border(ctx: &Context, map: &Value) -> Res<usize> {
    if !present(ctx, map, 1)? { return Ok(0); }
    let (mut low, mut high) = (1usize, 2usize);
    while present(ctx, map, high)? {
        low = high;
        let Some(next) = high.checked_mul(2) else { return Ok(low) };
        high = next;
    }
    while high - low > 1 {
        let mid = low + (high - low) / 2;
        if present(ctx, map, mid)? { low = mid } else { high = mid }
    }
    Ok(low)
}

/// Copies of `items`, with array holes read as NIL.
pub(super) fn filled(ctx: &Context, items: &[Value]) -> Res<Vec<Value>> {
    let mut out = Vec::new();
    append_copies(ctx, &mut out, items, true)?;
    Ok(out)
}

/// The elements of an iterable, with array holes read as NIL.
pub(super) fn snapshot(ctx: &Context, v: &Value) -> Res<Vec<Value>> {
    if let Some(items) = read_items(v, |items| filled(ctx, items)) { return items; }
    let mut out = snapshot_holes(ctx, v)?;
    fill_holes(&mut out);
    Ok(out)
}

fn fill_holes(items: &mut [Value]) {
    for x in items {
        if x.tag() == abi::HOLE { *x = Value::NIL; }
    }
}

/// The elements of an iterable, array holes kept.
pub(super) fn snapshot_holes(ctx: &Context, v: &Value) -> Res<Vec<Value>> {
    if is_keyed(ctx, v) {
        let n = border(ctx, v)?;
        // The sequence part holds the keys it covers.
        let quick = v.read_table(|t| {
            let mut out = Vec::new();
            out.try_reserve(n).ok()?;
            for i in 1..=n {
                let item = &t.items[position(ctx, i as i64, t.items.len())?];
                out.push(if item.tag() == abi::HOLE { Value::NIL } else { item.clone() });
            }
            Some(out)
        }).flatten();
        if let Some(out) = quick { return Ok(out); }
        let mut out = Vec::new();
        reserve(ctx, &mut out, n)?;
        for i in 1..=n {
            out.push(ctx.raw_get(v, &Value::int(i as i64))?.unwrap_or(Value::NIL));
        }
        return Ok(out);
    }
    match read_items(v, |items| cloned(ctx, items)) {
        Some(r) => r,
        None => ctx.elements(v),
    }
}

/// What a program gets that iterates the value, with array holes read as NIL: a list can have a way of its own.
pub(super) fn iterated(ctx: &Context, v: &Value) -> Res<Vec<Value>> {
    if ctx.steps_plainly(v) { snapshot(ctx, v) } else { ctx.collect(v) }
}

/// A new sequence: a list, or a map keyed from one.
pub(super) fn sequence(ctx: &Context, items: Vec<Value>) -> Res<Value> {
    if !keyed_sequences(ctx) { return ctx.new_list(abi::LIST, items); }
    let map = ctx.new_list(abi::MAP, Vec::new())?;
    for (i, v) in items.into_iter().enumerate() {
        ctx.raw_set(&map, Value::int(i as i64 + 1), v)?;
    }
    Ok(map)
}

/// A new table for records with text keys: an object where text keys are fields, else a map.
#[cfg(any(feature = "aot-json", feature = "aot-regex"))]
pub(super) fn record(ctx: &Context) -> Res<Value> {
    ctx.new_table(Table::new(if ctx.rules().has(Rules::TEXT_KEYS) { abi::OBJECT } else { abi::MAP }))
}

/// The argument as text. Other values are displayed.
#[cfg(any(feature = "aot-json", feature = "aot-regex"))]
pub(super) fn text_value(ctx: &Context, v: &Value) -> Res<Value> {
    if v.is_text() { return Ok(v.clone()); }
    let s = ctx.display(v, false)?;
    ctx.new_spelled(&s)
}

// The only places that look inside a table. `Table` keeps the elements of
// lists and tuples in `items`, the prototype of objects in `proto`, and the
// frozen flag in `flags`.

/// Run `f` on the elements of a list, or of a keyed table's sequence part when they lie in one
/// run, borrowed in place. None when they do not, or when `f` declines. `f` runs while the table
/// is borrowed: it must not reach the program.
pub(super) fn with_sequence<T>(ctx: &Context, v: &Value, f: impl FnOnce(&[Value]) -> Option<T>) -> Res<Option<T>> {
    if !is_keyed(ctx, v) {
        return Ok(v.read_table(|t| matches!(t.kind, abi::LIST | abi::TUPLE).then(|| f(&t.items)).flatten()).flatten());
    }
    let n = border(ctx, v)?;
    Ok(v.read_table(|t| {
        if n == 0 { return f(&[]); }
        let first = position(ctx, 1, t.items.len())?;
        let run = t.items.get(first..first.checked_add(n)?)?;
        (position(ctx, n as i64, t.items.len())? == first + n - 1).then(|| f(run)).flatten()
    }).flatten())
}

/// Look at the elements of a list or tuple in place, holes included. None for anything else. Unlike
/// [`with_items`] it leaves what is cached about the table alone. `f` must not reach the program.
pub(super) fn read_items<T>(v: &Value, f: impl FnOnce(&[Value]) -> T) -> Option<T> {
    v.read_elements(|kind| matches!(kind, abi::LIST | abi::TUPLE), f)
}

pub(super) fn with_items<T>(v: &Value, f: impl FnOnce(&mut Vec<Value>) -> T) -> Option<T> {
    v.with_elements(|kind, _| matches!(kind, abi::LIST | abi::TUPLE), f)
}

pub(super) const READONLY: &str = "attempt to modify a readonly table";

/// Run on the elements of a mutable list.
pub(super) fn on_list<T>(ctx: &Context, v: &Value, f: impl FnOnce(&mut Vec<Value>) -> Res<T>) -> Res<T> {
    if is_keyed(ctx, v) {
        if is_frozen(v) { return ctx.detail(TYPE, READONLY); }
        let mut items = snapshot(ctx, v)?;
        let before = items.len();
        let result = f(&mut items)?;
        let after = items.len();
        for (i, item) in items.into_iter().enumerate() {
            ctx.raw_set(v, Value::int(i as i64 + 1), item)?;
        }
        for i in after..before {
            ctx.remove(v, &Value::int(i as i64 + 1))?;
        }
        return Ok(result);
    }
    match v.with_elements(|kind, frozen| kind == abi::LIST && !frozen, f) {
        Some(r) => r,
        None => if v.table_kind().is_some() { ctx.detail(TYPE, READONLY) } else { ctx.bad_argument(1, "table", Some(v)) },
    }
}

pub(super) fn is_frozen(v: &Value) -> bool {
    if let Some(fields) = v.with_function(|f| f.fields.clone()) { return is_frozen(&fields); }
    v.read_table(|t| t.frozen() || t.kind == abi::TUPLE || t.fixed_text_only()).unwrap_or(false)
}

pub(super) fn freeze(v: &Value) {
    v.with_table(|t| t.freeze());
}

pub(super) fn prototype(v: &Value) -> Value {
    v.read_table(|t| t.proto.clone()).unwrap_or(Value::NIL)
}

pub(super) fn new_cursor(ctx: &Context, cursor: super::table::Cursor) -> Res<Value> {
    ctx.object(Object::Iterator(ctx.boxed(cursor)?))
}

/// Whether the value is a text rather than a symbol, which is held as one.
pub(super) fn is_plain_text(v: &Value) -> bool { v.is_text() && !super::text::is_symbol(v) }

/// Whether the value is no object: it is empty, a bool, a number, a text or a symbol.
pub(super) fn is_primitive(ctx: &Context, v: &Value) -> bool {
    v.table_kind().is_none() && matches!(kind_of(ctx, v), abi::ON_NIL | abi::ON_NULL | abi::ON_BOOL | abi::ON_INTEGER
        | abi::ON_NUMBER | abi::ON_TEXT | abi::ON_SYMBOL | abi::ON_BIGINT)
}

/// Whether the value is no object and has no items either.
pub(super) fn is_atom(ctx: &Context, v: &Value) -> bool { !is_plain_text(v) && is_primitive(ctx, v) }

/// Every value an iterator produces.
pub(super) fn drain(ctx: &Context, iterator: &Value) -> Res<Vec<Value>> {
    let mut out = Vec::new();
    while let Some(v) = ctx.advance(iterator)? {
        ctx.push(&mut out, v)?;
    }
    Ok(out)
}

#[cfg(feature = "aot-lib-basic")]
#[cfg_attr(not(feature = "aot-specialize"), inline(never))]
#[cfg_attr(feature = "aot-specialize", inline(always))]
fn basic(ctx: &Context, id: Intrinsic, args: &[Value]) -> Res<Value> {
    use Intrinsic as I;
    match id {
        I::Invoke => ctx.call_free(&arg(args, 0), cloned(ctx, args.get(1..).unwrap_or(&[]))?),
        I::ComponentsText => components_text(ctx, &arg(args, 0)),
        I::TypeCode => Ok(int_out(ctx, type_code(ctx, &arg(args, 0)))),
        I::InvokeList => ctx.call_free(&arg(args, 0), ctx.collect(&arg(args, 1))?),
        I::FunctionName => function_name(ctx, &arg(args, 0)),
        I::FunctionSource => ctx.function_source(&arg(args, 0)),
        I::FunctionArity => function_arity(ctx, &arg(args, 0)),
        I::FunctionRequired => function_required(ctx, &arg(args, 0)),
        I::BindTrailing => bind_trailing(ctx, args),
        I::TypeLabel => {
            let table = arg(args, 0);
            let key = ctx.to_int(&arg(args, 1))? as u32;
            let value = ctx.to_int(&arg(args, 2))? as u32;
            table.with_table(|t| t.labels = (key, value));
            let mode = ctx.to_int(&arg(args, 4))?;
            if !arg(args, 5).is_nil() {
                table.with_table(|t| t.name = arg(args, 5));
            }
            if mode != 0 {
                if let Some(items) = with_items(&table, |items| items.clone()) {
                    let mut out = Vec::new();
                    reserve(ctx, &mut out, items.len())?;
                    for item in items {
                        out.push(coerce_element(ctx, item, mode)?);
                    }
                    let _ = with_items(&table, |items| *items = out);
                }
            }
            Ok(table)
        }
        I::SameNumberKind => {
            let (value, model) = (arg(args, 0), arg(args, 1));
            Ok(match (value.tag(), model.tag()) {
                (abi::NUM, abi::INT) => value.as_num().map_or(value.clone(), |n| Value::int(n as i64)),
                (abi::INT, abi::NUM) => value.as_num().map_or(value.clone(), Value::num),
                _ => value,
            })
        }
        I::IsShared => Ok(Value::bool(arg(args, 0).with_table(|t| matches!(t.kind, abi::LIST | abi::MAP | abi::OBJECT) && t.labels.0 & abi::LABEL_COPIED == 0).unwrap_or(false))),
        I::IsLabelled => Ok(Value::bool(arg(args, 0).with_table(|t| t.labels != (0, 0)).unwrap_or(false))),
        I::ListAssign => {
            let (list, source) = (arg(args, 0), arg(args, 1));
            let items = snapshot(ctx, &source)?;
            if with_items(&list, |v| *v = items).is_none() {
                return ctx.bad_argument(1, "table", args.first());
            }
            Ok(Value::NIL)
        }
        I::CallMethod => {
            let name = arg(args, 1);
            match ctx.lookup(&arg(args, 0), &name)? {
                Some(f) => ctx.call_free(&f, cloned(ctx, args.get(2..).unwrap_or(&[]))?),
                None => ctx.raise(abi::MISSING_FIELD),
            }
        }
        I::VariantText => {
            let mut out = String::new();
            variant_text(ctx, &arg(args, 0), &mut out, 0)?;
            ctx.new_text(&out)
        }
        I::TypeLabelClass => Ok(arg(args, 0).read_table(|t| t.name.clone()).unwrap_or(Value::NIL)),
        I::TypeLabelKey => Ok(int_out(ctx, arg(args, 0).with_table(|t| i64::from(t.labels.0)).unwrap_or(0))),
        I::TypeLabelValue => Ok(int_out(ctx, arg(args, 0).with_table(|t| i64::from(t.labels.1)).unwrap_or(0))),
        I::ParseHexColor => {
            let lenient = args.get(2).is_some_and(|v| v.as_bool() == Some(true));
            let nothing = || if lenient { sequence(ctx, Vec::new()) } else { Ok(Value::NIL) };
            let Some(text) = ctx.text_of(&arg(args, 0)).and_then(|t| t.str().map(String::from)) else { return nothing() };
            if let Some(names) = args.get(1).filter(|v| !v.is_nil()) {
                let spelled: String = text.chars().filter(|c| !matches!(c, ' ' | '_' | '-')).flat_map(char::to_lowercase).collect();
                let key = ctx.new_text(&spelled)?;
                if let Some(found) = ctx.raw_get(names, &key)? { return Ok(found); }
            }
            match lumen_common::hexcolor::parse_hex_rgba(&text) {
                Some(c) => sequence(ctx, c.iter().map(|&b| Value::num(f64::from(b) / 255.0)).collect()),
                None => nothing(),
            }
        }
        I::ListTruncateNumbers => {
            let list = arg(args, 0);
            let _ = with_items(&list, |items| {
                for x in items.iter_mut() {
                    if x.tag() == abi::NUM {
                        if let Some(n) = x.as_num() { *x = Value::int(n as i64); }
                    }
                }
            });
            Ok(list)
        }
        I::ListCoerceNumbers => {
            let list = arg(args, 0);
            let _ = with_items(&list, |items| {
                for x in items.iter_mut() {
                    let n = match x.tag() {
                        abi::INT => x.word().bits as i64 as f64,
                        abi::INT32 => f64::from(x.word().bits as u32 as i32),
                        _ => continue,
                    };
                    *x = Value::num(n);
                }
            });
            Ok(list)
        }
        I::RecordFailure => {
            ctx.state().failed.set(true);
            if ctx.state().failure.borrow().is_none() && !args.is_empty() {
                let message = ctx.display(&arg(args, 0), false)?;
                *ctx.state().failure.borrow_mut() = Some(message);
            }
            Ok(Value::NIL)
        }
        I::ClockWall => wall_time(ctx, args),
        I::DateParts => date_parts(ctx, args),
        I::DateFormat => date_format(ctx, args),
        I::TextFormatDirectives => super::text::format_directives(ctx, args),
        I::TextParseDelimited => super::text::parse_delimited_items(ctx, args),
        I::TextJoinDelimited => super::text::join_delimited_items(ctx, args),
        I::DateField => calendar_field(ctx, args),
        I::DateShift => date_shift(ctx, args),
        I::DateBetween => date_between(ctx, args),
        I::DateShiftMonths => date_shift_months(ctx, args),
        I::DateFromParts => {
            let (y, m, d) = (int_arg(ctx, args, 0)?, int_arg(ctx, args, 1)?, int_arg(ctx, args, 2)?);
            let real = (1..=12).contains(&m) && d >= 1 && d <= i64::from(lumen_common::civil::days_in_month(y, m as u8));
            Ok(if real { Value::int(lumen_common::civil::days_from_civil(y, m, d)) } else { Value::NIL })
        }
        I::DateDifference => {
            let (a, b) = (num_arg(ctx, args, 0)?, num_arg(ctx, args, 1).unwrap_or(0.0));
            Ok(Value::num(libm::trunc(a) - libm::trunc(b)))
        }
        I::Assert => check_assert(ctx, args),
        I::ToText => {
            if args.is_empty() && strict_calls(ctx) { return ctx.missing_argument(1, "value"); }
            text_of(ctx, args, false)
        }
        I::ToKey => {
            let v = arg(args, 0);
            let v = ctx.primitive(&v, "string")?.unwrap_or(v);
            if v.is_text() || v.as_num().is_some() { return Ok(v); }
            text_of(ctx, &[v], false)
        }
        I::ToRepresentation => text_of(ctx, args, true),
        I::NumberOf => to_number(ctx, args.get(..1).unwrap_or(args)),
        I::ToNumber => {
            if args.is_empty() && strict_calls(ctx) { return ctx.missing_argument(1, "value"); }
            to_number(ctx, args)
        }
        I::ToInteger => to_integer(ctx, args),
        I::ToBool => Ok(Value::bool(ctx.truthy(&arg(args, 0))?)),
        I::TypeName => type_name(ctx, &arg(args, 0)),
        I::Length => {
            let subject = arg(args, 0);
            if subject.as_num().is_some() && ctx.rules().has(Rules::TEXT_TO_NUMBER) {
                let shown = ctx.display(&subject, false)?;
                return Ok(int_out(ctx, shown.len() as i64));
            }
            Ok(int_out(ctx, ctx.length(&subject)? as i64))
        }
        I::Throw => throw(ctx, args),
        I::ProtectedCall => protected(ctx, args, None),
        I::ProtectedCallWith => protected(ctx, args, Some(arg(args, 1))),
        I::CallWithReceiver => call_with_receiver(ctx, args),
        I::ApplyWithReceiver => apply_with_receiver(ctx, args),
        I::ConstructorCall => {
            let direct = if let [f, object, list, target] = args { ctx.direct_initializer(f, object, list, target) } else { None };
            let result = match direct {
                Some(done) => done?,
                None => ctx.constructing(&arg(args, 3), &arg(args, 0), || apply_with_receiver(ctx, args))?,
            };
            Ok(if ctx.replaces_instance(&result) { result } else { Value::NIL })
        }
        I::Bind => bind(ctx, args, arg(args, 1), false),
        I::BindReceiver => bind(ctx, args, if ctx.wants_receiver(&arg(args, 0)) { arg(args, 1) } else { Value::HOLE }, true),
        I::ClassName => Ok(arg(args, 0).read_table(|t| t.name.clone()).unwrap_or(Value::NIL)),
        I::ClassChain => {
            let class = arg(args, 0);
            let ancestors = class.read_table(|t| t.linear.clone()).unwrap_or_default();
            let mut chain = Vec::new();
            reserve(ctx, &mut chain, ancestors.len() + 1)?;
            chain.push(class);
            chain.extend(ancestors);
            ctx.new_list(abi::LIST, chain)
        }
        _ => ctx.raise(UNSUPPORTED),
    }
}

fn check_assert(ctx: &Context, args: &[Value]) -> Res<Value> {
    let subject = arg(args, 0);
    if !args.is_empty() && ctx.truthy(&subject)? {
        return give(ctx, cloned(ctx, args)?);
    }
    if let Some(m) = opt(args, 1) {
        if strict_calls(ctx) && !m.is_text() && m.as_num().is_none() { return ctx.bad_argument(2, "string", Some(m)); }
    }
    let message = match opt(args, 1) {
        Some(m) => m.clone(),
        None if args.is_empty() => ctx.new_text("missing argument #1")?,
        None => ctx.new_text("assertion failed!")?,
    };
    let message = positioned(ctx, message, 1)?;
    ctx.raise_value(message)
}

/// A text message prefixed with the position of the function `level` frames up.
fn positioned(ctx: &Context, message: Value, level: usize) -> Res<Value> {
    if !message.is_text() { return Ok(message); }
    let Some(prefix) = ctx.position(level) else { return Ok(message) };
    let piece = ctx.display_bytes(&message, false)?;
    let mut bytes: Vec<u8> = Vec::new();
    reserve(ctx, &mut bytes, prefix.len() + piece.len())?;
    bytes.extend_from_slice(prefix.as_bytes());
    bytes.extend_from_slice(&piece);
    ctx.new_bytes(&bytes)
}

fn throw(ctx: &Context, args: &[Value]) -> Res<Value> {
    let level = match opt(args, 1) {
        Some(v) => usize::try_from(ctx.to_int(v)?).unwrap_or(0),
        None => 1,
    };
    let value = positioned(ctx, arg(args, 0), level)?;
    ctx.raise_value(value)
}

fn text_of(ctx: &Context, args: &[Value], quoted: bool) -> Res<Value> {
    let v = arg(args, 0);
    if !quoted && v.is_text() && !super::text::is_symbol(&v) { return Ok(v); }
    ctx.display_text(&v, quoted)
}

/// The number a value stands for, or None when it has none.
fn numeric_of(ctx: &Context, v: &Value) -> Option<Value> {
    let rules = ctx.rules();
    match v.tag() {
        abi::INT | abi::INT32 | abi::NUM | abi::FLOAT32 => Some(v.clone()),
        abi::BOOL if rules.counts_bools() => Some(Value::num(f64::from(u8::from(v.as_bool() == Some(true))))),
        abi::NULL if rules.has(Rules::COERCES_TO_NUMBER) => Some(Value::num(0.0)),
        _ => None,
    }
}

/// The value for an input that is no number: NaN, NIL, or an error.
fn not_a_number(ctx: &Context) -> Res<Value> {
    let rules = ctx.rules();
    if rules.has(Rules::COERCES_TO_NUMBER) { Ok(Value::num(f64::NAN)) }
    else if rules.has(Rules::MISSING_THROWS) { ctx.raise(abi::DOMAIN) }
    else { Ok(Value::NIL) }
}

/// Like [`not_a_number`], naming the text in the error of a language that throws on it.
/// `radix` is 0 for a number and the radix for an integer.
fn unparsable(ctx: &Context, text: &Value, radix: i64) -> Res<Value> {
    let rules = ctx.rules();
    if rules.has(Rules::UNPARSABLE_IS_ZERO) { return Ok(if radix == 0 { Value::num(0.0) } else { Value::int(0) }); }
    if !rules.has(Rules::MISSING_THROWS) || rules.has(Rules::COERCES_TO_NUMBER) { return not_a_number(ctx); }
    let shown = ctx.display(text, true)?;
    if radix == 0 { return ctx.raise_with(abi::DOMAIN, abi::MSG_NOT_NUMBER, alloc::vec![shown]); }
    ctx.raise_with(abi::DOMAIN, abi::MSG_NOT_INTEGER, alloc::vec![shown, alloc::format!("{radix}")])
}

fn to_number(ctx: &Context, args: &[Value]) -> Res<Value> {
    let v = arg(args, 0);
    #[cfg(feature = "aot-bigint")]
    if let Some(n) = ctx.big_float(&v) { return Ok(Value::num(n)); }
    if super::text::is_symbol(&v) { ctx.refuse_symbol("number")?; }
    if args.len() < 2 {
        if let Some(n) = super::table::counted(&v) { return Ok(Value::num(f64::from(n))); }
    }
    if let Some(base) = opt_int(ctx, args, 1)? {
        return match parse_radix(&ctx.display(&v, false)?, base) {
            Some(n) => Ok(int_out(ctx, n)),
            None => unparsable(ctx, &v, base),
        };
    }
    if let Some(n) = numeric_of(ctx, &v) {
        let integer = matches!(n.tag(), abi::INT | abi::INT32);
        return Ok(if integer && ctx.rules().has(Rules::FIELD_ROLES) { Value::num(n.word().bits as i64 as f64) } else { n });
    }
    if let Some(p) = ctx.primitive(&v, "number")? { return to_number(ctx, &[p]); }
    if let Some(done) = by_conversion_role(ctx, &v, &[Hook::ToFloat, Hook::ToIndex, Hook::ToInteger], true)? { return Ok(done); }
    if v.is_text() {
        return match super::number::converted(&ctx.display(&v, false)?, ctx.rules()) {
            Some(n) => Ok(Value::num(n)),
            None => unparsable(ctx, &v, 0),
        };
    }
    if v.is_nil() && !ctx.rules().has(Rules::MISSING_THROWS) && !ctx.rules().has(Rules::COERCES_TO_NUMBER) {
        return Ok(Value::NIL);
    }
    if abi::compound(v.tag()) && ctx.rules().has(Rules::COERCES_TO_NUMBER) {
        return Ok(Value::num(ctx.to_num(&v)?));
    }
    if ctx.rules().has(Rules::MISSING_THROWS) { return ctx.bad_argument(1, "number", Some(&v)); }
    not_a_number(ctx)
}

/// What an object answers through the first conversion role it defines, as a float when `float`.
fn by_conversion_role(ctx: &Context, v: &Value, roles: &[Hook], float: bool) -> Res<Option<Value>> {
    if v.table_kind() != Some(abi::OBJECT) { return Ok(None); }
    for role in roles {
        let Some(function) = ctx.hook(v, *role) else { continue };
        let answer = ctx.call_value(&function, vec![v.clone()])?;
        return Ok(Some(if float { Value::num(ctx.to_num(&answer)?) } else { answer }));
    }
    if let Some(inner) = ctx.unboxed(v) {
        let args = [inner];
        return Ok(Some(if float { to_number(ctx, &args)? } else { to_integer(ctx, &args)? }));
    }
    Ok(None)
}

fn to_integer(ctx: &Context, args: &[Value]) -> Res<Value> {
    let v = arg(args, 0);
    let rules = ctx.rules();
    #[cfg(feature = "aot-bigint")]
    if opt(args, 1).is_none() && ctx.is_big(&v) { return Ok(v); }
    if let Some(n) = numeric_of(ctx, &v) {
        let x = match n.tag() {
            abi::INT | abi::INT32 => return Ok(n),
            _ => n.as_num().unwrap_or(f64::NAN),
        };
        let t = libm::trunc(x);
        if !t.is_finite() {
            if rules.has(Rules::COERCES_TO_NUMBER) { return Ok(Value::num(if x.is_nan() { 0.0 } else { x })); }
            return ctx.raise(if x.is_nan() { abi::DOMAIN } else { abi::OVERFLOW });
        }
        return Ok(if rules.has(Rules::COERCES_TO_NUMBER) { Value::num(t) } else { float_to_int(ctx, t)? });
    }
    if let Some(done) = by_conversion_role(ctx, &v, &[Hook::ToInteger, Hook::ToIndex], false)? { return Ok(done); }
    if v.is_text() {
        let s = ctx.display(&v, false)?;
        let base = opt_int(ctx, args, 1)?;
        let radix = base.unwrap_or(10);
        return match parse_radix(&s, radix) {
            Some(n) => Ok(int_out(ctx, n)),
            None => {
                #[cfg(feature = "aot-bigint")]
                if rules.has(Rules::PROMOTE_INTEGERS) && ((2..=36).contains(&radix) || radix == 0) {
                    let big = ctx.dispatch(Intrinsic::IntegerParse, alloc::vec![v.clone(), Value::int(radix)])?;
                    if !big.is_nil() { return Ok(big); }
                }
                unparsable(ctx, &v, radix)
            }
        };
    }
    if rules.has(Rules::MISSING_THROWS) { return ctx.bad_argument(1, "number", Some(&v)); }
    Ok(Value::NIL)
}

pub(super) fn fits_int(x: f64) -> Option<i64> {
    (x >= -9.223_372_036_854_775_808e18 && x < 9.223_372_036_854_775_808e18).then_some(x as i64)
}

pub(super) fn float_to_int(ctx: &Context, x: f64) -> Res<Value> {
    match fits_int(x) {
        Some(i) => Ok(int_out(ctx, i)),
        None => {
            #[cfg(feature = "aot-bigint")]
            if ctx.rules().has(Rules::PROMOTE_INTEGERS) {
                return ctx.dispatch(Intrinsic::IntegerFromFloat, alloc::vec![Value::num(x)]);
            }
            ctx.raise(abi::OVERFLOW)
        }
    }
}

/// Digits of `base` (0 detects a prefix), optionally signed, with `_` separators.
pub(super) fn parse_radix(s: &str, base: i64) -> Option<i64> {
    let s = s.trim();
    let (negative, rest) = match s.as_bytes().first()? {
        b'-' => (true, &s[1..]),
        b'+' => (false, &s[1..]),
        _ => (false, s),
    };
    let lower = |p: &str| rest.as_bytes().get(..2).is_some_and(|b| b.eq_ignore_ascii_case(p.as_bytes()));
    let (base, digits) = match base {
        0 if lower("0x") => (16, &rest[2..]),
        0 if lower("0o") => (8, &rest[2..]),
        0 if lower("0b") => (2, &rest[2..]),
        0 => (10, rest),
        16 if lower("0x") => (16, &rest[2..]),
        8 if lower("0o") => (8, &rest[2..]),
        2 if lower("0b") => (2, &rest[2..]),
        2..=36 => (base as u32, rest),
        _ => return None,
    };
    let mut value: i64 = 0;
    let mut any = false;
    let mut previous_separator = digits.len() == rest.len();
    for c in digits.chars() {
        if c == '_' && !previous_separator { previous_separator = true; continue; }
        let d = c.to_digit(base as u32)?;
        previous_separator = false;
        any = true;
        value = value.checked_mul(i64::from(base))?.checked_sub(i64::from(d))?;
    }
    if !any || previous_separator { return None; }
    if negative { Some(value) } else { value.checked_neg() }
}

/// The tag of a scalar, and 16 plus the receiver kind of a reference.
fn type_code(ctx: &Context, v: &Value) -> i64 {
    if super::text::is_symbol(v) { return abi::SYMBOL_CODE; }
    #[cfg(feature = "aot-bigint")]
    if ctx.is_big(v) { return 16 + i64::from(abi::ON_BIGINT); }
    let _ = ctx;
    if abi::compound(v.tag()) { 16 + i64::from(receiver_kind(v).unwrap_or(abi::ON_OBJECT)) } else { i64::from(v.tag()) }
}

/// The parameters a call still gives a function after its bound arguments, and how many of them it must
/// give. The receiver of a method never counts. A receiver bound to a function without a receiver
/// register is its first argument.
fn function_parameters(ctx: &Context, f: &Value) -> Res<(usize, usize)> {
    // No declaration says how many arguments a method of the library takes.
    if f.tag() == abi::NATIVE && f.word().bits & abi::NATIVE_METHOD != 0 { return Ok((0, 0)); }
    let mut f = f.clone();
    let (mut arguments, mut receiver) = (0usize, false);
    for _ in 0..16 {
        let Some((index, target, given, bound)) =
            f.with_function(|g| (g.index, g.target.clone(), g.arguments.len() + g.trailing.len(), g.receiver.tag() != abi::HOLE))
        else { break };
        arguments += given;
        receiver |= bound;
        if target.handle().is_some() {
            f = target;
            continue;
        }
        let Some(info) = ctx.state().module.functions.get(index as usize) else { break };
        let slot = usize::from(info.flags & abi::METHOD_BODY != 0);
        let taken = arguments + usize::from(receiver && slot == 0);
        let left = |n: u16| usize::from(n).saturating_sub(slot).saturating_sub(taken);
        return Ok((left(info.params), left(info.required)));
    }
    ctx.raise(abi::NOT_CALLABLE)
}

fn function_arity(ctx: &Context, f: &Value) -> Res<Value> {
    Ok(int_out(ctx, function_parameters(ctx, f)?.0 as i64))
}

fn function_required(ctx: &Context, f: &Value) -> Res<Value> {
    Ok(int_out(ctx, function_parameters(ctx, f)?.1 as i64))
}

pub(super) fn function_name(ctx: &Context, f: &Value) -> Res<Value> {
    #[cfg(feature = "aot-bind")]
    if f.tag() == abi::NATIVE {
        if let Some(name) = ctx.bound_name(f.word().bits) { return ctx.new_text(name); }
    }
    if f.tag() == abi::NATIVE {
        // Methods of several kinds can be one function, which has the first name.
        let word = f.word().bits as u32;
        let module = &ctx.state().module;
        if let Some(&(_, name, _)) = module.methods.iter().find(|m| m.2 == word) { return Ok(ctx.constant(name).clone()); }
        return match module.unnamed.name_of(word).and_then(|name| core::str::from_utf8(name).ok()) {
            Some(name) => ctx.new_text(name),
            None => Ok(Value::NIL),
        };
    }
    let mut f = f.clone();
    for _ in 0..16 {
        let Some((index, target, told)) = f.with_function(|g| (g.index, g.target.clone(), g.told)) else { break };
        if cfg!(feature = "aot-lib-objects") && told {
            let name = match target.table_kind() { Some(_) => ctx.lookup(&target, &ctx.new_text("name")?)?.unwrap_or(Value::NIL), None => function_name(ctx, &target)? };
            let mut out = String::new();
            append(ctx, &mut out, "bound ")?;
            if name.is_text() { append(ctx, &mut out, &ctx.display(&name, false)?)?; }
            return ctx.new_text(&out);
        }
        if !target.is_nil() {
            f = target;
            continue;
        }
        let name = ctx.state().module.functions.get(index as usize).map(|i| i.name);
        return match name {
            Some(c) if c != abi::NONE => Ok(ctx.constant(c).clone()),
            _ if ctx.rules().has(Rules::EMPTY_NAMES) => ctx.new_text(""),
            _ => Ok(Value::NIL),
        };
    }
    Ok(Value::NIL)
}

fn components_text(ctx: &Context, v: &Value) -> Res<Value> {
    let mut out = String::new();
    append(ctx, &mut out, "(")?;
    for (i, field) in drain(ctx, &ctx.iterate(v, 0)?)?.iter().enumerate() {
        if i > 0 { append(ctx, &mut out, ", ")?; }
        let s = ctx.display(field, false)?;
        append(ctx, &mut out, &s)?;
    }
    append(ctx, &mut out, ")")?;
    ctx.new_text(&out)
}

fn default_kind_name(kind: u8) -> &'static str {
    match kind {
        abi::ON_NIL => "nil",
        abi::ON_BOOL => "boolean",
        abi::ON_INTEGER | abi::ON_NUMBER => "number",
        abi::ON_TEXT => "string",
        abi::ON_FUNCTION => "function",
        abi::ON_LIST => "list",
        abi::ON_MAP => "map",
        abi::ON_SET => "set",
        abi::ON_FROZEN_SET => "frozenset",
        abi::ON_TUPLE => "tuple",
        _ => "object",
    }
}

/// The kind the module's library names `v` by.
pub(super) fn kind_of(ctx: &Context, v: &Value) -> u8 {
    let named = |kind: u8| ctx.state().module.kind_names.iter().any(|(k, _)| *k == kind);
    #[cfg(feature = "aot-lib-objects")]
    let callable = ctx.rules().has(Rules::PROTOTYPE_FIELD)
        && match v.table_kind() {
            Some(abi::CLASS) => true,
            Some(abi::OBJECT) => ctx.hook(v, abi::Hook::Call).is_some(),
            _ => false,
        };
    match v.tag() {
        abi::REF | abi::TEXT if super::text::is_symbol(v) => abi::ON_SYMBOL,
        #[cfg(feature = "aot-bigint")]
        abi::REF | abi::BIG_UINT if ctx.is_big(v) && named(abi::ON_BIGINT) => abi::ON_BIGINT,
        #[cfg(feature = "aot-lib-objects")]
        abi::REF if callable => abi::ON_FUNCTION,
        abi::REF if v.read_table(|t| t.opaque) == Some(true) && named(abi::ON_OPAQUE) => abi::ON_OPAQUE,
        abi::REF if v.table_kind() == Some(abi::CLASS) && named(abi::ON_CLASS) => abi::ON_CLASS,
        abi::REF if v.table_kind() == Some(abi::VALUE) && named(abi::ON_VALUE) => abi::ON_VALUE,
        tag => abi::simple_type_kind(tag).or_else(|| receiver_kind(v)).unwrap_or(abi::ON_OBJECT),
    }
}

fn type_name(ctx: &Context, v: &Value) -> Res<Value> {
    let kind = kind_of(ctx, v);
    let names = &ctx.state().module.kind_names;
    let named = |k: u8| names.iter().find(|(kk, _)| *kk == k).map(|(_, c)| *c);
    let found = abi::declared_type_name(kind, v.tag(), named);
    match found {
        Some(c) => Ok(ctx.constant(c).clone()),
        None => ctx.new_text(default_kind_name(kind)),
    }
}

impl Context {
    /// [`Intrinsic::KindLabel`].
    fn kind_label(&self, v: &Value, all: bool) -> Option<Value> {
        let inner = v.read_table(|t| t.wrapped().cloned()).flatten();
        let v = inner.as_ref().unwrap_or(v);
        let kind = match v.tag() { abi::NULL => abi::ON_NULL, _ => table::receiver_kind(v)? };
        let name = match kind {
            _ if v.table_kind() == Some(abi::CLASS) => if all { abi::NAME_LABEL + abi::ON_FUNCTION } else { return None },
            abi::ON_TEXT if text::is_symbol(v) => abi::NAME_LABEL + abi::ON_SYMBOL,
            abi::ON_FUNCTION => {
                let flags = v.with_function(|f| f.index).and_then(|i| self.state().module.functions.get(i as usize)).map_or(0, |f| f.flags);
                match flags & (abi::GENERATOR_BODY | abi::ASYNC_BODY) {
                    0 if all => abi::NAME_LABEL + kind,
                    0 => return None,
                    body => abi::NAME_BODY + body as u8,
                }
            }
            abi::ON_TEXT if !all => return None,
            abi::ON_ITERATOR if self.t_steps_over_matches(v) => abi::NAME_STEPS + abi::ON_REGEX,
            abi::ON_ITERATOR => abi::NAME_STEPS + self.t_steps_over(v)?,
            #[cfg(feature = "aot-fiber")]
            abi::ON_FIBER => kind + if fiber::steps_wait(v) { abi::NAME_STEPS } else { abi::NAME_LABEL },
            #[cfg(feature = "aot-buffer")]
            abi::ON_TYPED => abi::NAME_VIEW + typed::elem_code(self.typed_info(v)?.kind),
            _ => abi::NAME_LABEL + kind,
        };
        let (_, constant) = self.state().module.kind_names.iter().find(|(k, _)| *k == name)?;
        Some(self.constant(*constant).clone())
    }

    /// The name the module gives the kind of `v`, for error messages.
    pub(super) fn kind_name(&self, v: &Value) -> String {
        #[cfg(feature = "aot-lib-objects")]
        if v.table_kind() == Some(abi::OBJECT) && self.rules().has(Rules::FIELD_ROLES) {
            let holder = self.t_holder(v, abi::OBJECT);
            if let Some(n) = holder.read_table(|t| t.name.clone()).filter(Value::is_text).and_then(|n| self.display(&n, false).ok()) {
                return n;
            }
        }
        type_name(self, v).ok().and_then(|n| self.display(&n, false).ok()).unwrap_or_default()
    }
}

fn protected(ctx: &Context, args: &[Value], handler: Option<Value>) -> Res<Value> {
    let skip = if handler.is_some() { 2 } else { 1 };
    let mut rest = Vec::new();
    reserve(ctx, &mut rest, args.len().saturating_sub(skip))?;
    rest.extend(args.iter().skip(skip).cloned());
    let target = arg(args, 0);
    let state = ctx.state();
    let saved = state.direct.get();
    if target.tag() == abi::NATIVE { state.direct.set(state.activations.borrow().len()); }
    let result = ctx.call_values(&target, rest);
    state.direct.set(saved);
    let values = match result {
        Ok(values) => return prefixed(ctx, true, values),
        Err(status) if status == EXCEPTION => alloc::vec![ctx.caught()?],
        Err(status) => return Err(status),
    };
    match handler {
        Some(h) => {
            let handled = ctx.call_values(&h, values)?;
            prefixed(ctx, false, handled)
        }
        None => prefixed(ctx, false, values),
    }
}

fn prefixed(ctx: &Context, ok: bool, values: Vec<Value>) -> Res<Value> {
    let mut out = Vec::new();
    reserve(ctx, &mut out, values.len() + 1)?;
    out.push(Value::bool(ok));
    out.extend(values);
    give(ctx, out)
}

fn call_with_receiver(ctx: &Context, args: &[Value]) -> Res<Value> {
    let f = arg(args, 0);
    let mut rest = Vec::new();
    reserve(ctx, &mut rest, args.len())?;
    rest.extend(ctx.receiver_for(&f, arg(args, 1))?);
    rest.extend(args.iter().skip(2).cloned());
    ctx.call_value(&f, rest)
}

fn apply_with_receiver(ctx: &Context, args: &[Value]) -> Res<Value> {
    let f = arg(args, 0);
    let mut call = Vec::new();
    if let Some(on) = ctx.receiver_for(&f, arg(args, 1))? { ctx.push(&mut call, on)?; }
    if let Some(list) = opt(args, 2) {
        if list.table_kind() == Some(abi::LIST) || !ctx.rules().has(Rules::ARRAY_LIKE_INPUTS) {
            for v in snapshot(ctx, list)? { ctx.push(&mut call, v)?; }
        } else if !list.is_empty() {
            append_arguments(ctx, list, &mut call)?;
        }
    }
    ctx.call_value(&f, call)
}

/// Append the arguments that a value which is no list holds for a call.
#[inline(never)]
fn append_arguments(ctx: &Context, list: &Value, call: &mut Vec<Value>) -> Res<()> {
    if is_primitive(ctx, list) { return ctx.raise_with(TYPE, abi::MSG_ARGUMENT_LIST, alloc::vec![ctx.kind_name(list)]); }
    let Some(n) = lists::indexed_length(ctx, list, false)? else {
        for v in snapshot(ctx, list)? { ctx.push(call, v)?; }
        return Ok(());
    };
    if call.try_reserve(n).is_err() { return ctx.oversized("array length"); }
    for i in 0..n { call.push(ctx.get(list, &index_out(ctx, i))?); }
    Ok(())
}

fn bind(ctx: &Context, args: &[Value], receiver: Value, told: bool) -> Res<Value> {
    let target = arg(args, 0);
    if !ctx.is_callable(&target) { return ctx.raise(abi::NOT_CALLABLE); }
    let mut arguments = Vec::new();
    reserve(ctx, &mut arguments, args.len().saturating_sub(2))?;
    arguments.extend(args.iter().skip(2).cloned());
    ctx.new_bound(Extras { receiver, target, arguments, told, ..Extras::NONE })
}

fn bind_trailing(ctx: &Context, args: &[Value]) -> Res<Value> {
    let target = arg(args, 0);
    if !ctx.is_callable(&target) { return ctx.raise(abi::NOT_CALLABLE); }
    let trailing = cloned(ctx, args.get(1..).unwrap_or(&[]))?;
    ctx.new_bound(Extras { target, trailing, ..Extras::NONE })
}

#[cfg(test)]
mod tests {
    use super::parse_radix;

    #[test]
    fn radix_parsing_handles_prefixes_signs_and_limits() {
        assert_eq!(parse_radix(" -0x1F ", 0), Some(-31));
        assert_eq!(parse_radix("1_000", 10), Some(1000));
        assert_eq!(parse_radix("_1", 10), None);
        assert_eq!(parse_radix("ff", 16), Some(255));
        assert_eq!(parse_radix("-9223372036854775808", 10), Some(i64::MIN));
        assert_eq!(parse_radix("9223372036854775808", 10), None);
        assert_eq!(parse_radix("12", 2), None);
        assert_eq!(parse_radix("", 10), None);
    }

    #[test]
    fn a_method_of_lists_runs_on_what_has_elements_and_a_length() {
        use super::*;
        use crate::managed::dynamic::image::tests::with_methods;
        let plain = Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::UTF16, abi::NumberFormat::Shortest)
            .with(Rules::DOUBLE_NUMBERS).with(Rules::FIELDS_ARE_KEYS).with(Rules::PROTOTYPE_FIELD).with(Rules::TEXT_KEYS);
        let methods = [(abi::ON_LIST, 0, Intrinsic::ListPush as u32), (abi::ON_LIST, 1, Intrinsic::ListPop as u32), (abi::ON_LIST, 2, Intrinsic::ListReverse as u32)];
        let names = ["push", "pop", "reverse", "length", "0", "1", "2"];
        with_methods(plain.with(Rules::ARRAY_LIKE_INPUTS), &names, &methods, |ctx| {
            let object = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let name = |i: usize| ctx.constant(i as u32).clone();
            for (key, n) in [(4, 5), (5, 6), (3, 2)] { ctx.raw_set(&object, name(key), Value::int(n)).unwrap(); }
            let held = || [3, 4, 5, 6].map(|key| ctx.lookup(&object, &name(key)).unwrap().and_then(|v| v.as_index()));
            ctx.dispatch(Intrinsic::ListPush, vec![object.clone(), Value::int(7)]).unwrap();
            assert_eq!(held(), [Some(3), Some(5), Some(6), Some(7)]);
            // What gives back its list gives back the object.
            assert!(ctx.dispatch(Intrinsic::ListReverse, vec![object.clone()]).unwrap().same(&object));
            assert_eq!(held(), [Some(3), Some(7), Some(6), Some(5)]);
            assert_eq!(ctx.dispatch(Intrinsic::ListPop, vec![object.clone()]).unwrap().as_index(), Some(5));
            assert_eq!(held(), [Some(2), Some(7), Some(6), None]);
        });
    }
}

impl Context {
    /// Seconds of a host clock, 0 when the host installed none.
    pub(super) fn read_clock(&self, source: u32) -> f64 {
        // SAFETY: the host promised the callback stays valid.
        self.clock.get().map_or(0.0, |read| unsafe { read(source) })
    }
}

fn date_field(ctx: &Context, table: &Value, name: &str, default: Option<f64>) -> Res<f64> {
    let key = ctx.new_text(name)?;
    let value = ctx.get(table, &key)?;
    if !value.is_nil() { return ctx.to_num(&value); }
    match default {
        Some(d) => Ok(d),
        None => ctx.detail(abi::TYPE, &alloc::format!("missing field '{name}' in date table")),
    }
}

fn wall_time(ctx: &Context, args: &[Value]) -> Res<Value> {
    let Some(table) = opt(args, 0) else { return Ok(Value::num(libm::floor(ctx.read_clock(1)))) };
    let tm = lumen_common::civil::Tm {
        year: date_field(ctx, table, "year", None)? as i64,
        mon: date_field(ctx, table, "month", None)? as i32,
        mday: date_field(ctx, table, "day", None)? as i32,
        hour: date_field(ctx, table, "hour", Some(12.0))? as i32,
        min: date_field(ctx, table, "min", Some(0.0))? as i32,
        sec: date_field(ctx, table, "sec", Some(0.0))? as i32,
        ..Default::default()
    };
    let seconds = tm.to_epoch_utc();
    Ok(if seconds < 0 { Value::NIL } else { Value::num(seconds as f64) })
}

fn date_format(ctx: &Context, args: &[Value]) -> Res<Value> {
    let pattern = ctx.display(&arg(args, 0), false)?;
    let total = libm::round(num_arg(ctx, args, 1)? * 1000.0);
    if !total.is_finite() || total.abs() > 2.5e14 { return ctx.raise(abi::DOMAIN); }
    let total = total as i64;
    let tm = lumen_common::civil::Tm::from_epoch(total.div_euclid(1000), 0);
    ctx.new_bytes(lumen_common::civil::format_pattern(&pattern, &tm, total.rem_euclid(1000)).as_bytes())
}

fn date_parts(ctx: &Context, args: &[Value]) -> Res<Value> {
    let format = match opt(args, 0) {
        Some(f) => ctx.display(f, false)?,
        None => String::from("%c"),
    };
    let seconds = match opt(args, 1) {
        Some(s) => ctx.to_num(s)?,
        None => ctx.read_clock(1),
    };
    let seconds = libm::floor(seconds);
    if seconds < 0.0 || seconds > 253_402_300_799.0 { return Ok(Value::NIL); }
    let tm = lumen_common::civil::Tm::from_epoch(seconds as i64, 0);
    let format = format.strip_prefix('!').unwrap_or(&format);
    if !format.starts_with("*t") {
        let mut chars = format.chars();
        while let Some(c) = chars.next() {
            if c != '%' { continue; }
            match chars.next() {
                Some(spec) if "aAbBcdHIjmMpSUwWxXyYZ%".contains(spec) => {}
                _ => return ctx.argument_error(abi::TYPE, 1, "invalid conversion specifier"),
            }
        }
        let zone = lumen_common::strftime::ZoneFields { name: String::from("UTC"), offset: Some(0), epoch: seconds as i64 };
        return ctx.new_bytes(lumen_common::strftime::strftime(format, &tm, &zone).as_bytes());
    }
    let table = ctx.new_table(Table::new(abi::MAP))?;
    let fields = [
        ("year", tm.year as f64), ("month", f64::from(tm.mon)), ("day", f64::from(tm.mday)),
        ("hour", f64::from(tm.hour)), ("min", f64::from(tm.min)), ("sec", f64::from(tm.sec)),
        ("wday", f64::from((tm.wday + 1) % 7 + 1)), ("yday", f64::from(tm.yday)),
    ];
    for (name, value) in fields {
        let key = ctx.new_text(name)?;
        ctx.set(&table, key, Value::num(value))?;
    }
    let key = ctx.new_text("isdst")?;
    ctx.set(&table, key, Value::bool(false))?;
    Ok(table)
}

impl Context {
    /// Raise `kind` with a complete message of the runtime's own wording.
    pub(super) fn detail<T>(&self, kind: u32, text: &str) -> Res<T> {
        self.raise_with(kind, abi::MSG_DETAIL, alloc::vec![String::from(text)])
    }

    #[cold]
    pub(super) fn zero_division<T>(&self) -> Res<T> { self.raise_with(abi::ZERO_DIVISION, abi::MSG_ZERO_DIVISION, Vec::new()) }

    /// Raise `kind` for a library argument at `position` that has a bad value.
    pub(super) fn argument_error<T>(&self, kind: u32, position: usize, text: &str) -> Res<T> {
        let full = alloc::format!("invalid argument #{position} to '{}' ({text})", self.native_name());
        self.detail(kind, &full)
    }

    /// Raise TYPE for the argument at `position` (one based) of a library function.
    pub(super) fn bad_argument<T>(&self, position: usize, expected: &str, got: Option<&Value>) -> Res<T> {
        let Some(got) = got else { return self.missing_argument(position, expected) };
        let operands = alloc::vec![alloc::format!("{position}"), String::from(expected), self.kind_name(got), self.native_name()];
        self.raise_with(abi::TYPE, abi::MSG_ARGUMENT, operands)
    }

    pub(super) fn missing_argument<T>(&self, position: usize, expected: &str) -> Res<T> {
        let operands = alloc::vec![alloc::format!("{position}"), String::from(expected), self.native_name()];
        self.raise_with(abi::TYPE, abi::MSG_MISSING, operands)
    }

    /// The name the module's library tables give the running intrinsic. Only error paths look it up.
    fn native_name(&self) -> String {
        let id = u64::from(self.state().native.get());
        #[cfg(feature = "aot-bind")]
        if let Some(name) = self.bound_name(id) { return String::from(name); }
        let globals = self.state().globals.clone();
        let found = maps::pairs(self, &globals).ok().and_then(|top| {
            for (name, value) in top {
                if value.tag() == abi::NATIVE && value.word().bits == id { return self.display(&name, false).ok(); }
                if value.table_kind().is_some() {
                    for (inner, member) in maps::pairs(self, &value).ok()? {
                        if member.tag() == abi::NATIVE && member.word().bits == id { return self.display(&inner, false).ok(); }
                    }
                }
            }
            None
        });
        found.unwrap_or_default()
    }
}

/// Languages whose library functions refuse a call with no argument at all.
pub(super) fn strict_calls(ctx: &Context) -> bool {
    let rules = ctx.rules();
    rules.index() == crate::aot_abi::ONE_BASED && rules.has(Rules::TEXT_TO_NUMBER)
}

/// An element as the element mode of a labelled list wants it: 1 widens integers to doubles,
/// 2 turns symbols into plain text, 3 turns plain text into symbols.
fn coerce_element(ctx: &Context, v: Value, mode: i64) -> Res<Value> {
    match mode {
        1 => Ok(match v.tag() {
            abi::INT | abi::INT32 => v.as_num().map_or(v.clone(), Value::num),
            _ => v,
        }),
        2 if super::text::is_symbol(&v) => {
            let text = ctx.text_of(&v).and_then(|t| t.str().map(String::from));
            match text {
                Some(s) => ctx.new_text(&s),
                None => Ok(v),
            }
        }
        3 if v.is_text() && !super::text::is_symbol(&v) => super::text::to_symbol(ctx, &[v]),
        _ => Ok(v),
    }
}

fn variant_text(ctx: &Context, v: &Value, out: &mut String, depth: u32) -> Res<()> {
    if depth > 64 { return ctx.raise(abi::TYPE); }
    if v.is_nil() { return append(ctx, out, "null"); }
    match v.table_kind() {
        Some(abi::LIST) => {
            append(ctx, out, "[")?;
            for (i, item) in snapshot(ctx, v)?.iter().enumerate() {
                if i > 0 { append(ctx, out, ", ")?; }
                variant_text(ctx, item, out, depth + 1)?;
            }
            append(ctx, out, "]")
        }
        Some(abi::MAP) => {
            let entries = maps::pairs(ctx, v)?;
            if entries.is_empty() { return append(ctx, out, "{}"); }
            append(ctx, out, "{\n")?;
            for (i, (key, value)) in entries.iter().enumerate() {
                if i > 0 { append(ctx, out, ",\n")?; }
                variant_text(ctx, key, out, depth + 1)?;
                append(ctx, out, ": ")?;
                variant_text(ctx, value, out, depth + 1)?;
            }
            append(ctx, out, "\n}")
        }
        _ => {
            let s = ctx.display(v, true)?;
            append(ctx, out, &s)
        }
    }
}

const MILLIS_PER_DAY: i64 = 86_400_000;

fn date_total(ctx: &Context, days: f64) -> Res<i64> {
    let total = libm::round(days * MILLIS_PER_DAY as f64);
    if !total.is_finite() || total.abs() > 9.0e18 { return ctx.raise(abi::DOMAIN); }
    Ok(total as i64)
}

/// `(value, field, origin)`: a part of a date and time counted in days from `origin` days
/// after 1970-01-01. The time of day of a negative value counts forward from midnight.
/// Fields: 0 year, 1 month, 2 day, 3 weekday (1 is Sunday), 4 hour, 5 minute, 6 second,
/// 7 millisecond, 8 whole days, 9 milliseconds of the day.
fn calendar_field(ctx: &Context, args: &[Value]) -> Res<Value> {
    let total = date_total(ctx, num_arg(ctx, args, 0)?)?;
    let (field, origin) = (int_arg(ctx, args, 1)?, int_arg(ctx, args, 2)?);
    let days = total / MILLIS_PER_DAY;
    let ms = (total % MILLIS_PER_DAY).abs();
    let since = days.saturating_add(origin);
    let (y, m, d) = lumen_common::civil::civil_from_days(since);
    Ok(Value::int(match field {
        0 => y,
        1 => m as i64,
        2 => d as i64,
        3 => (lumen_common::civil::iso_weekday(since) % 7) as i64 + 1,
        4 => ms / 3_600_000,
        5 => ms / 60_000 % 60,
        6 => ms / 1000 % 60,
        7 => ms % 1000,
        8 => days,
        9 => ms,
        _ => return ctx.raise(abi::DOMAIN),
    }))
}

/// `(value, amount, unit)`: `value` days moved by `amount` units of `unit` milliseconds.
fn date_shift(ctx: &Context, args: &[Value]) -> Res<Value> {
    let total = date_total(ctx, num_arg(ctx, args, 0)?)?;
    let shift = int_arg(ctx, args, 1)?.saturating_mul(int_arg(ctx, args, 2)?);
    Ok(Value::num(total.saturating_add(shift) as f64 / MILLIS_PER_DAY as f64))
}

/// `(a, b, unit)`: the whole `unit` milliseconds between two values in days.
fn date_between(ctx: &Context, args: &[Value]) -> Res<Value> {
    let unit = int_arg(ctx, args, 2)?;
    if unit <= 0 { return ctx.raise(abi::DOMAIN); }
    let a = date_total(ctx, num_arg(ctx, args, 0)?)?;
    let b = date_total(ctx, num_arg(ctx, args, 1)?)?;
    Ok(Value::int(a.saturating_sub(b).saturating_abs() / unit))
}

/// `(value, months, origin)`: the date moved by months, the day clamped to the month, the time
/// of day kept. NIL when the year leaves 1..9999.
fn date_shift_months(ctx: &Context, args: &[Value]) -> Res<Value> {
    let total = date_total(ctx, num_arg(ctx, args, 0)?)?;
    let (n, origin) = (int_arg(ctx, args, 1)?, int_arg(ctx, args, 2)?);
    let days = total / MILLIS_PER_DAY;
    let ms = (total % MILLIS_PER_DAY).abs();
    let (y, m, d) = lumen_common::civil::civil_from_days(days.saturating_add(origin));
    let months = y.saturating_mul(12).saturating_add(m as i64 - 1).saturating_add(n);
    let (ny, nm) = (months.div_euclid(12), months.rem_euclid(12) + 1);
    if !(1..=9999).contains(&ny) { return Ok(Value::NIL); }
    let nd = (d as i64).min(i64::from(lumen_common::civil::days_in_month(ny, nm as u8)));
    let date = (lumen_common::civil::days_from_civil(ny, nm, nd) - origin) as f64;
    let time = ms as f64 / MILLIS_PER_DAY as f64;
    Ok(Value::num(if date >= 0.0 { date + time } else { date - time }))
}
