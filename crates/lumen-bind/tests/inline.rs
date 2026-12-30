//! `#[op(inline)]`: the steps the macro derives do what the fn does, and typed callbacks convert as their host does.
use lumen_bind::signature;
use lumen_bind::{Callback, NativeError, NativeResult};
use lumen_common::native::body::{Arith, Body, Compare, Step, Value, Wants};
use lumen_js::embed::JsHost;
use lumen_js::{Completion, Engine};
use std::cell::RefCell;

#[lumen_bind::module(name = "shapes")]
pub mod shapes {
    use super::*;

    #[op(inline)]
    pub fn clamp(x: f64, lo: f64, hi: f64) -> NativeResult<f64> {
        if lo > hi {
            return Err(NativeError::value_error("lo > hi"));
        }
        Ok(if x < lo { lo } else if x > hi { hi } else { x })
    }

    #[op(inline)]
    pub fn blend(a: f64, b: f64, c: f64) -> f64 {
        let t = -a * 2.5e-1 + b / c - (a - b) * c;
        let a = t.abs() - b;
        if a.is_nan() || !(a <= c) && b != c { a } else { (a - 1.0) * -c }
    }

    /// Halves until it is small, with every way through a loop.
    #[op(inline)]
    pub fn steps(x: f64, by: f64, _unused: f64) -> f64 {
        let mut left = x;
        let mut n = 0.0;
        while left > 1.0 {
            n += 1.0;
            if n >= 40.0 { break; }
            if by <= 1.0 { left -= 10.0; continue; }
            left /= by;
            if left == 3.0 { return -n; }
        }
        n
    }

    /// The operands of an expression are read from the left, and a block can write one of them.
    #[op(inline)]
    pub fn order(a: f64, b: f64, c: f64) -> f64 {
        let mut x = a;
        x + { x = b; x } * { x += c; x }
    }

    /// A sign comes before `as`, and both before the operators.
    #[op(inline)]
    pub fn signs(a: f64, b: f64, _c: f64) -> f64 {
        - -a as f64 - (-0_i32 as f64) * -b.abs()
    }

    #[op(inline)]
    pub fn between(a: f64, b: f64, c: f64) -> bool {
        a <= b && b < c || a == c
    }

    #[op(inline)]
    pub fn folded(n: u32, f: Callback<'_, (u32, f64), f64>) -> NativeResult<f64> {
        let mut out = 0.5;
        for i in 0..n {
            if i == 2 { continue; }
            out = f.call((i, out))? - i as f64;
        }
        Ok(out)
    }

    #[op(inline)]
    pub fn first_where(from: i32, to: i32, test: Callback<'_, (i32,), bool>) -> NativeResult<i32> {
        for i in from.max(-3)..to {
            if test.call((i,))? {
                return Ok(i);
            }
        }
        Ok(to)
    }

    #[op(inline)]
    pub fn each(n: u32, f: Callback<'_, (u32,), ()>) -> NativeResult<()> {
        for i in 0..n {
            f.call((i,))?;
        }
        Ok(())
    }
}

fn body(name: &str) -> Body {
    let text = signature::of::<JsHost, shapes::Module>();
    let module = signature::Module::parse(&text).unwrap();
    let f = module.functions.iter().find(|f| f.name == name).unwrap();
    f.body.clone().unwrap_or_else(|| panic!("{name} has no body"))
}

/// A compiled program compares the text in the signatures with that of the fn it is linked with.
#[test]
fn a_body_that_is_read_writes_the_text_of_its_fn() {
    let mut items = lumen_bind::ModuleItems::<JsHost>::default();
    <shapes::Module as lumen_bind::Module<JsHost>>::items(&mut items);
    assert!(items.functions.len() > 6);
    for f in &items.functions {
        assert_eq!(Some(body(f.desc.name).to_string().as_str()), f.desc.body);
    }
}

fn whole(v: Value) -> i64 {
    match v { Value::Whole(n) => n, v => panic!("{v:?} is no whole number") }
}
fn number(v: Value) -> f64 {
    match v { Value::Number(x) => x, v => panic!("{v:?} is no number") }
}

#[derive(Debug, PartialEq)]
enum End { Declined, Gave(Option<Value>) }

/// Run the steps with numbers and truth values. `call` is the only callback.
fn run(body: &Body, given: &[Value], call: &dyn Fn(&[Value]) -> Value) -> End {
    let mut regs = vec![Value::Bool(false); body.regs as usize];
    regs[..given.len()].copy_from_slice(given);
    let (mut at, mut left) = (0, 100_000);
    loop {
        left -= 1;
        assert!(left > 0, "the steps do not end: {body}");
        let step = &body.steps[at];
        at += 1;
        let r = |r: u32| regs[r as usize];
        let (dst, value) = match step {
            Step::Const { dst, value } => (*dst, *value),
            Step::Copy { dst, src } => (*dst, r(*src)),
            Step::Float { dst, src } => (*dst, Value::Number(whole(r(*src)) as f64)),
            Step::Arith { dst, op, a, b } => {
                let (a, b) = (number(r(*a)), number(r(*b)));
                (*dst, Value::Number(match op { Arith::Add => a + b, Arith::Sub => a - b, Arith::Mul => a * b, Arith::Div => a / b }))
            }
            Step::Negate { dst, src } => (*dst, Value::Number(-number(r(*src)))),
            Step::Compare { dst, op, a, b } => {
                let order = match (r(*a), r(*b)) {
                    (Value::Number(a), Value::Number(b)) => a.partial_cmp(&b),
                    (Value::Whole(a), Value::Whole(b)) => a.partial_cmp(&b),
                    (Value::Bool(a), Value::Bool(b)) => a.partial_cmp(&b),
                    other => panic!("{other:?} have different types"),
                };
                (*dst, Value::Bool(match op {
                    Compare::Lt => order.is_some_and(|o| o.is_lt()),
                    Compare::Le => order.is_some_and(|o| o.is_le()),
                    Compare::Eq => order.is_some_and(|o| o.is_eq()),
                    Compare::Ne => !order.is_some_and(|o| o.is_eq()),
                }))
            }
            Step::Not { dst, src } => (*dst, Value::Bool(r(*src) != Value::Bool(true))),
            Step::Next { reg } => (*reg, Value::Whole(whole(r(*reg)) + 1)),
            Step::Call { dst, wants, args, .. } => {
                let given: Vec<Value> = args.iter().map(|&a| r(a)).collect();
                let result = call(&given);
                if *wants == Wants::Nothing { continue; }
                (*dst, result)
            }
            Step::Jump { to } => { at = *to; continue; }
            Step::Branch { test, when, to } => {
                if r(*test) == Value::Bool(*when) { at = *to; }
                continue;
            }
            Step::Return { value } => return End::Gave(value.map(r)),
            Step::Decline => return End::Declined,
        };
        regs[dst as usize] = value;
    }
}

fn same(a: f64, b: f64) -> bool { a.to_bits() == b.to_bits() || a.is_nan() && b.is_nan() }

#[test]
fn the_steps_of_arithmetic_give_what_the_fn_gives() {
    let odd = [0.0, -0.0, 1.0, -1.0, 0.3, 2.0, 3.0, 12.0, 96.0, 1e300, -1e300, f64::NAN, f64::INFINITY, f64::NEG_INFINITY];
    type Op = fn(f64, f64, f64) -> f64;
    let ops: [(&str, Op); 4] = [("signs", shapes::signs), ("blend", shapes::blend), ("steps", shapes::steps), ("order", shapes::order)];
    let none = |_: &[Value]| unreachable!("no callback");
    let [clamp, between] = ["clamp", "between"].map(body);
    for (name, f) in ops {
        let steps = body(name);
        for a in odd { for b in odd { for c in odd {
            let End::Gave(Some(Value::Number(got))) = run(&steps, &[a, b, c].map(Value::Number), &none) else { panic!("{name}({a}, {b}, {c})") };
            assert!(same(got, f(a, b, c)), "{name}({a}, {b}, {c}): {got}, not {}\n{steps}", f(a, b, c));
        } } }
    }
    for a in odd { for b in odd { for c in odd {
        let given = [a, b, c].map(Value::Number);
        match (run(&clamp, &given, &none), shapes::clamp(a, b, c)) {
            (End::Declined, Err(_)) => {}
            (End::Gave(Some(Value::Number(got))), Ok(x)) if same(got, x) => {}
            (got, wanted) => panic!("clamp({a}, {b}, {c}): {got:?}, not {wanted:?}"),
        }
        assert_eq!(run(&between, &given, &none), End::Gave(Some(Value::Bool(shapes::between(a, b, c)))), "{a} {b} {c}");
    } } }
}

#[test]
fn the_steps_make_the_calls_of_the_fn() {
    for n in 0..6_u32 {
        let calls = RefCell::new(Vec::new());
        let got = run(&body("folded"), &[Value::Whole(n.into()), Value::Bool(false)], &|args| {
            calls.borrow_mut().push((whole(args[0]) as u32, number(args[1])));
            Value::Number(number(args[1]) * 3.0 + 1.0)
        });
        let steps = calls.take();
        let made = shapes::folded(n, Callback::new(|&(i, x): &(u32, f64)| {
            calls.borrow_mut().push((i, x));
            Ok(x * 3.0 + 1.0)
        }));
        assert_eq!((got, steps), (End::Gave(Some(Value::Number(made.unwrap()))), calls.take()));
    }
    for (from, to) in [(0, 0), (-9, 2), (1, 7), (5, 2)] {
        for at in -4..8 {
            let got = run(&body("first_where"), &[Value::Whole(from), Value::Whole(to), Value::Bool(false)], &|args| Value::Bool(whole(args[0]) >= at));
            let made = shapes::first_where(from as i32, to as i32, Callback::new(|&(i,): &(i32,)| Ok(i64::from(i) >= at)));
            assert_eq!(got, End::Gave(Some(Value::Whole(made.unwrap().into()))), "{from} {to} {at}");
        }
    }
    assert_eq!(run(&body("each"), &[Value::Whole(3), Value::Bool(false)], &|_| Value::Bool(true)), End::Gave(None));
}

#[test]
fn typed_callbacks_js() {
    let mut engine = Engine::new();
    assert!(engine.define_module::<shapes::Module>().is_ok());
    let script = r#"
        const check = (got, want) => { if (!Object.is(got, want)) throw new Error(`${String(got)} is not ${String(want)}`); };
        const thrown = f => { try { f(); } catch (e) { return e.name + ': ' + e.message; } };
        check(shapes.folded(1, () => '7'), 7);
        check(shapes.folded(1, () => ({ valueOf: () => 8 })), 8);
        check(shapes.folded(1, () => undefined), NaN);
        check(thrown(() => shapes.folded(1, () => 1n)).startsWith('TypeError'), true);
        check(shapes.first_where(0, 5, i => i === 3 ? 'yes' : ''), 3);
        const seen = [];
        check(shapes.each(3, (...a) => { seen.push(a.length, a[0]); return {}; }), undefined);
        check(seen.join(), '1,0,1,1,1,2');
        check(thrown(() => shapes.each(3, i => { throw new RangeError('at ' + i); })), 'RangeError: at 0');
        check(shapes.clamp(5, 1, 3), 3);
    "#;
    match engine.eval(script, false).expect("the script parses") {
        Completion::Value(_) => {}
        Completion::Throw { name, message } => panic!("{name}: {message}"),
    }
}

#[test]
fn typed_callbacks_python() {
    let mut it = lumen_py::Interp::new();
    assert!(lumen_py::bind::module_object::<shapes::Module>(&mut it).is_ok());
    let script = r#"
import shapes
class Eight:
    def __float__(self): return 8.0
assert shapes.folded(1, lambda i, x: 7) == 7.0
assert shapes.folded(1, lambda i, x: Eight()) == 8.0
try:
    shapes.folded(1, lambda i, x: "7")
except TypeError:
    pass
else:
    raise AssertionError
assert shapes.first_where(0, 5, lambda i: [0] if i == 3 else []) == 3
seen = []
assert shapes.each(3, lambda i: seen.append(i)) is None and seen == [0, 1, 2]
def fails(i): raise KeyError(i)
try:
    shapes.each(3, fails)
except KeyError as e:
    assert e.args == (0,)
else:
    raise AssertionError
"#;
    assert_eq!(it.run_source(script, "<inline>"), 0);
}

#[test]
fn typed_callbacks_luau() {
    let mut rt = lumen_luau::Runtime::new();
    lumen_luau::bind::install_module::<shapes::Module>(&mut rt, Some("shapes")).unwrap();
    let script = r#"
assert(shapes.folded(1, function() return "7" end) == 7)
local ok = pcall(shapes.folded, 1, function() return {} end)
assert(not ok)
assert(shapes.first_where(0, 5, function(i) return i == 3 and 0 or nil end) == 3)
local seen = {}
shapes.each(3, function(i) table.insert(seen, i) end)
assert(table.concat(seen, ",") == "0,1,2")
"#;
    let chunk = rt.load(script.as_bytes(), "=inline").unwrap_or_else(|e| panic!("{}", e.message()));
    rt.run_main(chunk, &[]).unwrap_or_else(|e| panic!("{}", e.message()));
}
