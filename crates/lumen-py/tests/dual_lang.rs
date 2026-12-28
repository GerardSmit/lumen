//! One module, declared once with `lumen_bind`, bound into both the JS engine and Python.

use lumen_js::embed::Value;
use lumen_js::Engine;
use lumen_py::vm::Interp;

#[lumen_bind::module(name = "demo")]
pub mod demo {
    use lumen_bind::{NativeError, NativeResult};

    #[record]
    pub struct Extent {
        min_x: f32,
        max_x: f64,
    }

    #[op]
    pub fn stretch(p: Extent) -> Extent {
        Extent { min_x: p.min_x, max_x: p.max_x * 2.0 }
    }

    /// Clamps `x` into `[lo, hi]`.
    #[op]
    pub fn clamp(
        #[kw] x: f64,
        #[kw]
        #[default(0.0)]
        lo: f64,
        #[kw]
        #[default(1.0)]
        hi: f64,
    ) -> NativeResult<f64> {
        if lo > hi {
            return Err(NativeError::value_error("lo must not exceed hi"));
        }
        Ok(x.clamp(lo, hi))
    }

    #[op]
    pub fn hypot2(a: f64, b: f64) -> f64 {
        a * a + b * b
    }

    #[op]
    pub fn repeat_str(s: &str, n: u32) -> String {
        s.repeat(n as usize)
    }

    /// Sums the bytes of any byte buffer, without copying it.
    #[op]
    pub fn byte_sum(data: &[u8]) -> u64 {
        data.iter().map(|&b| b as u64).sum()
    }

    #[op]
    pub fn total(#[varargs] xs: Vec<f64>) -> f64 {
        xs.iter().sum()
    }

    #[constant(name = "VERSION")]
    const VERSION: i32 = 2;

    #[class]
    pub struct Counter {
        n: i64,
        step: i64,
    }

    #[methods]
    impl Counter {
        #[constructor]
        fn new(
            #[default(0)] start: i64,
            #[kwonly]
            #[default(1)]
            step: i64,
        ) -> Counter {
            Counter { n: start, step }
        }

        #[getter]
        fn value(&self) -> i64 {
            self.n
        }

        fn bump(&mut self) -> i64 {
            self.n += self.step;
            self.n
        }

        #[proto(repr)]
        fn repr(&self) -> String {
            format!("Counter({})", self.n)
        }
    }
}

/// Functions of numbers and booleans only: native code calls them without values.
#[lumen_bind::module(name = "words")]
pub mod words {
    use lumen_bind::{NativeError, NativeResult};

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

    #[op]
    pub fn both(x: f64, #[kwonly] y: f64) -> f64 {
        x + y
    }
}

#[test]
fn python_native_code_calls_them_as_the_interpreter_does() {
    let mut it = Interp::new();
    assert!(lumen_py::bind::module_object::<words::Module>(&mut it).is_ok());
    let src = r#"
import words, sys

def text(f, *args):
    try:
        return repr(f(*args))
    except Exception as e:
        tb = e.__traceback__
        while tb.tb_next:
            tb = tb.tb_next
        return f"{type(e).__name__}: {e} {tb.tb_frame.f_code.co_name in ('scale', 'pack', 'half', 'note', 'both')}"

def scale(x, n, up, times=100000):
    for i in range(times):
        r = words.scale(x, n, up)
    return r
def pack(a, b, times=100000):
    f = words.pack
    for i in range(times):
        r = f(a, b)
    return r
def half(x, times=100000):
    for i in range(times):
        r = words.half(x)
    return r
def note(x, times=100000):
    for i in range(times):
        words.note(x)
        r = words.note(x)
    return r
def both(x, y, times=100000):
    for i in range(times):
        r = words.both(x, y)
    return r

scale(2.5, 3, True); pack(1, 2); half(3); note(1)
out = []
for f, *args in [
    (scale, 2.5, 3, True), (scale, -2.5, -3, False), (scale, 1, 0, True), (scale, "x", 3, True),
    (scale, 1, 2**31, True), (scale, 1, 1.5, True), (scale, True, True, 1), (scale, None, 1, True),
    (pack, 2**20, 7), (pack, 2**31, 7), (pack, 2**32 - 1, 2**32 - 1), (pack, -1, 7),
    (half, 0.1), (half, float('nan')), (note, 5), (note, 2**40), (both, 1.0, 2.0),
]:
    hot, cold = text(f, *args), text(f, *args, 1)
    assert hot == cold, (hot, cold)
    out.append(hot)
assert out[0] == "9" and out[2] == "ValueError: scale by nothing True", out
assert out[9] == str(2**63 + 7) and out[10] == str(2**64 - 1), out
assert out[14] == "None" and out[16].startswith("TypeError"), out

# Code and the host have the same objects for names.
name = "scale"
assert any(k is name for k in vars(words))
made = "".join(["sca", "le"])
assert made is not name and sys.intern(made) is name

# A tool sees every call.
seen = []
sys.setprofile(lambda frame, event, arg: seen.append(event) if arg is words.scale else None)
scale(2.5, 3, True, 1000)
sys.setprofile(None)
assert seen.count("c_call") == 1000 and seen.count("c_return") == 1000, len(seen)
"#;
    assert_eq!(it.run_source(src, "<words>"), 0);
}

fn js_true(e: &mut Engine, src: &str) {
    let v = e.eval_value(src).unwrap().ok().unwrap();
    assert!(matches!(v, Value::Bool(true)), "{src}");
}

#[test]
fn js_side() {
    let mut e = Engine::new();
    assert!(e.define_module::<demo::Module>().is_ok());
    js_true(
        &mut e,
        r#"
demo.stretch({maxX: 3, minX: 1}).maxX === 6
"#,
    );
    js_true(&mut e, "demo.clamp(5, 0, 2) === 2");
    js_true(&mut e, "demo.clamp(-1) === 0");
    js_true(
        &mut e,
        "demo.clamp.length === 1 && demo.hypot2.length === 2",
    );
    js_true(
        &mut e,
        "try { demo.clamp(1, 3, 2); false } catch (err) { err instanceof RangeError && err.message === 'lo must not exceed hi' }",
    );
    js_true(&mut e, "demo.hypot2(3, 4) === 25");
    js_true(&mut e, "demo.repeat_str('ab', 3) === 'ababab'");
    js_true(&mut e, "demo.byte_sum(new Uint8Array([1, 2, 250])) === 253");
    js_true(&mut e, "demo.total(1, 2, 3.5) === 6.5");
    js_true(&mut e, "demo.VERSION === 2");
    js_true(
        &mut e,
        "const c = new demo.Counter(5); c.bump(); c.bump() === 7 && c.value === 7",
    );
}

#[test]
fn python_side() {
    let mut it = Interp::new();
    assert!(lumen_py::bind::module_object::<demo::Module>(&mut it).is_ok());
    let src = r#"
import demo
from demo import clamp
assert demo.stretch({'max_x': 3, 'min_x': 1}) == {'min_x': 1, 'max_x': 6}
assert clamp(5, 0, 2) == 2
assert clamp(-1) == 0
assert clamp(0.5, hi=0.25) == 0.25
try:
    clamp(1, 3, 2)
except ValueError as e:
    assert str(e) == "lo must not exceed hi"
else:
    raise AssertionError
try:
    clamp()
except TypeError as e:
    assert str(e) == "clamp() missing required argument 'x' (pos 1)", e
try:
    clamp(1, lo=0, bogus=1)
except TypeError as e:
    assert str(e) == "'bogus' is an invalid keyword argument for clamp()", e
assert clamp.__text_signature__ == "($module, /, x, lo=0.0, hi=1.0)", clamp.__text_signature__
assert demo.hypot2.__text_signature__ == "($module, a, b, /)", demo.hypot2.__text_signature__
assert demo.hypot2(3, 4) == 25
assert demo.repeat_str("ab", 3) == "ababab"
try:
    demo.hypot2(3)
except TypeError as e:
    assert str(e) == "hypot2 expected 2 arguments, got 1", e
assert demo.byte_sum(b"\x01\x02\xfa") == 253
assert demo.byte_sum(bytearray(b"\x01\x02")) == 3
assert demo.total(1, 2, 3.5) == 6.5
assert demo.VERSION == 2
c = demo.Counter(5)
c.bump()
assert c.bump() == 7 and c.value == 7, c.value
assert repr(c) == "Counter(7)", repr(c)
assert demo.Counter(step=3).bump() == 3
assert type(c).__name__ == "Counter" and type(c).__module__ == "demo", type(c).__module__
"#;
    assert_eq!(it.run_source(src, "<dual>"), 0);
}

#[lumen_bind::module(name = "leaf")]
pub mod leaf {
    use lumen_bind::{NativeError, NativeResult};

    #[op]
    pub fn measure(s: &str) -> u32 {
        s.len() as u32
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
    pub fn number(x: f64) -> f64 {
        x
    }

    #[op]
    pub fn whole(n: i64) -> i64 {
        n
    }
}

fn run_with_leaf(src: &str) {
    let mut it = Interp::new();
    assert!(lumen_py::bind::module_object::<leaf::Module>(&mut it).is_ok());
    assert_eq!(it.run_source(src, "<leaf>"), 0);
}

#[test]
fn python_leaf_calls_do_what_any_call_does() {
    run_with_leaf(
        r#"
import leaf

def show(f, *args):
    try:
        return "ok " + repr(f(*args))
    except Exception as e:
        return f"{type(e).__name__}: {e}"

def short(f, x):
    r = f(x)
    return r

def dropped(f, x):
    f(x)
    return "done"

def cold(f, x):
    a = (x,)
    return f(*a)

for f, good, x, want in [
    (leaf.measure, "a", "abc", "ok 3"),
    (leaf.measure, "a", 5, "TypeError"),
    (leaf.measure, "a", None, "TypeError"),
    (leaf.shout, "a", "abc", "ok 'ABC'"),
    (leaf.shout, "a", b"abc", "TypeError"),
    (leaf.parse, "1", "2.5", "ok 2.5"),
    (leaf.parse, "1", "zz", "ValueError: not a number: zz"),
    (leaf.number, 1.0, "x", "TypeError"),
    (leaf.whole, 1, 2**70, "OverflowError"),
]:
    for i in range(3000):
        short(f, good)
        dropped(f, good)
    once = show(cold, f, x)
    assert once.startswith(want), (once, want)
    for i in range(3000):
        often = show(short, f, x)
        assert often == once, (often, once)
        thrown = show(dropped, f, x)
        assert thrown == ("ok 'done'" if once.startswith("ok") else once), (thrown, once)
"#,
    );
}

#[test]
fn a_python_conversion_that_runs_code_works_in_a_hot_loop() {
    run_with_leaf(
        r#"
import leaf

class Index:
    def __index__(self):
        return 7

class Float:
    def __float__(self):
        return 2.5

class Boom(Exception):
    pass

class Failing:
    def __init__(self, error):
        self.error = error
    def __index__(self):
        raise self.error
    def __float__(self):
        raise self.error

def number(x):
    r = leaf.number(x)
    return r

def whole(x):
    r = leaf.whole(x)
    return r

for i in range(3000):
    number(1.0), whole(1)
for i in range(3000):
    assert number(Float()) == 2.5
    assert number(Index()) == 7.0
    assert whole(Index()) == 7
    assert number(1.5) == 1.5
for f in (number, whole):
    error = Boom("x")
    failing = Failing(error)
    for i in range(3000):
        try:
            f(failing)
        except Boom as e:
            assert e is error
        else:
            raise AssertionError("no error")
"#,
    );
}

#[test]
fn the_traceback_of_a_leaf_native_names_the_line_of_the_call() {
    run_with_leaf(
        r#"
import leaf

def site(x):
    a = 1
    r = leaf.parse(x)
    return r

def line_of(x):
    try:
        site(x)
    except ValueError as e:
        tb = e.__traceback__
        while tb.tb_next:
            tb = tb.tb_next
        return tb.tb_frame.f_code.co_name, tb.tb_lineno - tb.tb_frame.f_code.co_firstlineno
    raise AssertionError("no error")

assert line_of("zz") == ("site", 2), line_of("zz")
for i in range(3000):
    site("1")
for i in range(3000):
    assert line_of("zz") == ("site", 2), line_of("zz")
"#,
    );
}

#[lumen_bind::module(name = "raws")]
pub mod raws {
    use lumen_bind::Rest;

    #[op]
    pub fn scaled(a: f64, #[default(2.0)] b: f64) -> f64 {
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
fn python_defaults_options_and_variadics_are_the_same_in_native_code() {
    let mut it = Interp::new();
    assert!(lumen_py::bind::module_object::<raws::Module>(&mut it).is_ok());
    let src = r#"
import raws

def show(f, args):
    try:
        return "ok " + repr(f(*args))
    except Exception as e:
        return f"{type(e).__name__}: {e}"

def check(name, args, want):
    ps = ", ".join(f"p{i}" for i in range(len(args)))
    ns = {"raws": raws}
    exec(f"def site({ps}):\n    r = raws.{name}({ps})\n    return r\n", ns)
    site = ns["site"]
    good = (1,) * len(args)
    for i in range(3000):
        show(site, good)
    once = show(getattr(raws, name), args)
    assert once.startswith(want), (name, args, once)
    for i in range(3000):
        often = show(site, args)
        assert often == once, (name, args, often, once)

check("scaled", (3,), "ok 6.0")
check("scaled", (3, 4), "ok 12.0")
check("scaled", (1.5, 2.5), "ok 3.75")
check("scaled", (), "TypeError")
check("scaled", (1, 2, 3), "TypeError")
check("scaled", ("3",), "TypeError")
check("scaled", (1, None), "TypeError")
check("offset", (1,), "ok 1.5")
check("offset", (1, 2), "ok 3.0")
check("offset", (1, None), "ok 1.5")
check("offset", (1, 2, 3), "TypeError")
check("offset", (1, 2**31), "OverflowError")
check("offset", (1, 1.5), "TypeError")
check("offset", (1, "7"), "TypeError")
check("total", (), "ok 0.0")
check("total", (1,), "ok 1.0")
check("total", (1, 2.5, 3), "ok 12.0")
check("total", (1,) * 10, "ok 1023.0")
check("total", (1, "2"), "TypeError")
check("total", (1, 2, None), "TypeError")
check("whole_total", (5,), "ok 5")
check("whole_total", (1, 2, 3), "ok 11")
check("whole_total", (1,) * 10, "ok 1023")
check("whole_total", (), "TypeError")
check("whole_total", (1, 1.5), "TypeError")
check("whole_total", (1, 2**63), "OverflowError")
check("whole_total", (1, "2"), "TypeError")
"#;
    assert_eq!(it.run_source(src, "<raws>"), 0);
}
