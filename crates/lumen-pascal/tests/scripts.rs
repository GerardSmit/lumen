//! Each `scripts/*.pas` runs through the library; every line it prints is compared with the
//! same-named `.out` file.

use std::cell::RefCell;
use std::rc::Rc;

use lumen_pascal::{Options, Runtime};

fn run_source(name: &str, src: &str, units: &'static [(&'static str, &'static str)]) -> Result<Vec<String>, String> {
    let lines = Rc::new(RefCell::new(Vec::new()));
    let sink = lines.clone();
    let mut rt = Runtime::with_options(Options {
        output: Box::new(move |line| sink.borrow_mut().push(line.to_string())),
        unit_loader: Some(Box::new(move |unit| {
            units.iter().find(|(n, _)| n.eq_ignore_ascii_case(unit)).map(|(_, src)| src.to_string())
        })),
        include_loader: Some(Box::new(move |file| {
            units.iter().find(|(n, _)| n.eq_ignore_ascii_case(file)).map(|(_, src)| src.to_string())
        })),
        defines: vec!["HOST".to_string()],
        access: Default::default(),
    });
    let program = rt.load(name, src).map_err(|e| format!("{name}{e}"))?;
    rt.run_main(&program).map_err(|e| rt.error_text(&e))?;
    let out = lines.borrow().clone();
    Ok(out)
}

fn check(name: &str, src: &str, expected: &str) {
    let got = run_source(name, src, &[]).unwrap_or_else(|e| panic!("{name}.pas: {e}"));
    let want: Vec<&str> = expected.lines().collect();
    for (i, (g, w)) in got.iter().zip(&want).enumerate() {
        assert_eq!(g, w, "{name}.pas: line {} differs", i + 1);
    }
    assert_eq!(got.len(), want.len(), "{name}.pas printed {} lines, expected {}", got.len(), want.len());
}

macro_rules! scripts {
    ($($name:ident),* $(,)?) => {$(
        #[test]
        fn $name() {
            check(
                stringify!($name),
                include_str!(concat!("scripts/", stringify!($name), ".pas")),
                include_str!(concat!("scripts/", stringify!($name), ".out")),
            );
        }
    )*};
}

scripts!(
    ints,
    floats,
    strings,
    lists,
    enums_sets,
    records,
    arrays,
    params,
    nested,
    procvars,
    control,
    exceptions,
    variants,
    format,
    casing,
    mixed,
    operators,
);

#[test]
fn every_script_file_is_tested() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/scripts");
    let mut found: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.strip_suffix(".pas").map(str::to_string))
        .collect();
    found.sort();
    assert_eq!(found.len(), 17, "{found:?}");
}

const UTIL: &str = "unit Util;

interface

function Twice(x: Integer): Integer;

implementation

var
  Loaded: Integer;

function Twice(x: Integer): Integer;
begin
  Result := x * 2;
end;

initialization
  Loaded := 1;
  WriteLn('util loaded ' + IntToStr(Loaded));

end.
";

#[test]
fn units_come_from_the_loader() {
    let src = "program Main;\nuses Util;\nbegin\n  WriteLn(IntToStr(Twice(21)));\nend.\n";
    let out = run_source("main", src, &[("util", UTIL)]).unwrap();
    assert_eq!(out, ["util loaded 1", "42"]);
}

#[test]
fn a_missing_unit_is_a_compile_error() {
    let src = "program Main;\nuses Nowhere;\nbegin\nend.\n";
    let e = run_source("main", src, &[]).unwrap_err();
    assert!(e.contains("Nowhere"), "{e}");
}

#[test]
fn include_files_and_conditions() {
    let files = &[
        ("lib/greet.inc", "procedure Greet;\nbegin\n{$IFDEF HOST}\n  WriteLn('host');\n{$ELSE}\n  nonsense!\n{$ENDIF}\nend;\n"),
        ("bad.inc", "var\n  a: Missing;\n"),
        ("loop.inc", "{$I loop.inc}"),
        ("wrong", "unit Wrong;\ninterface\nvar\n  x: Missing;\nimplementation\nend.\n"),
    ];
    let out = run_source("main", "{$I 'lib/greet.inc'}\nbegin\n  Greet;\nend.\n", files).unwrap();
    assert_eq!(out, ["host"]);
    let e = run_source("", "\n{$I bad.inc}\nbegin\nend.\n", files).unwrap_err();
    assert_eq!(e, "(2:1): 'bad.inc' (2:6): Unknown type 'Missing'");
    let e = run_source("", "uses Wrong;\nbegin\nend.\n", files).unwrap_err();
    assert_eq!(e, "(1:6): unit 'Wrong' (4:6): Unknown type 'Missing'");
    assert!(run_source("", "{$I loop.inc}\nbegin\nend.\n", files).unwrap_err().contains("too deeply"));
    assert!(run_source("", "{$I gone.inc}\nbegin\nend.\n", files).unwrap_err().contains("'gone.inc' not found"));
}

#[test]
fn every_class_is_a_tobject() {
    let src = "var o: TObject; l: TStringList;\nprocedure Show(s: TObject);\nbegin\n  if s is TStringList then WriteLn('list') else WriteLn('object');\nend;\n\
        begin\n  o := TObject.Create; Show(o); l := TStringList.Create; Show(l); o := l; TStringList(o).Add('x'); WriteLn(l[0]);\n\
        try o := TObject.Create; l := TStringList(o); except WriteLn('refused'); end;\nend.\n";
    assert_eq!(run_source("main", src, &[]).unwrap(), ["object", "list", "x", "refused"]);
}
