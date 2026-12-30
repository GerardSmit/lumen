//! The table library on lists, maps, proxies and frozen tables.

use super::values::*;
use super::Cx;

/// Statements that declare the table `t`, and its length.
struct Subject {
    setup: String,
    length: usize,
    logged: bool,
}

impl Subject {
    /// Call `call` and return what it gives, then `t` and what its metamethods saw.
    fn run(&self, call: &str) -> String {
        let seen = if self.logged { ", log" } else { "" };
        format!("{} local function r(...) return t{seen}, ... end return r({call})", self.setup)
    }
}

fn items(cx: &mut Cx, n: usize) -> Vec<String> {
    let strings = cx.rng.chance(20);
    (0..n)
        .map(|_| match cx.rng.below(14) {
            0 if !strings => pick(&mut cx.rng, &["true", "{}", "\"s\"", "1.5"]).to_string(),
            _ if strings => quote(pick(&mut cx.rng, &[&b"a"[..], b"b", b"B", b"", b"aa", b"a\0", b"\xc3\xa9", b"10"])),
            _ => signed(cx.rng.below(30) as i64 - 8),
        })
        .collect()
}

fn subject(cx: &mut Cx) -> Subject {
    let length = if cx.rng.chance(15) { 0 } else { 1 + cx.rng.below(7) };
    let list = format!("{{{}}}", items(cx, length).join(", "));
    let mut logged = false;
    let setup = match cx.rng.below(14) {
        // Lumen's `table` functions use metamethods also for Lua 5.2, as ComputerCraft's do.
        0 if cx.luau() => {
            logged = true;
            format!("local log = {{}} local t = logged({list}, log)")
        }
        1 if cx.luau() => format!("local t = setmetatable({{}}, {{__index = {list}}})"),
        2 => format!("local t = setmetatable({list}, {{__len = function() return {} end}})", cx.rng.below(10)),
        3 if cx.luau() => format!("local t = table.freeze({list})"),
        4 => format!("local t = {{}} for i, v in ipairs({list}) do t[i] = v end t.extra = true"),
        5 => {
            return Subject { setup: format!("local t = {}", map(&mut cx.rng)), length: 2, logged };
        }
        _ => format!("local t = {list}"),
    };
    Subject { setup, length, logged }
}

/// A position around a list of `length` items. Very negative ones would move for very long.
fn place(cx: &mut Cx, length: usize) -> String {
    match cx.rng.below(14) {
        0 => pick(&mut cx.rng, &["100", "(-3)", "2147483647", "2.5", "\"1\"", "nil", "(0/0)", "\"x\""]).to_string(),
        _ => signed(cx.rng.below(length + 5) as i64 - 2),
    }
}

pub(super) fn insert(cx: &mut Cx) -> String {
    let s = subject(cx);
    let value = if cx.rng.chance(10) { "nil".to_string() } else { plain(&mut cx.rng) };
    let call = match cx.rng.below(12) {
        0..=4 => format!("table.insert(t, {value})"),
        5..=9 => format!("table.insert(t, {}, {value})", place(cx, s.length)),
        10 => "table.insert(t)".to_string(),
        _ => format!("table.insert(t, 1, {value}, 4)"),
    };
    s.run(&call)
}

pub(super) fn remove(cx: &mut Cx) -> String {
    let s = subject(cx);
    let call = match cx.rng.below(8) {
        0..=3 => "table.remove(t)".to_string(),
        _ => format!("table.remove(t, {})", place(cx, s.length)),
    };
    s.run(&call)
}

/// Bounds of a range in a list, including huge ones that are empty, short or refused at once.
fn range(cx: &mut Cx, length: usize) -> String {
    match cx.rng.below(14) {
        0 => pick(
            &mut cx.rng,
            &["1, 100000000", "2147483646, 2147483647", "-2147483648, 2147483647", "1, nil", "nil, 2", "1.5, \"3\"", "-2147483648, -2147483646"],
        )
        .to_string(),
        1..=4 => place(cx, length),
        _ => format!("{}, {}", place(cx, length), place(cx, length)),
    }
}

pub(super) fn concat(cx: &mut Cx) -> String {
    let s = subject(cx);
    let sep = match cx.rng.below(10) {
        0 => pick(&mut cx.rng, &["nil", "5", "{}", "true"]).to_string(),
        _ => quote(pick(&mut cx.rng, &[&b""[..], b",", b", ", b"\0", b"--"])),
    };
    let call = match cx.rng.below(8) {
        0 | 1 => "table.concat(t)".to_string(),
        2..=4 => format!("table.concat(t, {sep})"),
        _ => format!("table.concat(t, {sep}, {})", range(cx, s.length)),
    };
    s.run(&call)
}

pub(super) fn unpack(cx: &mut Cx) -> String {
    let s = subject(cx);
    let name = if cx.rng.chance(50) { "unpack" } else { "table.unpack" };
    match cx.rng.below(8) {
        0..=2 => format!("{} return {name}(t)", s.setup),
        3 => format!("return {name}({})", wrong(&mut cx.rng)),
        _ => format!("{} return {name}(t, {})", s.setup, range(cx, s.length)),
    }
}

pub(super) fn pack(cx: &mut Cx) -> String {
    let args: Vec<_> = (0..cx.rng.below(6))
        .map(|_| if cx.rng.chance(30) { "nil".to_string() } else { plain(&mut cx.rng) })
        .collect();
    let args = args.join(", ");
    format!("local p = table.pack({args}) return p.n, p, select(\"#\", table.unpack(p, 1, p.n)), table.unpack(p, 1, p.n)")
}

pub(super) fn sort(cx: &mut Cx) -> String {
    let order = comparator(&mut cx.rng);
    let setup = match cx.rng.below(10) {
        0 => {
            let n = 10 + cx.rng.below(200);
            let step = 1 + cx.rng.below(100);
            let modulus = pick(&mut cx.rng, &[7, 101, 1009]);
            format!("local t = {{}} for i = 1, {n} do t[i] = (i * {step}) % {modulus} end")
        }
        1 => "local t = {\"b\", \"a\", \"C\", \"\", \"aa\", \"a\\000b\", \"a\\000a\", \"\\195\\169\", \"z\", \"10\", \"9\"}".to_string(),
        2 => "local t = {(1/0), 3, (-1/0), 2.5, 3, (-7), 1e100, 0}".to_string(),
        3 => format!("local t = {}", list(&mut cx.rng)),
        4 => format!("local t = {}", pick(&mut cx.rng, &["{2, \"a\", 1}", "{3, nil, 1}", "{{}, {}}", "{true, false}", "{1}"])),
        5 => subject(cx).setup,
        _ => {
            let n = 2 + cx.rng.below(12);
            let values: Vec<_> = (0..n).map(|_| signed(cx.rng.below(9) as i64 - 3)).collect();
            format!("local t = {{{}}}", values.join(", "))
        }
    };
    format!("{setup} table.sort(t, {order}) return t")
}

pub(super) fn maxn(cx: &mut Cx) -> String {
    let t = pick(
        &mut cx.rng,
        &[
            "{}",
            "{1, 2, 3}",
            "{[1.5] = 1}",
            "{[100] = 1, [2] = 2}",
            "{[-5] = 1}",
            "{a = 1, 1}",
            "{[1e100] = 1, 2}",
            "{nil, nil, 3}",
            "setmetatable({1}, {__len = function() return 50 end})",
            "nil",
            "\"x\"",
        ],
    );
    format!("return table.maxn({t})")
}

pub(super) fn getn(cx: &mut Cx) -> String {
    if cx.rng.chance(15) {
        return format!("return table.getn({})", wrong(&mut cx.rng));
    }
    format!("{} return table.getn(t)", subject(cx).setup)
}

pub(super) fn find(cx: &mut Cx) -> String {
    let s = subject(cx);
    let value = match cx.rng.below(6) {
        0 => plain(&mut cx.rng),
        1 => "nil".to_string(),
        _ => format!("t[{}]", 1 + cx.rng.below(s.length.max(1))),
    };
    let init = match cx.rng.below(3) {
        0 => format!(", {}", place(cx, s.length)),
        _ => String::new(),
    };
    format!("{} return table.find(t, {value}{init})", s.setup)
}

pub(super) fn create(cx: &mut Cx) -> String {
    let n = if cx.rng.chance(8) {
        pick(&mut cx.rng, &["(-1)", "nil", "1e9", "\"x\""]).to_string()
    } else {
        count(&mut cx.rng)
    };
    let value = match cx.rng.below(3) {
        0 => String::new(),
        _ => format!(", {}", plain(&mut cx.rng)),
    };
    format!("local t = table.create({n}{value}) return #t, t")
}

pub(super) fn clear(cx: &mut Cx) -> String {
    let s = subject(cx);
    let body = s.run("table.clear(t)");
    format!("{body}, #t, next(t)")
}

pub(super) fn clone(cx: &mut Cx) -> String {
    match cx.rng.below(8) {
        0 => "local t = setmetatable({1}, {__metatable = \"locked\"}) return table.clone(t)".to_string(),
        1 => format!("return table.clone({})", wrong(&mut cx.rng)),
        2 => "local m = {__index = function() return 5 end} local t = setmetatable({1, x = {}}, m) local c = table.clone(t) return c, c ~= t, getmetatable(c) == m, c.x == t.x, c.zz"
            .to_string(),
        _ => {
            let s = subject(cx);
            format!(
                "{} local c = table.clone(t) c[1] = \"changed\" c.more = 1 return t, c, table.isfrozen(c), getmetatable(c) == getmetatable(t)",
                s.setup
            )
        }
    }
}

pub(super) fn freeze(cx: &mut Cx) -> String {
    let s = subject(cx);
    let action = pick(
        &mut cx.rng,
        &[
            "t[1] = 2",
            "t.x = 1",
            "t[1] = nil",
            "rawset(t, 1, 2)",
            "table.insert(t, 1)",
            "table.insert(t, 1, 1)",
            "table.remove(t)",
            "table.sort(t)",
            "table.clear(t)",
            "table.move({1}, 1, 1, 1, t)",
            "setmetatable(t, {})",
            "setmetatable(t, nil)",
            "table.freeze(t)",
        ],
    );
    match cx.rng.below(6) {
        0 => format!("return table.isfrozen({}), table.freeze({})", list(&mut cx.rng), pick(&mut cx.rng, &["{}", "1", "nil", "setmetatable({}, {__metatable = 1})"])),
        1 => format!("return table.isfrozen({})", wrong(&mut cx.rng)),
        _ => format!("{} table.freeze(t) local was = table.isfrozen(t) {action} return was, t", s.setup),
    }
}

pub(super) fn foreach(cx: &mut Cx, name: &'static str) -> String {
    // Lists only: the order in which a map is walked is not defined.
    let n = cx.rng.below(6);
    let list = format!("{{{}}}", items(cx, n).join(", "));
    let callback = match cx.rng.below(8) {
        0 => "function(k, v) seen[#seen + 1] = {k, v} if k == 2 then return \"stop\", 2 end end".to_string(),
        1 => "function() error(\"P:each\", 0) end".to_string(),
        2 => wrong(&mut cx.rng),
        _ => "function(k, v) seen[#seen + 1] = {k, v} end".to_string(),
    };
    format!("local seen = {{}} local function r(...) return seen, ... end return r({name}({list}, {callback}))")
}

pub(super) fn table_move(cx: &mut Cx) -> String {
    let s = subject(cx);
    let n = s.length;
    if cx.rng.chance(8) {
        let refused = pick(
            &mut cx.rng,
            &["-1, 2147483647, 2", "0, 2147483647, 1", "1, 3, 2147483646", "1, 0, 5", "5, 1, 1", "1, nil, 1", "1, 2, \"x\""],
        );
        return format!("{} return table.move(t, {refused})", s.setup);
    }
    let small = |cx: &mut Cx| signed(cx.rng.below(n + 5) as i64 - 2);
    let (from, to, at) = (small(cx), small(cx), small(cx));
    match cx.rng.below(5) {
        0 => format!(
            "{} local u = {{\"u1\", \"u2\", \"u3\"}} local r = table.move(t, {from}, {to}, {at}, u) return t, u, r == u",
            s.setup
        ),
        1 => format!("{} local r = table.move(t, {from}, {to}, {at}, t) return t, r == t", s.setup),
        _ => format!("{} local r = table.move(t, {from}, {to}, {at}) return t, r == t", s.setup),
    }
}

/// Several operations one after another on the same table.
pub(super) fn deep(cx: &mut Cx) -> (String, String) {
    let s = subject(cx);
    let mut body = s.setup.clone();
    body.push_str(" local out = {}");
    let mut length = s.length;
    for _ in 0..2 + cx.rng.below(4) {
        let at = 1 + cx.rng.below(length + 1);
        let value = signed(cx.rng.below(30) as i64 - 8);
        let step = match cx.rng.below(9) {
            0 => {
                length += 1;
                format!("table.insert(t, {value})")
            }
            1 => {
                length += 1;
                format!("table.insert(t, {at}, {value})")
            }
            2 => {
                length = length.saturating_sub(1);
                "out[#out + 1] = table.remove(t)".to_string()
            }
            3 => {
                length = length.saturating_sub(1);
                format!("out[#out + 1] = table.remove(t, {})", at.min(length.max(1)))
            }
            4 => "table.sort(t, function(a, b) return sortkey(a) < sortkey(b) end)".to_string(),
            5 => "out[#out + 1] = #t".to_string(),
            6 => format!("t[#t + 1] = {value}"),
            7 => "out[#out + 1] = {unpack_(t)}".to_string(),
            _ => "for i, v in ipairs(t) do out[#out + 1] = v end".to_string(),
        };
        body.push(' ');
        body.push_str(&step);
    }
    body_with_result("table sequence", body, s.logged)
}

fn body_with_result(label: &str, body: String, logged: bool) -> (String, String) {
    let seen = if logged { ", log" } else { "" };
    (label.to_string(), format!("{body} return t, out{seen}"))
}
