//! Calling a native with plain 64-bit words, for a compiler that knows what the arguments are: no
//! boxed values, no context and no allocation.

use super::NativeError;
use alloc::boxed::Box;
use core::marker::PhantomData;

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
    pub ret: Raw,
    /// Takes the address of the arguments, of which there is room for at least one, and leaves the
    /// result in the first word. When it does not return 0 the native failed, and the word is a
    /// [`NativeError`] for [`raw_error`]. A native has no context here, so it cannot reach the
    /// runtime that calls it.
    pub call: unsafe extern "C" fn(*mut u64) -> u32,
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

/// The word kind of a result, and the conversion to it.
pub type RetWord<T> = Option<(Raw, fn(T) -> Result<u64, NativeError>)>;

impl<T: RawRet> Probe<T> {
    pub const RET: RetWord<T> = Some((T::RAW, T::into_word));
}

pub trait NoRaw<T> {
    const RET: RetWord<T> = None;
}

impl<T> NoRaw<T> for Probe<T> {}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe extern "C" fn half(words: *mut u64) -> u32 {
        let n = u32::from_word(*words);
        finish(words, if n % 2 == 0 { Ok(n / 2) } else { Err(NativeError::value_error("odd")) }.into_word())
    }

    #[test]
    fn a_result_or_an_error_comes_back_in_the_word() {
        let mut word = 84;
        assert_eq!((unsafe { half(&mut word) }, word), (0, 42));
        word = 3;
        assert_eq!(unsafe { half(&mut word) }, 1);
        assert_eq!(unsafe { raw_error(word) }.kind, super::super::ErrorKind::Value);
    }

    #[test]
    fn only_types_with_a_word_are_found_whatever_their_name() {
        type Alias<T> = Result<T, NativeError>;
        const YES: RetWord<Alias<f32>> = Probe::<Alias<f32>>::RET;
        const NO: RetWord<Alias<alloc::string::String>> = Probe::<Alias<alloc::string::String>>::RET;
        let (raw, into) = YES.unwrap();
        assert_eq!((raw, into(Ok(0.5)).unwrap()), (Raw::F64, 0.5f64.to_bits()));
        assert!(NO.is_none());
    }

    #[test]
    fn integers_are_extended_as_their_type_says() {
        assert_eq!((-1i32).into_word().unwrap(), u64::MAX);
        assert_eq!(u32::MAX.into_word().unwrap(), u64::from(u32::MAX));
        assert_eq!(i32::from_word((-5i64) as u64), -5);
    }
}
