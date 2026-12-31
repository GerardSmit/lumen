//! Calls of declared natives on words, without a frame, derived from the declaration: of an op that
//! may give up where it fails or needs script code (`ATOMIC`), see [`lumen_bind::Native`].

use crate::builtins::quick::{on_values, on_words};
use crate::builtins::string_words::own_word;
use crate::bytecode::shared::emit::layout::{COPY_WRITES, LIST_WRITES, PURE_WRITES};
use crate::embed_convert::{run_op, JsHost};
use crate::interpreter::Interp;
use crate::value::Value;
use lumen_bind::{flags, FnDesc, Native, Ty};
use lumen_codegen::ir::AliasClass;
use lumen_vm::bytecode::jit::{ManyFn, WordFn, WordGives, WordMany};
use std::marker::PhantomData;

#[derive(Clone, Copy, Debug)]
pub(crate) struct OpWords {
    call: unsafe extern "C" fn(*mut u8, u64, u64, u64) -> u64,
    wide: unsafe extern "C" fn(*mut u8, u64, u64, u64, u64) -> u64,
    many: ManyFn,
}

struct Of<N>(PhantomData<N>);

impl<N: Native<JsHost>> Of<N> {
    const WORDS: OpWords = OpWords { call: call::<N>, wide: wide::<N>, many: many::<N> };
}

pub(crate) const fn of<N: Native<JsHost>>() -> Option<&'static OpWords> {
    if N::ATOMIC && N::CALLBACKS == 0 { Some(&Of::<N>::WORDS) } else { None }
}

impl OpWords {
    pub(crate) fn word_fn(&self, desc: &FnDesc) -> WordFn {
        let ret = (desc.ret)();
        let gives = match ret {
            Ty::Float(_) => WordGives::Number,
            Ty::Int(kind) if kind.bits <= 32 => WordGives::Number,
            Ty::Bool => WordGives::Truth,
            Ty::Void => WordGives::Kept,
            _ => WordGives::Own,
        };
        let pure = desc.flags & flags::PURE != 0;
        let writes: &[AliasClass] = match (gives, ret) {
            (WordGives::Own, Ty::Str) if pure => LIST_WRITES,
            (WordGives::Own, _) => PURE_WRITES,
            _ if pure => &[],
            _ => COPY_WRITES,
        };
        WordFn {
            call: self.call,
            inline: None,
            args: desc.max_pos.min(3) as u8,
            least: desc.min_pos.min(3) as u8,
            gives,
            writes,
            caches: &[],
            releases: !pure,
            spares_numbers: false,
            makes: None,
            wide: (desc.max_pos > 2).then_some(self.wide),
            many: Some(WordMany { call: self.many, adds: None, move_one: None }),
            counts: None,
        }
    }
}

/// The ordinary call makes an error again, in its frame.
#[inline(always)]
fn run<N: Native<JsHost>>(i: &mut Interp, this: &Value, args: &[Value]) -> Option<Value> {
    let depths = i.refuse_script();
    let made = run_op(i, this, args, N::DESC, N::call);
    if !i.allow_script(depths) {
        return None;
    }
    i.unless_stopped(made)
}

unsafe extern "C" fn call<N: Native<JsHost>>(lang: *mut u8, this: u64, a: u64, b: u64) -> u64 {
    own_word(on_words(lang, this, [a, b], run::<N>))
}

unsafe extern "C" fn wide<N: Native<JsHost>>(lang: *mut u8, this: u64, a: u64, b: u64, c: u64) -> u64 {
    own_word(on_words(lang, this, [a, b, c], run::<N>))
}

unsafe extern "C" fn many<N: Native<JsHost>>(lang: *mut u8, this: u64, args: *const u64, n: usize) -> u64 {
    let args = std::slice::from_raw_parts(args, n);
    own_word(crate::builtins::quick::with_borrowed(args, |args| on_values(lang, this, args, run::<N>)))
}
