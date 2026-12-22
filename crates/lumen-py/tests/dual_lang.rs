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
