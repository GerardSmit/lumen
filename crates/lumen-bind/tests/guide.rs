//! The examples of `docs/bind.md`. The guide quotes this file verbatim (`tests/docs_sync.rs`
//! checks it), so every declaration and script shown there is compiled and run here against the
//! JS, Python and Luau hosts.

use lumen_js::embed::{js_name, Ctx, JsHost, OpError, SyncFn, Value};
use lumen_js::{Completion, Engine};
use lumen_bind::{BigInt, Callback, Data, FnItem, Index, Methods, NativeError, NativeResult, ParamKind, State};
use lumen_luau::bind::{install_module, Multi};
use lumen_luau::{LResult, LuauCtx, Runtime};
use lumen_py::bind::args::py_name;
use lumen_py::Interp;

fn new_js() -> Engine {
    let mut engine = Engine::new();
    run_js(
        &mut engine,
        "globalThis.assert = (ok, msg) => { if (!ok) throw new Error(msg || 'assertion failed'); };",
    );
    engine
}

fn run_js(engine: &mut Engine, script: &str) {
    match engine.eval(script, false).expect("the script parses") {
        Completion::Value(_) => {}
        Completion::Throw { name, message } => panic!("{name}: {message}"),
    }
}

fn run_py(it: &mut Interp, script: &str) {
    assert_eq!(it.run_source(script, "<guide>"), 0);
}

fn run_luau(rt: &mut Runtime, script: &str) {
    let chunk = rt
        .load(script.as_bytes(), "=guide")
        .unwrap_or_else(|e| panic!("{}", e.message()));
    rt.run_main(chunk, &[])
        .unwrap_or_else(|e| panic!("{}", e.message()));
}

// ---- quick start --------------------------------------------------------------------------------

#[lumen_bind::module(name = "geometry")]
pub mod geometry {
    use super::*;

    /// Clamps `x` into `[lo, hi]`.
    #[op]
    pub fn clamp(
        x: f64,
        #[kw] #[default(0.0)] lo: f64,
        #[kwonly] #[default(1.0)] hi: f64,
    ) -> NativeResult<f64> {
        if lo > hi {
            return Err(NativeError::value_error("lo must not exceed hi"));
        }
        Ok(x.clamp(lo, hi))
    }
}

#[test]
fn quick_start_js() {
    let mut engine = new_js();
    assert!(engine.define_module::<geometry::Module>().is_ok());
    run_js(
        &mut engine,
        r#"
assert(geometry.clamp(5, 0, 3) === 3);
assert(geometry.clamp(5) === 1);
assert(geometry.clamp.length === 1);
try {
    geometry.clamp(1, 3, 2);
    assert(false);
} catch (e) {
    assert(e instanceof RangeError && e.message === "lo must not exceed hi");
}
"#,
    );
}

#[test]
fn quick_start_python() {
    let mut it = Interp::new();
    assert!(lumen_py::bind::module_object::<geometry::Module>(&mut it).is_ok());
    run_py(
        &mut it,
        r#"
import geometry
assert geometry.clamp(5, 0, hi=3) == 3
assert geometry.clamp(5) == 1.0
assert geometry.clamp.__text_signature__ == "($module, x, /, lo=0.0, *, hi=1.0)"
try:
    geometry.clamp(1, 3, hi=2)
except ValueError as e:
    assert str(e) == "lo must not exceed hi"
else:
    raise AssertionError
"#,
    );
}

#[test]
fn quick_start_luau() {
    let mut rt = Runtime::new();
    install_module::<geometry::Module>(&mut rt, Some("geometry")).unwrap();
    run_luau(
        &mut rt,
        r#"
assert(geometry.clamp(5, 0, 3) == 3)
assert(geometry.clamp(5) == 1)
local ok, err = pcall(function() return geometry.clamp(1, 3, 2) end)
assert(not ok and tostring(err) == "lo must not exceed hi")
"#,
    );
}

#[test]
fn one_declaration_three_hosts_one_thread() {
    let mut engine = new_js();
    let mut it = Interp::new();
    let mut rt = Runtime::new();
    assert!(engine.define_module::<geometry::Module>().is_ok());
    assert!(lumen_py::bind::module_object::<geometry::Module>(&mut it).is_ok());
    install_module::<geometry::Module>(&mut rt, Some("geometry")).unwrap();
    run_js(&mut engine, "assert(geometry.clamp(-1) === 0);");
    run_py(&mut it, "import geometry\nassert geometry.clamp(-1) == 0\n");
    run_luau(&mut rt, "assert(geometry.clamp(-1) == 0)");
}

// ---- parameters and results -----------------------------------------------------------------------

#[lumen_bind::module(name = "params")]
pub mod params {
    use super::*;

    #[op]
    pub fn hypot(x: f64, y: f64) -> f64 {
        x.hypot(y)
    }

    #[op]
    pub fn greet(name: &str, greeting: Option<String>) -> String {
        format!("{}, {name}!", greeting.as_deref().unwrap_or("Hello"))
    }

    #[op]
    pub fn total(#[varargs] xs: Vec<f64>) -> f64 {
        xs.iter().sum()
    }

    #[op]
    pub fn nth(items: Vec<f64>, at: Index) -> Option<f64> {
        let i = at.resolve(items.len());
        (0..items.len() as i64).contains(&i).then(|| items[i as usize])
    }

    #[op]
    pub fn position(items: Vec<f64>, x: f64) -> Option<Index> {
        items.iter().position(|&y| y == x).map(|i| Index(i as i64))
    }

    #[op]
    pub fn byte_sum(data: &[u8]) -> u64 {
        data.iter().map(|&b| u64::from(b)).sum()
    }

    #[op]
    pub fn fill(buf: &mut [u8], value: u8) -> usize {
        buf.fill(value);
        buf.len()
    }

    #[op]
    pub fn divmod(a: i64, b: i64) -> NativeResult<(i64, i64)> {
        if b == 0 {
            return Err(NativeError::zero_division("division by zero"));
        }
        Ok((a.div_euclid(b), a.rem_euclid(b)))
    }
}

#[test]
fn parameters_js() {
    let mut engine = new_js();
    assert!(engine.define_module::<params::Module>().is_ok());
    run_js(
        &mut engine,
        r#"
assert(params.hypot(3, 4) === 5);
assert(params.hypot.length === 2);
assert(params.greet("lumen") === "Hello, lumen!");
assert(params.greet("lumen", "Hi") === "Hi, lumen!");
assert(params.greet.length === 1);
assert(params.total(1, 2, 3.5) === 6.5);
assert(params.total.length === 0);
assert(params.nth([10, 20, 30], 0) === 10);
assert(params.nth([10, 20, 30], -1) === 30);
assert(params.nth([10, 20, 30], 3) === undefined);
assert(params.position([10, 20, 30], 20) === 1);
assert(params.byte_sum(new Uint8Array([1, 2, 3])) === 6);
const buf = new Uint8Array(3);
assert(params.fill(buf, 7) === 3 && buf[2] === 7);
assert(params.divmod(7, 2).join() === "3,1");
try { params.divmod(1, 0); assert(false); } catch (e) { assert(e instanceof RangeError); }
try { params.hypot("a", 1); assert(false); } catch (e) {
    assert(e instanceof TypeError && e.message === "hypot: argument 1 (x) must be a number");
}
try { params.hypot(1); assert(false); } catch (e) {
    assert(e.message === "hypot: argument 2 (y) is required");
}
"#,
    );
}

#[test]
fn parameters_python() {
    let mut it = Interp::new();
    assert!(lumen_py::bind::module_object::<params::Module>(&mut it).is_ok());
    run_py(
        &mut it,
        r#"
import params
assert params.hypot(3, 4) == 5.0
assert params.hypot.__text_signature__ == "($module, x, y, /)"
assert params.greet("lumen") == "Hello, lumen!"
assert params.greet("lumen", "Hi") == "Hi, lumen!"
assert params.total(1, 2, 3.5) == 6.5
assert params.total.__text_signature__ == "($module, *xs)"
assert params.nth([10, 20, 30], 0) == 10.0
assert params.nth([10, 20, 30], -1) == 30.0
assert params.nth([10, 20, 30], 3) is None
assert params.position([10, 20, 30], 20) == 1
assert params.byte_sum(b"\x01\x02\x03") == 6
buf = bytearray(3)
assert params.fill(buf, 7) == 3 and buf == bytearray(b"\x07\x07\x07")
assert params.divmod(7, 2) == (3, 1)
try:
    params.divmod(1, 0)
except ZeroDivisionError:
    pass
else:
    raise AssertionError
try:
    params.hypot("a", 1)
except TypeError as e:
    assert str(e) == "must be real number, not str"
try:
    params.hypot(1)
except TypeError as e:
    assert str(e) == "hypot expected 2 arguments, got 1"
"#,
    );
}

#[test]
fn parameters_luau() {
    let mut rt = Runtime::new();
    install_module::<params::Module>(&mut rt, Some("params")).unwrap();
    run_luau(
        &mut rt,
        r#"
assert(params.hypot(3, 4) == 5)
assert(params.greet("lumen") == "Hello, lumen!")
assert(params.greet("lumen", "Hi") == "Hi, lumen!")
assert(params.greet("lumen", nil) == "Hello, lumen!")
assert(params.total(1, 2, 3.5) == 6.5)
assert(params.nth({10, 20, 30}, 1) == 10)
assert(params.nth({10, 20, 30}, -1) == 30)
assert(params.nth({10, 20, 30}, 0) == nil)
assert(params.nth({10, 20, 30}, 4) == nil)
assert(params.position({10, 20, 30}, 20) == 2)
assert(params.byte_sum("\1\2\3") == 6)
local buf = buffer.create(3)
assert(params.fill(buf, 7) == 3 and buffer.readu8(buf, 2) == 7)
local q, r = params.divmod(7, 2)
assert(q == 3 and r == 1)
local ok, err = pcall(params.divmod, 1, 0)
assert(not ok and tostring(err) == "division by zero" and err.kind == "zero_division")
local ok2, err2 = pcall(params.hypot, "a", 1)
assert(err2 == "invalid argument #1 to 'hypot' (number expected, got string)")
local ok3, err3 = pcall(params.hypot, 1)
assert(err3 == "missing argument #2 to 'hypot' (number expected)")
assert(params.hypot(3, 4, "extra arguments are ignored") == 5)
local bytes = buffer.create(3)
buffer.writeu8(bytes, 0, 5)
assert(params.byte_sum(bytes) == 5)
local ok4, err4 = pcall(params.byte_sum, {})
assert(not ok4 and err4 == "invalid argument #1 to 'byte_sum' (string or buffer expected, got table)")
local ok5, err5 = pcall(params.fill, "abc", 7)
assert(not ok5 and err5 == "invalid argument #1 to 'fill' (buffer expected, got string)")
"#,
    );
}

// ---- errors -------------------------------------------------------------------------------------

#[lumen_bind::module(name = "errors")]
pub mod errors {
    use super::*;

    #[op]
    pub fn fail(kind: &str) -> NativeResult<()> {
        Err(match kind {
            "type" => NativeError::type_error("bad type"),
            "value" => NativeError::value_error("bad value"),
            "overflow" => NativeError::overflow("too big"),
            "index" => NativeError::index_error("bad index"),
            "key" => NativeError::key_error("bad key"),
            "zero" => NativeError::zero_division("bad divisor"),
            "runtime" => NativeError::runtime("bad state"),
            "buffer" => NativeError::buffer_error("bad buffer"),
            "memory" => NativeError::memory("no memory"),
            "unsupported" => NativeError::not_implemented("not here"),
            "os" => NativeError::os(2, "no such file"),
            "named" => NativeError::named("SyntaxError", "bad syntax"),
            _ => NativeError::runtime("unknown kind"),
        })
    }

    #[op]
    pub fn with_code() -> NativeResult<()> {
        Err(NativeError::value_error("out of range").with_code("ERR_OUT_OF_RANGE"))
    }

    #[op]
    pub fn parse(text: &str) -> Result<i32, String> {
        text.trim().parse::<i32>().map_err(|e| format!("cannot parse {text:?}: {e}"))
    }

    #[op]
    pub fn missing() -> Result<(), std::io::Error> {
        Err(std::io::Error::new(std::io::ErrorKind::NotFound, "gone"))
    }
}

#[test]
fn errors_js() {
    let mut engine = new_js();
    assert!(engine.define_module::<errors::Module>().is_ok());
    run_js(
        &mut engine,
        r#"
const seen = {};
for (const kind of ["type", "value", "overflow", "index", "key", "zero", "runtime",
                    "buffer", "memory", "unsupported", "os", "named"]) {
    try { errors.fail(kind); } catch (e) { seen[kind] = e.name; }
}
assert(JSON.stringify(seen) === JSON.stringify({
    type: "TypeError", value: "RangeError", overflow: "RangeError", index: "RangeError",
    key: "Error", zero: "RangeError", runtime: "Error", buffer: "TypeError",
    memory: "RangeError", unsupported: "Error", os: "Error", named: "SyntaxError",
}));
try { errors.with_code(); } catch (e) { assert(e.code === "ERR_OUT_OF_RANGE"); }
try { errors.parse("x"); } catch (e) { assert(e.name === "Error" && e.message.startsWith("cannot parse")); }
"#,
    );
}

#[test]
fn errors_python() {
    let mut it = Interp::new();
    assert!(lumen_py::bind::module_object::<errors::Module>(&mut it).is_ok());
    run_py(
        &mut it,
        r#"
import errors
seen = {}
for kind in ["type", "value", "overflow", "index", "key", "zero", "runtime",
             "buffer", "memory", "unsupported", "os", "named"]:
    try:
        errors.fail(kind)
    except BaseException as e:
        seen[kind] = type(e).__name__
assert seen == {
    "type": "TypeError", "value": "ValueError", "overflow": "OverflowError",
    "index": "IndexError", "key": "KeyError", "zero": "ZeroDivisionError",
    "runtime": "RuntimeError", "buffer": "BufferError", "memory": "MemoryError",
    "unsupported": "NotImplementedError", "os": "FileNotFoundError", "named": "RuntimeError",
}, seen
try:
    errors.fail("os")
except OSError as e:
    assert e.errno == 2
try:
    errors.parse("x")
except RuntimeError as e:
    assert str(e).startswith("cannot parse")
try:
    errors.with_code()
except ValueError as e:
    assert e.code == "ERR_OUT_OF_RANGE"
try:
    errors.missing()
except FileNotFoundError as e:
    assert e.errno == 2 and e.code == "ENOENT"
else:
    raise AssertionError
"#,
    );
}

#[test]
fn errors_luau() {
    let mut rt = Runtime::new();
    install_module::<errors::Module>(&mut rt, Some("errors")).unwrap();
    run_luau(
        &mut rt,
        r#"
for _, kind in {"type", "value", "key", "os", "named"} do
    local ok, err = pcall(errors.fail, kind)
    assert(not ok and type(err) == "table" and err.kind == (kind == "named" and "SyntaxError" or kind))
end
local _, err = pcall(errors.fail, "value")
assert(tostring(err) == "bad value" and err.message == "bad value")
local _, os_err = pcall(errors.fail, "os")
assert(os_err.errno == 2 and tostring(os_err) == "no such file")
local _, coded = pcall(errors.with_code)
assert(coded.code == "ERR_OUT_OF_RANGE" and coded.kind == "value")
local _, missing = pcall(errors.missing)
assert(missing.kind == "os" and missing.code == "ENOENT")
local _, from_luau = pcall(function() errors.fail("value") end)
assert(tostring(from_luau) == "bad value")
"#,
    );
}

// ---- classes ------------------------------------------------------------------------------------

#[lumen_bind::module(name = "shapes")]
pub mod shapes {
    use super::*;

    #[constant(name = "UNIT")]
    const UNIT: f64 = 1.0;

    #[class]
    pub struct Point {
        x: f64,
        y: f64,
    }

    #[methods]
    impl Point {
        #[constructor]
        fn new(x: f64, #[default(0.0)] y: f64) -> Point {
            Point { x, y }
        }

        #[getter]
        fn x(&self) -> f64 {
            self.x
        }

        #[setter(name = "x")]
        fn set_x(&mut self, x: f64) {
            self.x = x;
        }

        fn scale(&mut self, k: f64) {
            self.x *= k;
            self.y *= k;
        }

        fn dist_to(&self, other: &Point) -> f64 {
            (self.x - other.x).hypot(self.y - other.y)
        }

        fn origin() -> Point {
            Point { x: 0.0, y: 0.0 }
        }

        #[proto(repr)]
        fn repr(&self) -> String {
            format!("Point({}, {})", self.x, self.y)
        }

        #[proto(add)]
        fn add(&self, other: &Point) -> Point {
            Point { x: self.x + other.x, y: self.y + other.y }
        }

        #[proto(eq)]
        fn eq(&self, other: &Point) -> bool {
            self.x == other.x && self.y == other.y
        }

        #[proto(len)]
        fn len(&self) -> usize {
            2
        }

        #[proto(getitem)]
        fn getitem(&self, at: Index) -> NativeResult<f64> {
            match at.resolve(2) {
                0 => Ok(self.x),
                1 => Ok(self.y),
                _ => Err(NativeError::index_error("Point index out of range")),
            }
        }
    }
}

#[test]
fn classes_js() {
    let mut engine = new_js();
    assert!(engine.define_module::<shapes::Module>().is_ok());
    run_js(
        &mut engine,
        r#"
const p = new shapes.Point(3, 4);
assert(p.x === 3);
p.x = 6;
p.scale(2);
assert(p.x === 12 && p[1] === 8 && p.length === 2);
assert(new shapes.Point(1).distTo(new shapes.Point(4, 4)) === 5);
assert(shapes.Point.origin().x === 0);
assert(shapes.UNIT === 1);
assert(shapes.Point.length === 1);
assert(Object.getOwnPropertyNames(shapes.Point.prototype).join() === "constructor,scale,distTo,toString,add,eq,x,length");
assert(String(p) === "Point(12, 8)" && p.add(p).eq(new shapes.Point(24, 16)));
try { shapes.Point(1); assert(false); } catch (e) { assert(e instanceof TypeError); }
try { shapes.Point.prototype.scale.call({}, 2); assert(false); } catch (e) {
    assert(e.message === "Point.scale: illegal invocation (receiver is not a Point)");
}
"#,
    );
}

#[test]
fn classes_python() {
    let mut it = Interp::new();
    assert!(lumen_py::bind::module_object::<shapes::Module>(&mut it).is_ok());
    run_py(
        &mut it,
        r#"
from shapes import Point, UNIT
p = Point(3, 4)
assert p.x == 3.0
p.x = 6
p.scale(2)
assert p.x == 12.0 and p[1] == 8.0 and len(p) == 2
assert Point(1).dist_to(Point(4, 4)) == 5.0
assert Point.origin().x == 0.0
assert UNIT == 1.0
assert repr(p) == "Point(12, 8)"
assert p + p == Point(24, 16)
assert Point.__text_signature__ == "(x, y=0.0, /)"
assert Point.scale.__text_signature__ == "($self, k, /)"
assert Point.__module__ == "shapes" and Point.__qualname__ == "Point"
try:
    p[2]
except IndexError as e:
    assert str(e) == "Point index out of range"
try:
    Point.scale({}, 2)
except TypeError as e:
    assert str(e) == "descriptor 'scale' for 'shapes.Point' objects doesn't apply to a 'dict' object"
"#,
    );
}

#[test]
fn classes_luau() {
    let mut rt = Runtime::new();
    install_module::<shapes::Module>(&mut rt, Some("shapes")).unwrap();
    run_luau(
        &mut rt,
        r#"
local Point = shapes.Point
local p = Point.new(3, 4)
assert(p.x == 3)
p.x = 6
p:scale(2)
assert(p.x == 12 and p[2] == 8 and #p == 2)
assert(Point.new(1):dist_to(Point.new(4, 4)) == 5)
assert(Point.origin().x == 0)
assert(shapes.UNIT == 1)
assert(tostring(p) == "Point(12, 8)")
assert(tostring(p + p) == "Point(24, 16)")
assert(p == Point.new(12, 8))
assert(typeof(p) == "Point" and type(p) == "userdata")
local ok, err = pcall(function() return p[3] end)
assert(not ok and tostring(err) == "Point index out of range" and err.kind == "index")
local ok2, err2 = pcall(function() return Point.scale({}, 2) end)
assert(string.find(err2, "invalid argument #1 to 'scale' (Point expected, got table)", 1, true))
"#,
    );
}

// ---- operators ----------------------------------------------------------------------------------

#[lumen_bind::module(name = "units")]
pub mod units {
    use super::*;

    #[class]
    pub struct Meters(f64);

    #[methods]
    impl Meters {
        #[constructor]
        fn new(value: f64) -> Meters {
            Meters(value)
        }

        #[getter]
        fn value(&self) -> f64 {
            self.0
        }

        #[proto(add)]
        fn add(&self, other: &Meters) -> Meters {
            Meters(self.0 + other.0)
        }

        #[proto(sub)]
        fn sub(&self, other: &Meters) -> Meters {
            Meters(self.0 - other.0)
        }

        #[proto(mul)]
        fn mul(&self, k: f64) -> Meters {
            Meters(self.0 * k)
        }

        #[proto(rmul)]
        fn rmul(&self, k: f64) -> Meters {
            Meters(k * self.0)
        }

        #[proto(neg)]
        fn neg(&self) -> Meters {
            Meters(-self.0)
        }

        #[proto(eq)]
        fn eq(&self, other: &Meters) -> bool {
            self.0 == other.0
        }

        #[proto(lt)]
        fn lt(&self, other: &Meters) -> bool {
            self.0 < other.0
        }

        #[proto(le)]
        fn le(&self, other: &Meters) -> bool {
            self.0 <= other.0
        }

        #[proto(call)]
        fn call(&self, k: f64) -> f64 {
            self.0 * k
        }

        #[proto(float)]
        fn float(&self) -> f64 {
            self.0
        }

        #[proto(repr)]
        fn repr(&self) -> String {
            format!("{} m", self.0)
        }

        #[proto(hash)]
        fn hash(&self) -> i64 {
            self.0 as i64
        }
    }
}

#[test]
fn operators_python() {
    let mut it = Interp::new();
    assert!(lumen_py::bind::module_object::<units::Module>(&mut it).is_ok());
    run_py(
        &mut it,
        r#"
from units import Meters
a, b = Meters(2), Meters(3)
assert (a + b).value == 5.0 and (b - a).value == 1.0
assert (a * 4).value == 8.0 and (4 * a).value == 8.0 and (-a).value == -2.0
assert a == Meters(2) and a != b
assert a < b and a <= b and not b < a and b > a
assert a(10) == 20.0
assert float(a) == 2.0 and repr(a) == "2 m"
assert hash(a) == hash(Meters(2))
"#,
    );
}

#[test]
fn operators_luau() {
    let mut rt = Runtime::new();
    install_module::<units::Module>(&mut rt, Some("units")).unwrap();
    run_luau(
        &mut rt,
        r#"
local a, b = units.Meters.new(2), units.Meters.new(3)
assert((a + b).value == 5 and (b - a).value == 1)
assert((a * 4).value == 8 and (4 * a).value == 8 and (-a).value == -2)
assert(a == units.Meters.new(2) and a ~= b)
assert(a < b and a <= b and not (b < a) and b > a)
assert(a(10) == 20)
assert(tostring(a) == "2 m" and a .. "!" == "2 m!")
assert(a:float() == 2 and a:hash() == units.Meters.new(2):hash())
local ok, err = pcall(function() return a + 1 end)
assert(not ok and string.find(err, "invalid argument #2 to 'add' (Meters expected, got number)", 1, true))
"#,
    );
}

#[test]
fn operators_js() {
    let mut engine = new_js();
    assert!(engine.define_module::<units::Module>().is_ok());
    run_js(
        &mut engine,
        r#"
const a = new units.Meters(2), b = new units.Meters(3);
assert(a.add(b).value === 5 && b.sub(a).value === 1 && a.mul(4).value === 8);
assert(a.eq(new units.Meters(2)) && a.lt(b) && a.neg().value === -2 && a.call(10) === 20);
assert(a < b && a * 4 === 8 && a + 1 === 3);
assert(String(a) === "2 m" && `${a}` === "2 m");
assert(typeof a.hash() === "number");
"#,
    );
}

// ---- opt-outs, names and hints ------------------------------------------------------------------

#[lumen_bind::module(name = "optouts")]
pub mod optouts {
    use super::*;

    #[op(name = "Verbatim")]
    pub fn verbatim() -> &'static str {
        "verbatim"
    }

    #[op(rename(js = "jsName", py = "py_name", luau = "luauName"))]
    pub fn renamed() -> &'static str {
        "renamed"
    }

    #[op(only(js, py))]
    pub fn not_in_luau() -> &'static str {
        "js or py"
    }

    #[op(skip(py))]
    pub fn not_in_python() -> &'static str {
        "js or luau"
    }

    #[op(hint(py(text_signature = "($module, /, a, b=1)")))]
    pub fn hinted(a: f64, #[kw] #[default(1.0)] b: f64) -> f64 {
        a + b
    }

    #[op(hint(py(aliases = "plus, add")))]
    pub fn sum2(a: f64, b: f64) -> f64 {
        a + b
    }
}

#[test]
fn opt_outs_js() {
    let mut engine = new_js();
    assert!(engine.define_module::<optouts::Module>().is_ok());
    run_js(
        &mut engine,
        r#"
assert(optouts.Verbatim() === "verbatim");
assert(optouts.jsName() === "renamed" && optouts.renamed === undefined);
assert(optouts.not_in_luau() === "js or py");
assert(optouts.not_in_python() === "js or luau");
assert(optouts.sum2(1, 2) === 3 && optouts.plus === undefined);
"#,
    );
}

#[test]
fn opt_outs_python() {
    let mut it = Interp::new();
    assert!(lumen_py::bind::module_object::<optouts::Module>(&mut it).is_ok());
    run_py(
        &mut it,
        r#"
import optouts
assert optouts.Verbatim() == "verbatim"
assert optouts.py_name() == "renamed" and not hasattr(optouts, "renamed")
assert optouts.not_in_luau() == "js or py"
assert not hasattr(optouts, "not_in_python")
assert optouts.hinted.__text_signature__ == "($module, /, a, b=1)"
assert optouts.sum2(1, 2) == 3.0 and optouts.plus(1, 2) == 3.0 and optouts.add(1, 2) == 3.0
"#,
    );
}

#[test]
fn opt_outs_luau() {
    let mut rt = Runtime::new();
    install_module::<optouts::Module>(&mut rt, Some("optouts")).unwrap();
    run_luau(
        &mut rt,
        r#"
assert(optouts.Verbatim() == "verbatim")
assert(optouts.luauName() == "renamed" and optouts.renamed == nil)
assert(optouts.not_in_luau == nil)
assert(optouts.not_in_python() == "js or luau")
assert(optouts.plus == nil)
"#,
    );
}

// ---- integer, byte and string conversions -------------------------------------------------------

#[lumen_bind::module(name = "kinds")]
pub mod kinds {
    use super::*;

    #[op]
    pub fn ints(a: i32, b: u32, c: i64, d: u8) -> (i32, u32, i64, u8) {
        (a, b, c, d)
    }

    #[op]
    pub fn big(x: BigInt) -> BigInt {
        x
    }

    #[op]
    pub fn max_i64() -> i64 {
        i64::MAX
    }

    #[op]
    pub fn flag(b: bool) -> bool {
        b
    }

    #[op]
    pub fn joined(a: &str, b: String, c: std::borrow::Cow<str>) -> String {
        format!("{a}{b}{c}")
    }

    #[op]
    pub fn bytes() -> Vec<u8> {
        vec![1, 2, 3]
    }

    #[op(coerce)]
    pub fn coerced(x: f64, s: String, b: bool) -> String {
        format!("{x}|{s}|{b}")
    }
}

#[test]
fn types_js() {
    let mut engine = new_js();
    assert!(engine.define_module::<kinds::Module>().is_ok());
    run_js(
        &mut engine,
        r#"
assert(kinds.ints(2 ** 32 + 5, -1, 2 ** 53 - 1, 300).join() === "5,4294967295,9007199254740991,44");
try { kinds.ints(1, 1, 1.5, 1); assert(false); } catch (e) {
    assert(e instanceof RangeError && e.message === "ints: argument 3 (c) must be a safe integer");
}
assert(typeof kinds.big(5n) === "bigint");
try { kinds.max_i64(); assert(false); } catch (e) { assert(e instanceof RangeError); }
try { kinds.flag(0); assert(false); } catch (e) { assert(e instanceof TypeError); }
try { kinds.joined(1, "b", "c"); assert(false); } catch (e) { assert(e instanceof TypeError); }
assert(kinds.joined("a", "b", "c") === "abc");
const bytes = kinds.bytes();
assert(bytes instanceof Uint8Array && bytes.join() === "1,2,3");
assert(kinds.coerced("4.5", 12, "") === "4.5|12|false");
"#,
    );
}

#[test]
fn types_python() {
    let mut it = Interp::new();
    assert!(lumen_py::bind::module_object::<kinds::Module>(&mut it).is_ok());
    run_py(
        &mut it,
        r#"
import kinds as t
assert t.ints(1, 2, 3, 4) == (1, 2, 3, 4)
for bad in [(2**31, 1, 1, 1), (1, -1, 1, 1), (1, 1, 2**63, 1), (1, 1, 1, 300)]:
    try:
        t.ints(*bad)
    except OverflowError:
        pass
    else:
        raise AssertionError(bad)
try:
    t.ints(1, 1, 1.5, 1)
except TypeError as e:
    assert str(e) == "'float' object cannot be interpreted as an integer"
assert t.big(2**100) == 2**100
assert t.max_i64() == 2**63 - 1
assert t.flag(0) is False and t.flag("x") is True
assert t.bytes() == b"\x01\x02\x03"
"#,
    );
}

#[test]
fn types_luau() {
    let mut rt = Runtime::new();
    install_module::<kinds::Module>(&mut rt, Some("kinds")).unwrap();
    run_luau(
        &mut rt,
        r#"
local a, b, c, d = kinds.ints(-5, 4294967295, 2 ^ 53, 255)
assert(a == -5 and b == 4294967295 and c == 2 ^ 53 and d == 255)
for _, bad in {{2 ^ 31, 1, 1, 1}, {1, -1, 1, 1}, {1, 1, 2 ^ 53 + 2, 1}, {1, 1, 1, 300}} do
    local ok, err = pcall(kinds.ints, unpack(bad))
    assert(not ok and string.find(err, "(number out of range)", 1, true))
end
local ok, err = pcall(kinds.ints, 1, 1, 1.5, 1)
assert(not ok and err == "invalid argument #3 to 'ints' (number has no integer representation)")
assert(kinds.big(5) == 5)
local ok2, err2 = pcall(kinds.max_i64)
assert(not ok2 and err2.kind == "overflow")
assert(kinds.flag(0) == true and kinds.flag(nil) == false)
assert(kinds.joined(1, "b", "c") == "1bc")
assert(kinds.bytes() == "\1\2\3")
"#,
    );
}

// ---- callbacks, host state, async and host-specific natives -------------------------------------

#[derive(Default)]
pub struct Calls(pub u32);

#[lumen_bind::module(name = "extras")]
pub mod extras {
    use super::*;

    /// `f(f(x))` with a script function of any host.
    #[op]
    pub fn call_twice(f: Callback<'_>, x: f64) -> NativeResult<f64> {
        let once = f.call(&[Data::Float(x)])?;
        let twice = f.call(&[once])?;
        twice.as_f64().ok_or_else(|| NativeError::type_error("f must return a number"))
    }

    #[op]
    pub fn count(calls: &mut State<Calls>) -> u32 {
        calls.0 += 1;
        calls.0
    }

    #[op(async)]
    pub fn later(x: f64) -> f64 {
        x * 2.0
    }

    #[op(only(js))]
    pub fn map_sync(ctx: &mut Ctx, f: SyncFn<'_>, x: f64) -> Result<Value, OpError> {
        f.call(ctx, Value::Undefined, &[Value::Num(x)])
    }

    #[op(only(py))]
    pub fn py_call(it: &mut Interp, f: &lumen_py::bind::Value, x: f64) -> lumen_py::bind::R<lumen_py::bind::Value> {
        it.call(f, vec![lumen_py::bind::Value::Float(x)], vec![])
    }

    #[op(only(luau))]
    pub fn pause(rt: &mut LuauCtx, v: f64) -> Multi {
        rt.yield_with(Box::new(|_, resumed| Ok(resumed.to_vec())));
        Multi(vec![lumen_luau::Value::Num(v)])
    }
}

#[test]
fn host_specific_js() {
    let mut engine = new_js();
    engine.ctx().op_state().put(Calls::default());
    assert!(engine.define_module::<extras::Module>().is_ok());
    run_js(
        &mut engine,
        r#"
assert(extras.call_twice(x => x * 3, 2) === 18);
try { extras.call_twice(() => { throw new SyntaxError("boom"); }, 1); assert(false); } catch (e) {
    assert(e instanceof SyntaxError && e.message === "boom");
}
assert(extras.map_sync(x => x + 1, 1) === 2);
assert(extras.count() === 1 && extras.count() === 2);
assert(extras.later(21) instanceof Promise);
assert(extras.py_call === undefined && extras.pause === undefined);
"#,
    );
}

#[test]
fn host_specific_python() {
    let mut it = Interp::new();
    it.put_state(Calls::default());
    assert!(lumen_py::bind::module_object::<extras::Module>(&mut it).is_ok());
    run_py(
        &mut it,
        r#"
import extras
assert extras.call_twice(lambda x: x * 3, 2) == 18.0
def boom(x):
    raise KeyError("boom")
try:
    extras.call_twice(boom, 1)
except KeyError as e:
    assert e.args == ("boom",)
else:
    raise AssertionError
assert extras.py_call(lambda x: x + 1, 1) == 2.0
assert extras.count() == 1 and extras.count() == 2
async def main():
    return await extras.later(21)
co = main()
try:
    co.send(None)
except StopIteration as e:
    assert e.value == 42.0
else:
    raise AssertionError
assert not hasattr(extras, "map_sync") and not hasattr(extras, "pause")
"#,
    );
}

#[test]
fn host_specific_luau() {
    let mut rt = Runtime::new();
    rt.put_state(Calls::default());
    install_module::<extras::Module>(&mut rt, Some("extras")).unwrap();
    run_luau(
        &mut rt,
        r#"
assert(extras.call_twice(function(x) return x * 3 end, 2) == 18)
local ok, err = pcall(extras.call_twice, function() error("boom", 0) end, 1)
assert(not ok and err == "boom")
assert(extras.count() == 1 and extras.count() == 2)
assert(extras.later(21) == 42)
local co = coroutine.create(function()
    local a, b = extras.pause(5)
    return a, b
end)
local ok2, yielded = coroutine.resume(co)
assert(ok2 and yielded == 5)
local ok3, a, b = coroutine.resume(co, "x", "y")
assert(ok3 and a == "x" and b == "y" and coroutine.status(co) == "dead")
assert(extras.map_sync == nil and extras.py_call == nil)
"#,
    );
}

// ---- inheritance and accessors ------------------------------------------------------------------

#[lumen_bind::module(name = "family")]
pub mod family {
    use super::*;

    #[class]
    pub struct Base {
        n: f64,
    }

    #[methods]
    impl Base {
        #[constructor]
        fn new(n: f64) -> Base {
            Base { n }
        }

        fn base_n(&self) -> f64 {
            self.n
        }

        #[getter]
        fn n(&self) -> f64 {
            self.n
        }

        #[setter]
        fn set_n(&mut self, n: f64) {
            self.n = n;
        }
    }

    #[class(extends = Base)]
    pub struct Derived {
        base: Base,
        m: f64,
    }

    #[methods]
    impl Derived {
        #[constructor]
        fn new(n: f64, m: f64) -> Derived {
            Derived { base: Base { n }, m }
        }

        fn derived_m(&self) -> f64 {
            self.m
        }
    }

    #[op]
    pub fn total(b: &Base) -> f64 {
        b.n
    }
}

#[test]
fn inheritance_js() {
    let mut engine = new_js();
    assert!(engine.define_module::<family::Module>().is_ok());
    run_js(
        &mut engine,
        r#"
const d = new family.Derived(1, 2);
assert(d instanceof family.Base && d instanceof family.Derived);
assert(d.baseN() + d.derivedM() === 3);
assert(family.Base.prototype.baseN.call(d) === 1);
d.n = 5;
assert(d.n === 5 && family.total(d) === 5);
"#,
    );
}

#[test]
fn inheritance_python() {
    let mut it = Interp::new();
    assert!(lumen_py::bind::module_object::<family::Module>(&mut it).is_ok());
    run_py(
        &mut it,
        r#"
import family
d = family.Derived(1, 2)
assert isinstance(d, family.Base) and issubclass(family.Derived, family.Base)
assert d.base_n() + d.derived_m() == 3.0
assert family.Base.base_n(d) == 1.0
d.n = 5
assert d.n == 5.0 and family.total(d) == 5.0
"#,
    );
}

#[test]
fn inheritance_luau() {
    let mut rt = Runtime::new();
    install_module::<family::Module>(&mut rt, Some("family")).unwrap();
    run_luau(
        &mut rt,
        r#"
local d = family.Derived.new(1, 2)
assert(typeof(d) == "Derived")
assert(d:base_n() + d:derived_m() == 3)
assert(family.Base.base_n(d) == 1)
d.n = 5
assert(d.n == 5 and family.total(d) == 5)
assert(d.set_n == nil)
local ok, err = pcall(function() d.missing = 1 end)
assert(not ok and string.find(err, "'missing' is not a settable property of Derived", 1, true))
"#,
    );
}

// ---- descriptors and derived names ----------------------------------------------------------------

#[test]
fn descriptors_are_neutral() {
    let desc = &geometry::clamp::DESC;
    assert_eq!(desc.name, "clamp");
    assert_eq!((desc.min_pos, desc.max_pos), (1, 2));
    let params: Vec<_> = desc.params.iter().map(|p| (p.name, p.kind, p.default)).collect();
    assert_eq!(
        params,
        [
            ("x", ParamKind::PosOnly, None),
            ("lo", ParamKind::PosOrKw, Some("0.0")),
            ("hi", ParamKind::KwOnly, Some("1.0")),
        ]
    );
}

#[test]
fn each_host_derives_its_own_names() {
    let mut members: Vec<FnItem<JsHost>> = Vec::new();
    <shapes::Point as Methods<JsHost>>::members(&mut members);
    let names: Vec<(&str, String, &str)> = members
        .iter()
        .map(|m| (m.desc.name, js_name(m.desc).into_owned(), py_name(m.desc)))
        .collect();
    assert_eq!(
        names,
        [
            ("new", "new".to_string(), "__new__"),
            ("x", "x".to_string(), "x"),
            ("set_x", "x".to_string(), "x"),
            ("scale", "scale".to_string(), "scale"),
            ("dist_to", "distTo".to_string(), "dist_to"),
            ("origin", "origin".to_string(), "origin"),
            ("repr", "repr".to_string(), "__repr__"),
            ("add", "add".to_string(), "__add__"),
            ("eq", "eq".to_string(), "__eq__"),
            ("len", "length".to_string(), "__len__"),
            ("getitem", "getitem".to_string(), "__getitem__"),
        ]
    );
    assert_eq!(js_name(&geometry::clamp::DESC), "clamp");
    assert_eq!(py_name(&geometry::clamp::DESC), "clamp");
}
