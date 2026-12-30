//! Line programs that compile one source text per case: hand-written ones for every rule of the
//! grammar, the limits, mutations of those and of whole programs, and noise. Only what repeats one
//! construct very often runs too.

use std::fmt::Write as _;

use super::calls::quote;
use super::tokens::{join, split, Token};
use super::flavor::Flavor;
use crate::common::Rng;

const SNIPPETS: &str = include_str!("syntax/snippets.lua");
const PROGRAMS: &str = include_str!("syntax/programs.lua");

/// The sections of `text` that are for `flavor`, each the lines behind its `--@` line.
fn sections(text: &str, flavor: Flavor) -> Vec<Vec<&str>> {
    let mut out: Vec<Vec<&str>> = Vec::new();
    let mut wanted = false;
    for line in text.lines() {
        if let Some(name) = line.strip_prefix("--@ ") {
            wanted = name == "all" || name == flavor.name();
            if wanted {
                out.push(Vec::new());
            }
        } else if wanted {
            out.last_mut().unwrap().push(line);
        }
    }
    out
}

/// The hand-written sources; `~~` stands for a new line.
fn snippets(flavor: Flavor) -> Vec<String> {
    sections(SNIPPETS, flavor).concat().iter().map(|l| l.replace("~~", "\n")).collect()
}

fn programs(flavor: Flavor) -> Vec<String> {
    sections(PROGRAMS, flavor).iter().map(|lines| lines.join("\n")).collect()
}

fn list(n: usize, sep: &str, item: impl Fn(usize) -> String) -> String {
    (0..n).map(item).collect::<Vec<_>>().join(sep)
}

fn nest(n: usize, open: &str, middle: &str, close: &str) -> String {
    format!("{}{middle}{}", open.repeat(n), close.repeat(n))
}

/// Sources at and beyond the limits of the compiler.
fn limit(rng: &mut Rng, flavor: Flavor) -> (&'static str, String) {
    let luau = flavor == Flavor::Luau;
    let kind = rng.below(16);
    let mut near = |limits: &[usize]| limits[rng.below(limits.len())] + rng.below(5) - 2;
    match kind {
        0 => {
            let n = near(&[199, 200, 255]);
            ("locals", list(n, " ", |i| format!("local v{i} = {i}")))
        }
        1 => {
            let n = near(&[200, 255]);
            ("locals in one statement", format!("local {} = ...", list(n, ", ", |i| format!("v{i}"))))
        }
        2 => {
            // Two levels of locals, since one function cannot declare more than 200.
            let n = near(&[60, 200, 255]);
            let outer = n.min(150);
            let inner = n - outer;
            let a = list(outer, " ", |i| format!("local a{i} = 0"));
            let b = list(inner, " ", |i| format!("local b{i} = 0"));
            let uses = list(outer, " ", |i| format!("a{i} = 1"));
            let more = list(inner, " ", |i| format!("b{i} = 1"));
            ("upvalues", format!("{a} local function f() {b} return function() {uses} {more} end end"))
        }
        3 => {
            let n = near(&[150, 200, 250]);
            ("nested parentheses", format!("x = {}", nest(n, "(", "1", ")")))
        }
        4 => {
            let n = near(&[100, 200, 300]);
            ("nested tables", format!("x = {}", nest(n, "{", "", "}")))
        }
        5 => {
            let n = near(&[100, 200, 250, 1000]);
            ("nested blocks", nest(n, "do ", "", "end "))
        }
        6 => {
            let n = near(&[100, 200, 300]);
            ("nested functions", format!("x = {}", nest(n, "function() return ", "1", " end")))
        }
        7 => {
            let n = near(&[250, 255, 256, 300]);
            ("call arguments", format!("f({})", list(n, ", ", |i| i.to_string())))
        }
        8 => {
            let n = near(&[250, 255, 300, 600]);
            ("return values", format!("local a = ... return {}", list(n, ", ", |_| "a".into())))
        }
        9 => {
            let n = near(&[100, 200, 255, 1000]);
            ("concat operands", format!("local a = ... return {}", list(n, " .. ", |_| "a".into())))
        }
        10 => {
            let n = near(&[100, 200, 250, 1000]);
            ("right nesting", format!("local a = ... return {}", list(n, " ^ ", |_| "a".into())))
        }
        11 => {
            let n = near(&[200, 500, 1000]);
            let clauses = list(n, " ", |i| format!("elseif x == {i} then y = {i}"));
            ("elseif chain", format!("if x then {clauses} end"))
        }
        12 => {
            let n = near(&[150, 200, 255, 300]);
            let targets = list(n, ", ", |i| format!("t[{i}]"));
            ("assignment targets", format!("local t = {{}} {targets} = 1"))
        }
        13 => {
            let n = near(&[100, 200, 300]);
            ("unary chain", format!("x = {}1", "not ".repeat(n)))
        }
        14 => {
            let n = near(&[255, 511, 2000]);
            ("constants", format!("x = {{{}}}", list(n, ", ", |i| format!("\"k{i}\""))))
        }
        _ => {
            let n = near(&[199, 200]);
            let params = list(n, ", ", |i| format!("p{i}"));
            let keyword = if luau { "local function f" } else { "function f" };
            ("parameters", format!("{keyword}({params}) local extra, more end"))
        }
    }
}

/// What to repeat, what is in the middle and what closes it, by construct.
const DEEP: [(&str, &str, &str, &str); 25] = [
    ("parentheses", "x = ", "(|1", ")"),
    ("tables", "x = ", "{|1", "}"),
    ("fields of tables", "x = ", "{a=|1", "}"),
    ("keys of tables", "x = ", "{[a]=|1", "}"),
    ("not", "x = ", "not |1", ""),
    ("minus", "x = ", "- |1", ""),
    ("powers", "x = ", "1^|1", ""),
    ("sums", "x = ", "a+|a", ""),
    ("sums and products", "x = ", "a+a*|a", ""),
    ("conditions", "x = ", "a and (b or |a", ")"),
    ("do", "", "do |", "end "),
    ("while", "", "while x do |", "end "),
    ("repeat", "", "repeat |", "until x "),
    ("for", "", "for i=1,2 do |", "end "),
    ("else", "", "if x then else |", "end "),
    ("elseif", "if x then ", "elseif x then |end", ""),
    ("functions", "x = ", "function() return |1", " end"),
    ("calls", "f", "()|", ""),
    ("methods", "f", ":a()|", ""),
    ("arguments", "f", "(f|", ")"),
    ("fields", "a", ".b|=1", ""),
    ("keys", "x = ", "a[|1", "]"),
    ("table types", "local x: ", "{|a", "}"),
    ("function types", "local x: ", "() -> (|a", ")"),
    ("interpolated strings", "x = ", "`{|1", "}`"),
];

/// An expression for a source that nests very deep.
fn deep(rng: &mut Rng, flavor: Flavor) -> (String, String) {
    let kinds = if flavor == Flavor::Luau { DEEP.len() } else { DEEP.len() - 3 };
    let (name, start, open, close) = DEEP[rng.below(kinds)];
    let (open, middle) = open.split_once('|').unwrap_or((open, ""));
    let n = match rng.below(8) {
        // Every byte of a source costs ticks, which the program has to pay from its budget.
        0 => 100_000,
        _ => [150, 250, 500, 1000][rng.below(4)] + rng.below(5) - 2,
    };
    let source = format!("{start:?} .. string.rep({open:?}, {n}) .. {middle:?} .. string.rep({close:?}, {n})");
    (format!("deep {name}"), source)
}

/// What comes first, what repeats (with its number for every `~`), what is between two of them and what
/// closes it, by construct.
const WIDE: [(&str, &str, &str, &str, &str); 31] = [
    ("statements", "local x = 0 ", "x = x + ~ ", "", "return x"),
    ("fields", "local t = {} ", "t.f~ = ~ ", "", "return t.f1"),
    ("numbers", "return #{", "~.5", ", ", "}"),
    ("strings", "return #{", "'k~'", ", ", "}"),
    ("named fields", "local t = {", "n~ = {~}", ", ", "} return t.n1[1]"),
    ("functions", "local t = {} ", "function t.f~(a) return a + ~ end ", "", "return t.f1(1)"),
    ("captured value", "local u, t = 1, {} ", "t[~] = function() return u end ", "", "return t[1]()"),
    ("captured variable", "local u, t = 1, {} ", "t[~] = function() u = u + ~ return u end ", "", "return t[1](), t[2]()"),
    ("constants", "local x = 0 ", "local v~ = ~ x = v1 + v~ ", "", "return x + v1"),
    ("locals", "local x = 0 ", "local v~ = x + 1 x = v~ ", "", "return x"),
    ("one local", "local x = 0 ", "local c = x + 1 x = c ", "", "return x"),
    ("unused locals", "local x = 0 ", "local c = x ", "", "return x"),
    ("local functions", "local x = 0 ", "local function c(a) return a + ~ end x = c(x) ", "", "return x"),
    ("pairs of locals", "local x = 0 ", "local a, b = x, 1 x = a + b ", "", "return x"),
    ("blocks", "local x = 0 ", "do local a, b = x, 1 x = a + b end ", "", "return x"),
    ("calls", "local function f(a, b) return a + b end local x = 0 ", "x = f(x, ~) ", "", "return x"),
    ("calls in calls", "local function f(a, b) return a + b end local x = 0 ", "x = f(f(1, ~), f(f(2, 3), x)) ", "", "return x"),
    ("open calls", "local function f(...) return select('#', ...), ... end local x = 0 ", "x = x + f(1, f(2, f(3))) ", "", "return x"),
    ("methods", "local t = {n = 1} function t:m(a) return self.n + a end local x = 0 ", "x = t:m(x) ", "", "return x"),
    ("ifs", "local x = 0 ", "if x == ~ then x = 1 else x = x + 2 end ", "", "return x"),
    ("elseifs", "local x, y = 100 if x == 0 then y = 0 ", "elseif x == ~ then y = ~ ", "", "end return y"),
    ("loops", "local x = 0 ", "for i = 1, 2 do x = x + i end ", "", "return x"),
    ("iterators", "local x = 0 ", "for k, v in pairs({~}) do x = x + v end ", "", "return x"),
    ("long loop", "local x = 0 for i = 1, 3 do ", "x = x + i * ~ ", "", "if x < 0 then break end end return x"),
    ("long iterator", "local x = 0 for k, v in ipairs({4, 5, 6}) do ", "x = x + v ", "", "end return x"),
    ("arguments", "return select('#', ", "~", ", ", ")"),
    ("concatenation", "return #(", "'a'", " .. ", ")"),
    ("sum", "local x = 1 return ", "x", " + ", ""),
    ("comments", "", "--[[ ~ ]]\n", "", "return 1"),
    ("labels", "do ", "::l~:: ", "", "end return 1"),
    ("gotos", "local x = 0 ", "if x == ~ + 1 then goto done end ", "", "::done:: return x"),
];

/// An expression for a source with very much of one construct.
fn wide(rng: &mut Rng, flavor: Flavor) -> (String, String) {
    let kinds = if flavor == Flavor::Luau { WIDE.len() - 2 } else { WIDE.len() };
    let (name, start, item, between, close) = WIDE[rng.below(kinds)];
    let n = match rng.below(12) {
        // Each function takes native code of its own.
        0 if !item.contains("function") => [32_767, 65_536][rng.below(2)] / 2 + rng.below(5) - 2,
        0..=2 => 5000,
        _ => [100, 127, 200, 255, 511, 1000][rng.below(6)] + rng.below(5) - 2,
    };
    (format!("wide {name}"), format!("wide({start:?}, {item:?}, {n}, {between:?}, {close:?})"))
}

const SHARED_WORDS: &str = "and break do else elseif end false for function if in local nil not or repeat return then true until while \
    + - * / % ^ # == ~= <= >= < > = ( ) { } [ ] ; : , . .. ... \
    a b f t x self 1 2.5 0x1F 1e5 \"s\" 'c' [[l]]";
const LUA52_WORDS: &str = "goto :: ::a:: _ENV continue type";
const LUAU_WORDS: &str = "continue type export const += -= *= /= %= ^= ..= //= // -> ? | & :: @ @native `i{x}` `s` 0b1 1_0 \
    number <T> if then else typeof";

fn vocabulary(flavor: Flavor) -> Vec<&'static str> {
    let own = match flavor {
        Flavor::Luau => LUAU_WORDS,
        Flavor::Lua52 => LUA52_WORDS,
    };
    SHARED_WORDS.split_whitespace().chain(own.split_whitespace()).collect()
}

fn mutate(rng: &mut Rng, words: &[&str], pool: &[String], tokens: &mut Vec<Token>) {
    let word = |rng: &mut Rng| Token { text: words[rng.below(words.len())].to_string(), newline: rng.chance(8) };
    for _ in 0..1 + rng.below(3) {
        if tokens.is_empty() {
            tokens.push(word(rng));
            continue;
        }
        let at = rng.below(tokens.len());
        match rng.below(8) {
            0 => {
                tokens.remove(at);
            }
            1 => {
                let copy = tokens[at].clone();
                tokens.insert(at, copy);
            }
            2 => {
                let other = rng.below(tokens.len());
                tokens.swap(at, other);
            }
            3 => tokens[at] = word(rng),
            4 => tokens[at].text = tokens[rng.below(tokens.len())].text.clone(),
            5 => tokens.insert(at, word(rng)),
            6 => tokens.truncate(at),
            _ => {
                let other = split(&pool[rng.below(pool.len())]);
                let from = rng.below(other.len() + 1);
                tokens.truncate(at);
                tokens.extend_from_slice(&other[from..]);
            }
        }
    }
}

fn noise(rng: &mut Rng) -> String {
    let length = 1 + rng.below(16);
    let interesting = b" \n\t\"'[]=-.0123456789eExXabz_(){};:<>~#%^*+/,\\@`?!&|$";
    let mut bytes: Vec<u8> = (0..length)
        .map(|_| match rng.below(5) {
            0 => rng.below(256) as u8,
            _ => interesting[rng.below(interesting.len())],
        })
        .collect();
    if rng.chance(30) {
        let mut head = b"x = ".to_vec();
        head.append(&mut bytes);
        bytes = head;
    }
    // Text that begins so is taken for bytecode.
    if bytes[0] == 27 {
        bytes[0] = b' ';
    }
    // Bytes that are no character each become one, so that the source stays a string.
    bytes.iter().map(|&b| b as char).collect()
}

/// A literal for `source`; characters up to U+00FF are single bytes if `raw`.
fn literal(source: &str, raw: bool) -> String {
    let bytes: Vec<u8> = match raw {
        true => source.chars().map(|c| c as u8).collect(),
        false => source.bytes().collect(),
    };
    quote(&bytes)
}

const PRELUDE: &str = include_str!("syntax/prelude.lua");

pub fn generate(flavor: Flavor, seed: u64) -> String {
    let mut rng = Rng::new(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0x1656_67B1_9E37_79F9);
    for _ in 0..4 {
        rng.next();
    }
    let snippets = snippets(flavor);
    let programs = programs(flavor);
    let words = vocabulary(flavor);
    let compile = match flavor {
        Flavor::Luau => "loadstring",
        Flavor::Lua52 => "load",
    };
    let mut out = format!(
        "--difftest flavor={} seed={seed} kind=syntax slice=300\nlocal compile = {compile}\n{PRELUDE}",
        flavor.name()
    );
    let cases = 80 + rng.below(71);
    // Consecutive seeds walk through all the snippets.
    let mut next = (seed as usize).wrapping_mul(50) % snippets.len();
    for n in 1..=cases {
        if rng.chance(2) {
            let (label, source) = wide(&mut rng, flavor);
            writeln!(out, "case({n}, \"{label}\", function() return run(compile({source}, \"=s\")) end)").unwrap();
            continue;
        }
        if rng.chance(2) {
            let (label, source) = deep(&mut rng, flavor);
            writeln!(out, "case({n}, \"{label}\", function() return compile({source}, \"=s\") end)").unwrap();
            continue;
        }
        let mut raw = false;
        let (label, source) = match rng.below(100) {
            0..=34 => {
                let k = next % snippets.len();
                next += 1;
                (format!("snippet {k}"), snippets[k].clone())
            }
            35..=38 => {
                let (name, source) = limit(&mut rng, flavor);
                (format!("limit {name}"), source)
            }
            39..=84 => {
                let (label, base) = if rng.chance(45) {
                    let k = rng.below(programs.len());
                    (format!("mutation of program {k}"), &programs[k])
                } else {
                    let k = rng.below(snippets.len());
                    (format!("mutation of {k}"), &snippets[k])
                };
                let mut tokens = split(base);
                let pool = if rng.chance(50) { &programs } else { &snippets };
                mutate(&mut rng, &words, pool, &mut tokens);
                (label, join(&tokens))
            }
            85..=95 => {
                let tokens: Vec<_> = (0..1 + rng.below(12))
                    .map(|_| Token { text: words[rng.below(words.len())].to_string(), newline: rng.chance(8) })
                    .collect();
                ("tokens".to_string(), join(&tokens))
            }
            _ => {
                raw = true;
                ("bytes".to_string(), noise(&mut rng))
            }
        };
        let source = literal(&source, raw);
        writeln!(out, "case({n}, \"{label}\", function() return compile({source}, \"=s\") end)").unwrap();
    }
    out
}
