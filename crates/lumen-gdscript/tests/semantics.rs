//! Behaviour found by differential testing against Godot (`scripts/crosstest`), each checked
//! against Godot 4.8's output.

use std::cell::RefCell;
use std::rc::Rc;

use lumen_gdscript::{Runtime, Value};

/// Run `main()` of script `src` and return what it printed.
fn run_main(src: &'static str) -> String {
    run_main_in(Runtime::new(), src)
}

/// [`run_main`] in `rt`.
fn run_main_in(mut rt: Runtime, src: &'static str) -> String {
    let out = Rc::new(RefCell::new(String::new()));
    let write = || {
        let sink = out.clone();
        move |line: &str| {
            let mut o = sink.borrow_mut();
            o.push_str(line);
            o.push('\n');
        }
    };
    rt.output = Box::new(write());
    rt.err_output = Box::new(write());
    rt.loader = Some(Box::new(move |p| (p == "t.gd").then(|| src.to_string())));
    lumen_gdscript::bind::enter(&mut rt);
    let class = lumen_gdscript::compile::load_script(&mut rt, "t.gd").unwrap_or_else(|e| panic!("{e}"));
    let Value::Class(g) = &class else { panic!("not a class") };
    let obj = lumen_gdscript::lang::instantiate(&mut rt, g, &[]).expect("instantiate");
    rt.call_method(&obj, "main", &[]).unwrap_or_else(|e| panic!("{e:?}"));
    let s = out.borrow().clone();
    s
}

/// Natives of numbers and booleans only: native code calls them without values.
#[lumen_bind::module(name = "words")]
pub mod words {
    use lumen_bind::{NativeError, NativeResult};

    #[op]
    pub fn word_scale(x: f64, n: i32, up: bool) -> NativeResult<i64> {
        match n {
            0 => Err(NativeError::value_error("scale by nothing")),
            _ => Ok(if up { x.ceil() } else { x.floor() } as i64 * i64::from(n)),
        }
    }

    #[op]
    pub fn word_half(x: f32) -> f32 {
        x / 2.0
    }

    #[op]
    pub fn word_note(n: u32) {
        let _ = n;
    }
}

#[test]
fn native_code_calls_natives_of_words_as_the_interpreter_does() {
    let runtime = || {
        let mut rt = Runtime::new();
        lumen_gdscript::bind::install_globals::<words::Module>(&mut rt);
        rt
    };
    let src = "\
func scale(x, n, up, times):
\tvar r
\tfor i in range(times):
\t\tr = word_scale(x, n, up)
\treturn r

func half(x, times):
\tvar r
\tfor i in range(times):
\t\tword_note(i)
\t\tr = word_half(x)
\treturn r

func main():
\tscale(2.5, 3, true, 100000)
\thalf(3, 100000)
\tfor times in [1, 100000]:
\t\tprint(scale(2.5, 3, true, times), scale(-2.5, -3, false, times), scale(1, 3000000000, true, times))
\t\tprint(scale(7, 2, 1, times), scale(true, 2.5, true, times), half(0.1, times), half(3, times))
";
    let got = run_main_in(runtime(), src);
    let lines: Vec<&str> = got.lines().collect();
    assert_eq!(lines.len(), 4);
    assert_eq!(lines[..2], lines[2..]);
    assert!(lines[0].starts_with("99"), "{}", lines[0]);

    let failing = "\
func scale(n):
\tvar r
\tfor i in range(100000):
\t\tr = word_scale(1.0, n, true)
\treturn r

func main():
\tscale(3)
\tscale(0)
";
    assert_eq!(run_main_in(runtime(), failing), ">> SCRIPT ERROR at t.gd:4 on scale(): scale by nothing\n");
}

/// A bare member variable is an address the operation reads when it runs: after the other
/// operands, seeing what their calls assigned.
#[test]
fn member_operands_are_read_when_the_operation_runs() {
    let src = "\
var g = 1

func f():
\tg = 5
\treturn 2

func main():
\tprint(g * f())
\tg = 1
\tprint(g + f() * 10)
\tg = 1
\tprint([g, f()])
\tg = 1
\tprint(g, f())
\tg = 1
\tprint({g: f()})
\tg = 1
\tg += f()
\tprint(g)
";
    assert_eq!(run_main(src), "10\n25\n[5, 2]\n52\n{ 5: 2 }\n7\n");
}

/// `Class.new` is made per lookup; the method cache must not keep a pointer to it.
#[test]
fn inner_class_new_in_a_loop() {
    let src = "\
class K:
\tvar y
\tfunc _init(x0, y0):
\t\ty = y0 + x0

func make(i):
\treturn K.new(i, 1).y

func main():
\tvar s = 0
\tfor i in range(300):
\t\ts += make(i)
\t\ts += K.new(0, 0).y
\tprint(s)
";
    assert_eq!(run_main(src), "45150\n");
}

#[test]
fn numeric_extrema_preserve_types_and_fallbacks() {
    let src = "\
func main():
\tprint(min(9007199254740993, 9007199254740992))
\tprint(max(1.5, 2.5, 0.5))
\tprint(typeof(max(2, 1.0)) == TYPE_FLOAT)
\tprint(min(\"b\", \"a\"))
";
    assert_eq!(run_main(src), "9007199254740992\n2.5\ntrue\na\n");
}

#[test]
fn a_static_variable_keeps_the_type_it_declares() {
    let src = r#"
static var count: int = 1
static var free = 2
class Box:
    static var share: float = 3
func main():
    print(count / 2, " ", free)
    count = 5.5
    print(count / 2)
    Box.share = 5
    print(Box.share / 2)
    var held = Box
    held.share = 7
    print(Box.share / 2)
    return
"#;
    assert_eq!(run_main(src), "0 2\n2\n2.5\n3.5\n");
}

#[test]
fn typed_arithmetic_keeps_integer_and_float_rules() {
    let src = "\
func compute(x: int, y: int, f: float, g: float):
\tprint((x + y) - x)
\tprint((f + g) - f)
\tprint((-y - y) / y)
\tprint(typeof(y + g) == TYPE_FLOAT)

func main():
\tcompute(9007199254740992, 1, 9007199254740992.0, 1.0)
";
    assert_eq!(run_main(src), "1\n0.0\n-2\ntrue\n");
}

#[lumen_bind::module(name = "leaf")]
pub mod leaf {
    use lumen_bind::{NativeError, NativeResult};

    #[op]
    pub fn leaf_measure(s: &str) -> u32 {
        s.len() as u32
    }

    #[op]
    pub fn leaf_shout(s: &str) -> String {
        s.to_uppercase()
    }

    #[op]
    pub fn leaf_parse(s: &str) -> NativeResult<i64> {
        s.parse().map_err(|_| NativeError::value_error(format!("not a number: {s}")))
    }
}

/// An error ends the function it happens in, which gives null to its caller.
#[test]
fn leaf_natives_do_what_a_call_through_a_callable_does() {
    let src = "\
func measure(x):
\tvar r = leaf_measure(x)
\treturn r

func measure_far(x):
\tvar f = leaf_measure
\treturn f.call(x)

func shout(x):
\tvar r = leaf_shout(x)
\treturn r

func shout_far(x):
\tvar f = leaf_shout
\treturn f.call(x)

func parse(x):
\tvar r = leaf_parse(x)
\treturn r

func parse_far(x):
\tvar f = leaf_parse
\treturn f.call(x)

func dropped(x):
\tleaf_parse(x)
\treturn \"after\"

func main():
\tvar a
\tfor i in range(3000):
\t\ta = [measure(\"abc\"), shout(\"abc\"), parse(\"12\"), dropped(\"1\")]
\tprint(a)
\tprint([measure_far(\"abc\"), shout_far(\"abc\"), parse_far(\"12\")])
\tprint([measure(5), measure_far(5)])
\tprint([shout(true), shout_far(true)])
\tprint([parse(\"zz\"), parse_far(\"zz\")])
\tprint(dropped(\"zz\"))
\tfor i in range(3000):
\t\tparse(\"zz\")
\tprint(\"end\")
";
    let mut rt = Runtime::new();
    lumen_gdscript::bind::install_globals::<leaf::Module>(&mut rt);
    let got = run_main_in(rt, src);
    let lines: Vec<&str> = got.lines().collect();
    assert_eq!(lines[0], "[3, \"ABC\", 12, \"after\"]");
    assert_eq!(lines[1], "[3, \"ABC\", 12]");
    let message = |line: &str| line.split_once("(): ").unwrap_or_else(|| panic!("{got:.2000}")).1.to_string();
    // measure, shout, parse: the direct call's error, the callable's, then what each gave.
    for k in 0..3 {
        let at = 2 + k * 3;
        assert_eq!(message(lines[at]), message(lines[at + 1]));
        assert_eq!(lines[at + 2], "[<null>, <null>]");
    }
    assert!(message(lines[2]).contains("leaf_measure"), "{}", lines[2]);
    assert!(message(lines[5]).contains("leaf_shout"), "{}", lines[5]);
    assert_eq!(message(lines[8]), "not a number: zz");
    assert_eq!(message(lines[11]), "not a number: zz");
    assert_eq!(lines[12], "<null>");
    assert_eq!(lines.len(), 13 + 3000 + 1);
    assert!(lines[13..3013].iter().all(|l| *l == lines[8]));
    assert_eq!(lines[3013], "end");
}

#[test]
fn a_property_is_written_directly_in_the_function_that_sets_it() {
    let src = "
class Base:
\tvar level: int = 1: set = set_level, get = get_level
\tstatic var total: int = 0: set = set_total

\tfunc set_level(v):
\t\tlevel = v * 2

\tfunc get_level():
\t\treturn level

\tstatic func set_total(v):
\t\ttotal = v + 1

class Derived extends Base:
\tfunc set_level(v):
\t\tlevel = v * 3

func main():
\tvar a = Base.new()
\tvar b = Derived.new()
\ta.level = 4
\tb.level = 4
\tBase.total = 5
\tprint([a.level, b.level, Base.total])
";
    assert_eq!(run_main(src), "[8, 12, 6]\n");
}

#[test]
fn a_constructor_is_a_value() {
    let src = "
class Item:
\tvar n := 5

func main():
\tvar item: Callable = Item.new
\tvar native: Callable = RefCounted.new
\tprint([item.call().n, native.call() is RefCounted])
";
    assert_eq!(run_main(src), "[5, true]\n");
}
