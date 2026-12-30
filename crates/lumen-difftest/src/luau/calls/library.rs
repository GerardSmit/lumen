//! Every library function with what its parameters take.

use super::values::*;
use super::{limits, runtime, strings, tables, Cx};
use crate::luau::flavor::Flavor;

#[derive(Clone, Copy)]
pub(super) enum Call {
    /// Parameter kinds, separated by spaces; `?` marks an optional one, `*` one that repeats.
    /// `=` in front returns the first argument as well, `~` rounds the results to 13 digits and
    /// `%` to 6.
    Sig(&'static str),
    Custom(fn(&mut Cx) -> String),
    /// Like `Custom`, for generators that serve several functions.
    Named(fn(&mut Cx, &'static str) -> String),
}

pub(super) struct Entry {
    pub name: &'static str,
    pub luau: bool,
    pub lua52: bool,
    pub call: Call,
}

impl Entry {
    pub fn has(&self, flavor: Flavor) -> bool {
        match flavor {
            Flavor::Luau => self.luau,
            Flavor::Lua52 => self.lua52,
        }
    }
}

const fn both(name: &'static str, sig: &'static str) -> Entry {
    Entry { name, luau: true, lua52: true, call: Call::Sig(sig) }
}
const fn luau(name: &'static str, sig: &'static str) -> Entry {
    Entry { name, luau: true, lua52: false, call: Call::Sig(sig) }
}
const fn custom(name: &'static str, luau: bool, lua52: bool, f: fn(&mut Cx) -> String) -> Entry {
    Entry { name, luau, lua52, call: Call::Custom(f) }
}

const fn named(name: &'static str, luau: bool, lua52: bool, f: fn(&mut Cx, &'static str) -> String) -> Entry {
    Entry { name, luau, lua52, call: Call::Named(f) }
}

/// What Lua 5.2 has and Lumen leaves out or to the host (`docs/languages/luau.md`).
pub(super) static LEFT_OUT: &[&str] = &[
    "require", "module", "package.loadlib", "package.searchpath", "package.seeall", "string.dump", "dofile", "loadfile",
    "debug.debug", "debug.gethook", "debug.sethook", "debug.setlocal", "debug.upvaluejoin", "debug.getuservalue", "debug.setuservalue", "os.execute", "os.exit", "os.getenv",
    "os.remove", "os.rename", "os.setlocale", "os.tmpname",
];

pub(super) static LIBRARY: &[Entry] = &[
    custom("_G", true, true, runtime::globals),
    custom("_VERSION", true, true, runtime::version),
    custom("assert", true, true, runtime::assert),
    custom("collectgarbage", true, true, runtime::collectgarbage),
    custom("error", true, true, runtime::error),
    custom("getmetatable", true, true, runtime::getmetatable),
    custom("setmetatable", true, true, runtime::setmetatable),
    custom("ipairs", true, true, runtime::ipairs),
    custom("pairs", true, true, runtime::pairs),
    custom("next", true, true, runtime::next),
    custom("pcall", true, true, runtime::pcall),
    custom("xpcall", true, true, runtime::xpcall),
    custom("select", true, true, runtime::select),
    custom("tostring", true, true, strings::tostring),
    custom("tonumber", true, true, strings::tonumber),
    custom("type", true, true, runtime::type_of),
    custom("typeof", true, false, runtime::typeof_),
    named("rawequal", true, true, runtime::raw),
    named("rawget", true, true, runtime::raw),
    named("rawlen", true, true, runtime::raw),
    named("rawset", true, true, runtime::raw),
    custom("getfenv", true, false, runtime::getfenv),
    custom("setfenv", true, false, runtime::setfenv),
    custom("newproxy", true, false, runtime::newproxy),
    custom("loadstring", true, true, runtime::loadstring),
    custom("load", false, true, runtime::load),
    custom("unpack", true, true, tables::unpack),
    custom("coroutine.close", true, false, runtime::co_close),
    custom("coroutine.create", true, true, runtime::co_create),
    custom("coroutine.finally", true, false, runtime::co_finally),
    custom("coroutine.isyieldable", true, false, runtime::co_isyieldable),
    custom("coroutine.resume", true, true, runtime::co_resume),
    custom("coroutine.running", true, true, runtime::co_running),
    custom("coroutine.status", true, true, runtime::co_status),
    custom("coroutine.wrap", true, true, runtime::co_wrap),
    custom("coroutine.yield", true, true, runtime::co_yield),
    custom("debug.info", true, false, runtime::debug_info),
    custom("debug.traceback", true, true, runtime::traceback),
    custom("debug.getinfo", false, true, runtime::getinfo),
    custom("debug.getlocal", false, true, runtime::getlocal),
    named("debug.getupvalue", false, true, runtime::upvalues),
    named("debug.setupvalue", false, true, runtime::upvalues),
    named("debug.upvalueid", false, true, runtime::upvalues),
    named("debug.getmetatable", false, true, runtime::debug_meta),
    named("debug.setmetatable", false, true, runtime::debug_meta),
    custom("debug.getregistry", false, true, runtime::registry),
    custom("os.date", true, true, runtime::date),
    custom("os.time", true, true, runtime::time),
    named("math.random", true, true, limits::random),
    named("math.randomseed", true, true, limits::random),
    both("os.difftime", "t t?"),
    both("math.abs", "n"),
    both("math.ceil", "n"),
    both("math.floor", "n"),
    both("math.sqrt", "n"),
    both("math.fmod", "n n"),
    both("math.modf", "n"),
    both("math.frexp", "n"),
    luau("math.ldexp", "n i"),
    custom("math.ldexp", false, true, ldexp),
    both("math.max", "n n* "),
    both("math.min", "n n*"),
    both("math.acos", "~n"),
    both("math.asin", "~n"),
    luau("math.atan", "~n n?"),
    custom("math.atan", false, true, |cx| call(cx, "math.atan", "~n")),
    both("math.atan2", "~n n"),
    both("math.cos", "~n"),
    both("math.cosh", "~n"),
    both("math.deg", "~n"),
    both("math.exp", "~n"),
    both("math.log", "~n n?"),
    both("math.log10", "~n"),
    both("math.pow", "~n n"),
    both("math.rad", "~n"),
    both("math.sin", "~n"),
    both("math.sinh", "~n"),
    both("math.tan", "~n"),
    both("math.tanh", "~n"),
    luau("math.round", "n"),
    luau("math.sign", "n"),
    luau("math.clamp", "n n n"),
    luau("math.lerp", "n n n"),
    luau("math.map", "n n n n n"),
    luau("math.noise", "%n n? n?"),
    luau("math.isfinite", "n"),
    luau("math.isinf", "n"),
    luau("math.isnan", "n"),
    named("math.e", true, false, runtime::constant),
    named("math.huge", true, true, runtime::constant),
    named("math.nan", true, false, runtime::constant),
    named("math.phi", true, false, runtime::constant),
    named("math.pi", true, true, runtime::constant),
    named("math.sqrt2", true, false, runtime::constant),
    named("math.tau", true, false, runtime::constant),
    both("bit32.arshift", "x f"),
    both("bit32.band", "x* x"),
    both("bit32.bnot", "x"),
    both("bit32.bor", "x*"),
    both("bit32.btest", "x*"),
    both("bit32.bxor", "x*"),
    both("bit32.extract", "x f f?"),
    both("bit32.lrotate", "x f"),
    both("bit32.lshift", "x f"),
    both("bit32.replace", "x x f f?"),
    both("bit32.rrotate", "x f"),
    both("bit32.rshift", "x f"),
    luau("bit32.byteswap", "x"),
    luau("bit32.countlz", "x"),
    luau("bit32.countrz", "x"),
    luau("buffer.create", "c"),
    luau("buffer.fromstring", "s"),
    luau("buffer.tostring", "b"),
    luau("buffer.len", "b"),
    luau("buffer.copy", "=b o b o? o?"),
    luau("buffer.fill", "=b o x o?"),
    luau("buffer.readbits", "b o c"),
    luau("buffer.writebits", "=b o c x"),
    luau("buffer.readf32", "b o"),
    luau("buffer.readf64", "b o"),
    luau("buffer.readi8", "b o"),
    luau("buffer.readi16", "b o"),
    luau("buffer.readi32", "b o"),
    luau("buffer.readu8", "b o"),
    luau("buffer.readu16", "b o"),
    luau("buffer.readu32", "b o"),
    luau("buffer.readstring", "b o c"),
    luau("buffer.readvectorf32x2", "b o"),
    luau("buffer.readvectorf32x3", "b o"),
    luau("buffer.writef32", "=b o n"),
    luau("buffer.writef64", "=b o n"),
    luau("buffer.writei8", "=b o x"),
    luau("buffer.writei16", "=b o x"),
    luau("buffer.writei32", "=b o x"),
    luau("buffer.writeu8", "=b o x"),
    luau("buffer.writeu16", "=b o x"),
    luau("buffer.writeu32", "=b o x"),
    luau("buffer.writestring", "=b o s c?"),
    luau("buffer.writevectorf32x2", "=b o v"),
    luau("buffer.writevectorf32x3", "=b o v"),
    luau("vector.create", "n n n?"),
    luau("vector.abs", "v"),
    luau("vector.ceil", "v"),
    luau("vector.floor", "v"),
    luau("vector.sign", "v"),
    luau("vector.clamp", "v v v"),
    luau("vector.max", "v v*"),
    luau("vector.min", "v v*"),
    luau("vector.cross", "v v"),
    luau("vector.dot", "v v"),
    luau("vector.lerp", "v v n"),
    luau("vector.magnitude", "v"),
    luau("vector.normalize", "v"),
    luau("vector.angle", "%v v v?"),
    named("vector.one", true, false, runtime::constant),
    named("vector.zero", true, false, runtime::constant),
    both("string.byte", "s p? p?"),
    custom("string.char", true, true, strings::char),
    custom("string.find", true, true, strings::find),
    custom("string.format", true, true, strings::format),
    custom("string.gmatch", true, true, strings::gmatch),
    custom("string.gsub", true, true, strings::gsub),
    custom("string.match", true, true, strings::matched),
    both("string.len", "s"),
    both("string.lower", "s"),
    both("string.upper", "s"),
    both("string.reverse", "s"),
    custom("string.rep", true, true, strings::rep),
    both("string.sub", "s p p?"),
    custom("string.pack", true, false, strings::pack),
    custom("string.packsize", true, false, strings::packsize),
    custom("string.unpack", true, false, strings::unpack),
    luau("string.split", "s S?"),
    custom("stringmeta.__index", true, true, runtime::string_meta),
    custom("table.clear", true, false, tables::clear),
    custom("table.clone", true, false, tables::clone),
    custom("table.concat", true, true, tables::concat),
    custom("table.create", true, false, tables::create),
    custom("table.find", true, false, tables::find),
    named("table.foreach", true, false, tables::foreach),
    named("table.foreachi", true, false, tables::foreach),
    custom("table.freeze", true, false, tables::freeze),
    custom("table.isfrozen", true, false, tables::freeze),
    custom("table.getn", true, false, tables::getn),
    custom("table.insert", true, true, tables::insert),
    custom("table.maxn", true, true, tables::maxn),
    custom("table.move", true, false, tables::table_move),
    custom("table.pack", true, true, tables::pack),
    custom("table.remove", true, true, tables::remove),
    custom("table.sort", true, true, tables::sort),
    custom("table.unpack", true, true, tables::unpack),
    custom("utf8.char", true, false, strings::utf8_char),
    custom("utf8.charpattern", true, false, strings::utf8_charpattern),
    custom("utf8.codepoint", true, false, strings::utf8_codepoint),
    custom("utf8.codes", true, false, strings::utf8_codes),
    custom("utf8.len", true, false, strings::utf8_len),
    custom("utf8.offset", true, false, strings::utf8_offset),
];

fn argument(cx: &mut Cx, kind: char) -> String {
    let rng = &mut cx.rng;
    match kind {
        'n' => number(rng),
        'i' => integer(rng),
        'p' => position(rng),
        'c' => count(rng),
        's' => string(rng),
        'S' => pick(rng, &["\",\"", "\"\"", "\" \"", "\"ab\"", "\"\\000\"", "\"::\"", "\"a\""]).to_string(),
        'x' => bits(rng, cx.flavor),
        // A position or width in the 32 bits.
        'f' => signed(rng.below(44) as i64 - 6),
        't' => pick(rng, &["0", "1", "(-1)", "2.5", "\"10\"", "1e9", "86400"]).to_string(),
        'b' => buffer(rng),
        'o' => offset(rng),
        'v' => vector(rng),
        _ => any(rng),
    }
}

/// With an exponent that fits an `int` of C: the machine decides how others convert.
fn ldexp(cx: &mut Cx) -> String {
    let exponent = pick(&mut cx.rng, &["0", "1", "(-1)", "10", "53", "1023", "1024", "(-1074)", "(-1075)", "2000", "(-2000)", "\"3\"", "nil", "{}"]);
    format!("return math.ldexp({}, {exponent})", number(&mut cx.rng))
}

/// `return name(arguments)` for a function described by `sig`.
pub(super) fn call(cx: &mut Cx, name: &str, sig: &str) -> String {
    let (mutates, sig) = match sig.strip_prefix('=') {
        Some(rest) => (true, rest),
        None => (false, sig),
    };
    let (round, sig) = match (sig.strip_prefix('~'), sig.strip_prefix('%')) {
        (Some(rest), _) => (Some("g13"), rest),
        (_, Some(rest)) => (Some("g6"), rest),
        _ => (None, sig),
    };
    let mut args = Vec::new();
    for param in sig.split_whitespace() {
        let kind = param.chars().next().unwrap();
        let times = if param.ends_with('*') {
            cx.rng.below(4)
        } else if param.ends_with('?') && cx.rng.chance(40) {
            break;
        } else {
            1
        };
        for _ in 0..times {
            let mut value = argument(cx, kind);
            if cx.rng.chance(12) {
                value = wrong(&mut cx.rng);
                // A number where a string is expected is coerced, never refused.
                if kind == 'c' && value == "\"abc\"" {
                    value = "nil".to_string();
                }
            }
            args.push(value);
        }
    }
    if cx.rng.chance(4) {
        args.pop();
    } else if cx.rng.chance(3) {
        match (cx.flavor, name) {
            // `math.atan` takes two numbers, as later versions of Lua do.
            (Flavor::Lua52, "math.atan") => {}
            (flavor, _) if name.starts_with("bit32.") => args.push(bits(&mut cx.rng, flavor)),
            _ => args.push(plain(&mut cx.rng)),
        }
    }
    if mutates && !args.is_empty() {
        let first = std::mem::replace(&mut args[0], "a".to_string());
        return format!(
            "local a = {first} local function r(...) return a, ... end return r({name}({}))",
            args.join(", ")
        );
    }
    let inner = format!("{name}({})", args.join(", "));
    match round {
        Some(f) => format!("return {f}({inner})"),
        None => format!("return {inner}"),
    }
}
