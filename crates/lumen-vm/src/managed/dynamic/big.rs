//! Arbitrary-precision integers for modules whose rules promote on overflow
//! ([`Rules::PROMOTE_INTEGERS`]). A big value is never one that fits INT, so
//! equal numbers have one representation.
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
    pub(super) fn big_value(&self, v: &Value) -> Option<BigInt> {
        let payload = v.payload()?;
        let guard = payload.try_borrow().ok()?;
        match &guard.kind {
            Kind::Dynamic(Object::Big(b)) => Some(b.clone()),
            _ => None,
        }
    }

    /// An INT when the value fits one, else a big payload.
    pub(super) fn integer_value(&self, value: BigInt) -> Res<Value> {
        match value.to_i64() {
            Some(i) if !self.distinct_bigints() => Ok(Value::int(i)),
            _ => self.object(Object::Big(value)),
        }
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
        let (x, y) = (self.big_value(a), self.big_value(b));
        if x.is_none() && y.is_none() { return Ok(None); }
        if self.distinct_bigints() {
            return match (x, y) {
                (Some(x), Some(y)) => self.big_op(op, &x, &y).map(Some),
                _ => {
                    let other = if self.big_value(a).is_some() { b } else { a };
                    let joins = op == ADD && self.rules().has(Rules::ADD_TEXT) && other.is_text();
                    if joins || other.table_kind().is_some() { return Ok(None); }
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
            BigIntError::DivisionByZero => self.raise(abi::ZERO_DIVISION),
            BigIntError::NegativeExponent => self.raise(abi::DOMAIN),
        }
    }

    pub(super) fn big_op(&self, op: u32, x: &BigInt, y: &BigInt) -> Res<Value> {
        let rules = self.rules();
        let result = match op {
            abi::ARITH_AND => Ok(x.bitand(y)),
            abi::ARITH_OR => Ok(x.bitor(y)),
            abi::ARITH_XOR => Ok(x.bitxor(y)),
            abi::ARITH_USHR if !x.is_negative() => return self.big_op(abi::ARITH_SHR, x, y),
            ADD => x.checked_add(y),
            SUB => x.checked_sub(y),
            MUL => x.checked_mul(y),
            DIV if rules.has(Rules::TRUE_DIVISION) && !self.distinct_bigints() => {
                if y.is_zero() && rules.has(Rules::ZERO_DIVISION_THROWS) { return self.raise(abi::ZERO_DIVISION); }
                return Ok(Value::num(x.to_f64() / y.to_f64()));
            }
            DIV | IDIV | MOD if y.is_zero() => return self.raise(abi::ZERO_DIVISION),
            IDIV if rules.has(Rules::FLOOR_MOD) => match x.divmod_floor(y) {
                Some((q, _)) => Ok(q),
                None => return self.raise(abi::ZERO_DIVISION),
            },
            DIV | IDIV => x.checked_div(y),
            MOD if rules.has(Rules::FLOOR_MOD) => match x.divmod_floor(y) {
                Some((_, r)) => Ok(r),
                None => return self.raise(abi::ZERO_DIVISION),
            },
            MOD => x.checked_rem(y),
            POW if y.is_negative() => return Ok(Value::num(libm::pow(x.to_f64(), y.to_f64()))),
            POW => x.pow(y),
            abi::ARITH_SHL | abi::ARITH_SHR => {
                let Some(count) = y.to_i64() else { return self.raise(abi::DOMAIN) };
                if count < 0 { return self.raise(abi::DOMAIN); }
                if op == abi::ARITH_SHL { x.checked_shl(count as u128) } else { Ok(x.shr(count as u64)) }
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

    pub(super) fn big_is_zero(&self, v: &Value) -> Option<bool> { self.big_value(v).map(|n| n.is_zero()) }

    /// Order of two values when either is big. The outer None means neither is.
    pub(super) fn big_cmp(&self, a: &Value, b: &Value) -> Option<Option<Ordering>> {
        let (x, y) = (self.big_value(a), self.big_value(b));
        let other = |v: &Value, big: &BigInt| -> Option<Ordering> {
            match v.tag() {
                abi::NUM | abi::FLOAT32 => big.cmp_f64(v.as_num().unwrap_or(f64::NAN)),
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
        self.distinct_bigints() && self.big_value(a).is_some() != self.big_value(b).is_some()
    }

    pub(super) fn big_same(&self, a: &Value, b: &Value) -> Option<bool> {
        match (self.big_value(a), self.big_value(b)) {
            (None, None) => None,
            (Some(x), Some(y)) => Some(x == y),
            _ => Some(false),
        }
    }

    pub(super) fn big_hash(&self, v: &Value) -> Option<u64> {
        let (negative, words) = {
            let big = self.big_value(v)?;
            let (negative, words) = big.words();
            (negative, words.to_vec())
        };
        Some(words.iter().fold(mix(u64::from(negative) + 0x6269_67), |h, &w| mix(h ^ w)))
    }

    pub(super) fn big_text(&self, v: &Value) -> Option<alloc::string::String> {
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
                let n = self.integer_operand(&arg(1))?;
                if id == I::BigAsIntN { self.integer_value(n.as_int_n(bits)) } else {
                    match n.as_uint_n(bits) { Ok(r) => self.integer_value(r), Err(e) => self.big_error(e) }
                }
            }
            _ => self.raise(UNSUPPORTED),
        }
    }

    fn to_big(&self, v: &Value) -> Res<Value> {
        if self.big_value(v).is_some() { return Ok(v.clone()); }
        if let Some(b) = v.as_bool() { return self.integer_value(BigInt::from_i64(i64::from(b))); }
        if let Some(i) = v.as_index() { return self.integer_value(BigInt::from_i64(i)); }
        if let Some(x) = v.as_num() {
            return match BigInt::from_f64(x) {
                Some(n) => self.integer_value(n),
                None => self.raise(abi::DOMAIN),
            };
        }
        let Some(text) = self.text_of(v).and_then(|t| t.str().map(alloc::string::String::from)) else { return self.raise(TYPE) };
        let text = text.trim();
        let (radix, digits) = match text.as_bytes() {
            [b'0', b'x' | b'X', ..] => (16, &text[2..]),
            [b'0', b'o' | b'O', ..] => (8, &text[2..]),
            [b'0', b'b' | b'B', ..] => (2, &text[2..]),
            _ => (10, text),
        };
        if digits.is_empty() && radix == 10 { return self.integer_value(BigInt::zero()); }
        let (negative, digits) = match digits.as_bytes() {
            [b'-', ..] if radix == 10 => (true, &digits[1..]),
            [b'+', ..] if radix == 10 => (false, &digits[1..]),
            _ => (false, digits),
        };
        match BigInt::parse_radix_checked(digits, radix) {
            Ok(Some(n)) => self.integer_value(if negative { n.neg() } else { n }),
            Ok(None) => self.raise(abi::MALFORMED),
            Err(e) => self.big_error(e),
        }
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
