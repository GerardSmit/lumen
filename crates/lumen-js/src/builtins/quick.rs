//! The usual case of natives, for calls that need no frame: no user code runs, nothing is thrown, and
//! a call that is not usual changes nothing. Native code calls them on words (see [`WordFn`]).

use super::array_fast::{array_at, array_concat, array_includes, array_index_of, array_join, array_shift, array_slice, finds_arrays, plain_len, shift_dense, store_len};
use super::collection_data::CollectionKind;
use super::array_iterates;
use super::collections::{LIST, MAP, SET, borrowed, cursor_of, kept_word, map_clear, map_delete, map_entries, map_keys, map_set_iter_next, map_values, set_clear, set_delete, set_entries, set_values};
use super::string_words::own_word;
use super::typedarray::{self, tad_fill, tad_slice, ta_set, ta_subarray};
use super::primitives::{nf_boolean, nf_number, nf_number_is_finite, nf_number_is_integer, nf_number_is_nan, nf_number_to_fixed, nf_number_to_precision, nf_number_to_string};
use super::globals::{nf_is_finite, nf_is_nan, nf_parse_float, nf_parse_int};
use super::{ta_buffer_get, ta_bytelength_get, ta_byteoffset_get, array_splice, nf_array_pop, nf_object_entries, nf_object_keys, nf_object_values, norm_index, pop_dense};
use super::{nf_array_is_array, nf_has_own_property, nf_object_assign, nf_object_get_prototype_of, nf_object_has_own, nf_object_is, nf_string, str_fast, StrFast};
use crate::bytecode::shared::emit::layout::{edge_word, internal_word, is_iterable, pop_word, COPY_WRITES, ELEMENT_WRITES, ENTRY_WRITES, LIST_WRITES, MATCH_WRITES, RECORD_WRITES, VIEW_WRITES};
use crate::bytecode::shared::emit::records::Entries;
use crate::interpreter::{Interp, MAX_STR_LEN};
use crate::lstr::LStr;
use crate::value::{Callable, Exotic, Gc, Kinds, NativeFn, Object, PackedValue, Value, PACK_STR};
use lumen_codegen::ir::AliasClass;
use lumen_vm::bytecode::jit::{ManyFn, WordFn, WordGives, WordInlineFn, WordMakes, WordMany};
use lumen_vm::bytecode::CodeTable;
use lumen_vm::heap::Ref;
use lumen_vm::table::packed_vec;
use std::cell::RefCell;
use std::sync::OnceLock;

type Own = fn(&mut Interp, &Value, &[Value]) -> Option<Value>;

/// How the usual case of a native runs.
#[derive(Clone, Copy)]
enum Run {
    Own(Own),
    /// One key, kept packed in native code.
    Delete(CollectionKind),
    /// Like `Own`, with the same guards for any number of arguments.
    Variadic(Own),
    /// As the native itself, which runs no code of the program where its arguments are no objects, nor
    /// what it is called on if it is a `method`.
    Itself { method: bool },
    /// On strings as [`str_fast`] does, else as the method itself.
    Text(StrFast),
}

impl Quick {
    // As a part of what calls it, so that no value goes through memory as a whole that was written in parts.
    #[inline(always)]
    fn run(&self, i: &mut Interp, this: &Value, args: &[Value]) -> Option<Value> {
        let method = match self.run {
            Run::Own(run) | Run::Variadic(run) => return run(i, this, args),
            Run::Delete(kind) => {
                let data = i.entries_of_mut(this.as_obj()?).filter(|data| data.kind() == kind)?;
                return Some(Value::Bool(data.remove(&args[0])));
            }
            Run::Text(kind) => {
                if let Value::Str(s) = this {
                    if let Some(v) = str_fast(kind, s, args) {
                        return Some(v);
                    }
                }
                true
            }
            Run::Itself { method } => method,
        };
        let object = |v: &Value| matches!(v, Value::Obj(_));
        if method && object(this) || args.iter().any(object) {
            return None;
        }
        // Of an error the ordinary call makes the one to throw, in its frame.
        let made = (self.native)(i, this.clone(), args);
        i.unless_stopped(made)
    }
}

struct Quick {
    native: NativeFn,
    run: Run,
    least: u8,
    args: u8,
    gives: WordGives,
    writes: &'static [AliasClass],
    releases: bool,
    spares_numbers: bool,
    makes: Option<WordMakes>,
    inline: Option<WordInlineFn>,
    counts: Option<Own>,
}

/// `q`, which may have the elements of what it copies borrowed.
const fn copying(q: Quick) -> Quick {
    Quick { writes: COPY_WRITES, ..q }
}

const fn releasing(q: Quick) -> Quick {
    Quick { releases: true, ..q }
}

const fn deleting(native: NativeFn, kind: CollectionKind) -> Quick {
    Quick {
        writes: ENTRY_WRITES,
        releases: true,
        spares_numbers: matches!(kind, CollectionKind::Set),
        ..pure(native, Run::Delete(kind), 1, 1, WordGives::Truth)
    }
}

/// `q`, which does what `counts` does but for the result, of which that gives only what it counts as in a condition.
const fn counting(q: Quick, counts: Own) -> Quick {
    Quick { counts: Some(counts), ..q }
}

const fn in_place(q: Quick, inline: WordInlineFn) -> Quick {
    Quick { inline: Some(inline), ..q }
}

const fn quick(native: NativeFn, run: Own, least: u8, args: u8, gives: WordGives, writes: &'static [AliasClass]) -> Quick {
    Quick { native, run: Run::Own(run), least, args, gives, writes, releases: false, spares_numbers: false, makes: None, inline: None, counts: None }
}

/// A native that runs as `run` says and changes nothing.
const fn pure(native: NativeFn, run: Run, least: u8, args: u8, gives: WordGives) -> Quick {
    let writes: &[AliasClass] = if matches!(gives, WordGives::Own) { LIST_WRITES } else { &[] };
    Quick { native, run, least, args, gives, writes, releases: false, spares_numbers: false, makes: None, inline: None, counts: None }
}

const fn method(native: NativeFn, least: u8, args: u8, gives: WordGives) -> Quick {
    pure(native, Run::Itself { method: true }, least, args, gives)
}

const fn function(native: NativeFn, least: u8, args: u8, gives: WordGives) -> Quick {
    pure(native, Run::Itself { method: false }, least, args, gives)
}

const fn text(native: NativeFn, kind: StrFast, least: u8, args: u8, gives: WordGives) -> Quick {
    pure(native, Run::Text(kind), least, args, gives)
}

/// The method `native` of Maps, Sets or arrays (`OF`) that makes an iterator.
const fn iterates<const OF: u8, const KIND: u8>(native: NativeFn) -> Quick {
    let makes = Some(WordMakes { of: Entries::<OF, KIND>::of, guard: is_iterable::<OF> });
    Quick { makes, ..quick(native, cursor::<OF, KIND>, 0, 0, WordGives::Own, LIST_WRITES) }
}

const COUNT: usize = 113;
static QUICK: [Quick; COUNT] = {
    use WordGives::{Kept, Number, Own, Truth};
    [
        quick(array_slice, slice, 0, 2, Own, COPY_WRITES),
        copying(pure(array_concat, Run::Variadic(concat), 0, 3, Own)),
        quick(array_join, join, 0, 1, Own, LIST_WRITES),
        quick(array_index_of, index_of, 1, 1, Number, &[]),
        quick(array_includes, includes, 1, 1, Truth, &[]),
        quick(nf_object_keys, keys, 1, 1, Own, LIST_WRITES),
        quick(nf_object_values, values, 1, 1, Own, LIST_WRITES),
        quick(nf_object_entries, entries, 1, 1, Own, LIST_WRITES),
        quick(tad_fill, fill, 1, 3, Kept, VIEW_WRITES),
        quick(ta_set, set, 1, 2, Kept, VIEW_WRITES),
        quick(ta_subarray, subarray, 0, 2, Own, LIST_WRITES),
        quick(tad_slice, view_slice, 0, 2, Own, LIST_WRITES),
        iterates::<SET, 0>(set_values),
        iterates::<SET, 2>(set_entries),
        iterates::<MAP, 0>(map_values),
        iterates::<MAP, 1>(map_keys),
        iterates::<MAP, 2>(map_entries),
        iterates::<LIST, 0>(array_iterates::<0>),
        iterates::<LIST, 1>(array_iterates::<1>),
        iterates::<LIST, 2>(array_iterates::<2>),
        quick(nf_number, number, 1, 1, Number, &[]),
        deleting(map_delete, CollectionKind::Map),
        deleting(set_delete, CollectionKind::Set),
        counting(releasing(quick(array_splice, splice, 1, 3, Own, ELEMENT_WRITES)), |i, this, a| {
            removed(i, this, a, |p, from, count, added| {
                p.splice(from, count, added.iter().cloned().map(PackedValue::pack))
            }).map(|_| Value::Bool(true))
        }),
        quick(array_at, at, 1, 1, Kept, &[]),
        quick(ta_buffer_get, view_buffer, 0, 0, Kept, &[]),
        quick(ta_byteoffset_get, view_offset, 0, 0, Number, &[]),
        quick(ta_bytelength_get, view_bytes, 0, 0, Number, &[]),
        in_place(quick(nf_array_pop, pop, 0, 0, Own, ELEMENT_WRITES), pop_word),
        quick(array_shift, shift, 0, 0, Own, ELEMENT_WRITES),
        releasing(quick(map_clear, clear::<false>, 0, 0, Kept, ENTRY_WRITES)),
        releasing(quick(set_clear, clear::<true>, 0, 0, Kept, ENTRY_WRITES)),
        quick(nf_number_is_finite, |_, _, a| tests(a, f64::is_finite), 1, 1, Truth, &[]),
        quick(nf_number_is_nan, |_, _, a| tests(a, f64::is_nan), 1, 1, Truth, &[]),
        quick(nf_number_is_integer, |_, _, a| tests(a, |n| n.is_finite() && n.fract() == 0.0), 1, 1, Truth, &[]),
        text(super::nf_str_index_of, StrFast::IndexOf, 1, 2, Number),
        in_place(text(super::nf_str_starts_with, StrFast::StartsWith, 1, 2, Truth), edge_word::<true>),
        in_place(text(super::nf_str_ends_with, StrFast::EndsWith, 1, 2, Truth), edge_word::<false>),
        text(super::nf_str_includes, StrFast::Includes, 1, 2, Truth),
        text(super::nf_string_slice, StrFast::Slice, 0, 2, Own),
        text(super::nf_str_trim, StrFast::Trim, 0, 0, Own),
        text(super::nf_str_trim_start, StrFast::TrimStart, 0, 0, Own),
        text(super::nf_str_trim_end, StrFast::TrimEnd, 0, 0, Own),
        text(super::nf_str_repeat, StrFast::Repeat, 1, 1, Own),
        text(super::nf_str_at, StrFast::At, 1, 1, Own),
        text(super::nf_str_to_upper_case, StrFast::ToUpperCase, 0, 0, Own),
        text(super::nf_str_to_lower_case, StrFast::ToLowerCase, 0, 0, Own),
        method(super::nf_str_pad_start, 1, 2, Own),
        method(super::nf_str_pad_end, 1, 2, Own),
        quick(super::nf_string_split, super::regexp::strings::quick_split, 1, 2, Own, MATCH_WRITES),
        quick(super::nf_string_replace, |i, this, a| super::replace::quick_replace(i, this, a, false), 2, 2, Own, MATCH_WRITES),
        quick(super::nf_str_replace_all, |i, this, a| super::replace::quick_replace(i, this, a, true), 2, 2, Own, MATCH_WRITES),
        counting(quick(super::nf_string_match, super::regexp::usual::quick::string_match, 1, 1, Own, MATCH_WRITES), super::regexp::usual::quick::string_matches),
        quick(super::nf_string_search, super::regexp::usual::quick::search, 1, 1, Number, MATCH_WRITES),
        counting(quick(super::regexp::regexp_exec, super::regexp::usual::quick::exec, 1, 1, Own, MATCH_WRITES), super::regexp::usual::quick::matches),
        quick(super::regexp::re_test, super::regexp::usual::quick::test, 1, 1, Truth, MATCH_WRITES),
        method(super::nf_str_last_index_of, 1, 2, Number),
        method(super::nf_str_substr, 1, 2, Own),
        method(super::string_substring::substring, 1, 2, Own),
        method(super::nf_str_locale_compare, 1, 1, Number),
        method(super::nf_str_concat, 1, 2, Own),
        method(super::nf_str_normalize, 0, 1, Own),
        method(nf_number_to_string, 0, 1, Own),
        method(nf_number_to_fixed, 0, 1, Own),
        method(nf_number_to_precision, 0, 1, Own),
        function(nf_parse_int, 1, 2, Number),
        function(nf_parse_float, 1, 1, Number),
        function(nf_is_nan, 1, 1, Truth),
        function(nf_is_finite, 1, 1, Truth),
        function(super::nf_string_from_char_code, 1, 2, Own),
        function(super::nf_string_from_code_point, 1, 2, Own),
        quick(nf_string, string, 0, 1, Own, LIST_WRITES),
        quick(nf_boolean, |i, _, a| Some(Value::Bool(i.to_boolean(&a[0]))), 1, 1, Truth, &[]),
        quick(nf_object_is, |_, _, a| Some(Value::Bool(super::same_value(&a[0], &a[1]))), 2, 2, Truth, &[]),
        // What time it is, and the next random number, are not read twice.
        quick(super::date::nf_date_now, |_, _, _| Some(Value::Num(super::date::now_ms())), 0, 0, Number, LIST_WRITES),
        quick(super::math::nf_math_random, |_, _, _| Some(Value::Num(super::next_random())), 0, 0, Number, LIST_WRITES),
        quick(nf_array_is_array, is_array, 1, 1, Truth, &[]),
        quick(nf_object_get_prototype_of, prototype_of, 1, 1, Kept, &[]),
        quick(nf_has_own_property, |i, this, a| has_own(i, this, &a[0]), 1, 1, Truth, &[]),
        quick(nf_object_has_own, |i, _, a| has_own(i, &a[0], &a[1]), 2, 2, Truth, &[]),
        releasing(quick(nf_object_assign, assign, 2, 2, Own, RECORD_WRITES)),
        quick(super::array_fast::array_unshift, unshift, 1, 1, Number, ELEMENT_WRITES),
        in_place(function(super::date::nf_date_get_time, 0, 0, Number), internal_word::<{ Exotic::Date as u8 }>),
        function(super::date::nf_date_get_timezone_offset, 0, 0, Number),
        function(super::date::nf_date_get::<0, true>, 0, 0, Number),
        function(super::date::nf_date_get::<1, true>, 0, 0, Number),
        function(super::date::nf_date_get::<2, true>, 0, 0, Number),
        function(super::date::nf_date_get::<3, true>, 0, 0, Number),
        function(super::date::nf_date_get::<4, true>, 0, 0, Number),
        function(super::date::nf_date_get::<5, true>, 0, 0, Number),
        function(super::date::nf_date_get::<6, true>, 0, 0, Number),
        function(super::date::nf_date_get::<7, true>, 0, 0, Number),
        function(super::date::nf_date_get::<0, false>, 0, 0, Number),
        function(super::date::nf_date_get::<1, false>, 0, 0, Number),
        function(super::date::nf_date_get::<2, false>, 0, 0, Number),
        function(super::date::nf_date_get::<3, false>, 0, 0, Number),
        function(super::date::nf_date_get::<4, false>, 0, 0, Number),
        function(super::date::nf_date_get::<5, false>, 0, 0, Number),
        function(super::date::nf_date_get::<6, false>, 0, 0, Number),
        function(super::date::nf_date_get::<7, false>, 0, 0, Number),
        function(super::primitives::nf_number_value_of, 0, 0, Number),
        function(super::primitives::nf_boolean_value_of, 0, 0, Truth),
        function(super::primitives::nf_boolean_to_string, 0, 0, Own),
        function(super::nf_string_value_of, 0, 0, Kept),
        function(super::regexp::re_has_indices_get, 0, 0, Kept),
        function(super::regexp::re_global_get, 0, 0, Kept),
        function(super::regexp::re_ignore_case_get, 0, 0, Kept),
        function(super::regexp::re_multiline_get, 0, 0, Kept),
        function(super::regexp::re_dot_all_get, 0, 0, Kept),
        function(super::regexp::re_unicode_get, 0, 0, Kept),
        function(super::regexp::re_unicode_sets_get, 0, 0, Kept),
        function(super::regexp::re_sticky_get, 0, 0, Kept),
        function(super::regexp::re_source_get, 0, 0, Own),
    ]
};

/// A native constructor, and what makes in its usual case what `new` of it gives: from the `prototype` it has and the
/// arguments. `None`, nothing having changed, when the constructor itself has to run.
pub(super) type Maker = (NativeFn, fn(&mut Interp, Gc, &[Value]) -> Option<Value>);

/// `new Array(..)`: of its arguments, or as long as the one number says.
const ARRAYS: [Maker; 1] = [(super::nf_array_ctor, |_, proto, args| {
    if let [Value::Num(n)] = args {
        let len = *n as u32;
        return (f64::from(len) == *n).then(|| Value::Obj(Object::new_array_of_length(Some(proto), len)));
    }
    Some(Value::Obj(Object::new_array_from_iter(Some(proto), args.iter().cloned())))
})];

static MAKERS: [&[Maker]; 4] = [&ARRAYS, &super::collections::MAKERS, &typedarray::MAKERS, &super::date::MAKERS];

/// `new callee(...args)` for a native constructor in its usual case.
pub(crate) fn construct(i: &mut Interp, callee: &Value, args: &[Value]) -> Option<Value> {
    let Value::Obj(f) = callee else { return None };
    let (make, proto) = {
        let b = f.try_borrow().ok()?;
        let Callable::Native(native) = b.call else { return None };
        let make = maker(native)?;
        let proto = i.maker_proto.get(&b.props, "prototype").filter(|p| !p.accessor())?.value();
        let Value::Obj(proto) = proto else { return None };
        (make, proto)
    };
    make(i, proto, args)
}

fn maker(f: NativeFn) -> Option<fn(&mut Interp, Gc, &[Value]) -> Option<Value>> {
    MAKERS.iter().copied().flatten().find(|m| m.0 as usize == f as usize).map(|m| m.1)
}

/// [`construct`] by the constructor `f`, which is its receiver, on words.
pub(crate) fn make_fn(f: NativeFn) -> Option<WordFn> {
    maker(f)?;
    Some(WordFn {
        call: made,
        inline: None,
        args: 3,
        least: 0,
        gives: WordGives::Own,
        writes: RECORD_WRITES,
        caches: &[],
        releases: false,
        spares_numbers: false,
        makes: None,
        wide: Some(made_wide),
        many: None,
        counts: None,
    })
}

unsafe extern "C" fn made(lang: *mut u8, f: u64, a: u64, b: u64) -> u64 {
    own_word(on_words(lang, f, [a, b], construct))
}

unsafe extern "C" fn made_wide(lang: *mut u8, f: u64, a: u64, b: u64, c: u64) -> u64 {
    own_word(on_words(lang, f, [a, b, c], construct))
}

#[inline]
fn find(f: NativeFn) -> Option<usize> {
    static NUMBERS: OnceLock<CodeTable<usize>> = OnceLock::new();
    let numbers = NUMBERS.get_or_init(|| CodeTable::new(&QUICK.iter().enumerate().map(|(k, q)| (q.native as usize, k)).collect::<Vec<_>>()));
    numbers.get(f as usize).copied()
}

/// The usual case of a call of `f`; `None`, nothing having changed, when the ordinary call is needed.
pub(crate) fn try_call(i: &mut Interp, f: NativeFn, this: &Value, args: &[Value]) -> Option<Value> {
    let q = &QUICK[find(f)?];
    let fits = args.len() <= usize::from(q.args) || matches!(q.run, Run::Variadic(_));
    (fits && args.len() >= usize::from(q.least)).then(|| q.run(i, this, args))?
}

/// A [`Quick`] for native code.
struct Entry {
    call: unsafe extern "C" fn(*mut u8, u64, u64, u64) -> u64,
    wide: unsafe extern "C" fn(*mut u8, u64, u64, u64, u64) -> u64,
    many: ManyFn,
    counts: unsafe extern "C" fn(*mut u8, u64, u64, u64) -> u64,
}

const fn entry<const K: usize>() -> Entry {
    Entry { call: word::<K>, wide: wide_word::<K>, many: many_words::<K>, counts: counted::<K> }
}

macro_rules! entries {
    ($($k:literal)*) => { [$(entry::<$k>()),*] };
}

static ENTRIES: [Entry; COUNT] = entries!(
    0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30 31 32 33 34 35 36 37 38 39
    40 41 42 43 44 45 46 47 48 49 50 51 52 53 54 55 56 57 58 59 60 61 62 63 64 65 66 67 68 69 70 71 72 73 74 75 76 77 78 79
    80 81 82 83 84 85 86 87 88 89 90 91 92 93 94 95 96 97 98 99 100 101 102 103 104 105 106 107 108 109 110 111 112
);

pub(crate) fn word_fn(f: NativeFn) -> Option<WordFn> {
    let at = find(f)?;
    let (q, entry) = (&QUICK[at], &ENTRIES[at]);
    let Quick { args, least, gives, writes, releases, makes, inline, .. } = *q;
    // A fixed guarded entry can only see the arguments it declared.
    let many = (!matches!(q.run, Run::Own(_) | Run::Delete(_))).then_some(WordMany { call: entry.many, adds: None, move_one: None });
    let wide = (args > 2).then_some(entry.wide);
    Some(WordFn { call: entry.call, inline, args, least, gives, writes, caches: &[], releases, spares_numbers: q.spares_numbers, makes, wide, many, counts: q.counts.map(|_| entry.counts) })
}

// Which native it is is known here, so that it runs as a part of these where it is small.
unsafe extern "C" fn word<const K: usize>(lang: *mut u8, this: u64, a: u64, b: u64) -> u64 {
    if let Run::Delete(kind) = QUICK[K].run {
        if a == HOLE || crate::bytecode::shared::emit::records::record_busy(lang) {
            return HOLE;
        }
        // SAFETY: the JIT uses the release policy of `deleting` for this entry.
        return super::collections::delete_word(this, a, kind);
    }
    if let (Run::Text(kind), HOLE) = (QUICK[K].run, b) {
        if let Some(found) = search_word(kind, this, a) {
            return found;
        }
    }
    words(lang, &QUICK[K], this, [a, b])
}

/// What [`str_fast`] gives for the string `this` and nothing but the string `part` to look for in it.
///
/// # Safety
/// The words are of live values.
#[inline(always)]
unsafe fn search_word(kind: StrFast, this: u64, part: u64) -> Option<u64> {
    if !matches!(kind, StrFast::IndexOf | StrFast::Includes | StrFast::StartsWith | StrFast::EndsWith) {
        return None;
    }
    let text = |word: u64| std::mem::ManuallyDrop::new(PackedValue::from_bits(word)).handle::<LStr>(PACK_STR);
    let (this, part) = (text(this)?, text(part)?);
    if !this.ascii_hint() {
        return None;
    }
    let (this, part) = (this.as_bytes(), part.as_bytes());
    Some(kept_word(Some(match kind {
        StrFast::StartsWith => Value::Bool(this.starts_with(part)),
        StrFast::EndsWith => Value::Bool(this.ends_with(part)),
        StrFast::Includes => Value::Bool(lumen_common::search::find(this, part).is_some()),
        _ => Value::Num(lumen_common::search::find(this, part).map_or(-1.0, |at| at as f64)),
    })))
}

unsafe extern "C" fn wide_word<const K: usize>(lang: *mut u8, this: u64, a: u64, b: u64, c: u64) -> u64 {
    words(lang, &QUICK[K], this, [a, b, c])
}

unsafe extern "C" fn many_words<const K: usize>(lang: *mut u8, this: u64, args: *const u64, n: usize) -> u64 {
    many(lang, &QUICK[K], this, std::slice::from_raw_parts(args, n))
}

unsafe extern "C" fn counted<const K: usize>(lang: *mut u8, this: u64, a: u64, b: u64) -> u64 {
    kept_word(on_words(lang, this, [a, b], |i, this, args| QUICK[K].counts?(i, this, args)))
}

#[inline(never)]
unsafe fn many(lang: *mut u8, q: &Quick, this: u64, args: &[u64]) -> u64 {
    answer(q, with_borrowed(args, |args| on_values(lang, this, args, |i, this, args| q.run(i, this, args))))
}

/// `run` with the values of `words`.
///
/// # Safety
/// The words are of live values.
pub(crate) unsafe fn with_borrowed<R>(words: &[u64], run: impl FnOnce(&[Value]) -> R) -> R {
    let args: Vec<_> = words.iter().map(|&w| borrowed(w)).collect();
    // SAFETY: `ManuallyDrop` has the layout of what it holds.
    run(std::slice::from_raw_parts(args.as_ptr().cast::<Value>(), args.len()))
}

/// The word of what `q` gives, called on the word `this` with those of `given` that are no holes.
///
/// # Safety
/// `lang` is the language, and the words are of live values.
#[inline(always)]
unsafe fn words<const N: usize>(lang: *mut u8, q: &Quick, this: u64, given: [u64; N]) -> u64 {
    answer(q, on_words(lang, this, given, |i, this, args| q.run(i, this, args)))
}

#[inline(always)]
fn answer(q: &Quick, v: Option<Value>) -> u64 {
    if matches!(q.gives, WordGives::Own) { own_word(v) } else { kept_word(v) }
}

const HOLE: u64 = <crate::value::JsPack as lumen_vm::value::PackSpec>::HOLE;

/// What `run` gives for the word `this` and those of `given` that are no holes.
///
/// # Safety
/// As for [`words`].
#[inline(always)]
pub(crate) unsafe fn on_words<const N: usize>(
    lang: *mut u8, this: u64, given: [u64; N], run: impl FnOnce(&mut Interp, &Value, &[Value]) -> Option<Value>,
) -> Option<Value> {
    let mut n = 0;
    let mut args = [const { std::mem::ManuallyDrop::new(Value::Undefined) }; N];
    while n < N && given[n] != HOLE {
        args[n] = borrowed(given[n]);
        n += 1;
    }
    // SAFETY: `ManuallyDrop` has the layout of what it holds.
    on_values(lang, this, std::slice::from_raw_parts(args.as_ptr().cast::<Value>(), n), run)
}

/// [`on_words`] with the values themselves.
#[inline(always)]
pub(crate) unsafe fn on_values(
    lang: *mut u8, this: u64, args: &[Value], run: impl FnOnce(&mut Interp, &Value, &[Value]) -> Option<Value>,
) -> Option<Value> {
    let i = &mut (*(lang as *mut crate::bytecode::shared::JsLang)).0;
    if i.terminating || lumen_common::buffer::gc_pressure() {
        return None;
    }
    // A free function is called on nothing.
    let this = if this == HOLE { std::mem::ManuallyDrop::new(Value::Undefined) } else { borrowed(this) };
    run(i, &this, args)
}

/// Objects that have not changed since something about them was found out.
pub(crate) struct Unchanged {
    /// The first of them, a prototype.
    proto: usize,
    flags: Vec<lumen_vm::heap::Flag>,
}

impl Unchanged {
    fn of(objects: &[&Gc]) -> Option<Unchanged> {
        let flags = objects.iter().map(|o| o.watch()).collect::<Option<Vec<_>>>()?;
        Some(Unchanged { proto: Gc::as_ptr(objects[0]) as usize, flags })
    }

    #[inline]
    fn holds(&self, proto: &Gc) -> bool {
        self.proto == Gc::as_ptr(proto) as usize && self.flags.iter().all(|f| f.holds())
    }
}

/// What was found out about the realm's own prototypes.
#[derive(Default)]
pub(crate) struct Proofs {
    /// The prototype of arrays makes arrays in turn, and neither it nor its own says that arrays are not
    /// spread.
    arrays: RefCell<Option<Unchanged>>,
    /// The text of an array is that of its elements with commas between them.
    joined: RefCell<Option<Unchanged>>,
    /// Views of one kind make views of that kind, and their `buffer` is the usual one.
    views: RefCell<Vec<(crate::value::TaKind, Unchanged)>>,
    /// A loop over an iterator of a Map or Set runs the `next` it was made with, and nothing else.
    cursors: RefCell<Vec<Unchanged>>,
    /// The same of the iterators over the matches of a RegExp.
    match_iterators: RefCell<Option<Unchanged>>,
    /// Arrays inherit no property that is named as a number is written, but for elements.
    numbers: RefCell<Option<Unchanged>>,
}

/// Whether the array `o` has no property named as the number `n` that is no index, nor inherits one.
#[inline]
pub(crate) fn lacks_number(i: &Interp, o: &Gc) -> bool {
    let known = || i.lang.quick.numbers.borrow().as_ref().is_some_and(|p| p.holds(&i.array_proto));
    bare_array(i, o).is_some() && (known() || numbers_proof(i).is_some())
}

#[cold]
fn numbers_proof(i: &Interp) -> Option<()> {
    let b = i.array_proto.try_borrow().ok()?;
    let above = b.proto.as_ref()?;
    let top = above.try_borrow().ok()?;
    let number = |name: &str| name.starts_with(|c: char| c == '-' || c.is_ascii_digit()) || matches!(name, "NaN" | "Infinity");
    let plain = |b: &Object| b.ic_plain.get() && !b.props.iter_named().any(|(name, _)| number(name));
    if !plain(&b) || !plain(&top) || top.proto.is_some() {
        return None;
    }
    *i.lang.quick.numbers.borrow_mut() = Some(Unchanged::of(&[&i.array_proto, above])?);
    Some(())
}

fn pop(i: &mut Interp, this: &Value, _: &[Value]) -> Option<Value> {
    pop_dense(i, this)
}

fn shift(i: &mut Interp, this: &Value, _: &[Value]) -> Option<Value> {
    shift_dense(i, this)
}

fn at(_: &mut Interp, this: &Value, args: &[Value]) -> Option<Value> {
    let (Value::Obj(o), Value::Num(n)) = (this, &args[0]) else { return None };
    let b = o.try_borrow().ok().filter(|b| matches!(b.exotic, Exotic::Array) && b.ic_plain.get())?;
    let all = b.props.packed_elements()?;
    if !matches!(b.props.length_property()?.value(), Value::Num(len) if len == all.len() as f64) {
        return None;
    }
    let n = if n.is_nan() { 0.0 } else { n.trunc() };
    let k = if n < 0.0 { all.len() as f64 + n } else { n };
    if k < 0.0 || k >= all.len() as f64 {
        return Some(Value::Undefined);
    }
    Some(&all[k as usize]).filter(|v| !v.is_hole()).map(PackedValue::unpack)
}

/// The view `this`, what it views, and how many elements it has.
fn view(i: &Interp, this: &Value) -> Option<(usize, crate::value::TaInfo, usize)> {
    let Value::Obj(o) = this else { return None };
    let at = Gc::as_ptr(o) as usize;
    let info = *i.typed_arrays.get(&at)?;
    Some((at, info, i.ta_len(&info)?))
}

/// [`typedarray::win_span`] of `this`, when it has a record.
fn span(this: &Value) -> Option<(usize, usize, usize)> {
    typedarray::win_span(this.as_obj()?)
}

fn view_buffer(i: &mut Interp, this: &Value, _: &[Value]) -> Option<Value> {
    let at = match span(this) {
        Some(_) => Gc::as_ptr(this.as_obj()?) as usize,
        None => view(i, this)?.0,
    };
    i.ta_buffer.get(&at).cloned()
}

fn view_offset(i: &mut Interp, this: &Value, _: &[Value]) -> Option<Value> {
    let offset = match span(this) {
        Some((offset, ..)) => offset,
        None => view(i, this)?.1.offset,
    };
    Some(Value::Num(offset as f64))
}

fn view_bytes(i: &mut Interp, this: &Value, _: &[Value]) -> Option<Value> {
    let bytes = match span(this) {
        Some((_, len, size)) => len * size,
        None => {
            let (_, info, len) = view(i, this)?;
            len * info.kind.elsize()
        }
    };
    Some(Value::Num(bytes as f64))
}

fn number(i: &mut Interp, _: &Value, args: &[Value]) -> Option<Value> {
    match &args[0] {
        Value::Obj(_) | Value::Sym(_) | Value::BigInt(_) => None,
        v => i.to_number(v).ok().map(Value::Num),
    }
}

fn string(i: &mut Interp, _: &Value, args: &[Value]) -> Option<Value> {
    match args.first() {
        None => Some(Value::str("")),
        Some(v @ Value::Str(_)) => Some(v.clone()),
        Some(Value::Obj(_) | Value::Sym(_)) => None,
        Some(v) => i.to_string(v).ok().map(Value::Str),
    }
}

/// Whether `v` is an array; `None` for a proxy, which stands for something else.
fn is_array(i: &mut Interp, _: &Value, args: &[Value]) -> Option<Value> {
    let Value::Obj(o) = &args[0] else { return Some(Value::Bool(false)) };
    let b = o.try_borrow().ok()?;
    let array = b.exotic.is_array();
    (array || b.ic_plain.get() || !i.proxies.contains_key(&(Gc::as_ptr(o) as usize))).then_some(Value::Bool(array))
}

fn prototype_of(i: &mut Interp, _: &Value, args: &[Value]) -> Option<Value> {
    let Value::Obj(o) = &args[0] else { return None };
    let b = i.ordinary(o)?;
    Some(b.proto.clone().map_or(Value::Null, Value::Obj))
}

/// Whether the ordinary object or array `on` has a property of its own with the name or index `key`.
fn has_own(i: &mut Interp, on: &Value, key: &Value) -> Option<Value> {
    let Value::Obj(o) = on else { return None };
    let b = o.try_borrow().ok()?;
    if !b.is_plain(Kinds::PLAIN) {
        return None;
    }
    match key {
        Value::Str(k) if !Interp::is_private_key(k) => i.has_own_str(&b, k).map(Value::Bool),
        Value::Num(n) => {
            let all = b.props.packed_elements()?;
            let at = *n as usize;
            (at as f64 == *n && at < all.len() && !all[at].is_hole()).then_some(Value::Bool(true))
        }
        _ => None,
    }
}

fn assign(i: &mut Interp, _: &Value, args: &[Value]) -> Option<Value> {
    let (Value::Obj(to), Value::Obj(from)) = (&args[0], &args[1]) else { return None };
    (i.ordinary(to).is_some() && i.ordinary(from).is_some() && i.assign_props_fast(to, from)).then(|| args[0].clone())
}

fn unshift(i: &mut Interp, this: &Value, args: &[Value]) -> Option<Value> {
    let o = this.as_obj()?;
    drop(usual_array(i, this)?);
    if !i.array_append_unshadowed(o) {
        return None;
    }
    let mut b = o.try_borrow_mut().ok()?;
    let len = if b.extensible { plain_len(&b)? } else { return None };
    let n = len.checked_add(args.len() as u32)?;
    b.props.unshift_packed(len, args).then(|| {
        store_len(&mut b, n);
        Value::Num(f64::from(n))
    })
}

fn cursor<const OF: u8, const KIND: u8>(i: &mut Interp, this: &Value, _: &[Value]) -> Option<Value> {
    cursor_of(i, this, OF, KIND)
}

/// Whether the ordinary object `b` has no properties of its own.
fn only_inherits(b: &Object) -> bool {
    b.ic_plain.get() && matches!(b.exotic, Exotic::None) && b.props.is_bare()
}

/// Whether a loop over the iterator `b` of a Map or Set finds only what the language gave it.
pub(crate) fn cursor_usual(i: &Interp, b: &Object) -> bool {
    b.proto.as_ref().is_some_and(|proto| only_inherits(b) && iterator_usual(i, proto))
}

/// Whether a loop over an iterator of a Map, a Set or an array with the prototype `proto` finds what the
/// language gave that.
pub(crate) fn iterator_usual(i: &Interp, proto: &Gc) -> bool {
    i.lang.quick.cursors.borrow().iter().any(|p| p.holds(proto)) || cursors_proof(i, proto).is_some()
}

/// The prototypes that the iterators of Maps, Sets and arrays have, when loops over those find only what the
/// language gave them.
pub(crate) fn usual_cursors(i: &Interp) -> Option<Vec<Gc>> {
    let mut all = Vec::with_capacity(6);
    for key in ["%MapIteratorPrototype%", "%SetIteratorPrototype%", "%ArrayIteratorPrototype%"] {
        let proto = i.extra_protos.get(key)?;
        if !i.lang.quick.cursors.borrow().iter().any(|p| p.holds(proto)) {
            cursors_proof(i, proto)?;
        }
        all.push(proto.clone());
        all.push(proto.try_borrow().ok()?.proto.clone()?);
    }
    Some(all)
}

/// Whether a loop over `b`, an iterator over the matches of a RegExp, finds only what the language gave it.
#[cfg(feature = "jit")]
pub(super) fn matches_usual(i: &Interp, b: &Object) -> bool {
    let Some(proto) = b.proto.as_ref().filter(|_| only_inherits(b)) else { return false };
    if i.lang.quick.match_iterators.borrow().as_ref().is_some_and(|p| p.holds(proto)) {
        return true;
    }
    let proof = iterators_proof(i, proto, &|f| f as usize == super::regexp_string_iterator_next as NativeFn as usize);
    let usual = proof.is_some();
    *i.lang.quick.match_iterators.borrow_mut() = proof;
    usual
}

#[cold]
fn cursors_proof(i: &Interp, proto: &Gc) -> Option<()> {
    let steps = |f: NativeFn| f as usize == map_set_iter_next as NativeFn as usize || super::array_iterator::is_next(f);
    let proof = iterators_proof(i, proto, &steps)?;
    let mut all = i.lang.quick.cursors.borrow_mut();
    all.retain(|p| p.flags.iter().all(|f| f.holds()));
    all.push(proof);
    Some(())
}

/// That an object without properties of its own whose prototype is `proto` is its own iterator, and its `next` one
/// of `steps`.
#[cold]
fn iterators_proof(i: &Interp, proto: &Gc, steps: &dyn Fn(NativeFn) -> bool) -> Option<Unchanged> {
    let key = super::well_known_key(i, "iterator")?;
    let b = proto.try_borrow().ok()?;
    let above = b.proto.as_ref()?;
    let top = above.try_borrow().ok()?;
    let plain = |b: &Object| b.ic_plain.get() && matches!(b.exotic, Exotic::None);
    let native = |b: &Object, name: &str, is: &dyn Fn(NativeFn) -> bool| {
        let held = b.props.get(name).filter(|p| !p.accessor()).map(|p| p.value());
        let held = held.as_ref().and_then(|v| v.as_obj()?.try_borrow().ok());
        held.is_some_and(|b| matches!(b.call, Callable::Native(g) if is(g)))
    };
    if !plain(&b) || !plain(&top) || b.props.get(&key).is_some() || !native(&b, "next", steps) || !native(&top, &key, &|f| f as usize == super::return_this as NativeFn as usize) {
        return None;
    }
    Unchanged::of(&[proto, above])
}

/// The array `v` with no other property than its elements and `length`, that all methods see as the
/// language made it.
#[inline]
fn usual_array<'a>(i: &Interp, v: &'a Value) -> Option<Ref<'a, Object>> {
    let Value::Obj(o) = v else { return None };
    let b = bare_array(i, o)?;
    arrays_usual(i, o).then_some(b)
}

#[inline]
fn bare_array<'a>(i: &Interp, o: &'a Gc) -> Option<Ref<'a, Object>> {
    let b = o.try_borrow().ok()?;
    let bare = matches!(b.exotic, Exotic::Array)
        && b.ic_plain.get()
        && b.props.only_length()
        && b.proto.as_ref().is_some_and(|p| Gc::ptr_eq(p, &i.array_proto));
    bare.then_some(b)
}

/// Whether `o` is an array as [`usual_array`] tells.
#[inline]
pub(super) fn is_usual_array(i: &Interp, o: &Gc) -> bool {
    bare_array(i, o).is_some() && arrays_usual(i, o)
}

fn arrays_usual(i: &Interp, o: &Gc) -> bool {
    if i.lang.quick.arrays.borrow().as_ref().is_some_and(|p| p.holds(&i.array_proto)) {
        return true;
    }
    arrays_proof(i, o).is_some()
}

#[cold]
fn arrays_proof(i: &Interp, o: &Gc) -> Option<()> {
    if !finds_arrays(i, o) {
        return None;
    }
    let spread = super::well_known_key(i, "isConcatSpreadable")?;
    let b = i.array_proto.try_borrow().ok()?;
    let above = b.proto.as_ref()?;
    let ctor = b.props.get("constructor")?.value();
    let plain = |b: &Object| b.ic_plain.get() && b.props.get(&spread).is_none();
    let top = above.try_borrow().ok()?;
    if !plain(&b) || !plain(&top) || top.proto.is_some() {
        return None;
    }
    let proof = Unchanged::of(&[&i.array_proto, above, ctor.as_obj()?])?;
    *i.lang.quick.arrays.borrow_mut() = Some(proof);
    Some(())
}

fn joined_usual(i: &Interp) -> bool {
    if i.lang.quick.joined.borrow().as_ref().is_some_and(|p| p.holds(&i.array_proto)) {
        return true;
    }
    joined_proof(i).is_some()
}

#[cold]
fn joined_proof(i: &Interp) -> Option<()> {
    let own = super::well_known_key(i, "toPrimitive")?;
    let b = i.array_proto.try_borrow().ok()?;
    let above = b.proto.as_ref()?;
    let top = above.try_borrow().ok()?;
    let native = |name: &str, f: NativeFn| {
        let held = b.props.get(name).filter(|p| !p.accessor()).map(|p| p.value());
        let held = held.as_ref().and_then(|v| v.as_obj()?.try_borrow().ok());
        held.is_some_and(|b| matches!(b.call, Callable::Native(g) if g as usize == f as usize))
    };
    let plain = |b: &Object| b.ic_plain.get() && b.props.get(&own).is_none();
    if !plain(&b) || !plain(&top) || top.proto.is_some() || !native("toString", super::array_to_string) || !native("join", array_join) {
        return None;
    }
    let proof = Unchanged::of(&[&i.array_proto, above])?;
    *i.lang.quick.joined.borrow_mut() = Some(proof);
    Some(())
}

/// The position the argument `v` names in `len` elements, `none` when it is not given.
#[inline]
fn position(v: Option<&Value>, len: usize, none: usize) -> Option<usize> {
    match v {
        None | Some(Value::Undefined) => Some(none),
        Some(Value::Num(n)) => Some(norm_index(*n, len as i64) as usize),
        _ => None,
    }
}

fn slice(i: &mut Interp, this: &Value, args: &[Value]) -> Option<Value> {
    let b = usual_array(i, this)?;
    let len = b.props.packed_elements()?.len();
    if !matches!(b.props.length_property()?.value(), Value::Num(n) if n == len as f64) {
        return None;
    }
    let from = position(args.first(), len, 0)?;
    let to = position(args.get(1), len, len)?.max(from);
    drop(b);
    Object::slice_packed(&*Object::lending(this.as_obj()?, to - from)?, from, to, i.array_proto.clone()).map(Value::Obj)
}

/// A spread into an empty literal, also when the number of elements varies.
pub(crate) fn spread_list(last: bool) -> WordFn {
    WordFn {
        call: if last { spread_word::<true> } else { spread_word::<false> },
        inline: None,
        args: 0,
        least: 0,
        gives: WordGives::Own,
        writes: if last { ELEMENT_WRITES } else { COPY_WRITES },
        caches: &[],
        releases: false,
        spares_numbers: false,
        makes: None,
        wide: None,
        many: None,
        counts: None,
    }
}

unsafe extern "C" fn spread_word<const LAST: bool>(lang: *mut u8, this: u64, _: u64, _: u64) -> u64 {
    if crate::bytecode::shared::emit::records::record_busy(lang) {
        return HOLE;
    }
    let i = &(*(lang as *mut crate::bytecode::shared::JsLang)).0;
    let mut value = borrowed(this);
    let Value::Obj(from) = &mut *value else { return HOLE };
    if !crate::bytecode::iter_fast::array_ok(i, from) {
        return HOLE;
    }
    own_word(Object::spread_packed(from, i.array_proto.clone(), LAST).map(Value::Obj))
}

pub(super) fn concat(i: &mut Interp, this: &Value, args: &[Value]) -> Option<Value> {
    if !matches!(this, Value::Obj(_)) {
        return None;
    }
    // Keep every borrow until the copy. The fixed-arity entries need no scratch allocation.
    enum Part<'a> {
        List(Ref<'a, Object>),
        One(PackedValue),
    }
    const LOCAL: usize = 4;
    let n = 1 + args.len();
    let mut local = [const { None }; LOCAL];
    let mut more = Vec::new();
    let parts: &mut [Option<Part<'_>>] = if n <= LOCAL {
        &mut local[..n]
    } else {
        more.resize_with(n, || None);
        &mut more
    };
    for (part, v) in parts.iter_mut().zip(std::iter::once(this).chain(args)) {
        *part = Some(match v {
            Value::Obj(list) => {
                usual_array(i, v)?;
                Part::List(Object::lending(list, usize::MAX)?)
            }
            v => Part::One(PackedValue::pack(v.clone())),
        });
    }
    let none = packed_vec::Part::from(&[][..]);
    let mut short = [none; LOCAL];
    let mut extra = Vec::new();
    let runs: &mut [packed_vec::Part<'_, PackedValue>] = if n <= LOCAL {
        &mut short[..n]
    } else {
        extra.resize(n, none);
        &mut extra
    };
    let mut len = 0usize;
    for (run, part) in runs.iter_mut().zip(parts.iter()) {
        *run = match part.as_ref()? {
            Part::List(b) => b.props.full_part()?,
            Part::One(v) => std::slice::from_ref(v).into(),
        };
        len = len.checked_add(run.len())?;
        if len > crate::interpreter::MAX_ARRAY_OP_LEN {
            return None;
        }
    }
    Some(Value::Obj(Object::new_array_of(i.array_proto.clone(), runs)))
}

fn join(i: &mut Interp, this: &Value, args: &[Value]) -> Option<Value> {
    let b = usual_array(i, this)?;
    let between = match args.first() {
        None | Some(Value::Undefined) => ",",
        Some(Value::Str(s)) => s.as_str(),
        _ => return None,
    };
    let all = b.props.full_packed()?;
    let mut out = String::with_capacity(all.len() * (between.len() + 8));
    join_to(i, &mut out, all, between, 0)?;
    out.is_ascii().then(|| Value::from_string(out))
}

/// Arrays in arrays joined at most.
const NESTED: usize = 8;

fn join_to(i: &mut Interp, out: &mut String, all: &[PackedValue], between: &str, depth: usize) -> Option<()> {
    for (k, v) in all.iter().enumerate() {
        if k != 0 {
            out.push_str(between);
        }
        match &*v.get() {
            Value::Str(s) => out.push_str(s.as_str()),
            Value::Num(n) => i.push_number(out, *n),
            Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Value::Undefined | Value::Null => {}
            inner @ Value::Obj(_) if depth < NESTED && joined_usual(i) => {
                let b = usual_array(i, inner)?;
                join_to(i, out, b.props.full_packed()?, ",", depth + 1)?;
            }
            _ => return None,
        }
        if out.len() > MAX_STR_LEN {
            return None;
        }
    }
    Some(())
}

/// The first of `all` that `is` holds for, found without a branch for each of them.
#[inline(always)]
fn first_that(all: &[PackedValue], is: impl Fn(&PackedValue) -> bool) -> Option<usize> {
    const MANY: usize = 16;
    let before = all.chunks_exact(MANY).take_while(|some| !some.iter().fold(false, |found, e| found | is(e))).count() * MANY;
    all[before..].iter().position(is).map(|k| before + k)
}

/// The first element that is `v`, by `same` where the words of equal values differ.
fn search(i: &Interp, this: &Value, v: &Value, same: impl Fn(&Value, &Value) -> bool) -> Option<Option<usize>> {
    let b = usual_array(i, this)?;
    let Value::Num(len) = b.props.length_property()?.value() else { return None };
    let all = b.props.packed_elements().filter(|all| all.len() as f64 == len)?;
    let want = PackedValue::bits_of(v);
    // SAFETY: the elements are live values.
    let value = |e: &PackedValue| unsafe { borrowed(e.bits()) };
    let at = match v {
        Value::Num(n) if *n == 0.0 || n.is_nan() => all.iter().position(|e| e.is_hole() || same(&value(e), v)),
        Value::Str(s) => all.iter().position(|e| e.bits() == want || e.is_hole() || matches!(&*value(e), Value::Str(e) if e == s)),
        Value::BigInt(_) => all.iter().position(|e| e.is_hole() || same(&value(e), v)),
        _ => {
            if b.props.elements_without_holes().is_some() {
                first_that(all, |e| e.bits() == want)
            } else {
                first_that(all, |e| e.bits() == want || e.is_hole())
            }
        }
    };
    // What a hole reads as is for the ordinary call to find out.
    at.is_none_or(|at| !all[at].is_hole()).then_some(at)
}

fn clear<const SET: bool>(i: &mut Interp, this: &Value, _: &[Value]) -> Option<Value> {
    let kind = if SET { CollectionKind::Set } else { CollectionKind::Map };
    i.entries_of_mut(this.as_obj()?).filter(|data| data.kind() == kind)?.clear();
    Some(Value::Undefined)
}

fn tests(args: &[Value], what: impl Fn(f64) -> bool) -> Option<Value> {
    Some(Value::Bool(matches!(args[0], Value::Num(n) if what(n))))
}

fn splice(i: &mut Interp, this: &Value, args: &[Value]) -> Option<Value> {
    removed(i, this, args, |p, from, count, added| i.make_splice(p, from, count, added))
}

/// Longer arrays do not grow here, so that every length stays an index.
const MOST_GROWN: usize = 1 << 30;

/// What `splice` takes out of the array `this`, which has the arguments behind the second in its place then.
fn removed<R>(
    i: &Interp,
    this: &Value,
    args: &[Value],
    take: impl FnOnce(&mut lumen_vm::table::PackedVec<PackedValue>, usize, usize, &[Value]) -> R,
) -> Option<R> {
    let added = args.get(2..).unwrap_or_default();
    let (len, from, count) = {
        let b = usual_array(i, this)?;
        let len = b.props.packed_elements()?.len();
        if plain_len(&b)? as usize != len {
            return None;
        }
        let from = position(args.first(), len, 0)?;
        let count = match args.get(1) {
            None => len - from,
            Some(Value::Num(n)) => (n.max(0.0) as usize).min(len - from),
            _ => return None,
        };
        // New indices must not reach a setter of a prototype.
        if added.len() > count && !(b.extensible && len < MOST_GROWN && i.array_prototypes_unshadowed()) {
            return None;
        }
        (len, from, count)
    };
    let mut b = this.as_obj()?.try_borrow_mut().ok()?;
    let removed = take(b.props.for_splice(len as u32, from, count)?, from, count, added);
    store_len(&mut b, (len - count + added.len()) as u32);
    Some(removed)
}

fn index_of(i: &mut Interp, this: &Value, args: &[Value]) -> Option<Value> {
    let at = search(i, this, &args[0], crate::bytecode::shared::lang::strict_equals)?;
    Some(Value::Num(at.map_or(-1.0, |at| at as f64)))
}

fn includes(i: &mut Interp, this: &Value, args: &[Value]) -> Option<Value> {
    search(i, this, &args[0], super::same_value_zero).map(|at| Value::Bool(at.is_some()))
}

fn keys(i: &mut Interp, _: &Value, args: &[Value]) -> Option<Value> {
    let Value::Obj(o) = &args[0] else { return None };
    let b = i.ordinary(o)?;
    let names = i.shown_names(&b)?;
    Some(i.make_array_iter(names.list.iter().map(|(_, name)| name.clone())))
}

/// The value of the data property in `slot`.
fn value_in(b: &Object, slot: u32) -> Option<Value> {
    b.props.entry_at(slot as usize).filter(|p| !p.accessor()).map(|p| p.value())
}

fn values(i: &mut Interp, _: &Value, args: &[Value]) -> Option<Value> {
    let Value::Obj(o) = &args[0] else { return None };
    let b = i.ordinary(o)?;
    let all = i.shown_names(&b)?.list.iter().map(|(slot, _)| value_in(&b, *slot)).collect::<Option<Vec<_>>>()?;
    Some(i.make_array(all))
}

fn entries(i: &mut Interp, _: &Value, args: &[Value]) -> Option<Value> {
    let Value::Obj(o) = &args[0] else { return None };
    let b = i.ordinary(o)?;
    let names = i.shown_names(&b)?;
    let pair = |(slot, name): &(u32, Value)| Some(i.make_array_iter([name.clone(), value_in(&b, *slot)?].into_iter()));
    let all = names.list.iter().map(pair).collect::<Option<Vec<_>>>()?;
    Some(i.make_array(all))
}

fn fill(i: &mut Interp, this: &Value, args: &[Value]) -> Option<Value> {
    let Value::Obj(o) = this else { return None };
    let Value::Num(n) = args[0] else { return None };
    if let Some(len) = typedarray::win_len(o) {
        let from = position(args.get(1), len, 0)?;
        let to = position(args.get(2), len, len)?;
        if from >= to || typedarray::win_fill_elements(o, n, from, to) {
            return Some(this.clone());
        }
    }
    let info = *i.typed_arrays.get(&(Gc::as_ptr(o) as usize))?;
    let len = i.ta_len(&info)?;
    if info.kind.is_bigint() || i.buffer_immutable(info.buffer) {
        return None;
    }
    let from = position(args.get(1), len, 0)?;
    let to = position(args.get(2), len, len)?;
    if from < to {
        typedarray::fill_elements(i, &info, n, from, to);
    }
    Some(this.clone())
}

fn set(i: &mut Interp, this: &Value, args: &[Value]) -> Option<Value> {
    let (Value::Obj(to), Value::Obj(from)) = (this, &args[0]) else { return None };
    let at = match args.get(1) {
        None | Some(Value::Undefined) => 0,
        Some(Value::Num(n)) if *n >= 0.0 && *n <= f64::from(u32::MAX) => *n as usize,
        _ => return None,
    };
    let to = *i.typed_arrays.get(&(Gc::as_ptr(to) as usize))?;
    let from = *i.typed_arrays.get(&(Gc::as_ptr(from) as usize))?;
    let (room, count) = (i.ta_len(&to)?, i.ta_len(&from)?);
    if to.kind != from.kind || at + count > room || i.buffer_immutable(to.buffer) {
        return None;
    }
    i.ta_copy_bytes(&from, 0, &to, at, count);
    Some(Value::Undefined)
}

/// The prototype of the view `o` of `kind`, when a method that makes another one of what `o` is makes a view with
/// the same prototype, and runs nothing of the program for it.
pub(super) fn usual_view_proto(i: &Interp, o: &Gc, kind: crate::value::TaKind) -> Option<Gc> {
    let proto = {
        let b = o.try_borrow().ok()?;
        if !b.props.is_blank() {
            return None;
        }
        b.proto.clone()?
    };
    views_usual(i, &proto, kind).then_some(proto)
}

fn view_slice(i: &mut Interp, this: &Value, args: &[Value]) -> Option<Value> {
    let Value::Obj(o) = this else { return None };
    let info = *i.typed_arrays.get(&(Gc::as_ptr(o) as usize))?;
    let len = i.ta_len(&info)?;
    let from = position(args.first(), len, 0)?;
    let to = position(args.get(1), len, len)?.max(from);
    let proto = usual_view_proto(i, o, info.kind)?;
    let size = info.kind.elsize();
    let part = info.offset + from * size..info.offset + to * size;
    let bytes = i.with_buffer_bytes(info.buffer, |all| all.get(part).map(<[u8]>::to_vec))??;
    typedarray::new_view(i, proto, lumen_common::buffer::ByteStore::new(bytes), info.kind)
}

fn subarray(i: &mut Interp, this: &Value, args: &[Value]) -> Option<Value> {
    let Value::Obj(o) = this else { return None };
    let mut info = *i.typed_arrays.get(&(Gc::as_ptr(o) as usize))?;
    let len = i.ta_len(&info)?;
    if info.track {
        return None;
    }
    let proto = usual_view_proto(i, o, info.kind)?;
    let from = position(args.first(), len, 0)?;
    let to = position(args.get(1), len, len)?.max(from);
    let buffer = i.ta_buffer.get(&(Gc::as_ptr(o) as usize))?.clone();
    info.offset += from * info.kind.elsize();
    info.len = to - from;
    Some(Value::Obj(typedarray::make_view(i, Some(proto), info, buffer)))
}

fn views_usual(i: &Interp, proto: &Gc, kind: crate::value::TaKind) -> bool {
    if i.lang.quick.views.borrow().iter().any(|(of, p)| *of == kind && p.holds(proto)) {
        return true;
    }
    views_proof(i, proto, kind).is_some()
}

#[cold]
fn views_proof(i: &Interp, proto: &Gc, kind: crate::value::TaKind) -> Option<()> {
    if !i.extra_protos.get(kind.name()).is_some_and(|p| Gc::ptr_eq(p, proto)) {
        return None;
    }
    let native = |f: &Value, is: usize| {
        f.as_obj().and_then(|f| f.try_borrow().ok()).is_some_and(|b| matches!(b.call, Callable::Native(f) if f as usize == is))
    };
    let b = proto.try_borrow().ok()?;
    let above = b.proto.as_ref()?;
    let ctor = b.props.get("constructor").filter(|p| !p.accessor())?.value();
    let ctor = ctor.as_obj()?;
    let c = ctor.try_borrow().ok()?;
    let maker = c.proto.as_ref()?;
    let species = super::well_known_key(i, "species")?;
    let made_here = matches!(c.call, Callable::Native(f) if typedarray::constructor_kind(f) == Some(kind))
        && c.ic_plain.get()
        && c.props.get(&species).is_none()
        && c.props.get("prototype").is_some_and(|p| matches!(p.value(), Value::Obj(p) if Gc::ptr_eq(&p, proto)));
    let given = maker.try_borrow().ok()?.props.get(&species).and_then(|p| p.getter().cloned())?;
    if !made_here || !native(&given, super::nf_species_getter as NativeFn as usize) {
        return None;
    }
    let buffer = above.try_borrow().ok()?.props.get("buffer").and_then(|p| p.getter().cloned())?;
    if b.props.get("buffer").is_some() || !native(&buffer, super::ta_buffer_get as NativeFn as usize) {
        return None;
    }
    let proof = Unchanged::of(&[proto, above, ctor, maker])?;
    let mut all = i.lang.quick.views.borrow_mut();
    all.retain(|(_, p)| p.flags.iter().all(|f| f.holds()));
    all.push((kind, proof));
    Some(())
}
