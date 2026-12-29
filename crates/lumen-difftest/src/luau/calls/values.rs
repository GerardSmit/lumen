//! Expressions for the values that cases are called with.

use std::fmt::Write as _;

use crate::common::Rng;
use crate::luau::flavor::Flavor;

/// `bytes` as a string literal that both languages read.
pub fn quote(bytes: &[u8]) -> String {
    let mut out = String::from("\"");
    for &b in bytes {
        match b {
            b'"' | b'\\' => write!(out, "\\{b:03}").unwrap(),
            32..=126 => out.push(b as char),
            _ => write!(out, "\\{b:03}").unwrap(),
        }
    }
    out.push('"');
    out
}

pub(super) fn pick<T: Copy>(rng: &mut Rng, list: &[T]) -> T {
    list[rng.below(list.len())]
}

pub(super) const NUMBERS: &[&str] = &[
    "0", "(-0.0)", "1", "(-1)", "2", "3.7", "(-3.7)", "0.5", "(-0.5)", "1.5", "2.5", "1e15", "1e16", "1e100",
    "(-1e100)", "2147483647", "2147483648", "4294967295", "4294967296", "9007199254740992", "9007199254740994",
    "(-2147483648)", "9223372036854775808", "(1/0)", "(-1/0)", "(0/0)", "1e-5", "0.1", "(1/3)", "123456789012",
    "4.9406564584124654e-324", "1.7976931348623157e308", "100", "255", "256",
];

pub(super) const NUMERIC_STRINGS: &[&str] =
    &["\"10\"", "\" 0x10 \"", "\"1e2\"", "\"abc\"", "\"\"", "\"-7\"", "\"  3.5  \"", "\"0x\"", "\"inf\"", "\"nan\""];

pub(super) fn random_number(rng: &mut Rng) -> String {
    match rng.below(5) {
        0 | 1 => signed(rng.below(20) as i64 - 6),
        2 => signed(rng.below(2_000_001) as i64 - 1_000_000),
        3 => {
            let v = (rng.below(20_001) as i64 - 10_000) as f64 / pick(rng, &[2.0, 4.0, 8.0, 10.0, 100.0]);
            if v < 0.0 {
                format!("({v:?})")
            } else {
                format!("{v:?}")
            }
        }
        _ => {
            let mantissa = 1 + rng.next() % (1 << 53);
            let exponent = rng.below(160) as i64 - 80;
            format!("math.ldexp({mantissa}, {exponent})")
        }
    }
}

pub(super) fn signed(v: i64) -> String {
    if v < 0 {
        format!("({v})")
    } else {
        v.to_string()
    }
}

pub(super) fn number(rng: &mut Rng) -> String {
    match rng.below(10) {
        0..=4 => pick(rng, NUMBERS).to_string(),
        5 => pick(rng, NUMERIC_STRINGS).to_string(),
        _ => random_number(rng),
    }
}

pub(super) fn integer(rng: &mut Rng) -> String {
    match rng.below(10) {
        0 => pick(rng, NUMBERS).to_string(),
        1 => pick(rng, &["2.5", "(-2.5)", "\"3\"", "1000000"]).to_string(),
        _ => signed(rng.below(12) as i64 - 3),
    }
}

/// A position in a string or list, mostly small.
pub(super) fn position(rng: &mut Rng) -> String {
    match rng.below(12) {
        0 => pick(rng, &["2147483647", "(-2147483648)", "(0/0)", "2.5", "\"2\"", "100", "(-100)"]).to_string(),
        _ => signed(rng.below(16) as i64 - 6),
    }
}

/// A repetition count or size, never one that takes much memory.
pub(super) fn count(rng: &mut Rng) -> String {
    match rng.below(10) {
        0 => pick(rng, &["(-1)", "(-100)", "0", "(0/0)", "2.5", "\"3\""]).to_string(),
        _ => pick(rng, &["0", "1", "2", "3", "4", "5", "7", "10", "16", "40", "100"]).to_string(),
    }
}

const WORDS: &[&str] = &[
    "a", "ab", "abc", "hello", "world", "Lumen", "MiXeD", "x", "key", "value", "foo", "bar", "42", "3.14", "-1",
    "%d", "%", " ", ", ", "::", ".", "\n", "\t", "_", "(", ")", "[", "]", "^", "$", "*", "+", "-", "?",
];

pub(super) fn bytes(rng: &mut Rng) -> Vec<u8> {
    match rng.below(12) {
        0 => Vec::new(),
        1 => vec![rng.below(256) as u8],
        2 => b"a\0b\0\0c".to_vec(),
        3 => (0..1 + rng.below(8)).map(|_| 128 + rng.below(128) as u8).collect(),
        4 => pick(rng, &["h\u{e9}llo", "\u{20ac}100", "\u{1F600}x\u{1F601}", "\u{4e2d}\u{6587}"]).as_bytes().to_vec(),
        5 => pick(rng, &[&b"\xc3"[..], b"a\x80b", b"\xed\xa0\x80", b"\xf4\x90\x80\x80", b"\xc0\xaf", b"\xff\xfe"]).to_vec(),
        6 => b"line one\nline two\r\n\n".to_vec(),
        7 => (0..1 + rng.below(12)).map(|_| b'0' + rng.below(10) as u8).collect(),
        _ => {
            let mut s = Vec::new();
            for _ in 0..1 + rng.below(5) {
                s.extend_from_slice(pick(rng, WORDS).as_bytes());
            }
            s
        }
    }
}

pub(super) fn string(rng: &mut Rng) -> String {
    if rng.chance(8) {
        let unit = bytes(rng);
        let n = pick(rng, &[100, 300, 1000]) / unit.len().max(1);
        return format!("string.rep({}, {n})", quote(&unit));
    }
    quote(&bytes(rng))
}

/// A value of any type that has no address in its text form.
pub(super) fn plain(rng: &mut Rng) -> String {
    match rng.below(8) {
        0 => "nil".to_string(),
        1 => pick(rng, &["true", "false"]).to_string(),
        2 | 3 => number(rng),
        _ => string(rng),
    }
}

/// A value of any type.
pub(super) fn any(rng: &mut Rng) -> String {
    match rng.below(10) {
        0 => pick(rng, &["{}", "{1, 2, 3}", "{a = 1, b = \"two\"}", "{{}, {1}}"]).to_string(),
        1 => pick(rng, &["math.abs", "function() return 1 end", "coroutine.create(function() end)"]).to_string(),
        2 => pick(rng, &["O(1, \"tostring\")", "O(1, \"all\")", "O(2, \"metatable\")"]).to_string(),
        _ => plain(rng),
    }
}

/// Something of a type that the parameter does not expect.
pub(super) fn wrong(rng: &mut Rng) -> String {
    pick(rng, &["nil", "true", "false", "{}", "function() end", "\"abc\"", "1.5", "(-1)", "\"\""]).to_string()
}

pub(super) fn list(rng: &mut Rng) -> String {
    match rng.below(8) {
        0 => "{}".to_string(),
        1 => "{\"b\", \"a\", \"c\", \"aa\", \"\"}".to_string(),
        2 => "{1, \"a\", 2.5, \"10\"}".to_string(),
        3 => "{1, {}, true}".to_string(),
        _ => {
            let items: Vec<_> = (0..1 + rng.below(8)).map(|_| signed(rng.below(20) as i64 - 5)).collect();
            format!("{{{}}}", items.join(", "))
        }
    }
}

pub(super) fn map(rng: &mut Rng) -> String {
    pick(
        rng,
        &[
            "{a = 1, b = 2}",
            "{[1] = \"x\", n = 2}",
            "{[1.5] = 1, [true] = 2, [false] = 3}",
            "{10, 20, x = 30}",
            "{[10] = 1}",
        ],
    )
    .to_string()
}

pub(super) fn function(rng: &mut Rng) -> String {
    pick(
        rng,
        &[
            "function(...) return ... end",
            "function(a) return a end",
            "function() end",
            "function(a, b) return b, a end",
            "function(...) return select(\"#\", ...) end",
            "function() error(\"P:raised\", 0) end",
            "function() error({1}) end",
            "math.abs",
            "tostring",
            "type",
            "O(1, \"call\")",
        ],
    )
    .to_string()
}

pub(super) fn comparator(rng: &mut Rng) -> String {
    pick(
        rng,
        &[
            "nil",
            "function(a, b) return a < b end",
            "function(a, b) return a > b end",
            "function(a, b) return b < a end",
            "function(a, b) error(\"P:cmp\", 0) end",
            "function(a, b) error({a ~= nil}) end",
            "function(a, b) return a.field.x end",
            "5",
        ],
    )
    .to_string()
}

pub(super) fn buffer(rng: &mut Rng) -> String {
    match rng.below(4) {
        0 => format!("buffer.create({})", pick(rng, &[0, 1, 4, 8, 16, 32])),
        1 => format!("buffer.fromstring({})", quote(&bytes(rng))),
        _ => "buffer.fromstring(\"\\001\\002\\003\\004\\005\\200\\201\\202\\255\\000\\127\\128\\240\\063\\000\\192\")".to_string(),
    }
}

/// A byte offset at, around or beyond the ends of a small buffer.
pub(super) fn offset(rng: &mut Rng) -> String {
    match rng.below(10) {
        0 => pick(rng, &["(-1)", "2147483647", "(-2147483648)", "4294967296", "2.5", "(0/0)", "1000"]).to_string(),
        _ => pick(rng, &["0", "1", "2", "3", "4", "6", "7", "8", "12", "14", "15", "16"]).to_string(),
    }
}

pub(super) fn vector(rng: &mut Rng) -> String {
    if rng.chance(20) {
        return pick(rng, &["vector.zero", "vector.one"]).to_string();
    }
    let mut c = || {
        pick(rng, &["0", "1", "(-1)", "2", "0.5", "3", "4", "1e38", "1e39", "(1/0)", "(0/0)", "(-0.0)", "0.1", "(-7.5)"])
    };
    format!("vector.create({}, {}, {})", c(), c(), c())
}

/// An operand of bit32: a number that wraps, truncates or is out of range.
///
/// Lua 5.2 rounds fractions and gives no rule for what does not fit 53 bits.
pub(super) fn bits(rng: &mut Rng, flavor: Flavor) -> String {
    if flavor == Flavor::Lua52 && rng.chance(25) {
        return pick(rng, &["(-1)", "(-2147483648)", "4294967295", "4294967296", "4294967297", "1099511627775"]).to_string();
    }
    let kind = if flavor == Flavor::Lua52 { 2 + rng.below(6) } else { rng.below(8) };
    match kind {
        0 => number(rng),
        1 => pick(rng, &["(-1)", "(-2147483648)", "4294967295", "4294967296", "4294967297", "2.5", "(-2.5)", "1e18"])
            .to_string(),
        2 => signed(rng.below(70) as i64 - 35),
        _ => (rng.next() as u32).to_string(),
    }
}
