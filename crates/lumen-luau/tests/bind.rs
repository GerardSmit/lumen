//! The Luau `lumen_bind` host: positional keywords, defaults, tuples as multiple returns,
//! 1-based `Index`, classes with `:` receivers, argument errors.

mod common;
use common::*;
use lumen_bind::{Index, NativeError, NativeResult};
use lumen_luau::bind::install_module;
use lumen_luau::obj::table;
use lumen_luau::{ops, LResult, LuauCtx, Value};

#[lumen_bind::module(name = "demo")]
pub mod demo {
    use super::*;

    #[op]
    pub fn clamp(x: f64, #[kw] #[default(0.0)] lo: f64, #[kwonly] hi: f64) -> NativeResult<f64> {
        if lo > hi {
            return Err(NativeError::value_error("lo > hi"));
        }
        Ok(x.max(lo).min(hi))
    }

    #[op]
    pub fn divmod(a: i64, b: i64) -> (i64, i64, String) {
        (a.div_euclid(b), a.rem_euclid(b), "done".into())
    }

    #[op]
    pub fn nothing() {}

    #[op]
    pub fn pick(items: Vec<f64>, at: Index) -> Option<f64> {
        let i = at.resolve(items.len());
        (0..items.len() as i64).contains(&i).then(|| items[i as usize])
    }

    #[op]
    pub fn position(items: Vec<f64>, x: f64) -> Option<Index> {
        items.iter().position(|&y| y == x).map(|i| Index(i as i64))
    }

    #[op]
    pub fn nested() -> Vec<(i64, i64)> {
        vec![(1, 2), (3, 4)]
    }

    #[op]
    pub fn flag(b: bool, name: Option<String>) -> String {
        format!("{b}:{}", name.unwrap_or_else(|| "-".into()))
    }

    #[class]
    pub struct Counter {
        n: f64,
    }

    #[methods]
    impl Counter {
        #[constructor]
        fn new(#[default(0.0)] start: f64) -> Counter {
            Counter { n: start }
        }
        #[getter]
        fn value(&self) -> f64 {
            self.n
        }
        fn add(&mut self, k: f64) -> f64 {
            self.n += k;
            self.n
        }
        fn merge(&mut self, other: &Counter) {
            self.n += other.n;
        }
        #[proto(repr)]
        fn repr(&self) -> String {
            format!("Counter({})", self.n)
        }
        fn zero() -> Counter {
            Counter { n: 0.0 }
        }
    }
}

/// Natives of numbers and booleans only: native code calls them without values.
#[lumen_bind::module(name = "words")]
pub mod words {
    use super::*;

    #[op]
    pub fn scale(x: f64, n: i32, up: bool) -> NativeResult<i64> {
        match n {
            0 => Err(NativeError::value_error("scale by nothing")),
            _ => Ok(if up { x.ceil() } else { x.floor() } as i64 * i64::from(n)),
        }
    }

    #[op]
    pub fn pack(high: u32, low: u32) -> u64 {
        u64::from(high) << 32 | u64::from(low)
    }

    #[op]
    pub fn half(x: f32) -> f32 {
        x / 2.0
    }

    #[op]
    pub fn note(n: u32) {
        let _ = n;
    }
}

#[test]
fn native_code_calls_them_as_the_interpreter_does() {
    let rt = &mut setup();
    install_module::<words::Module>(rt, Some("words")).unwrap();
    let src = r#"
        local function text(ok, v) return if ok then tostring(v) else "error " .. tostring(v) end
        local function scale(times, x, n, up) local r for i = 1, times do r = words.scale(x, n, up) end return r end
        local function pack(times, a, b) local r for i = 1, times do r = words.pack(a, b) end return r end
        local function half(times, x) local r for i = 1, times do r = words.half(x) end return r end
        local function note(times, x) local r for i = 1, times do r = words.note(x) words.note(x) end return r end
        scale(100000, 2.5, 3, true) pack(100000, 1, 2) half(100000, 3) note(100000, 1)
        local out = {}
        local function same(f, ...)
            local often, once = text(pcall(f, 100000, ...)), text(pcall(f, 1, ...))
            if often ~= once then error(often .. " is not " .. once) end
            table.insert(out, often)
        end
        same(scale, 2.5, 3, true)
        same(scale, -2.5, -3, false)
        same(scale, 1, 0, false)
        same(scale, "2.5", 3, true)
        same(scale, 1, 2^31, true)
        same(scale, 1, 1.5, true)
        same(scale, 1, 1)
        same(scale, nil, 1, true)
        same(pack, 2^20, 7)
        same(pack, 2^21, 7)
        same(pack, -1, 7)
        same(half, 0.1)
        same(half, {})
        same(note, 5)
        return table.concat(out, "|")
    "#;
    let f = rt.load(src.as_bytes(), "=words").unwrap_or_else(|e| panic!("{}", e.message()));
    let got = rt.run_main(f, &[]).unwrap_or_else(|e| panic!("{}", e.message()));
    let Value::Str(got) = &got[0] else { panic!("no text") };
    let got = String::from_utf8_lossy(got.as_bytes()).into_owned();
    let got: Vec<&str> = got.split('|').collect();
    assert_eq!(got[..3], ["9", "9", "error scale by nothing"]);
    assert_eq!(got[8], "4503599627370503");
    assert!(got[9].starts_with("error "), "{}", got[9]);
    assert_eq!(got[13], "nil");
}

fn setup() -> lumen_luau::Runtime {
    let mut rt = rt();
    install_module::<demo::Module>(&mut rt, Some("demo")).unwrap();
    rt
}

#[test]
fn positional_keywords_and_defaults() {
    let rt = &mut setup();
    check(&ok(rt, "demo.clamp", &[n(5.0), n(1.0), n(3.0)]), &[n(3.0)]);
    check(&ok(rt, "demo.clamp", &[n(-5.0), Value::Nil, n(3.0)]), &[n(0.0)]);
    assert_eq!(err(rt, "demo.clamp", &[n(1.0), n(5.0), n(3.0)]), "lo > hi");
    assert_eq!(err(rt, "demo.clamp", &[n(1.0)]), "missing argument #3 to 'clamp' (number expected)");
    assert_eq!(
        err(rt, "demo.clamp", &[s("x"), n(1.0), n(2.0)]),
        "invalid argument #1 to 'clamp' (number expected, got string)"
    );
    // extra arguments are ignored, numeric strings convert
    check(&ok(rt, "demo.clamp", &[s("2"), n(1.0), n(3.0), n(99.0)]), &[n(2.0)]);
    check(&ok(rt, "demo.flag", &[Value::Nil]), &[s("false:-")]);
    check(&ok(rt, "demo.flag", &[n(0.0), s("x")]), &[s("true:x")]);
}

#[test]
fn tuples_are_multiple_returns() {
    let rt = &mut setup();
    check(&ok(rt, "demo.divmod", &[n(-7.0), n(2.0)]), &[n(-4.0), n(1.0), s("done")]);
    check(&ok(rt, "demo.nothing", &[]), &[]);
    let v = ok(rt, "demo.nested", &[]);
    assert_eq!(v.len(), 1);
    let outer = table(v[0].as_table().unwrap());
    assert_eq!(outer.len(), 2);
    let second = outer.get_int(2);
    let inner = table(second.as_table().unwrap());
    check(&[inner.get_int(1), inner.get_int(2)], &[n(3.0), n(4.0)]);
}

#[test]
fn one_based_index() {
    let rt = &mut setup();
    let items = lumen_luau::obj::new_table(lumen_luau::table::Table::from_array(vec![n(10.0), n(20.0), n(30.0)]));
    check(&ok(rt, "demo.pick", &[items.clone(), n(1.0)]), &[n(10.0)]);
    check(&ok(rt, "demo.pick", &[items.clone(), n(3.0)]), &[n(30.0)]);
    check(&ok(rt, "demo.pick", &[items.clone(), n(-1.0)]), &[n(30.0)]);
    check(&ok(rt, "demo.pick", &[items.clone(), n(0.0)]), &[Value::Nil]);
    check(&ok(rt, "demo.pick", &[items.clone(), n(4.0)]), &[Value::Nil]);
    check(&ok(rt, "demo.position", &[items.clone(), n(20.0)]), &[n(2.0)]);
    check(&ok(rt, "demo.position", &[items, n(99.0)]), &[Value::Nil]);
}

#[test]
fn classes_with_receivers() {
    let rt = &mut setup();
    let c = ok1(rt, "demo.Counter.new", &[n(5.0)]);
    check(&ok(rt, "typeof", std::slice::from_ref(&c)), &[s("Counter")]);
    check(&ok(rt, "type", std::slice::from_ref(&c)), &[s("userdata")]);
    let add = ops::index(rt, &c, &s("add")).unwrap();
    check(&rt.call(&add, &[c.clone(), n(2.0)]).unwrap(), &[n(7.0)]);
    // a getter is a property
    let value = |rt: &mut lumen_luau::Runtime, v: &Value| vec![ops::index(rt, v, &s("value")).unwrap()];
    check(&value(rt, &c), &[n(7.0)]);
    check(&ok(rt, "tostring", std::slice::from_ref(&c)), &[s("Counter(7)")]);
    let d = ok1(rt, "demo.Counter.new", &[]);
    check(&value(rt, &d), &[n(0.0)]);
    let merge = ops::index(rt, &c, &s("merge")).unwrap();
    rt.call(&merge, &[d.clone(), c.clone()]).unwrap();
    check(&value(rt, &d), &[n(7.0)]);
    let z = ok1(rt, "demo.Counter.zero", &[]);
    check(&value(rt, &z), &[n(0.0)]);

    // the receiver is argument #1, so a method's own arguments count from #2
    assert_eq!(
        rt.call(&add, &[c.clone(), s("x")]).unwrap_err().message(),
        "invalid argument #2 to 'add' (number expected, got string)"
    );
    assert_eq!(
        rt.call(&add, &[n(1.0), n(1.0)]).unwrap_err().message(),
        "invalid argument #1 to 'add' (Counter expected, got number)"
    );
    // merging a counter into itself needs two borrows of the same object
    assert_eq!(
        rt.call(&merge, &[c.clone(), c]).unwrap_err().message(),
        "invalid argument #1 to 'merge' (object is already in use)"
    );
}

#[test]
fn a_class_that_looks_names_up_in_its_own_object_fails() {
    let mut rt = setup();
    let src = r#"
        local c = demo.Counter.new(1)
        setmetatable(demo.Counter, { __index = c })
        for i = 1, 100 do
            local ok, e = pcall(function() return c.missing end)
            assert(not ok and string.find(e, 'stack overflow', 1, true), e)
            assert(demo.divmod(7, 2) == 3)
        end
        return true
    "#;
    passes(&mut rt, src);
}

#[lumen_bind::module(name = "held")]
pub mod held {
    use super::*;

    #[class]
    pub struct Busy {
        n: f64,
    }

    #[methods]
    impl Busy {
        #[constructor]
        fn new() -> Busy {
            Busy { n: 0.0 }
        }
        #[getter]
        fn value(&self) -> f64 {
            self.n
        }
        fn during(&mut self, rt: &mut LuauCtx, f: Value) -> LResult<()> {
            self.n += 1.0;
            rt.call(&f, &[])?;
            Ok(())
        }
        fn peek(&self) -> f64 {
            self.n
        }
        fn bump(&mut self) {
            self.n += 1.0;
        }
        #[proto(repr)]
        fn repr(&self) -> String {
            format!("Busy({})", self.n)
        }
    }
}

/// Runs `src` as a chunk that returns `true`.
fn passes(rt: &mut lumen_luau::Runtime, src: &str) {
    let f = rt.load(src.as_bytes(), "=t").unwrap_or_else(|e| panic!("{}", e.message()));
    let got = rt.run_main(f, &[]).unwrap_or_else(|e| panic!("{}", e.message()));
    check(&got, &[Value::Bool(true)]);
}

#[test]
fn a_script_cannot_use_an_object_that_a_method_holds() {
    let mut rt = rt();
    rt.open_lua();
    install_module::<held::Module>(&mut rt, Some("held")).unwrap();
    let src = r#"
        local c = held.Busy.new()
        local during, peek, bump = c.during, c.peek, c.bump
        local mt = debug.getmetatable(c)
        local ran = false
        c:during(function()
            local function busy(ok, e) assert(not ok and string.find(e, 'object is already in use', 1, true), e) end
            for i = 1, 3000 do
                assert(typeof(c) == 'Busy' and type(c) == 'userdata')
                busy(pcall(tostring, c))
                busy(pcall(peek, c))
                busy(pcall(bump, c))
            end
            collectgarbage()
            busy(pcall(function() return c.value end))
            busy(pcall(function() c:during(function() end) end))
            assert(debug.getmetatable(c) == mt and c == c)
            assert(debug.setmetatable(c, {}) == c)
            typeof(c)
            tostring(c)
            collectgarbage()
            busy(pcall(peek, c))
            busy(pcall(during, c, function() end))
            debug.setmetatable(c, mt)
            busy(pcall(tostring, c))
            ran = true
        end)
        assert(ran and c.value == 1 and tostring(c) == 'Busy(1)')
        c:bump()
        assert(c:peek() == 2)
        assert(not pcall(during, c, function() error('out') end))
        c:bump()
        assert(c:peek() == 4)
        return true
    "#;
    passes(&mut rt, src);
}

#[lumen_bind::module(name = "leaf")]
pub mod leaf {
    use super::*;

    #[op]
    pub fn measure(s: &str) -> f64 {
        s.len() as f64
    }

    #[op]
    pub fn shout(s: &str) -> String {
        s.to_uppercase()
    }

    #[op]
    pub fn parse(s: &str) -> NativeResult<f64> {
        s.parse().map_err(|_| NativeError::value_error(format!("not a number: {s}")))
    }

    #[op]
    pub fn pair(s: &str) -> (String, f64) {
        (s.to_uppercase(), s.len() as f64)
    }

    #[op]
    pub fn silent(s: &str) {
        let _ = s;
    }
}

fn leaf_setup() -> lumen_luau::Runtime {
    let mut rt = rt();
    install_module::<leaf::Module>(&mut rt, Some("leaf")).unwrap();
    rt
}

#[test]
fn a_call_that_wants_one_result_does_what_any_call_does() {
    let src = r#"
        local function show(ok, v) return (ok and 'ok ' or 'error ') .. tostring(v) end
        local function short(f, x) local r = f(x) return r end local function long(f, x) return f(x) end local function dropped(f, x) f(x) return 'done' end
        local function same(f, good, x, want)
            for i = 1, 3000 do short(f, good) dropped(f, good) end
            local once = show(pcall(long, f, x))
            assert(string.find(once, want, 1, true), once)
            for i = 1, 3000 do
                local often = show(pcall(short, f, x))
                if often ~= once then error(often .. ' is not ' .. once) end
                local ok, e = pcall(dropped, f, x)
                assert(show(ok, ok and '' or e) == (string.sub(once, 1, 2) == 'ok' and 'ok ' or once))
            end
        end
        same(leaf.measure, 'a', 'abc', 'ok 3')
        same(leaf.measure, 'a', {}, "invalid argument #1 to 'measure' (string expected, got table)")
        same(leaf.measure, 'a', nil, "'measure'")
        same(leaf.shout, 'a', 'abc', 'ok ABC')
        same(leaf.shout, 'a', true, "invalid argument #1 to 'shout' (string expected, got boolean)")
        same(leaf.parse, '1', '2.5', 'ok 2.5')
        same(leaf.parse, '1', 'zz', 'not a number: zz')
        same(leaf.parse, '1', {}, "invalid argument #1 to 'parse'")
        return true
    "#;
    passes(&mut leaf_setup(), src);
}

#[test]
fn several_results_give_the_first_where_one_is_wanted_and_none_give_nil() {
    let src = r#"
        local function one(x) local r = leaf.pair(x) return r end
        local function none(x) local r = 'old' r = leaf.silent(x) return r end
        for i = 1, 3000 do
            assert(one('ab') == 'AB')
            assert(none('ab') == nil)
            local r = leaf.pair('cd')
            assert(r == 'CD')
            r = leaf.silent('cd')
            assert(r == nil)
            leaf.pair('cd')
        end
        local a, b = leaf.pair('ab')
        assert(a == 'AB' and b == 2)
        assert(select('#', leaf.pair('ab')) == 2 and select('#', leaf.silent('ab')) == 0)
        return true
    "#;
    passes(&mut leaf_setup(), src);
}

#[test]
fn an_interrupt_stops_a_loop_of_leaf_calls() {
    for body in ["local r = leaf.measure('a')", "leaf.measure('a')"] {
        let mut rt = leaf_setup();
        let stop = lumen_common::limits::InterruptHandle::new();
        rt.set_interrupt(stop.clone());
        let watchdog = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(100));
            stop.interrupt();
        });
        let src = format!("while true do {body} end");
        let chunk = rt.load(src.as_bytes(), "=spin").unwrap_or_else(|e| panic!("{}", e.message()));
        let started = std::time::Instant::now();
        let failure = rt.run_main(chunk, &[]).unwrap_err();
        watchdog.join().unwrap();
        assert!(started.elapsed() < std::time::Duration::from_secs(5), "{body}");
        assert_eq!(failure.message(), lumen_luau::runtime::INTERRUPTED, "{body}");
    }
}

#[lumen_bind::module(name = "raws")]
pub mod raws {
    use lumen_bind::Rest;

    #[op]
    pub fn scaled(a: f64, #[default(2.0)] b: f64) -> f64 {
        a * b
    }

    #[op(coerce)]
    pub fn coerced(a: f64, #[default(2.0)] b: f64) -> f64 {
        a * b
    }

    #[op]
    pub fn offset(a: f64, by: Option<i32>) -> f64 {
        a + by.map_or(0.5, f64::from)
    }

    #[op]
    pub fn total(#[varargs] xs: Rest<f64>) -> f64 {
        xs.iter().fold(0.0, |sum, x| sum * 2.0 + x)
    }

    #[op]
    pub fn whole_total(first: i64, #[varargs] xs: Rest<i64>) -> i64 {
        xs.iter().fold(first, |sum, &x| sum.wrapping_mul(2).wrapping_add(x))
    }
}

#[test]
fn defaults_options_and_variadics_are_the_same_in_native_code() {
    // (native, arguments, the start of what it gives)
    let cases: &[(&str, &[&str], &str)] = &[
        ("scaled", &["3"], "ok 6"),
        ("scaled", &["3", "4"], "ok 12"),
        ("scaled", &["3", "4", "5"], "ok 12"),
        ("scaled", &["1.5", "nil"], "ok 3"),
        ("scaled", &["'3'", "'4'"], "ok 12"),
        ("scaled", &[], "error missing argument #1"),
        ("scaled", &["{}"], "error invalid argument #1"),
        ("scaled", &["1", "true"], "error invalid argument #2"),
        ("coerced", &["'3'"], "ok 6"),
        ("coerced", &["3", "'4'"], "ok 12"),
        ("coerced", &["'x'"], "error invalid argument #1"),
        ("offset", &["1"], "ok 1.5"),
        ("offset", &["1", "2"], "ok 3"),
        ("offset", &["1", "2", "3"], "ok 3"),
        ("offset", &["1", "nil"], "ok 1.5"),
        ("offset", &["1", "'7'"], "ok 8"),
        ("offset", &["1", "2^31"], "error "),
        ("offset", &["1", "1.5"], ""),
        ("offset", &["1", "true"], "error invalid argument #2"),
        ("total", &[], "ok 0"),
        ("total", &["1"], "ok 1"),
        ("total", &["1", "2", "3"], "ok 11"),
        ("total", &["1", "1", "1", "1", "1", "1", "1", "1", "1", "1"], "ok 1023"),
        ("total", &["'1'", "2.5"], "ok 4.5"),
        ("total", &["1", "true"], "error invalid argument #2"),
        ("total", &["1", "2", "{}"], "error invalid argument #3"),
        ("whole_total", &["5"], "ok 5"),
        ("whole_total", &["1", "2", "3"], "ok 11"),
        ("whole_total", &["1", "1", "1", "1", "1", "1", "1", "1", "1", "1"], "ok 1023"),
        ("whole_total", &["'5'", "2"], "ok 12"),
        ("whole_total", &[], "error missing argument #1"),
        ("whole_total", &["1", "1.5"], ""),
        ("whole_total", &["1", "2^63"], "error "),
        ("whole_total", &["1", "false"], "error invalid argument #2"),
    ];
    let mut rt = rt();
    install_module::<raws::Module>(&mut rt, Some("raws")).unwrap();
    for (name, args, want) in cases {
        let n = args.len();
        let params = (1..=n).map(|k| format!("p{k}")).collect::<Vec<_>>().join(", ");
        let args = args.join(", ");
        let good = vec!["1"; n].join(", ");
        let comma = if n == 0 { "" } else { ", " };
        let src = format!(
            r#"
            local f = raws.{name}
            local function show(ok, v) return (ok and 'ok ' or 'error ') .. tostring(v) end
            local function site({params}) local r = f({params}) return r end local function cold({params}) return f({params}) end
            for i = 1, 3000 do pcall(site{comma}{good}) end
            local once = show(pcall(cold{comma}{args}))
            for i = 1, 3000 do
                local often = show(pcall(site{comma}{args}))
                if often ~= once then error(often .. ' is not ' .. once) end
            end
            return once
            "#
        );
        let chunk = rt.load(src.as_bytes(), "=raws").unwrap_or_else(|e| panic!("{}", e.message()));
        let got = rt.run_main(chunk, &[]).unwrap_or_else(|e| panic!("{name}({args}): {}", e.message()));
        let got = text(&got[0]).replace("raws:4: ", "");
        assert!(got.starts_with(want), "{name}({args}): {got}");
    }
}

#[test]
fn type_and_typeof_are_the_same_in_a_hot_loop() {
    let src = r#"
        local function kind(v) local r = type(v) return r end
        local function named(v) local r = typeof(v) return r end
        local c = demo.Counter.new()
        local proxy = newproxy(true)
        getmetatable(proxy).__type = 'Ignored'
        local cases = {
            {nil, 'nil', 'nil'}, {true, 'boolean', 'boolean'}, {1, 'number', 'number'},
            {'x', 'string', 'string'}, {{}, 'table', 'table'}, {print, 'function', 'function'},
            {c, 'userdata', 'Counter'}, {proxy, 'userdata', 'userdata'},
            {setmetatable({}, {__type = 'Point'}), 'table', 'table'},
        }
        for i = 1, 3000 do
            for k = 1, #cases do
                local case = cases[k]
                assert(kind(case[1]) == case[2], case[2])
                assert(named(case[1]) == case[3], case[3])
            end
        end
        local function message(ok, e) assert(not ok) return (string.gsub(e, '^.-:%d+: ', '')) end
        assert(message(pcall(function() local r = type() return r end)) == message(pcall(function() return type() end)))
        assert(message(pcall(function() local r = typeof() return r end)) == message(pcall(function() return typeof() end)))
        return true
    "#;
    passes(&mut setup(), src);
}
