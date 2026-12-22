//! Constant expressions evaluated by the compiler, constant conditions, and utility functions
//! run in place: the same results as at run time, and no work left where there was none to do.

use std::cell::RefCell;
use std::rc::Rc;

use lumen_gdscript::obj::{payload, ObjKind};
use lumen_gdscript::{Runtime, Value};

/// Run `main()` of script `src`: what it printed and the listing of its bytecode.
fn run(src: &'static str) -> (String, String) {
    let mut rt = Runtime::new();
    let out = Rc::new(RefCell::new(String::new()));
    let sink = out.clone();
    rt.output = Box::new(move |line| {
        let mut o = sink.borrow_mut();
        o.push_str(line);
        o.push('\n');
    });
    rt.err_output = Box::new(|_| {});
    rt.loader = Some(Box::new(move |p| (p == "t.gd").then(|| src.to_string())));
    lumen_gdscript::bind::enter(&mut rt);
    lumen_gdscript::host::install(&mut rt);
    let class = lumen_gdscript::compile::load_script(&mut rt, "t.gd").unwrap_or_else(|e| panic!("{e}"));
    let Value::Class(g) = &class else { panic!("not a class") };
    // SAFETY: the class is built and nothing borrows it.
    let main = unsafe { lumen_gdscript::class::class_ref(g) }.methods["main"].func.clone();
    let Value::Func(f) = &main else { panic!("not a function") };
    // SAFETY: function objects are immutable.
    let ObjKind::Closure(f) = (unsafe { &payload(f).kind }) else { panic!("not a script function") };
    let code = f.cl.proto.disassemble();
    let obj = lumen_gdscript::lang::instantiate(&mut rt, g, &[]).expect("instantiate");
    rt.call_method(&obj, "main", &[]).unwrap_or_else(|e| panic!("{e:?}"));
    let s = out.borrow().clone();
    (s, code)
}

#[test]
fn typed_method_runs_from_a_bytecode_image_without_the_source_loader() {
    use lumen_gdscript::{bind, compile, host, image, lang};
    let image = {
        let mut compiler = Runtime::new();
        compiler.defer_static_init = true;
        compiler.loader = Some(Box::new(|p| {
            (p == "actor.gd").then(|| "func move(x: int, dx: int) -> int:\n\treturn x + dx\n".to_owned())
        }));
        bind::enter(&mut compiler);
        host::install(&mut compiler);
        compile::load_script(&mut compiler, "actor.gd").unwrap_or_else(|e| panic!("{e}"));
        image::encode(&compiler, "actor.gd").unwrap()
    };
    let mut rt = Runtime::new();
    bind::enter(&mut rt);
    host::install(&mut rt);
    let Value::Class(class) = image::load(&mut rt, &image).unwrap() else { panic!("missing script class") };
    // SAFETY: deserialization has finished and both class and closure stay rooted.
    let method = unsafe { lumen_gdscript::class::class_ref(&class) }.methods["move"].func.clone();
    let Value::Func(handle) = &method else { panic!("missing method") };
    let ObjKind::Closure(function) = (unsafe { &payload(handle).kind }) else { panic!("missing function") };
    let proto = &function.cl.proto;
    assert!(proto.native_requested());
    assert_eq!(&*proto.param_guards(), &[0, 1 << 2, 1 << 2]);
    let actor = lang::instantiate(&mut rt, &class, &[]).unwrap();
    let value = rt.call_method(&actor, "move", &[Value::Int(40), Value::Int(2)]).unwrap();
    assert!(matches!(value, Value::Int(42)));
}

/// Runs `main` of `src` from an image of it in a runtime that has compiled `first`.
fn run_image_after(first: &str, src: &str) -> String {
    use lumen_gdscript::{bind, compile, host, image, lang};
    let runtime = |sources: Vec<(&'static str, String)>| {
        let mut rt = Runtime::new();
        rt.loader = Some(Box::new(move |p| sources.iter().find(|(name, _)| *name == p).map(|(_, s)| s.clone())));
        bind::enter(&mut rt);
        host::install(&mut rt);
        rt
    };
    let mut compiler = runtime(vec![("app.gd", src.to_owned())]);
    compiler.defer_static_init = true;
    compile::load_script(&mut compiler, "app.gd").unwrap_or_else(|e| panic!("{e}"));
    let image = image::encode(&compiler, "app.gd").unwrap();
    let mut rt = runtime(vec![("first.gd", first.to_owned())]);
    let out = Rc::new(RefCell::new(String::new()));
    let sink = out.clone();
    rt.output = Box::new(move |line| {
        let mut o = sink.borrow_mut();
        o.push_str(line);
        o.push('\n');
    });
    bind::enter(&mut rt);
    let mut scripts = vec![compile::load_script(&mut rt, "first.gd").unwrap_or_else(|e| panic!("{e}"))];
    scripts.insert(0, image::load(&mut rt, &image).unwrap());
    for script in scripts {
        let Value::Class(class) = script else { panic!("missing script class") };
        let object = lang::instantiate(&mut rt, &class, &[]).expect("instantiate");
        rt.call_method(&object, "main", &[]).unwrap_or_else(|e| panic!("{e:?}"));
    }
    let s = out.borrow().clone();
    s
}

#[test]
fn an_image_knows_the_classes_its_code_names() {
    let script = |k: &str| format!("\
const K = [{k}, 2]
static var count := {k}
class Inner:
\tconst DEEP = [{k}]

func main():
\tcount += 1
\tprint(K, \" \", count, \" \", Inner.DEEP)
");
    assert_eq!(run_image_after(&script("7"), &script("1")), "[1, 2] 2 [1]\n[7, 2] 8 [7]\n");
}

#[test]
fn borrowed_string_addition_matches_constant_folding() {
    let (out, _) = run("\
func joined(a, b):
\treturn a + b

func main():
\tprint(\"left\" + \"right\")
\tprint(joined(\"left\", &\"right\"))
\tvar a = &\"left\"
\ta = joined(a, \"right\")
\tprint(a)
\tprint(typeof(a) == TYPE_STRING)
\tprint(joined(3, 5))
");
    assert_eq!(out, "leftright\nleftright\nleftright\ntrue\n8\n");
}

#[test]
fn pure_calls_with_constant_arguments_are_constants() {
    let (out, code) = run("\
const HALF_TURN = deg_to_rad(180.0)

func main():
\tvar a = sqrt(6.25)
\tvar b = floor(2.5) + max(1, 2) * absi(-3)
\tvar c = Vector2(1, 2).x
\tvar d = Vector2.ONE.y
\tvar e = Vector2(3, 4) * 2
\treturn [a, b, c, d, e, HALF_TURN]
");
    assert_eq!(out, "");
    assert!(!code.contains("GetGlobal") && !code.contains("GetField") && !code.contains("Call"), "{code}");
}

#[test]
fn folded_calls_have_their_run_time_results() {
    let (out, _) = run("\
func main():
\tvar x = 6.25
\tvar i = -3
\tprint(sqrt(6.25) == sqrt(x), deg_to_rad(90.0) == deg_to_rad(x * 14.4))
\tprint(absi(-3) == absi(i), abs(-3) == abs(i), sign(-3) == sign(i))
\tprint(typeof(floor(2.5)), typeof(floor(2)), typeof(floori(2.5)), typeof(max(1, 2.0)))
\tprint(sqrt(4.0) * 2, \" \", min(3, 2), \" \", char(65))
\tprint(Vector2(1, 2).y, \" \", Vector2.ZERO.x, \" \", Vector2i(3, 4).x)
");
    assert_eq!(out, "truetrue\ntruetruetrue\n3223\n4.0 2 A\n2.0 0.0 3\n");
}

/// `absi`, `mini` and `maxi` cut float arguments first, in a loop that gets compiled too.
#[test]
fn integer_functions_cut_floats() {
    let (out, _) = run("\
func f(n, x, y):
\tvar s = 0
\tfor i in range(n):
\t\ts = maxi(x, i % 7) + mini(x, y) * 100 + absi(y) * 10000 + maxi(i % 3, 4)
\treturn s

func main():
\tfor n in [1, 20000]:
\t\tprint(f(n, 2.7, -3.9), \" \", f(n, -2.7, 3.9), \" \", f(n, -0.5, -0.1), \" \", f(n, 0.5, 3.9))
\tprint(absi(-9223372036854775807 - 1))
");
    let line = "29706 29804 4 30004\n";
    assert_eq!(out, format!("{line}{line}-9223372036854775808\n"));
}

/// The constant vector in the code is not the one the script changes.
#[test]
fn folded_values_are_not_shared() {
    let (out, _) = run("\
func fresh():
\tvar v = Vector2(1, 2)
\tv.x += 10
\treturn v.x

func main():
\tprint(fresh(), \" \", fresh(), \" \", fresh())
\tvar z = Vector2.ZERO
\tz.x = 5
\tprint(Vector2.ZERO.x, \" \", z.x)
\tvar a = [Vector2(1, 1), Vector2(1, 1)]
\ta[0].x = 7
\tprint(a[1].x)
");
    assert_eq!(out, "11.0 11.0 11.0\n0.0 5.0\n1.0\n");
}

/// Random functions, and methods of the same name as a utility function, are called.
#[test]
fn other_calls_stay() {
    let (out, code) = run("\
func sqrt(x):
\tprint(\"mine\")
\treturn x

func main():
\tprint(sqrt(4.0))
\tvar r = randi_range(1, 1)
\tprint(r)
");
    assert_eq!(out, "mine\n4.0\n1\n");
    assert!(code.contains("GetGlobal"), "{code}");
}

#[test]
fn constant_conditions_drop_the_dead_side() {
    let (out, code) = run("\
const DEBUG = false

func main():
\tif DEBUG:
\t\tvar detail = 1
\t\tprint(\"dead\", detail)
\telse:
\t\tprint(\"else\")
\tvar n = 0
\twhile true:
\t\tn += 1
\t\tif n == 3:
\t\t\tbreak
\tprint(n, \" \", 1 if DEBUG else 2, \" \", DEBUG and n == 3, \" \", not DEBUG or n == 0)
");
    assert_eq!(out, "else\n3 2 false true\n");
    assert!(!code.contains("JumpIfNot"), "{code}");
}

/// Errors in a function with folded code still end it, returning null.
#[test]
fn errors_still_end_the_function() {
    let (out, _) = run("\
func broken(x):
\tif true:
\t\tvar y = 1 + 1
\t\treturn x.missing + y
\treturn 1

func main():
\tprint(broken(5))
\tprint(\"after\")
");
    assert_eq!(out, "<null>\nafter\n");
}

/// One call site sees a function often, then everything else.
#[test]
fn utility_functions_in_hot_loops() {
    let (out, _) = run("\
func floors(values, n):
\tvar last
\tfor v in values:
\t\tfor i in n:
\t\t\tlast = floor(v)
\t\tprint(last, \" \", typeof(last))

func all(x, n):
\tvar r = []
\tfor k in n:
\t\tr = [sqrt(x), roundi(x), abs(x), min(x, 2), max(x, 2.5), signf(x), absf(x), minf(x, 1.0)]
\treturn r

func main():
\tfloors([2.5, -2.5, 7, -0.5], 20000)
\tprint(all(6.25, 20000))
\tprint(all(4, 20000))
");
    assert_eq!(
        out,
        "2.0 3\n-3.0 3\n7 2\n-1.0 3\n[2.5, 6, 6.25, 2.0, 6.25, 1.0, 6.25, 1.0]\n[2.0, 4, 4, 2, 4.0, 1.0, 4.0, 1.0]\n"
    );
}

/// A folded vector is one constant, and changing a variable that holds it leaves the constant alone.
#[test]
fn constant_vectors_stay_what_they_are() {
    let (out, code) = run("\
const ORIGIN = Vector2(1, 2)

func moved(n):
\tvar v = ORIGIN * 2
\tv.x += n
\tvar box = Rect2(1, 2, 3, 4)
\tbox.position.y = n
\treturn [v, box, ORIGIN]

func main():
\tprint(moved(1))
\tprint(moved(5))
\tprint(Transform3D.IDENTITY)
\tprint(Color(0.25, 0.5, 1.0), \" \", Vector3i(1, 2, 3) + Vector3i.ONE)
");
    assert_eq!(
        out,
        "[(3.0, 4.0), [P: (1.0, 1.0), S: (3.0, 4.0)], (1.0, 2.0)]\n[(7.0, 4.0), [P: (1.0, 5.0), S: (3.0, 4.0)], (1.0, 2.0)]\n\
         [X: (1.0, 0.0, 0.0), Y: (0.0, 1.0, 0.0), Z: (0.0, 0.0, 1.0), O: (0.0, 0.0, 0.0)]\n(0.25, 0.5, 1.0, 1.0) (2, 3, 4)\n"
    );
    assert!(!code.contains("Vector"), "{code}");
}
