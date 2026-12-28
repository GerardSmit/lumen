//! Calling a native with plain 64-bit words, for a compiler that knows what the arguments are: no
//! boxed values, no context and no allocation.

use super::NativeError;
use alloc::boxed::Box;
use alloc::vec::Vec;
use core::marker::PhantomData;
use core::ops::Deref;

/// The most arguments that are passed so.
pub const MOST: usize = 8;

/// How a word holds an argument or a result.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Raw {
    /// The bits of an `f64`. (An `f32` is passed so too.)
    F64,
    /// Integers, extended to 64 bits as their type says.
    I32,
    U32,
    I64,
    U64,
    /// 0 or 1.
    Bool,
    /// Result only: nothing. The word is anything.
    Void,
}

/// The entry of a native that takes and returns nothing but numbers and booleans. It means the same
/// as the ordinary call with the values of those words does in every language.
#[derive(Clone, Copy, Debug)]
pub struct RawEntry {
    pub args: &'static [Raw],
    /// How many of them each call gives. The others may be left out from the last on.
    pub least: usize,
    /// What the arguments behind those are, where a call may give more.
    pub rest: Option<Raw>,
    pub ret: Raw,
    /// Whether the native can fail.
    pub fails: bool,
    /// Takes the address of the arguments, where there is room for at least one, and their number, and
    /// leaves the result in the first word. When it does not return 0 the native failed, and the word is a
    /// [`NativeError`] for [`raw_error`]. A native has no context here, so it cannot reach the
    /// runtime that calls it.
    pub call: unsafe extern "C" fn(*mut u64, usize) -> u32,
}

impl RawEntry {
    /// Whether it can be called with `given` arguments.
    pub fn takes(&self, given: usize) -> bool {
        (self.least..=MOST).contains(&given) && (given <= self.args.len() || self.rest.is_some())
    }

    /// What argument `k` is, one of a number of them that it [takes](RawEntry::takes).
    pub fn arg(&self, k: usize) -> Raw {
        self.args.get(k).copied().or(self.rest).expect("an argument it takes")
    }
}

/// The numbers or booleans behind the named arguments of a native, as a slice.
pub struct Rest<T> {
    len: usize,
    few: [T; MOST],
    /// All of them, when they are more than [`MOST`].
    many: Vec<T>,
}

impl<T: RawArg + Default> Rest<T> {
    /// The `len` values that `next` gives in turn.
    #[inline]
    pub fn collect<E>(len: usize, mut next: impl FnMut(usize) -> Result<T, E>) -> Result<Rest<T>, E> {
        let mut rest = Rest { len, few: [T::default(); MOST], many: Vec::new() };
        if len > MOST {
            rest.many = (0..len).map(next).collect::<Result<_, E>>()?;
        } else {
            for (k, x) in rest.few[..len].iter_mut().enumerate() {
                *x = next(k)?;
            }
        }
        Ok(rest)
    }

    /// Those behind the first `named` of `given` words.
    ///
    /// # Safety
    /// `words` are arguments of a [`RawEntry`] whose [`rest`](RawEntry::rest) is [`RawArg::RAW`].
    #[inline(always)]
    pub unsafe fn from_words(words: *const u64, named: usize, given: usize) -> Rest<T> {
        let len = given.saturating_sub(named).min(MOST);
        let mut few = [T::default(); MOST];
        for (k, x) in few[..len].iter_mut().enumerate() {
            *x = T::from_word(*words.add(named + k));
        }
        Rest { len, few, many: Vec::new() }
    }
}

impl<T> Deref for Rest<T> {
    type Target = [T];
    #[inline]
    fn deref(&self) -> &[T] {
        if self.len > MOST { &self.many } else { &self.few[..self.len] }
    }
}

/// The error a [`RawEntry`] left.
///
/// # Safety
/// `word` was left by an entry that failed, and is used once.
pub unsafe fn raw_error(word: u64) -> NativeError {
    *Box::from_raw(word as usize as *mut NativeError)
}

/// An argument type that has a word.
pub trait RawArg: Copy {
    const RAW: Raw;
    /// `word` is one that [`RawArg::RAW`] describes and that holds a value of this type.
    fn from_word(word: u64) -> Self;
}

/// A result type that has a word: implement it for a type that every host converts as it does the
/// number (or nothing) in that word.
pub trait RawRet: Sized {
    const RAW: Raw;
    /// Whether [`RawRet::into_word`] can give an error.
    const FAILS: bool = true;
    fn into_word(self) -> Result<u64, NativeError>;
}

macro_rules! raw {
    ($($t:ty: $raw:ident, $from:expr, $into:expr;)*) => {$(
        impl RawArg for $t {
            const RAW: Raw = Raw::$raw;
            #[inline(always)]
            fn from_word(word: u64) -> $t {
                $from(word)
            }
        }
        impl RawRet for $t {
            const RAW: Raw = Raw::$raw;
            const FAILS: bool = false;
            #[inline(always)]
            fn into_word(self) -> Result<u64, NativeError> {
                Ok($into(self))
            }
        }
    )*};
}
raw! {
    f64: F64, f64::from_bits, f64::to_bits;
    f32: F64, |w| f64::from_bits(w) as f32, |x: f32| f64::from(x).to_bits();
    i32: I32, |w| w as i32, |n: i32| i64::from(n) as u64;
    u32: U32, |w| w as u32, u64::from;
    i64: I64, |w| w as i64, |n: i64| n as u64;
    u64: U64, |w| w, |n| n;
    bool: Bool, |w| w != 0, u64::from;
}

impl RawRet for () {
    const RAW: Raw = Raw::Void;
    const FAILS: bool = false;
    #[inline(always)]
    fn into_word(self) -> Result<u64, NativeError> {
        Ok(0)
    }
}

impl<T: RawRet> RawRet for Result<T, NativeError> {
    const RAW: Raw = T::RAW;
    #[inline(always)]
    fn into_word(self) -> Result<u64, NativeError> {
        self.and_then(T::into_word)
    }
}

/// The body of a [`RawEntry::call`]: leave the result.
///
/// # Safety
/// `words` is what the entry got.
#[inline(always)]
pub unsafe fn finish(words: *mut u64, result: Result<u64, NativeError>) -> u32 {
    match result {
        Ok(word) => {
            *words = word;
            0
        }
        Err(e) => fail(words, e),
    }
}

#[cold]
#[inline(never)]
unsafe fn fail(words: *mut u64, e: NativeError) -> u32 {
    *words = Box::into_raw(Box::new(e)) as usize as u64;
    1
}

/// Whether `T` has a word, for generated code that cannot tell from how the type is spelled:
/// `Probe::<T>::RET` is the constant of the inherent impl where `T: RawRet`, and that of
/// [`NoRaw`] for any other type.
pub struct Probe<T>(PhantomData<T>);

/// The word kind of a result, whether the conversion to it can fail, and that.
pub type RetWord<T> = Option<(Raw, bool, fn(T) -> Result<u64, NativeError>)>;

impl<T: RawRet> Probe<T> {
    pub const RET: RetWord<T> = Some((T::RAW, T::FAILS, T::into_word));
}

pub trait NoRaw<T> {
    const RET: RetWord<T> = None;
}

impl<T> NoRaw<T> for Probe<T> {}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe extern "C" fn half(words: *mut u64, _: usize) -> u32 {
        let n = u32::from_word(*words);
        finish(words, if n % 2 == 0 { Ok(n / 2) } else { Err(NativeError::value_error("odd")) }.into_word())
    }

    #[test]
    fn a_result_or_an_error_comes_back_in_the_word() {
        let mut word = 84;
        assert_eq!((unsafe { half(&mut word, 1) }, word), (0, 42));
        word = 3;
        assert_eq!(unsafe { half(&mut word, 1) }, 1);
        assert_eq!(unsafe { raw_error(word) }.kind, super::super::ErrorKind::Value);
    }

    #[test]
    fn an_entry_says_which_calls_it_takes() {
        let entry = RawEntry { args: &[Raw::F64, Raw::I32], least: 1, rest: None, ret: Raw::Void, fails: false, call: half };
        assert_eq!([0, 1, 2, 3].map(|n| entry.takes(n)), [false, true, true, false]);
        let entry = RawEntry { rest: Some(Raw::U32), ..entry };
        assert_eq!([0, 3, MOST, MOST + 1].map(|n| entry.takes(n)), [false, true, true, false]);
        assert_eq!([0, 1, 2, 7].map(|k| entry.arg(k)), [Raw::F64, Raw::I32, Raw::U32, Raw::U32]);
    }

    #[test]
    fn few_and_many_values_are_one_slice() {
        for len in [0, 3, MOST, MOST + 5] {
            let rest = Rest::collect(len, |k| Ok::<_, ()>(k as i32)).unwrap();
            assert!(rest.iter().copied().eq(0..len as i32));
        }
        assert!(Rest::<i32>::collect(9, |k| if k < 4 { Ok(0) } else { Err(k) }).is_err_and(|k| k == 4));
        let words = [1u64, 2, 3];
        // SAFETY: they are words of `u32`.
        assert_eq!(*unsafe { Rest::<u32>::from_words(words.as_ptr(), 1, 3) }, [2, 3]);
    }

    #[test]
    fn only_types_with_a_word_are_found_whatever_their_name() {
        type Alias<T> = Result<T, NativeError>;
        const YES: RetWord<Alias<f32>> = Probe::<Alias<f32>>::RET;
        const NO: RetWord<Alias<alloc::string::String>> = Probe::<Alias<alloc::string::String>>::RET;
        let (raw, fails, into) = YES.unwrap();
        assert_eq!((raw, fails, into(Ok(0.5)).unwrap()), (Raw::F64, true, 0.5f64.to_bits()));
        assert!(!Probe::<f32>::RET.unwrap().1);
        assert!(NO.is_none());
    }

    #[test]
    fn integers_are_extended_as_their_type_says() {
        assert_eq!((-1i32).into_word().unwrap(), u64::MAX);
        assert_eq!(u32::MAX.into_word().unwrap(), u64::from(u32::MAX));
        assert_eq!(i32::from_word((-5i64) as u64), -5);
    }
}
