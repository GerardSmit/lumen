//! Behaviour found by differential testing against Godot (`scripts/crosstest`), each checked
//! against Godot 4.8's output.

use std::cell::RefCell;
use std::rc::Rc;

use lumen_gdscript::{Runtime, Value};

/// Run `main()` of script `src` and return what it printed.
fn run_main(src: &'static str) -> String {
    let mut rt = Runtime::new();
    let out = Rc::new(RefCell::new(String::new()));
    let sink = out.clone();
    rt.output = Box::new(move |line| {
        let mut o = sink.borrow_mut();
        o.push_str(line);
        o.push('\n');
    });
    rt.loader = Some(Box::new(move |p| (p == "t.gd").then(|| src.to_string())));
    lumen_gdscript::bind::enter(&mut rt);
    let class = lumen_gdscript::compile::load_script(&mut rt, "t.gd").unwrap_or_else(|e| panic!("{e}"));
    let Value::Class(g) = &class else { panic!("not a class") };
    let obj = lumen_gdscript::lang::instantiate(&mut rt, g, &[]).expect("instantiate");
    rt.call_method(&obj, "main", &[]).unwrap_or_else(|e| panic!("{e:?}"));
    let s = out.borrow().clone();
    s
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
