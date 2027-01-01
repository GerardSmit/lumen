//! Arbitrary-precision integers for modules whose rules promote on overflow
//! ([`Rules::PROMOTE_INTEGERS`]) or have a distinct integer type. Keep a
//! single unsigned limb in the word until an operation needs more precision.
use crate::math::functions as libm;
use super::*;
use super::arith::mix;
use core::cmp::Ordering;
use lumen_common::bigint::{BigInt, BigIntError};

const ADD: u32 = 0;
const SUB: u32 = 1;
const MUL: u32 = 2;
const DIV: u32 = 3;
const IDIV: u32 = 4;
const MOD: u32 = 5;
const POW: u32 = 6;

impl Context {
    pub(super) fn is_big(&self, v: &Value) -> bool {
        v.tag() == abi::BIG_UINT || v.payload().is_some_and(|p| p.try_borrow().is_ok_and(|g|
            matches!(&g.kind, Kind::Dynamic(Object::Big(_)))))
    }

    pub(super) fn big_value(&self, v: &Value) -> Option<BigInt> {
        if v.tag() == abi::BIG_UINT { return Some(BigInt::from_u64(v.word().bits)); }
        let payload = v.payload()?;
        let guard = payload.try_borrow().ok()?;
        match &guard.kind {
            Kind::Dynamic(Object::Big(b)) => Some(b.clone()),
            _ => None,
        }
    }

    /// Promoting languages keep INT as their canonical small integer.
    fn unsigned_integer(&self, n: u64) -> Value {
        Value::plain(Word::unsigned_integer(n, self.distinct_bigints()))
    }

    pub(super) fn integer_value(&self, value: BigInt) -> Res<Value> {
        if let Some(n) = value.to_i128() {
            if let Ok(u) = u64::try_from(n) { return Ok(self.unsigned_integer(u)); }
            if !self.distinct_bigints() {
                if let Ok(i) = i64::try_from(n) { return Ok(Value::int(i)); }
            }
        }
        self.object(Object::Big(value))
    }

    pub(super) fn big_float(&self, v: &Value) -> Option<f64> {
        if v.tag() == abi::BIG_UINT { return Some(v.word().bits as f64); }
        self.big_value(v).map(|n| n.to_f64())
    }

    pub(super) fn distinct_bigints(&self) -> bool { self.rules().has(Rules::DISTINCT_BIGINTS) }

    pub(super) fn big_operand(&self, v: &Value) -> Option<BigInt> {
        if let Some(b) = self.big_value(v) { return Some(b); }
        match v.tag() {
            abi::INT | abi::INT32 => Some(BigInt::from_i64(v.word().bits as i64)),
            abi::BOOL if self.rules().has(Rules::BOOL_IS_INT) => Some(BigInt::from_i64(v.word().bits as i64)),
            _ => None,
        }
    }

    /// The exact result of an operation that overflowed 64 bits.
    pub(super) fn promote(&self, op: u32, a: i64, b: i64) -> Res<Value> {
        self.big_op(op, &BigInt::from_i64(a), &BigInt::from_i64(b))
    }

    /// Arithmetic with a big operand. None when neither operand is big.
    pub(super) fn big_binary(&self, op: u32, a: &Value, b: &Value) -> Res<Option<Value>> {
        if a.tag() == abi::BIG_UINT && b.tag() == abi::BIG_UINT {
            let (x, y) = (a.word().bits, b.word().bits);
            let limb = match op {
                ADD => x.checked_add(y),
                SUB => x.checked_sub(y),
                MUL => x.checked_mul(y),
                DIV if self.rules().has(Rules::TRUE_DIVISION) && !self.distinct_bigints() => None,
                DIV | IDIV => x.checked_div(y),
                MOD => x.checked_rem(y),
                abi::ARITH_AND => Some(x & y),
                abi::ARITH_OR => Some(x | y),
                abi::ARITH_XOR => Some(x ^ y),
                abi::ARITH_SHL if y < 64 => u64::try_from(u128::from(x) << y).ok(),
                abi::ARITH_SHR if y < 64 => Some(x >> y),
                abi::ARITH_USHR if y < 64 && !self.distinct_bigints() => Some(x >> y),
                _ => None,
            };
            if let Some(n) = limb { return Ok(Some(self.unsigned_integer(n))); }
        }
        let (x, y) = (self.big_value(a), self.big_value(b));
        if x.is_none() && y.is_none() { return Ok(None); }
        if self.distinct_bigints() {
            return match (x, y) {
                (Some(x), Some(y)) => self.big_op(op, &x, &y).map(Some),
                _ => {
                    let other = if self.is_big(a) { b } else { a };
                    let joins = op == ADD && self.rules().has(Rules::ADD_TEXT) && other.is_text();
                    if joins || self.object_like(other) { return Ok(None); }
                    self.detail(TYPE, "Cannot mix BigInt and other types, use explicit conversions")
                }
            };
        }
        let float = |v: &Value| matches!(v.tag(), abi::NUM | abi::FLOAT32);
        if float(a) || float(b) {
            let widen = |v: &Value, big: Option<BigInt>| big.map_or_else(|| v.clone(), |n| Value::num(n.to_f64()));
            return self.arith(op, &widen(a, x), &widen(b, y)).map(Some);
        }
        let (Some(x), Some(y)) = (self.big_operand(a), self.big_operand(b)) else { return Ok(None) };
        self.big_op(op, &x, &y).map(Some)
    }

    fn big_error<T>(&self, error: BigIntError) -> Res<T> {
        match error {
            BigIntError::TooLarge => self.exhausted(),
            BigIntError::DivisionByZero => self.zero_division(),
            BigIntError::NegativeExponent => self.raise(abi::DOMAIN),
        }
    }

    pub(super) fn big_op(&self, op: u32, x: &BigInt, y: &BigInt) -> Res<Value> {
        let rules = self.rules();
        let result = match op {
            abi::ARITH_AND => Ok(x.bitand(y)),
            abi::ARITH_OR => Ok(x.bitor(y)),
            abi::ARITH_XOR => Ok(x.bitxor(y)),
            abi::ARITH_USHR if self.distinct_bigints() => return self.detail(TYPE, "BigInts have no unsigned right shift, use >> instead"),
            abi::ARITH_USHR if !x.is_negative() => return self.big_op(abi::ARITH_SHR, x, y),
            ADD => x.checked_add(y),
            SUB => x.checked_sub(y),
            MUL => x.checked_mul(y),
            DIV if rules.has(Rules::TRUE_DIVISION) && !self.distinct_bigints() => {
                if y.is_zero() && rules.has(Rules::ZERO_DIVISION_THROWS) { return self.zero_division(); }
                return Ok(Value::num(x.to_f64() / y.to_f64()));
            }
            DIV | IDIV | MOD if y.is_zero() => return self.zero_division(),
            IDIV if rules.has(Rules::FLOOR_MOD) => match x.divmod_floor(y) {
                Some((q, _)) => Ok(q),
                None => return self.zero_division(),
            },
            DIV | IDIV => x.checked_div(y),
            MOD if rules.has(Rules::FLOOR_MOD) => match x.divmod_floor(y) {
                Some((_, r)) => Ok(r),
                None => return self.zero_division(),
            },
            MOD => x.checked_rem(y),
            POW if y.is_negative() && self.distinct_bigints() => return self.detail(abi::DOMAIN, "Exponent must be non-negative"),
            POW if y.is_negative() => return Ok(Value::num(libm::pow(x.to_f64(), y.to_f64()))),
            POW => x.pow(y),
            abi::ARITH_SHL | abi::ARITH_SHR => {
                let Some(count) = y.to_i64() else { return self.raise(abi::DOMAIN) };
                if count < 0 && !self.distinct_bigints() { return self.raise(abi::DOMAIN); }
                // A negative count shifts the other way.
                let left = (op == abi::ARITH_SHL) == (count >= 0);
                if left { x.checked_shl(count.unsigned_abs().into()) } else { Ok(x.shr(count.unsigned_abs())) }
            }
            _ => return self.raise(TYPE),
        };
        match result {
            Ok(value) => self.integer_value(value),
            Err(error) => self.big_error(error),
        }
    }

    pub(super) fn big_negate(&self, v: &Value) -> Option<Res<Value>> {
        let n = self.big_value(v)?;
        Some(self.integer_value(n.neg()))
    }

    pub(super) fn big_complement(&self, v: &Value) -> Option<Res<Value>> {
        let n = self.big_value(v)?;
        Some(self.integer_value(n.not()))
    }

    pub(super) fn big_is_zero(&self, v: &Value) -> Option<bool> {
        if v.tag() == abi::BIG_UINT { return Some(v.word().bits == 0); }
        self.big_value(v).map(|n| n.is_zero())
    }

    /// Order of two values when either is big. The outer None means neither is.
    pub(super) fn big_cmp(&self, a: &Value, b: &Value) -> Option<Option<Ordering>> {
        if a.tag() == abi::BIG_UINT && b.tag() == abi::BIG_UINT {
            return Some(Some(a.word().bits.cmp(&b.word().bits)));
        }
        let (x, y) = (self.big_value(a), self.big_value(b));
        // An object converts before it is compared.
        if self.distinct_bigints() && (x.is_none() && self.object_like(a) || y.is_none() && self.object_like(b)) { return None; }
        let coerces = self.rules().has(Rules::COERCES_TO_NUMBER);
        let other = |v: &Value, big: &BigInt| -> Option<Ordering> {
            match v.tag() {
                abi::NUM | abi::FLOAT32 => big.cmp_f64(v.as_num().unwrap_or(f64::NAN)),
                abi::BOOL if coerces => Some(big.cmp(&BigInt::from_i64(i64::from(v.as_bool() == Some(true))))),
                abi::NULL if coerces => Some(big.cmp(&BigInt::zero())),
                _ if coerces && v.is_text() => self.big_of_text(v).and_then(Result::ok).flatten().map(|n| big.cmp(&n)),
                _ => self.big_operand(v).map(|n| big.cmp(&n)),
            }
        };
        match (x, y) {
            (None, None) => None,
            (Some(x), Some(y)) => Some(Some(x.cmp(&y))),
            (Some(x), None) => Some(other(b, &x)),
            (None, Some(y)) => Some(other(a, &y).map(Ordering::reverse)),
        }
    }

    /// Whether strict equality sees exactly one of the values as big.
    pub(super) fn big_mismatch(&self, a: &Value, b: &Value) -> bool {
        self.distinct_bigints() && self.is_big(a) != self.is_big(b)
    }

    pub(super) fn big_same(&self, a: &Value, b: &Value) -> Option<bool> {
        if a.tag() == abi::BIG_UINT && b.tag() == abi::BIG_UINT { return Some(a.same(b)); }
        match (self.big_value(a), self.big_value(b)) {
            (None, None) => None,
            (Some(x), Some(y)) => Some(x == y),
            _ => Some(false),
        }
    }

    pub(super) fn big_hash(&self, v: &Value) -> Option<u64> {
        if v.tag() == abi::BIG_UINT {
            // The canonical magnitude of zero has no words.
            let seed = mix(0x6269_67);
            return Some(if v.word().bits == 0 { seed } else { mix(seed ^ v.word().bits) });
        }
        let big = self.big_value(v)?;
        let (negative, words) = big.words();
        Some(words.iter().fold(mix(u64::from(negative) + 0x6269_67), |h, &w| mix(h ^ w)))
    }

    pub(super) fn big_text(&self, v: &Value) -> Option<alloc::string::String> {
        if v.tag() == abi::BIG_UINT { return Some(alloc::string::ToString::to_string(&v.word().bits)); }
        self.big_value(v).map(|b| b.to_string_radix(10))
    }
}

impl Context {
    fn integer_operand(&self, v: &Value) -> Res<BigInt> {
        match self.big_operand(v) {
            Some(n) => Ok(n),
            None => match v.as_index() {
                Some(i) => Ok(BigInt::from_i64(i)),
                None => self.raise(TYPE),
            },
        }
    }

    fn radix_of(&self, v: Option<&Value>) -> Res<u32> {
        match v.filter(|v| !v.is_nil()) {
            None => Ok(10),
            Some(v) => match v.as_index().and_then(|r| u32::try_from(r).ok()).filter(|r| (0..=36).contains(r) && *r != 1) {
                Some(r) => Ok(r),
                None => self.raise(abi::DOMAIN),
            },
        }
    }

    #[cfg_attr(not(feature = "aot-specialize"), inline(never))]
    #[cfg_attr(feature = "aot-specialize", inline(always))]
    pub(super) fn big_intrinsic(&self, id: Intrinsic, args: &[Value]) -> Res<Value> {
        use Intrinsic as I;
        let arg = |i: usize| args.get(i).cloned().unwrap_or(Value::NIL);
        match id {
            I::ModPow => {
                let (base, exp, modulus) = (self.integer_operand(&arg(0))?, self.integer_operand(&arg(1))?, self.integer_operand(&arg(2))?);
                match base.pow_mod(&exp, &modulus) {
                    Some(r) => self.integer_value(r),
                    None => self.raise(abi::DOMAIN),
                }
            }
            I::IntegerSqrt => match self.integer_operand(&arg(0))?.isqrt() {
                Some(r) => self.integer_value(r),
                None => self.raise(abi::DOMAIN),
            },
            I::Gcd => {
                let (a, b) = (self.integer_operand(&arg(0))?, self.integer_operand(&arg(1))?);
                self.integer_value(a.gcd(&b))
            }
            I::BitLength => Ok(Value::int(self.integer_operand(&arg(0))?.bit_len() as i64)),
            I::IntegerParse => {
                let radix = self.radix_of(args.get(1))?;
                let Some(text) = self.text_of(&arg(0)).and_then(|t| t.str().map(alloc::string::String::from)) else {
                    return self.raise(TYPE);
                };
                let (negative, digits) = match text.trim().as_bytes() {
                    [b'-', ..] => (true, &text.trim()[1..]),
                    [b'+', ..] => (false, &text.trim()[1..]),
                    _ => (false, text.trim()),
                };
                let (radix, digits) = match prefixed(digits, radix) {
                    Some(split) => split,
                    None => return Ok(Value::NIL),
                };
                match BigInt::parse_radix_checked(&digits, radix) {
                    Ok(Some(n)) => self.integer_value(if negative { n.neg() } else { n }),
                    Ok(None) => Ok(Value::NIL),
                    Err(error) => self.big_error(error),
                }
            }
            I::IntegerFormat => {
                let radix = self.radix_of(args.get(1))?;
                let n = self.integer_operand(&arg(0))?;
                match n.to_string_radix_checked(radix, self.text_budget()) {
                    Some(s) => self.new_text(&s),
                    None => self.exhausted(),
                }
            }
            I::IntegerFromFloat => {
                let Some(x) = arg(0).as_num().or_else(|| arg(0).as_index().map(|i| i as f64)) else { return self.raise(TYPE) };
                match BigInt::from_f64(libm::trunc(x)) {
                    Some(n) => self.integer_value(n),
                    None => self.raise(abi::DOMAIN),
                }
            }
            I::ToBig => self.to_big(&arg(0)),
            I::BigAsIntN | I::BigAsUintN => {
                let Some(bits) = arg(0).as_index().and_then(|b| u64::try_from(b).ok()) else { return self.raise(abi::DOMAIN) };
                let operand = arg(1);
                if id == I::BigAsUintN && operand.tag() == abi::BIG_UINT && self.distinct_bigints() {
                    let mask = 1u64.checked_shl(bits.min(64) as u32).unwrap_or(0).wrapping_sub(1);
                    return Ok(Value::plain(Word::big_uint(operand.word().bits & mask)));
                }
                let n = self.integer_operand(&operand)?;
                if id == I::BigAsIntN { self.integer_value(n.as_int_n(bits)) } else {
                    match n.as_uint_n(bits) { Ok(r) => self.integer_value(r), Err(e) => self.big_error(e) }
                }
            }
            _ => self.raise(UNSUPPORTED),
        }
    }

    /// The big integer that is stored for `v` where only big integers belong: numbers do not become one there.
    pub(super) fn big_element(&self, v: &Value) -> Res<Value> {
        let v = self.primitive(v, "number")?.unwrap_or_else(|| v.clone());
        if self.is_big(&v) || v.is_text() && !super::text::is_symbol(&v) || v.as_bool().is_some() { self.to_big(&v) } else { self.not_big(TYPE, &v) }
    }

    fn not_big<T>(&self, kind: u32, v: &Value) -> Res<T> {
        let shown = if super::text::is_symbol(v) { self.display(v, false)? } else { self.display_plain(v, false)? };
        self.raise_with(kind, abi::MSG_NOT_BIG, alloc::vec![shown])
    }

    fn to_big(&self, v: &Value) -> Res<Value> {
        if self.is_big(v) { return Ok(v.clone()); }
        if let Some(given) = self.primitive(v, "number")? { return self.to_big(&given); }
        if super::text::is_symbol(v) { return self.not_big(TYPE, v); }
        if self.distinct_bigints() {
            if let Some(i) = v.as_index().and_then(|i| u64::try_from(i).ok()) {
                return Ok(Value::plain(Word::big_uint(i)));
            }
        }
        if let Some(b) = v.as_bool() { return self.integer_value(BigInt::from_i64(i64::from(b))); }
        if let Some(i) = v.as_index() { return self.integer_value(BigInt::from_i64(i)); }
        if let Some(x) = v.as_num() {
            return match BigInt::from_f64(x) {
                Some(n) => self.integer_value(n),
                None => self.raise_with(abi::DOMAIN, abi::MSG_BIG_FRACTION, alloc::vec![self.display_plain(v, false)?]),
            };
        }
        match self.big_of_text(v) {
            Some(Ok(Some(n))) => self.integer_value(n),
            Some(Ok(None)) => self.not_big(abi::MALFORMED, v),
            Some(Err(e)) => self.big_error(e),
            None => self.not_big(TYPE, v),
        }
    }

    /// The integer that a text spells, None for any other value.
    fn big_of_text(&self, v: &Value) -> Option<Result<Option<BigInt>, BigIntError>> {
        let text = self.text_of(v).and_then(|t| t.str().map(alloc::string::String::from))?;
        let text = super::number::trimmed(&text, self.rules());
        let (radix, digits) = match text.as_bytes() {
            [b'0', b'x' | b'X', ..] => (16, &text[2..]),
            [b'0', b'o' | b'O', ..] => (8, &text[2..]),
            [b'0', b'b' | b'B', ..] => (2, &text[2..]),
            _ => (10, text),
        };
        if digits.is_empty() && radix == 10 { return Some(Ok(Some(BigInt::zero()))); }
        let (negative, digits) = match digits.as_bytes() {
            [b'-', ..] if radix == 10 => (true, &digits[1..]),
            [b'+', ..] if radix == 10 => (false, &digits[1..]),
            _ => (false, digits),
        };
        Some(BigInt::parse_radix_checked(digits, radix).map(|n| n.map(|n| if negative { n.neg() } else { n })))
    }
}

/// The radix and digits of integer text: a `0x`, `0o` or `0b` prefix matching the radix is dropped,
/// and `_` may separate digits (or follow the prefix). None when the underscores are misplaced.
fn prefixed(digits: &str, radix: u32) -> Option<(u32, alloc::string::String)> {
    let mut radix = radix;
    let mut rest = digits;
    let mut after_prefix = false;
    for (prefix, r) in [("0x", 16), ("0o", 8), ("0b", 2)] {
        if (radix == r || radix == 0) && rest.len() > 2 && rest.as_bytes()[..2].eq_ignore_ascii_case(prefix.as_bytes()) {
            rest = &rest[2..];
            radix = r;
            after_prefix = true;
            break;
        }
    }
    if radix == 0 { radix = 10; }
    let mut out = alloc::string::String::new();
    let mut separator = !after_prefix;
    for c in rest.chars() {
        if c == '_' {
            if separator { return None; }
            separator = true;
            continue;
        }
        separator = false;
        out.push(c);
    }
    if separator && !rest.is_empty() { return None; }
    Some((radix, out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::managed::dynamic::image::tests::with_names;

    #[test]
    fn word_integers_keep_exact_type_hash_and_full_products() {
        with_names(Rules::DISTINCT_BIGINTS, &[], |ctx| {
            for n in [0, 1, 1 << 63, u64::MAX] {
                let x = ctx.integer_value(BigInt::from_u64(n)).unwrap();
                assert_eq!((x.tag(), x.word().bits), (abi::BIG_UINT, n));
                let boxed = ctx.object(Object::Big(BigInt::from_u64(n))).unwrap();
                assert_eq!(ctx.big_hash(&x), ctx.big_hash(&boxed));
                assert_eq!(ctx.big_same(&x, &boxed), Some(true));
                assert_eq!(ctx.big_cmp(&x, &boxed), Some(Some(Ordering::Equal)));
                assert_eq!(ctx.big_is_zero(&x), Some(n == 0));
                assert!(ctx.big_mismatch(&x, &Value::num(n as f64)));
            }
            let top = ctx.unsigned_integer(u64::MAX);
            let one = ctx.unsigned_integer(1);
            let product = ctx.big_binary(MUL, &top, &top).unwrap().unwrap();
            assert_eq!(product.tag(), abi::REF);
            let quotient = ctx.big_binary(DIV, &product, &top).unwrap().unwrap();
            assert_eq!(quotient.tag(), abi::BIG_UINT);
            assert_eq!(quotient.word().bits, u64::MAX);
            let wide = ctx.big_binary(ADD, &top, &one).unwrap().unwrap();
            assert_eq!(ctx.big_text(&wide).as_deref(), Some("18446744073709551616"));
            let neg = ctx.big_binary(SUB, &one, &wide).unwrap().unwrap();
            assert_eq!(ctx.big_text(&neg).as_deref(), Some("-18446744073709551615"));
            for bits in [0, 1, 8, 63, 64, 65] {
                let low = ctx.big_intrinsic(Intrinsic::BigAsUintN, &[Value::int(bits), top.clone()]).unwrap();
                assert_eq!(low.tag(), abi::BIG_UINT);
                assert_eq!(low.word().bits, 1_u64.checked_shl(bits as u32).unwrap_or(0).wrapping_sub(1));
            }
        });
    }

    #[test]
    fn promotion_recovers_small_signed_integers_and_true_division() {
        with_names(Rules::PROMOTE_INTEGERS.with(Rules::TRUE_DIVISION), &[], |ctx| {
            let wide = ctx.promote(ADD, i64::MAX, 1).unwrap();
            assert_eq!((wide.tag(), wide.word().bits), (abi::BIG_UINT, 1 << 63));
            let small = ctx.big_binary(SUB, &wide, &wide).unwrap().unwrap();
            assert_eq!((small.tag(), small.as_index()), (abi::INT, Some(0)));
            let quotient = ctx.big_binary(DIV, &wide, &wide).unwrap().unwrap();
            assert_eq!((quotient.tag(), quotient.as_num()), (abi::NUM, Some(1.0)));
        });
    }
}
