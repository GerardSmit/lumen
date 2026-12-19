//! A native module known only by its signatures, as a compiled program sees one: scripts name its
//! unit and record type, call its functions with checked arguments and call the record's name to
//! make one. The functions run only in a program compiled with the module.

use lumen_pascal::Runtime;

const VECMATH: &str = r#"{"module": "vecmath",
 "types": [{"record": "Vec3", "fields": [{"name": "x", "type": "f64"}, {"name": "y", "type": "f64"}, {"name": "z", "type": "f64"}]}],
 "functions": [
  {"name": "vec3", "params": [{"name": "x", "type": "f64"}, {"name": "y", "type": "f64"}, {"name": "z", "type": "f64"}], "result": {"record": "Vec3"}},
  {"name": "add", "params": [{"name": "a", "type": {"record": "Vec3"}}, {"name": "b", "type": {"record": "Vec3"}}], "result": {"record": "Vec3"}},
  {"name": "dot", "params": [{"name": "a", "type": {"record": "Vec3"}}, {"name": "b", "type": {"record": "Vec3"}}], "result": "f64"}]}"#;

fn runtime() -> Runtime {
    let mut rt = Runtime::new();
    let module = lumen_bind::signature::Module::parse(VECMATH).unwrap();
    lumen_pascal::bind::declare_module(&mut rt, &module);
    rt
}

#[test]
fn signatures_declare_types_and_functions() {
    let mut rt = runtime();
    let src = "program P;\nuses vecmath;\nvar a, b: Vec3;\nbegin\n  a := Vec3(1, 2, 3);\n  b := Add(a, a);\n  WriteLn(FloatToStr(Dot(a, b) + b.X));\nend.";
    if let Err(e) = rt.load("p", src) {
        panic!("{e:?}");
    }
}

#[test]
fn signatures_check_calls() {
    let mut rt = runtime();
    for src in [
        "program P;\nbegin\n  Add(1, 2);\nend.",
        "program P;\nvar a: Vec3;\nbegin\n  a := Add(a);\nend.",
        "program P;\nvar s: string;\nbegin\n  s := Vec3(1, 2, 3);\nend.",
        "program P;\nvar d: Double;\nbegin\n  d := Dot(Vec3(1, 2, 3), 'x');\nend.",
    ] {
        assert!(rt.load("p", src).is_err(), "{src}");
    }
}

#[test]
fn a_script_type_keeps_its_own_name() {
    let mut rt = runtime();
    let src = "program P;\ntype Vec3 = Integer;\nvar n: Vec3;\nbegin\n  n := Vec3(7);\nend.";
    if let Err(e) = rt.load("p", src) {
        panic!("{e:?}");
    }
}

#[test]
fn unlinked_functions_raise() {
    let mut rt = runtime();
    let p = rt.load("p", "program P;\nvar a: Vec3;\nbegin\n  a := Vec3(1, 2, 3);\nend.").unwrap();
    assert!(rt.run_main(&p).is_err());
}
