//! `string.format`, `tonumber`, `tostring` and the text of numbers.

use super::super::values::*;
use super::super::Cx;

fn whole(cx: &mut Cx) -> String {
    match cx.rng.below(8) {
        0 => pick(&mut cx.rng, &["2.5", "(-2.5)", "4294967296", "9007199254740992", "(-9007199254740992)", "\"12\""])
            .to_string(),
        1 => signed(cx.rng.below(2_000_000_000) as i64 - 1_000_000_000),
        2 => pick(&mut cx.rng, &["0", "1", "(-1)", "127", "255", "256", "2147483647", "(-2147483648)"]).to_string(),
        _ => signed(cx.rng.below(200) as i64 - 50),
    }
}

/// An argument that suits the conversion.
fn argument(cx: &mut Cx, conversion: u8) -> String {
    match conversion {
        b'd' | b'i' | b'u' | b'x' | b'X' | b'o' => whole(cx),
        b'c' => cx.rng.below(256).to_string(),
        b'q' => {
            if cx.rng.chance(85) {
                string(&mut cx.rng)
            } else {
                number(&mut cx.rng)
            }
        }
        b's' | b'*' => match cx.rng.below(8) {
            0 => "O(7, \"tostring\")".to_string(),
            1 if cx.luau() => vector(&mut cx.rng),
            _ => plain(&mut cx.rng),
        },
        _ => number(&mut cx.rng),
    }
}

fn directive(cx: &mut Cx, out: &mut Vec<u8>) -> u8 {
    out.push(b'%');
    let flags = if cx.rng.chance(3) { 6 } else { pick(&mut cx.rng, &[0, 0, 0, 1, 1, 2]) };
    for _ in 0..flags {
        out.push(pick(&mut cx.rng, b"-+ #0"));
    }
    if cx.rng.chance(35) {
        let width = match cx.rng.below(12) {
            0 => pick(&mut cx.rng, &[99, 100, 123]),
            _ => 1 + cx.rng.below(24),
        };
        out.extend(width.to_string().bytes());
    }
    if cx.rng.chance(30) {
        out.push(b'.');
        if cx.rng.chance(85) {
            let precision = match cx.rng.below(12) {
                0 => pick(&mut cx.rng, &[20, 99, 100]),
                _ => cx.rng.below(18),
            };
            out.extend(precision.to_string().bytes());
        }
    }
    let conversion = if cx.rng.chance(6) {
        pick(&mut cx.rng, b"ypbnhlLvz$")
    } else if cx.luau() && cx.rng.chance(12) {
        b'*'
    } else {
        pick(&mut cx.rng, b"diucxXoeEfFgGaAqssddfg")
    };
    out.push(conversion);
    conversion
}

pub(super) fn directives(cx: &mut Cx) -> (String, String) {
    let mut fmt = Vec::new();
    let mut args = Vec::new();
    let mut label = None;
    for _ in 0..pick(&mut cx.rng, &[1, 1, 1, 2, 3]) {
        if cx.rng.chance(30) {
            fmt.extend_from_slice(pick(&mut cx.rng, &[&b"x="[..], b" ", b"%%", b"|", b"\n", b"\0", b"[", b"]"]));
        }
        let conversion = directive(cx, &mut fmt);
        label.get_or_insert(conversion as char);
        let value = argument(cx, conversion);
        // Integer conversions of infinities and nan are undefined in C.
        let integral = b"diucxXo".contains(&conversion);
        match cx.rng.below(30) {
            0 => args.push(pick(&mut cx.rng, &["nil", "true", "{}", "\"abc\""]).to_string()),
            1 => {}
            2 if !integral => args.push(number(&mut cx.rng)),
            _ => args.push(value),
        }
    }
    if cx.rng.chance(4) {
        fmt.push(b'%');
    }
    // A table or function would show its address.
    if fmt.iter().any(|&c| c == b's' || c == b'*') {
        for a in &mut args {
            if a == "{}" {
                *a = "nil".to_string();
            }
        }
    }
    let args: String = args.iter().map(|a| format!(", {a}")).collect();
    let body = format!("return string.format({}{args})", quote(&fmt));
    (format!("string.format %{}", label.unwrap_or('%')), body)
}

pub(in super::super) fn format(cx: &mut Cx) -> String {
    directives(cx).1
}

fn numeral(cx: &mut Cx) -> Vec<u8> {
    let rng = &mut cx.rng;
    let mut s = Vec::new();
    if rng.chance(20) {
        s.extend_from_slice(pick(rng, &[&b" "[..], b"  \t", b"\n", b"\x0b", b"\0"]));
    }
    if rng.chance(25) {
        s.extend_from_slice(pick(rng, &[&b"-"[..], b"+", b"--", b"- "]));
    }
    let (prefix, digits): (&[u8], &[u8]) = match rng.below(8) {
        0 | 1 => (pick(rng, &[&b"0x"[..], b"0X"]), b"0123456789abcdefABCDEF"),
        2 => (pick(rng, &[&b"0b"[..], b"0B", b"0o"]), b"0101012"),
        _ => (b"", b"0123456789"),
    };
    s.extend_from_slice(prefix);
    let run = |rng: &mut crate::common::Rng, s: &mut Vec<u8>, most: usize| {
        let n = if rng.chance(6) { 18 + rng.below(10) } else { rng.below(most) };
        for _ in 0..n {
            s.push(pick(rng, digits));
            if rng.chance(3) {
                s.push(b'_');
            }
        }
    };
    run(rng, &mut s, 5);
    if rng.chance(30) {
        s.push(b'.');
        run(rng, &mut s, 4);
    }
    if rng.chance(30) {
        let marks: &[u8] = if prefix.len() == 2 && prefix[1] | 32 == b'x' { b"pPe" } else { b"eE" };
        s.push(pick(rng, marks));
        if rng.chance(40) {
            s.push(pick(rng, b"+-"));
        }
        for _ in 0..rng.below(4) {
            s.push(pick(rng, b"0123456789"));
        }
    }
    if rng.chance(15) {
        s.extend_from_slice(pick(rng, &[&b" "[..], b"  \n", b"x", b" 1", b"\0", b".", b"f", b"L", b"#"]));
    }
    if rng.chance(5) {
        s = pick(rng, &[&b"inf"[..], b"-inf", b"nan", b"infinity", b"1.#INF", b"0x.", b".", b"", b"e5", b".5", b"5."]).to_vec();
    }
    s
}

pub(in super::super) fn tonumber(cx: &mut Cx) -> String {
    if cx.rng.chance(60) {
        let s = quote(&numeral(cx));
        return match cx.rng.below(6) {
            0 => format!("return tonumber({s}, 10)"),
            1 => format!("return {s} + 0"),
            _ => format!("return tonumber({s})"),
        };
    }
    let base = 2 + cx.rng.below(35);
    let mut s = Vec::new();
    if cx.rng.chance(15) {
        s.extend_from_slice(pick(&mut cx.rng, &[&b" "[..], b"-", b"0x", b"+"]));
    }
    let longest = if cx.rng.chance(8) { 24 } else { 6 };
    for _ in 0..1 + cx.rng.below(longest) {
        let limit = if cx.rng.chance(8) { 36 } else { base };
        let digit = b"0123456789abcdefghijklmnopqrstuvwxyz"[cx.rng.below(limit)];
        s.push(if cx.rng.chance(30) { digit.to_ascii_uppercase() } else { digit });
    }
    if cx.rng.chance(10) {
        s.extend_from_slice(pick(&mut cx.rng, &[&b" "[..], b".5", b"e1", b"\0", b"_"]));
    }
    let base = match cx.rng.below(10) {
        0 => pick(&mut cx.rng, &["0", "1", "37", "(-1)", "2.5", "\"16\"", "nil", "100", "true"]).to_string(),
        _ => base.to_string(),
    };
    let value = match cx.rng.below(10) {
        0 => pick(&mut cx.rng, &["10", "255", "1.5", "nil", "true", "{}"]).to_string(),
        _ => quote(&s),
    };
    format!("return tonumber({value}, {base})")
}

/// A double made of a random mantissa and exponent, or written as a random decimal numeral.
fn double(cx: &mut Cx) -> String {
    let negative = cx.rng.chance(30);
    let magnitude = match cx.rng.below(4) {
        0 => {
            let mantissa = 1 + cx.rng.next() % (1 << 53);
            format!("math.ldexp({mantissa}, {})", cx.rng.below(2100) as i64 - 1127)
        }
        1 => format!("{}e{}", 1 + cx.rng.below(1_000_000), cx.rng.below(50) as i64 - 25),
        2 => format!("{}.{:06}", cx.rng.below(100_000), cx.rng.below(1_000_000)),
        _ => {
            let digits = 1 + cx.rng.next() % 100_000_000_000_000_000;
            format!("{digits}e{}", cx.rng.below(40) as i64 - 30)
        }
    };
    if negative {
        format!("(-{magnitude})")
    } else {
        magnitude
    }
}

pub(super) fn number_text(cx: &mut Cx) -> String {
    let x = if cx.rng.chance(25) { pick(&mut cx.rng, NUMBERS).to_string() } else { double(cx) };
    format!("local x = {x} return x, tostring(x), x .. \"\", tonumber(tostring(x)) == x")
}

pub(in super::super) fn tostring(cx: &mut Cx) -> String {
    match cx.rng.below(10) {
        0 => "return (string.match(tostring({}), \"^(%a+: )\")), (string.match(tostring(print), \"^(%a+: )\"))".to_string(),
        1 => "return tostring(O(5, \"tostring\")), tostring(setmetatable({}, {__tostring = function() return 1, 2 end}))"
            .to_string(),
        2 => "return tostring(setmetatable({}, {__tostring = function() return 12 end}))".to_string(),
        3 => pick(&mut cx.rng, &["return tostring()", "return tostring(nil)", "return tostring(true, 2)"]).to_string(),
        4 if cx.luau() => format!("return tostring({})", vector(&mut cx.rng)),
        5 | 6 => number_text(cx),
        _ => format!("return tostring({})", plain(&mut cx.rng)),
    }
}
