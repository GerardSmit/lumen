/// Format an exact integer without an intermediate String. Both signed
/// zeros print as "0". Languages that preserve the sign can write it
/// separately and pass the absolute value.
#[derive(Default)]
pub struct IntegerBuffer(itoa::Buffer);

impl IntegerBuffer {
    #[inline]
    pub fn unsigned(&mut self, n: u64) -> &str {
        self.0.format(n)
    }

    /// Decimal signed integer text, including both 64-bit endpoints.
    #[inline]
    pub fn signed(&mut self, n: i64) -> &str {
        self.0.format(n)
    }

    /// Include the endpoints of the interval of consecutive integers that
    /// binary64 can represent. Larger values need a shortest-digit policy.
    #[inline]
    pub fn exact_value(n: f64) -> Option<i64> {
        if n.abs() > 9_007_199_254_740_992.0 {
            return None;
        }
        let v = n as i64;
        if v as f64 != n {
            return None;
        }
        Some(v)
    }

    /// The digits of an integer accepted by [`Self::exact_value`].
    #[inline]
    pub fn exact(&mut self, n: f64) -> Option<&str> {
        Some(self.signed(Self::exact_value(n)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::string::ToString;

    #[test]
    fn signed_limbs() {
        let mut buf = IntegerBuffer::default();
        for n in [i64::MIN, i32::MIN as i64, -1, 0, 1, i32::MAX as i64, i64::MAX] {
            assert_eq!(buf.signed(n), n.to_string());
        }
    }

    #[test]
    fn exact_boundaries() {
        let mut buf = IntegerBuffer::default();
        for n in [
            0.0,
            -0.0,
            1.0,
            -1.0,
            1e15,
            -1e15,
            9007199254740992.0,
            -9007199254740992.0,
        ] {
            assert_eq!(buf.exact(n).unwrap(), (n as i64).to_string());
        }
        for n in [
            9007199254740994.0,
            -9007199254740994.0,
            0.1,
            0.5,
            1e-7,
            f64::NAN,
            f64::INFINITY,
        ] {
            assert!(buf.exact(n).is_none());
        }
    }
}
