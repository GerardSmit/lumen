//! Compile errors carry the line and column of the offending token; uncaught runtime errors say
//! where they happened.

use lumen_pascal::ast::Pos;
use lumen_pascal::{CompileError, Options, Runtime};

fn quiet() -> Runtime {
    Runtime::with_options(Options { output: Box::new(|_| {}), ..Options::default() })
}

fn compile_error(src: &str) -> CompileError {
    let mut rt = quiet();
    match rt.load("t", src) {
        Ok(_) => panic!("compiled without an error:\n{src}"),
        Err(e) => e,
    }
}

fn at(e: &CompileError) -> (u32, u32) {
    (e.pos.line, e.pos.col)
}

#[test]
fn unknown_identifier() {
    let e = compile_error("program T;\nbegin\n  Missing := 1;\nend.\n");
    assert_eq!(at(&e), (3, 3), "{e}");
    assert!(e.message.contains("Missing"), "{e}");
}

#[test]
fn unknown_identifier_in_an_expression() {
    let e = compile_error("program T;\nvar\n  n: Integer;\nbegin\n  n := 1 + Nope;\nend.\n");
    assert_eq!(at(&e), (5, 12), "{e}");
    assert!(e.message.contains("Nope"), "{e}");
}

#[test]
fn type_mismatch() {
    let e = compile_error("program T;\nvar\n  n: Integer;\nbegin\n  n := 'text';\nend.\n");
    assert_eq!(at(&e), (5, 8), "{e}");
    assert!(!e.message.is_empty());
}

#[test]
fn type_mismatch_in_a_condition() {
    let e = compile_error("program T;\nbegin\n  if 5 then\n    WriteLn('x');\nend.\n");
    assert_eq!(e.pos.line, 3, "{e}");
}

#[test]
fn missing_semicolon() {
    let e = compile_error("program T;\nbegin\n  WriteLn('a')\n  WriteLn('b');\nend.\n");
    assert_eq!(at(&e), (4, 3), "{e}");
}

#[test]
fn wrong_argument_count() {
    let src = "program T;\nprocedure P(a: Integer);\nbegin\nend;\nbegin\n  P(1, 2);\nend.\n";
    let e = compile_error(src);
    assert_eq!(e.pos.line, 6, "{e}");
    let e = compile_error("program T;\nprocedure P(a: Integer);\nbegin\nend;\nbegin\n  P;\nend.\n");
    assert_eq!(e.pos.line, 6, "{e}");
}

#[test]
fn unterminated_string() {
    let e = compile_error("program T;\nbegin\n  WriteLn('open);\nend.\n");
    assert_eq!(e.pos.line, 3, "{e}");
}

#[test]
fn missing_end() {
    let e = compile_error("program T;\nbegin\n  WriteLn('a');\n");
    assert!(e.pos.line >= 3, "{e}");
}

#[test]
fn the_error_prints_with_its_position() {
    let e = compile_error("program T;\nbegin\n  Missing := 1;\nend.\n");
    assert!(e.to_string().starts_with("(3:3): "), "{e}");
    assert_eq!(e.pos, Pos { line: 3, col: 3, file: 0 });
}

#[test]
fn wrong_event_signature() {
    let mut rt = quiet();
    rt.declare_event("procedure OnTick(Count: Integer)").unwrap();
    let e = rt.load("t", "program T;\nprocedure OnTick(Count: string);\nbegin\nend;\nbegin\nend.\n").unwrap_err();
    assert_eq!(at(&e), (2, 11), "{e}");

    let e = rt.load("t", "program T;\nprocedure OnTick(Count: Integer; Extra: Integer);\nbegin\nend;\nbegin\nend.\n").unwrap_err();
    assert_eq!(at(&e), (2, 11), "{e}");

    let e = rt.load("t", "program T;\nfunction OnTick(Count: Integer): Integer;\nbegin\nend;\nbegin\nend.\n").unwrap_err();
    assert_eq!(at(&e), (2, 10), "{e}");

    let ok = rt.load("t", "program T;\nprocedure OnTick(Count: Integer);\nbegin\nend;\nbegin\nend.\n");
    assert!(ok.is_ok());
}

#[test]
fn a_bad_event_heading_is_refused() {
    let mut rt = quiet();
    assert!(rt.declare_event("procedure OnTick(Count: NoSuchType)").is_err());
    assert!(rt.declare_event("procedure OnTick(").is_err());
}

fn runtime_error(src: &str) -> String {
    let mut rt = quiet();
    let program = rt.load("t", src).unwrap_or_else(|e| panic!("{e}"));
    match rt.run_main(&program) {
        Ok(()) => panic!("ran without an error"),
        Err(e) => rt.error_text(&e),
    }
}

#[test]
fn uncaught_division_by_zero() {
    let t = runtime_error("program T;\nvar\n  z: Integer;\nbegin\n  z := 0;\n  z := 5 div z;\nend.\n");
    assert!(t.contains("(6:"), "{t}");
    assert!(t.contains("divide by Zero"), "{t}");
}

#[test]
fn uncaught_error_names_the_procedure() {
    let t = runtime_error("program T;\nprocedure Boom;\nbegin\n  RaiseException(erCustomError, 'kaboom');\nend;\nbegin\n  Boom;\nend.\n");
    assert!(t.starts_with("[Boom] (4:"), "{t}");
    assert!(t.ends_with("kaboom"), "{t}");
}

#[test]
fn uncaught_range_error() {
    let t = runtime_error("program T;\nvar\n  a: array of Integer;\nbegin\n  SetLength(a, 2);\n  a[2] := 1;\nend.\n");
    assert!(t.contains("Out Of Range"), "{t}");
    assert!(t.contains("(6:"), "{t}");
}

#[test]
fn uncaught_null_variant() {
    let t = runtime_error("program T;\nvar\n  v: Variant;\n  s: string;\nbegin\n  v := Null;\n  s := v;\nend.\n");
    assert!(t.contains("Null variant error"), "{t}");
}

#[test]
fn runaway_recursion_ends_with_a_stack_error() {
    let t = runtime_error("program T;\nprocedure Down(n: Integer);\nbegin\n  Down(n + 1);\nend;\nbegin\n  Down(0);\nend.\n");
    assert!(t.contains("Out Of Stack Range"), "{t}");
}

#[test]
fn a_finally_block_does_not_hide_the_error() {
    let t = runtime_error("program T;\nbegin\n  try\n    RaiseException(erCustomError, 'inner');\n  finally\n    WriteLn('cleanup');\n  end;\nend.\n");
    assert!(t.ends_with("inner"), "{t}");
}

#[test]
fn calling_a_missing_procedure() {
    let mut rt = quiet();
    let program = rt.load("t", "program T;\nbegin\nend.\n").unwrap();
    let e = rt.call(&program, "Nothing", &[]).err().expect("an error");
    assert!(rt.error_text(&e).contains("Could not call proc"), "{}", rt.error_text(&e));
    assert!(rt.fire(&program, "Nothing", ()).unwrap().is_none());
}

#[test]
fn long_and_deep_expressions_do_not_overflow_the_stack() {
    let long = format!("var a: Integer;\nbegin\n  a := 1{};\nend.\n", " + a".repeat(4000));
    let deep = format!("var a: Integer;\nbegin\n  a := {}a{};\nend.\n", "(".repeat(150), ")".repeat(150));
    for src in [long, deep] {
        if let Err(e) = quiet().load("t", &src) {
            assert!(e.message.contains("deep"), "{e}");
        }
    }
}
