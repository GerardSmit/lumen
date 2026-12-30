//! The string and utf8 libraries, each part with a grammar of its own.

mod format;
mod pack;

pub(super) use self::format::{format, tonumber, tostring};
pub(super) use self::pack::{pack, packsize, unpack};

use super::patterns::{pattern, Pattern};
use super::values::*;
use super::Cx;

pub(super) fn char(cx: &mut Cx) -> String {
    let rng = &mut cx.rng;
    let args: Vec<_> = (0..rng.below(6))
        .map(|_| match rng.below(12) {
            0 => pick(rng, &["256", "(-1)", "65.5", "\"65\"", "nil", "(0/0)", "1000000"]).to_string(),
            _ => rng.below(256).to_string(),
        })
        .collect();
    format!("return string.char({})", args.join(", "))
}

/// The call `string.NAME(subject, pattern, rest)`, sometimes written as a method call.
fn on_string(cx: &mut Cx, name: &str, subject: &[u8], rest: &str) -> String {
    let subject = quote(subject);
    if cx.rng.chance(20) {
        format!("({subject}):{name}({rest})")
    } else {
        format!("string.{name}({subject}, {rest})")
    }
}

fn init(cx: &mut Cx, length: usize) -> String {
    match cx.rng.below(8) {
        0 => position(&mut cx.rng),
        1 => signed(-(cx.rng.below(length + 3) as i64)),
        _ => signed(cx.rng.below(length + 4) as i64),
    }
}

fn search(cx: &mut Cx, name: &str) -> String {
    let Pattern { text, subject, .. } = pattern(&mut cx.rng);
    let mut rest = quote(&text);
    if cx.rng.chance(40) {
        rest = format!("{rest}, {}", init(cx, subject.len()));
        if name == "find" && cx.rng.chance(30) {
            rest = format!("{rest}, {}", pick(&mut cx.rng, &["true", "false", "nil", "1"]));
        }
    }
    format!("return {}", on_string(cx, name, &subject, &rest))
}

pub(super) fn find(cx: &mut Cx) -> String {
    search(cx, "find")
}

pub(super) fn matched(cx: &mut Cx) -> String {
    search(cx, "match")
}

pub(super) fn gmatch(cx: &mut Cx) -> String {
    let p = pattern(&mut cx.rng);
    let mut subject = p.subject.clone();
    if cx.rng.chance(50) {
        subject.push(b' ');
        subject.extend_from_slice(&p.subject);
    }
    let call = on_string(cx, "gmatch", &subject, &quote(&p.text));
    format!(
        "local t = {{}} for a, b, c, d in {call} do t[#t + 1] = {{a, b, c, d}} if #t >= 20 then break end end return #t, t"
    )
}

fn replacement(cx: &mut Cx, p: &Pattern) -> String {
    let rng = &mut cx.rng;
    match rng.below(10) {
        0..=4 => {
            let mut text = Vec::new();
            for _ in 0..rng.below(5) {
                match rng.below(8) {
                    0..=3 => {
                        let most = if rng.chance(12) { 10 } else { p.captures.max(1) + 1 };
                        text.extend([b'%', b'0' + rng.below(most.min(10)) as u8]);
                    }
                    4 => text.extend(b"%%"),
                    5 if rng.chance(30) => text.extend(pick(rng, &[&b"%x"[..], b"%", b"% "])),
                    _ => text.extend_from_slice(pick(rng, &[&b"<"[..], b">", b"-", b"ab", b"", b"$1", b"\0"])),
                }
            }
            quote(&text)
        }
        5 => {
            let mut fields = Vec::new();
            for _ in 0..1 + rng.below(4) {
                let from = rng.below(p.subject.len() + 1);
                let to = (from + rng.below(4)).min(p.subject.len());
                let value = pick(rng, &["\"X\"", "\"%1\"", "false", "1.5", "\"\"", "true", "{}", "7"]);
                fields.push(format!("[{}] = {value}", quote(&p.subject[from..to])));
            }
            if rng.chance(20) {
                let fields = fields.join(", ");
                return format!("setmetatable({{{fields}}}, {{__index = function(_, k) return k end}})");
            }
            format!("{{{}}}", fields.join(", "))
        }
        6..=8 => pick(
            rng,
            &[
                "function(...) return select(\"#\", ...) end",
                "function(a) return a end",
                "function(a, b) return b, a end",
                "function(a) return string.upper(a) end",
                "function(...) return table.concat({...}, \"|\") end",
                "function() return false end",
                "function() return nil end",
                "function() return 42.5 end",
                "function() return \"%1\" end",
                "function() return true end",
                "function() return {} end",
                "function() error(\"P:repl\", 0) end",
                "string.rep",
                "tostring",
            ],
        )
        .to_string(),
        _ => pick(rng, &["nil", "true", "5", "(-0.5)", "O(1, \"call\")"]).to_string(),
    }
}

pub(super) fn gsub(cx: &mut Cx) -> String {
    let mut p = pattern(&mut cx.rng);
    if cx.rng.chance(40) {
        let again = p.subject.clone();
        p.subject.push(b' ');
        p.subject.extend(again);
    }
    let mut rest = format!("{}, {}", quote(&p.text), replacement(cx, &p));
    if cx.rng.chance(25) {
        let n = pick(&mut cx.rng, &["0", "1", "2", "3", "(-1)", "100", "nil", "1.5", "\"2\""]);
        rest = format!("{rest}, {n}");
    }
    format!("return {}", on_string(cx, "gsub", &p.subject, &rest))
}

pub(super) fn rep(cx: &mut Cx) -> String {
    if cx.luau() && cx.rng.chance(4) {
        return "return string.rep(\"abcdefgh\", 268435456)".to_string();
    }
    let unit = quote(&bytes(&mut cx.rng));
    let n = count(&mut cx.rng);
    let sep = match cx.rng.below(3) {
        0 => format!(", {}", quote(&bytes(&mut cx.rng))),
        _ => String::new(),
    };
    format!("local s = string.rep({unit}, {n}{sep}) return #s, s")
}

fn codepoint(cx: &mut Cx) -> String {
    match cx.rng.below(8) {
        0 => pick(&mut cx.rng, &["(-1)", "2147483647", "2147483648", "1114112", "55296", "65.5", "\"65\"", "(0/0)"])
            .to_string(),
        1 => cx.rng.below(0x11_0000).to_string(),
        _ => pick(&mut cx.rng, &["0", "65", "127", "128", "2047", "2048", "65535", "65536", "1114111", "8364"]).to_string(),
    }
}

fn utf8_subject(cx: &mut Cx) -> Vec<u8> {
    let mut s = Vec::new();
    for _ in 0..cx.rng.below(6) {
        s.extend_from_slice(pick(&mut cx.rng, &["a", "\u{e9}", "\u{20ac}", "\u{1F600}", "0", "\0"]).as_bytes());
    }
    if cx.rng.chance(25) {
        let at = cx.rng.below(s.len() + 1);
        let bad = pick(&mut cx.rng, &[&b"\x80"[..], b"\xc3", b"\xff", b"\xed\xa0\x80", b"\xc0\x80", b"\xf4\x90\x80\x80"]);
        s.splice(at..at, bad.iter().copied());
    }
    s
}

pub(super) fn utf8_char(cx: &mut Cx) -> String {
    let args: Vec<_> = (0..cx.rng.below(5)).map(|_| codepoint(cx)).collect();
    format!("return utf8.char({})", args.join(", "))
}

pub(super) fn utf8_charpattern(cx: &mut Cx) -> String {
    let s = quote(&utf8_subject(cx));
    format!("local t = {{}} for c in string.gmatch({s}, utf8.charpattern) do t[#t + 1] = c end return utf8.charpattern, t")
}

/// `name(subject, up to two positions)`.
fn utf8_call(cx: &mut Cx, name: &str, first: Option<String>) -> String {
    let s = utf8_subject(cx);
    let mut args = vec![quote(&s)];
    args.extend(first);
    for _ in 0..cx.rng.below(3) {
        args.push(init(cx, s.len()));
    }
    format!("return utf8.{name}({})", args.join(", "))
}

pub(super) fn utf8_codepoint(cx: &mut Cx) -> String {
    utf8_call(cx, "codepoint", None)
}

pub(super) fn utf8_len(cx: &mut Cx) -> String {
    utf8_call(cx, "len", None)
}

pub(super) fn utf8_offset(cx: &mut Cx) -> String {
    let n = signed(cx.rng.below(11) as i64 - 5);
    utf8_call(cx, "offset", Some(n))
}

pub(super) fn utf8_codes(cx: &mut Cx) -> String {
    let s = quote(&utf8_subject(cx));
    format!("local t = {{}} for p, c in utf8.codes({s}) do t[#t + 1] = {{p, c}} end return #t, t")
}

/// Indices, case changes and splitting.
fn slices(cx: &mut Cx) -> (String, String) {
    let subject = bytes(&mut cx.rng);
    let s = quote(&subject);
    let n = subject.len();
    let (name, body) = match cx.rng.below(6) {
        0 => {
            let (i, j) = (init(cx, n), init(cx, n));
            ("sub", format!("return string.sub({s}, {i}, {j}), string.sub({s}, {i})"))
        }
        1 => {
            let (i, j) = (init(cx, n), init(cx, n));
            ("byte", format!("return string.byte({s}, {i}, {j})"))
        }
        2 => ("case", "return string.upper(ALL), string.lower(ALL)".to_string()),
        3 => ("reverse", format!("local s = {s} return string.reverse(s), string.len(s), #s, string.reverse(ALL)")),
        4 if cx.luau() => {
            let sep = match cx.rng.below(3) {
                0 => String::new(),
                1 if n > 0 => format!(", {}", quote(&subject[cx.rng.below(n)..][..1])),
                _ => format!(", {}", quote(pick(&mut cx.rng, &[&b""[..], b",", b" ", b"ab", b"l", b"\0"]))),
            };
            ("split", format!("return string.split({s}{sep})"))
        }
        _ => ("rep", rep(cx)),
    };
    (format!("string.{name}"), body)
}

pub(super) fn deep(cx: &mut Cx) -> (String, String) {
    match cx.rng.below(100) {
        0..=11 => ("pattern find".to_string(), find(cx)),
        12..=19 => ("pattern match".to_string(), matched(cx)),
        20..=26 => ("pattern gmatch".to_string(), gmatch(cx)),
        27..=41 => ("pattern gsub".to_string(), gsub(cx)),
        42..=64 => format::directives(cx),
        65..=73 => ("tonumber numeral".to_string(), tonumber(cx)),
        74..=80 => ("number to string".to_string(), format::number_text(cx)),
        81..=88 if cx.luau() => match cx.rng.below(3) {
            0 => ("string.pack".to_string(), pack(cx)),
            1 => ("string.unpack".to_string(), unpack(cx)),
            _ => ("string.packsize".to_string(), packsize(cx)),
        },
        89..=93 if cx.luau() => match cx.rng.below(5) {
            0 => ("utf8.char".to_string(), utf8_char(cx)),
            1 => ("utf8.codepoint".to_string(), utf8_codepoint(cx)),
            2 => ("utf8.len".to_string(), utf8_len(cx)),
            3 => ("utf8.offset".to_string(), utf8_offset(cx)),
            _ => ("utf8.codes".to_string(), utf8_codes(cx)),
        },
        _ => slices(cx),
    }
}
