//! `folds`: small functions whose bodies a compiler can put in place of their calls, for compiled programs of every
//! language.

#[lumen_bind::module(name = "folds")]
pub mod folds {
    use lumen_bind::{Callback, NativeError, NativeResult};

    #[op(inline)]
    pub fn clamp(x: f64, lo: f64, hi: f64) -> NativeResult<f64> {
        if lo > hi {
            return Err(NativeError::value_error("lo > hi"));
        }
        Ok(if x < lo { lo } else if x > hi { hi } else { x })
    }

    /// `f(0) + f(1) + ..`, `n` of them.
    #[op(inline)]
    pub fn sum_by(n: u32, f: Callback<'_, (u32,), f64>) -> NativeResult<f64> {
        let mut sum = 0.0;
        for i in 0..n {
            sum += f.call((i,))?;
        }
        Ok(sum)
    }

    /// The first whole number from `from` up to `to` that `test` accepts, or `to`.
    #[op(inline)]
    pub fn first_where(from: i32, to: i32, test: Callback<'_, (i32,), bool>) -> NativeResult<i32> {
        for i in from..to {
            if test.call((i,))? {
                return Ok(i);
            }
        }
        Ok(to)
    }

    #[op(inline)]
    pub fn ratio(a: f64, b: f64, negate: bool) -> f64 {
        let q = a / b;
        if negate && q == q { -q } else { q }
    }
}
