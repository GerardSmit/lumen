//! Every operator on every kind of value, with the operands coming from the places that error
//! messages name.

use super::values::*;
use super::Cx;

/// The kind of a value, and an expression for it.
type Operand = (&'static str, &'static str);

const SHARED: &[Operand] = &[
    ("nil", "nil"),
    ("boolean", "true"),
    ("boolean", "false"),
    ("number", "0"),
    ("number", "1"),
    ("number", "(-1)"),
    ("number", "2"),
    ("number", "3.7"),
    ("number", "(-7)"),
    ("number", "(-0.0)"),
    ("number", "(1/0)"),
    ("number", "(0/0)"),
    ("number", "9007199254740993"),
    ("number", "1e100"),
    ("string", "\"10\""),
    ("string", "\" 0x10 \""),
    ("string", "\"3.5\""),
    ("string", "\"abc\""),
    ("string", "\"\""),
    ("table", "{}"),
    ("table", "{1, 2, 3}"),
    ("function", "math.abs"),
    ("function", "function() end"),
    ("thread", "coroutine.create(function() end)"),
];

const LUAU_ONLY: &[Operand] = &[
    ("vector", "vector.create(1, 2, 3)"),
    ("vector", "vector.create(0, -1, 0.5)"),
    ("vector", "vector.zero"),
    ("buffer", "buffer.create(2)"),
    ("userdata", "newproxy()"),
];

const BINARY: &[(&str, &str)] = &[
    ("+", "add"),
    ("-", "sub"),
    ("*", "mul"),
    ("/", "div"),
    ("%", "mod"),
    ("^", "pow"),
    ("//", "idiv"),
    ("==", "eq"),
    ("~=", "eq"),
    ("<", "lt"),
    ("<=", "le"),
    (">", "lt"),
    (">=", "le"),
    ("..", "concat"),
    ("and", "add"),
    ("or", "add"),
];

fn operand(cx: &mut Cx, event: &str) -> (String, String) {
    if cx.rng.chance(22) {
        let event = if cx.rng.chance(60) { event } else { pick(&mut cx.rng, &["all", "eq", "lt", "le", "concat", "len", "add"]) };
        let value = pick(&mut cx.rng, &["1", "2", "3", "\"s\""]);
        // Ordering objects whose values are strings fails inside the metamethod, which is fine.
        return ("object".to_string(), format!("O({value}, \"{event}\")"));
    }
    let luau = cx.luau();
    let n = SHARED.len() + if luau { LUAU_ONLY.len() } else { 0 };
    let i = cx.rng.below(n);
    let (kind, text) = if i < SHARED.len() { SHARED[i] } else { LUAU_ONLY[i - SHARED.len()] };
    (kind.to_string(), text.to_string())
}

/// Statements and an expression that hands `value` to the operator from a named place.
fn placed(cx: &mut Cx, name: &str, value: &str) -> (String, String) {
    let n = cx.fresh();
    match cx.rng.below(9) {
        0 => (format!("local {name} = {value} "), name.to_string()),
        1 => (String::new(), value.to_string()),
        2 => (format!("local {name} = {{in_{name} = {{deep = {value}}}}} "), format!("{name}.in_{name}.deep")),
        3 => (format!("g{name}_{n} = {value} "), format!("g{name}_{n}")),
        4 => (format!("local function f{name}() return {value} end "), format!("f{name}()")),
        5 => (format!("local {name} = {{function() return {value} end}} "), format!("{name}[1]()")),
        6 => (format!("local {name} = {{{value}}} local i{name} = 1 "), format!("{name}[i{name}]")),
        7 => (format!("local {name} = {{field = {value}}} "), format!("{name}.field")),
        _ => (format!("local {name} = {value} "), name.to_string()),
    }
}

fn binary(cx: &mut Cx) -> (String, String) {
    let (op, event) = loop {
        let (op, event) = BINARY[cx.rng.below(BINARY.len())];
        if op != "//" || cx.luau() {
            break (op, event);
        }
    };
    let (ka, a) = operand(cx, event);
    let (kb, mut b) = operand(cx, event);
    let mut kb = kb;
    if cx.rng.chance(15) {
        (kb, b) = (ka.clone(), a.clone());
    }
    let label = format!("op {op} {ka} {kb}");
    let compound = matches!(op, "+" | "-" | "*" | "/" | "%" | "^" | "//" | "..");
    let body = match cx.rng.below(12) {
        0 | 1 => format!("return {a} {op} {b}"),
        2 => format!("local a = {a} local b = {b} return (function() return a {op} b end)()"),
        3 => format!("local a = {a} return a {op} {b}"),
        4 => format!("local b = {b} return {a} {op} b"),
        5 if compound && cx.luau() => format!("local a = {a} a {op}= {b} return a"),
        6 if compound && cx.luau() => format!("local t = {{x = {a}}} t.x {op}= {b} return t"),
        7 => format!("local a = {a} local b = {b} if a {op} b then return \"then\" end return \"else\""),
        8 => format!("local a = {a} local b = {b} local x = not (a {op} b) return x, a {op} b"),
        _ => {
            let (sa, ea) = placed(cx, "a", &a);
            let (sb, eb) = placed(cx, "b", &b);
            format!("{sa}{sb}return {ea} {op} {eb}")
        }
    };
    (label, body)
}

fn unary(cx: &mut Cx) -> (String, String) {
    let (op, event) = pick(&mut cx.rng, &[("-", "unm"), ("#", "len"), ("not ", "eq")]);
    let (kind, value) = operand(cx, event);
    let body = match cx.rng.below(4) {
        0 => format!("return {op}{value}"),
        _ => {
            let (setup, expression) = placed(cx, "a", &value);
            format!("{setup}return {op}{expression}")
        }
    };
    (format!("unary {} {kind}", op.trim()), body)
}

fn concatenation(cx: &mut Cx) -> (String, String) {
    let n = 2 + cx.rng.below(4);
    let mut setup = String::new();
    let mut parts = Vec::new();
    for i in 0..n {
        let value = match cx.rng.below(6) {
            0 => operand(cx, "concat").1,
            1 => number(&mut cx.rng),
            _ => pick(&mut cx.rng, &["\"a\"", "\"\"", "1", "2.5", "\"x y\""]).to_string(),
        };
        if cx.rng.chance(60) {
            let name = ["p", "q", "r", "s", "u"][i];
            setup.push_str(&format!("local {name} = {value} "));
            parts.push(name.to_string());
        } else {
            parts.push(format!("({value})"));
        }
    }
    ("concat chain".to_string(), format!("{setup}return {}", parts.join(" .. ")))
}

/// Index, assign to or call a value.
fn access(cx: &mut Cx) -> (String, String) {
    let event = pick(&mut cx.rng, &["index", "newindex", "call"]);
    let (kind, value) = operand(cx, event);
    let (setup, x) = placed(cx, "a", &value);
    // A statement cannot begin with a literal or a parenthesis.
    let (setup, x) = match x.starts_with(|c: char| c.is_ascii_alphabetic()) && !x.starts_with("function") && !matches!(x.as_str(), "nil" | "true" | "false") {
        true => (setup, x),
        false => (format!("{setup}local v = {x} "), "v".to_string()),
    };
    let key = pick(&mut cx.rng, &["1", "\"k\"", "nil", "(0/0)", "2.5", "true", "\"x\"", "\"y\""]);
    let (what, statement) = match cx.rng.below(9) {
        0 => ("index", format!("return {x}.field")),
        1 => ("index", format!("return {x}[{key}]")),
        2 => ("index", format!("return {x}.one.two")),
        3 => ("assign", format!("{x}.field = 1 return {x}.field")),
        4 => ("assign", format!("{x}[{key}] = 2 return {x}")),
        5 => ("call", format!("return {x}()")),
        6 => ("call", format!("return {x}(1, \"two\")")),
        7 => ("method", format!("return {x}:absent(1)")),
        _ => ("call field", format!("return {x}.absent()")),
    };
    (format!("{what} {kind}"), format!("{setup}{statement}"))
}

/// Whether `from - step + step` is `from`, which is where loops begin in Lua 5.2.
fn survives(from: &str, step: &str) -> bool {
    let value = |text: &str| match text.trim_matches(['(', ')', '"']) {
        "1/0" => Some(f64::INFINITY),
        "-1/0" => Some(f64::NEG_INFINITY),
        number => number.parse::<f64>().ok(),
    };
    match (value(from), value(step)) {
        (Some(from), Some(step)) => (from - step + step).to_bits() == from.to_bits(),
        _ => true,
    }
}

fn counted(cx: &mut Cx) -> (String, String) {
    let mut bound = || match cx.rng.below(10) {
        0 => pick(&mut cx.rng, &["nil", "\"3\"", "\"x\"", "{}", "true", "(0/0)", "(1/0)", "(-1/0)"]).to_string(),
        1 => pick(&mut cx.rng, &["0", "1e100", "9007199254740992", "0.5", "(-0.5)", "(-0.0)", "0.1"]).to_string(),
        _ => signed(cx.rng.below(9) as i64 - 3),
    };
    let (from, to, step) = (bound(), bound(), bound());
    // A step that is no number ends the loop in Lua 5.2 and lets it run once in Luau.
    let step = if step == "(0/0)" || !cx.luau() && !survives(&from, &step) { "1".to_string() } else { step };
    let from = if cx.luau() || survives(&from, &step) { from } else { "1".to_string() };
    let step = if cx.rng.chance(30) && (cx.luau() || survives(&from, "1")) { String::new() } else { format!(", {step}") };
    let body = format!(
        "local out = {{}} for i = {from}, {to}{step} do out[#out + 1] = i if #out > 5 then break end end return out"
    );
    ("numeric for".to_string(), body)
}

fn iteration(cx: &mut Cx) -> (String, String) {
    let value = match cx.rng.below(5) {
        0 => operand(cx, "call").1,
        1 => "nil, 1".to_string(),
        2 => pick(&mut cx.rng, &["5", "\"abc\"", "true", "nil", "next, nil", "next, 5", "pairs(5)", "ipairs(nil)"]).to_string(),
        3 => "function(s, i) if i < 3 then return i + 1, s end end, \"st\", 0".to_string(),
        _ => "next, {10, 20, 30}".to_string(),
    };
    let body = format!(
        "local out = {{}} for k, v in {value} do out[#out + 1] = {{k, v}} if #out > 4 then break end end return out"
    );
    ("iteration".to_string(), body)
}

pub(super) fn deep(cx: &mut Cx) -> (String, String) {
    match cx.rng.below(100) {
        0..=54 => binary(cx),
        55..=64 => unary(cx),
        65..=71 => concatenation(cx),
        72..=90 => access(cx),
        91..=95 => counted(cx),
        _ => iteration(cx),
    }
}
