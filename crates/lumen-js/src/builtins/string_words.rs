//! The String methods native code calls on the words of their values (see [`WordFn`]).

use super::collections::{borrowed, kept_word};
use super::{str_fast, StrFast};
use crate::bytecode::shared::emit::layout::{character_word, unit_word, RECORD_WRITES};
use crate::interpreter::Interp;
use crate::value::{JsPack, NativeFn, PackedValue, Value};
use lumen_vm::bytecode::jit::{WordFn, WordGives};
use lumen_vm::value::PackSpec;

/// `ElemSpec::text`: the string of one code unit.
pub(crate) const CHARACTER: WordFn =
    WordFn { call: word_character, inline: Some(character_word), args: 1, least: 1, gives: WordGives::Kept, writes: &[], caches: &[], releases: false, makes: None, wide: None, many: None };

pub(crate) fn word_fn(f: NativeFn) -> Option<WordFn> {
    use WordGives::{Kept, Number, Own};
    let is = |g: NativeFn| f as usize == g as usize;
    let of = |call, args, least, gives| {
        let writes = if gives == Own { RECORD_WRITES } else { &[] };
        Some(WordFn { call, inline: None, args, least, gives, writes, caches: &[], releases: false, makes: None, wide: None, many: None })
    };
    if is(super::nf_char_code_at) {
        return Some(WordFn { call: word_unit, inline: Some(unit_word), args: 1, least: 1, gives: Number, writes: &[], caches: &[], releases: false, makes: None, wide: None, many: None });
    }
    if is(super::nf_code_point_at) {
        return Some(WordFn { call: word_point, inline: Some(unit_word), args: 1, least: 1, gives: Kept, writes: &[], caches: &[], releases: false, makes: None, wide: None, many: None });
    }
    if is(super::nf_char_at) {
        return Some(CHARACTER);
    }
    if is(super::nf_str_index_of) {
        return of(word_fast::<{ StrFast::IndexOf as u8 }>, 2, 1, Number);
    }
    if is(super::nf_str_starts_with) {
        return of(word_fast::<{ StrFast::StartsWith as u8 }>, 2, 1, Kept);
    }
    if is(super::nf_str_ends_with) {
        return of(word_fast::<{ StrFast::EndsWith as u8 }>, 2, 1, Kept);
    }
    if is(super::nf_str_includes) {
        return of(word_fast::<{ StrFast::Includes as u8 }>, 2, 1, Kept);
    }
    if is(super::nf_string_slice) {
        return of(word_fast::<{ StrFast::Slice as u8 }>, 2, 0, Own);
    }
    if is(super::nf_str_trim) {
        return of(word_fast::<{ StrFast::Trim as u8 }>, 0, 0, Own);
    }
    if is(super::nf_str_repeat) {
        return of(word_fast::<{ StrFast::Repeat as u8 }>, 1, 1, Own);
    }
    None
}

/// The word of `v`, which is the caller's, or the hole.
pub(crate) fn own_word(v: Option<Value>) -> u64 {
    v.map_or(JsPack::HOLE, |v| std::mem::ManuallyDrop::new(PackedValue::pack(v)).bits())
}

/// The methods [`str_fast`] knows, for as far as it does.
unsafe extern "C" fn word_fast<const K: u8>(_: *mut u8, this: u64, a: u64, b: u64) -> u64 {
    const KINDS: [StrFast; 7] =
        [StrFast::StartsWith, StrFast::EndsWith, StrFast::Includes, StrFast::IndexOf, StrFast::Slice, StrFast::Trim, StrFast::Repeat];
    let Some(&kind) = KINDS.iter().find(|k| **k as u8 == K) else { return JsPack::HOLE };
    let given = [a, b];
    let n = given.iter().take_while(|w| **w != JsPack::HOLE).count();
    let this = borrowed(this);
    let Value::Str(s) = &*this else { return JsPack::HOLE };
    let args = given.map(|w| if w == JsPack::HOLE { std::mem::ManuallyDrop::new(Value::Undefined) } else { borrowed(w) });
    // SAFETY: `ManuallyDrop` has the layout of what it holds.
    let args = std::slice::from_raw_parts(args.as_ptr().cast::<Value>(), n);
    own_word(str_fast(kind, s, args))
}

/// The code unit of the string `this` at the number `at`, truncated: `Err` with whether the ordinary
/// call is needed when there is none.
unsafe fn unit(lang: *mut u8, this: u64, at: u64) -> Result<(u16, usize), bool> {
    let i: &mut Interp = &mut (*(lang as *mut crate::bytecode::shared::JsLang)).0;
    let (this, at) = (borrowed(this), borrowed(at));
    let (Value::Str(s), Value::Num(n)) = (&*this, &*at) else { return Err(true) };
    let n = if n.is_nan() { 0.0 } else { n.trunc() };
    if !(0.0..f64::from(u32::MAX)).contains(&n) {
        return Err(false);
    }
    i.unit_at(s, n as usize).map(|u| (u, n as usize)).ok_or(false)
}

unsafe extern "C" fn word_unit(lang: *mut u8, this: u64, at: u64, _: u64) -> u64 {
    match unit(lang, this, at) {
        Ok((u, _)) => kept_word(Some(Value::Num(f64::from(u)))),
        Err(false) => kept_word(Some(Value::Num(f64::NAN))),
        Err(true) => JsPack::HOLE,
    }
}

unsafe extern "C" fn word_point(lang: *mut u8, this: u64, at: u64, _: u64) -> u64 {
    match unit(lang, this, at) {
        // Half of a pair.
        Ok((0xD800..0xDC00, _)) | Err(true) => JsPack::HOLE,
        Ok((u, _)) => kept_word(Some(Value::Num(f64::from(u)))),
        Err(false) => kept_word(Some(Value::Undefined)),
    }
}

/// Strings of one unit are kept for the lower units. Where there is no unit it depends on who asks.
unsafe extern "C" fn word_character(lang: *mut u8, this: u64, at: u64, _: u64) -> u64 {
    if !matches!(&*borrowed(at), Value::Num(n) if n.trunc() == *n) {
        return JsPack::HOLE;
    }
    match unit(lang, this, at) {
        Ok((u, _)) if u < 256 => kept_word(Some(Value::Str((*(lang as *mut crate::bytecode::shared::JsLang)).0.unit_lstr(u)))),
        _ => JsPack::HOLE,
    }
}
