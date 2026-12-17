//! Exercise the real CLI in a second process. Merely checking stdout can miss
//! a cache miss followed by a successful interpreter run.
mod common;

use lumen_codegen::llvm::Module;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::Duration;

struct Fixture(PathBuf);

impl Fixture {
    fn new(name: &str) -> Option<Self> {
        if let Err(why) = Module::new("probe") {
            assert!(std::env::var_os("LUMEN_LLVM_LIB").is_none(), "{why}");
            eprintln!("optional LLVM library unavailable: {why}");
            return None;
        }
        let dir = std::env::temp_dir().join(format!("lumen-llvm-{name}-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        Some(Self(dir))
    }

    #[cfg(any(feature = "js", feature = "luau", feature = "gdscript", feature = "py", feature = "pascal"))]
    fn write(&self, name: &str, text: &str) {
        fs::write(self.0.join(name), text).unwrap();
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_lumen-cli"));
        cmd.current_dir(&self.0)
            .env("LUMEN_VM_JIT_LOG", "1")
            .env_remove("LUMEN_VM_JIT")
            .args(args);
        cmd
    }

    fn run(&self, args: &[&str]) -> Output {
        common::output_within(self.command(args), Duration::from_secs(60))
    }

    fn success(&self, args: &[&str]) -> (String, String) {
        let out = self.run(args);
        let err = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(out.status.success(), "{args:?} {:?} {err}", out.status);
        (
            String::from_utf8(out.stdout).unwrap().replace('\r', ""),
            err,
        )
    }

    fn check(&self, entry: &str, name: &str, typed: bool) {
        let (report, _) = self.success(&["compile", entry, "--backend", "llvm", "-o", "app.bc"]);
        if typed {
            assert!(
                report.contains("guarded parameter") && !report.contains(", 0 guarded"),
                "{report}"
            );
        }
        let bytes = fs::read(self.0.join("app.bc")).unwrap();
        assert!(bytes.starts_with(b"BC\xc0\xde"));
        let module = Module::from_bitcode(&bytes).unwrap();
        let ir = module.ir().unwrap();
        assert!(ir.contains("@lumen_vm_"));
        assert!(ir.contains("@lumen_llvm_exports_v1"));
        assert!(!ir.contains("@lumen_import_") && !ir.contains("@lumen_symbol_"));
        let (out, err) = self.success(&["--llvm-bitcode", "app.bc", entry]);
        assert_eq!(out.trim(), "190", "{entry} {err}");
        assert!(
            err.contains(&format!("{name}: installed LLVM code")),
            "{entry} {err}"
        );
    }

    fn record(&self, entry: &str) {
        let args = [
            "compile",
            entry,
            "--backend",
            "llvm",
            "--llvm-function",
            "integrate",
            "-o",
            "body.bc",
        ];
        assert!(
            !self.run(&args).status.success(),
            "implicit binding for {entry}"
        );
        for (fields, x, speed) in [("speed,x", 1, 0), ("x,speed", 0, 1)] {
            let (out, _) = self.success(&[&args[..], &["--llvm-record", fields]].concat());
            assert!(out.contains("C ABI integrate(F64*) -> F64"), "{out}");
            let m = Module::from_bitcode(&fs::read(self.0.join("body.bc")).unwrap()).unwrap();
            let ir = m.ir().unwrap();
            assert!(
                ir.contains("store double") && !ir.contains("@lumen_"),
                "{ir}"
            );
            let jit = m.jit().unwrap();
            // SAFETY: the C caller lends exactly the two declared doubles.
            let step: extern "C" fn(*mut f64) -> f64 =
                unsafe { std::mem::transmute(jit.address("integrate").unwrap()) };
            let mut data = [123.0; 4];
            data[1 + x] = 3.5;
            data[1 + speed] = -0.5;
            for expected in [3.0, 2.5, 2.0] {
                assert_eq!(step(data[1..3].as_mut_ptr()), expected);
                assert_eq!(data[1 + x], expected);
                assert_eq!(data[1 + speed], -0.5);
                assert_eq!((data[0], data[3]), (123.0, 123.0));
            }
        }
    }

    fn standalone(&self, entry: &str, name: &str) -> Module {
        self.success(&[
            "compile",
            entry,
            "--backend",
            "llvm",
            "--llvm-function",
            name,
            "-o",
            "leaf.bc",
        ]);
        let m = Module::from_bitcode(&fs::read(self.0.join("leaf.bc")).unwrap()).unwrap();
        assert_eq!(m.target(), None);
        assert_eq!(m.functions(), [name.rsplit("::").next().unwrap()]);
        let ir = m.ir().unwrap();
        assert!(!ir.contains("lumen_vm_") && !ir.contains("lumen_llvm_exports"));
        m
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // This directory was created exclusively by this test.
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(feature = "js")]
const JS: &str =
    "function sum(n) { let x = 0; for(let i=0;i<n;++i) x += i; return x; } console.log(sum(20));";

#[cfg(any(feature = "js", feature = "luau", feature = "gdscript", feature = "py", feature = "pascal"))]
#[test]
fn shared_frontends_run_saved_bitcode() {
    let Some(f) = Fixture::new("sources") else {
        return;
    };
    for (entry, src, name, typed) in [
        #[cfg(feature = "js")]
        ("sum.js", JS, "sum", false),
        #[cfg(feature = "js")]
        ("sum.ts", "function sum(n: number): number { let x: number = 0; for(let i=0;i<n;++i) x += i; return x; } console.log(sum(20));", "sum", cfg!(feature = "typed")),
        #[cfg(feature = "luau")]
        ("sum.luau", "local function sum(n: number): number\n local x = 0\n for i=0,n-1 do x += i end\n return x\nend\nprint(sum(20))", "sum", true),
        #[cfg(feature = "gdscript")]
        ("sum.gd", "extends RefCounted\nfunc sum(n: int) -> int:\n\tvar x: int = 0\n\tfor i in range(n):\n\t\tx += i\n\treturn x\nfunc main():\n\tprint(sum(20))", "sum", true),
        #[cfg(feature = "py")]
        ("sum.py", "def sum_n(n):\n    s = 0\n    for i in range(n): s += i\n    return s\nprint(sum_n(20))", "sum_n", false),
        #[cfg(feature = "pascal")]
        ("sum.pas", "function Sum(n: Integer): Integer;\nvar i: Integer;\nbegin\n  Result := 0;\n  for i := 0 to n - 1 do Result := Result + i;\nend;\nbegin\n  WriteLn(IntToStr(Sum(20)));\nend.", "Sum", true),
    ] {
        f.write(entry, src);
        f.check(entry, name, typed);
        match entry {
            "sum.ts" | "sum.luau" if typed => {
                let jit = f.standalone(entry, name).jit().unwrap();
                // SAFETY: number -> number, using the C ABI.
                let sum: extern "C" fn(f64) -> f64 =
                    unsafe { std::mem::transmute(jit.address(name).unwrap()) };
                assert_eq!(sum(20.0), 190.0);
                assert_eq!(sum(-1.0), 0.0);
            }
            "sum.pas" => {
                let jit = f.standalone(entry, name).jit().unwrap();
                // SAFETY: Pascal Script represents integers as signed 64-bit values.
                let sum: extern "C" fn(i64) -> i64 =
                    unsafe { std::mem::transmute(jit.address(name).unwrap()) };
                assert_eq!(sum(20), 190);
                assert_eq!(sum(-1), 0);
            }
            _ => {}
        }
    }
}

#[cfg(feature = "gdscript")]
#[test]
fn static_method_omits_the_implicit_receiver() {
    let Some(f) = Fixture::new("gd") else { return };
    f.write("math.gd", "extends RefCounted\nstatic func scale(x: float, y: float) -> float:\n\treturn x * y + 3.5\n");
    let jit = f.standalone("math.gd", "scale").jit().unwrap();
    // SAFETY: both GDScript floats and the result are double precision.
    let scale: extern "C" fn(f64, f64) -> f64 =
        unsafe { std::mem::transmute(jit.address("scale").unwrap()) };
    assert_eq!(scale(2.0, 4.0), 11.5);
}

#[cfg(feature = "luau")]
#[test]
fn live_handles_survive_collection_and_descending_loops_work() {
    let Some(f) = Fixture::new("gc") else { return };
    f.write(
        "tables.luau",
        r#"local function keep(t, n: number)
    for k=1,n do
        t = { x = t.x + 1 }
        if k%10==0 then collectgarbage() end
    end
    return t.x
end
local function count(n: number): number
    local s = 0
    for i=n,1,-1 do s += i end
    return s
end
print(keep({x=3}, 500))
print(count(20))"#,
    );
    f.success(&["compile", "tables.luau", "--backend", "llvm"]);
    let (out, log) = f.success(&["--llvm-bitcode", "tables.bc", "tables.luau"]);
    assert_eq!(out.trim(), "503\n210", "{log}");
    assert!(log.contains("keep: installed LLVM code"), "{log}");
    let jit = f.standalone("tables.luau", "count").jit().unwrap();
    // SAFETY: a single numeric parameter and a numeric result.
    let count: extern "C" fn(f64) -> f64 =
        unsafe { std::mem::transmute(jit.address("count").unwrap()) };
    assert_eq!(count(20.0), 210.0);
    assert_eq!(count(0.0), 0.0);
    assert_eq!(count(f64::NAN), 0.0);
}

#[cfg(feature = "node")]
#[cfg(feature = "typed")]
#[test]
fn commonjs_jsdoc_matches_dynamic_function_offsets() {
    let Some(f) = Fixture::new("jsdoc") else {
        return;
    };
    f.write(
        "doc.cjs",
        "/** @param {number} x */\nfunction triple(x) { return x * 3; }\nconsole.log(triple(5));",
    );
    let (report, _) = f.success(&["compile", "doc.cjs", "--backend", "llvm"]);
    assert!(report.contains("1 guarded parameter"), "{report}");
    let (out, log) = f.success(&["--llvm-bitcode", "doc.bc", "doc.cjs"]);
    assert_eq!(out.trim(), "15");
    assert!(log.contains("triple: installed LLVM code"), "{log}");
    let (out, log) = f.success(&["--llvm", "doc.cjs"]);
    assert_eq!(out.trim(), "15");
    assert!(log.contains("triple: installed LLVM code"), "{log}");
}

#[cfg(feature = "typed")]
#[test]
fn bitwise_exports_keep_ecmascript_conversion_semantics() {
    let Some(f) = Fixture::new("bits") else {
        return;
    };
    f.write(
        "bits.ts",
        "export function shift(x: number, n: number): number { return x >>> n; }",
    );
    let jit = f.standalone("bits.ts", "shift").jit().unwrap();
    // SAFETY: two TypeScript numbers return an unsigned result as a number.
    let shift: extern "C" fn(f64, f64) -> f64 =
        unsafe { std::mem::transmute(jit.address("shift").unwrap()) };
    assert_eq!(shift(-1.0, 0.0), 4_294_967_295.0);
    assert_eq!(shift(4_294_967_305.8, 33.0), 4.0);
    assert_eq!(shift(-42.75, -1.0), 1.0);
    assert_eq!(shift(f64::NAN, 4.0), 0.0);
    assert_eq!(shift(f64::INFINITY, 4.0), 0.0);
}

#[cfg(feature = "typed")]
#[test]
fn typescript_module_guards_and_dynamic_callers() {
    let Some(f) = Fixture::new("ts") else { return };
    f.write(
        "add.mts",
        "export function add(x: number, y: number) { return x + y; }",
    );
    f.write(
        "entry.mjs",
        "import {add} from './add.mts'; console.log(add(4,5)); console.log(add('a', 'b'));",
    );
    let (msg, _) = f.success(&["compile", "entry.mjs", "--backend", "llvm"]);
    assert!(msg.contains("2 guarded parameters"), "{msg}");
    let (out, log) = f.success(&["--llvm-bitcode", "entry.bc", "entry.mjs"]);
    assert_eq!(out.trim(), "9\nab", "{log}");
    assert!(log.contains("add: installed LLVM code"), "{log}");
    let m = f.standalone("entry.mjs", "add");
    let ir = m.ir().unwrap();
    assert!(ir.contains("fadd double") && !ir.contains("call "), "{ir}");
    let jit = m.jit().unwrap();
    // SAFETY: two TypeScript numbers return a number via the direct C ABI.
    let add: extern "C" fn(f64, f64) -> f64 =
        unsafe { std::mem::transmute(jit.address("add").unwrap()) };
    assert_eq!(add(4.5, 5.25), 9.75);
    if Module::new("probe")
        .unwrap()
        .set_target("armv5te-none-eabi")
        .is_ok()
    {
        f.success(&[
            "compile",
            "entry.mjs",
            "--backend",
            "llvm",
            "--llvm-function",
            "add",
            "--target",
            "armv5te-none-eabi",
            "--emit",
            "obj",
            "-o",
            "arm.o",
        ]);
        let obj = fs::read(f.0.join("arm.o")).unwrap();
        assert!(obj.starts_with(b"\x7fELF\x01\x01"));
        assert_eq!(u16::from_le_bytes([obj[18], obj[19]]), 40);
        f.success(&[
            "compile",
            "entry.mjs",
            "--backend",
            "llvm",
            "--llvm-function",
            "add",
            "--target",
            "armv6k-none-eabihf",
            "--llvm-cpu",
            "mpcore",
            "--llvm-features",
            "+vfp2",
            "--emit",
            "obj",
            "-o",
            "arm11.o",
        ]);
        let obj = fs::read(f.0.join("arm11.o")).unwrap();
        assert!(obj.starts_with(b"\x7fELF\x01\x01"));
        assert!(!String::from_utf8_lossy(&obj).contains("__aeabi_dadd"));
    }
    f.write(
        "effects.ts",
        "function effect(x: number) { console.log(x); return x; }",
    );
    let out = f.run(&[
        "compile",
        "effects.ts",
        "--backend",
        "llvm",
        "--llvm-function",
        "effect",
    ]);
    assert!(!out.status.success());
    assert!(!f.0.join("effects.bc").exists());
}

#[cfg(feature = "js")]
#[test]
fn explicit_parameters_only_specialize_standalone_numeric_calls() {
    let Some(f) = Fixture::new("parameters") else {
        return;
    };
    f.write("add.js", "function add(x, y) { return x + y; }");
    let base = ["compile", "add.js", "--backend", "llvm"];
    let export = [base.as_slice(), &["--llvm-function", "add"]].concat();
    for args in [
        export.clone(),
        [base.as_slice(), &["--llvm-params", "f64,f64"]].concat(),
        [&export[..], &["--llvm-params", "f64"]].concat(),
        [&export[..], &["--llvm-params", "i64,f64"]].concat(),
        [&export[..], &["--llvm-params", "f64,"]].concat(),
    ] {
        assert!(!f.run(&args).status.success(), "{args:?}");
        assert!(!f.0.join("add.bc").exists());
    }
    let opts = ["--llvm-params", "f64,f64"];
    f.success(&[&export[..], &opts].concat());
    let bytes = fs::read(f.0.join("add.bc")).unwrap();
    let module = Module::from_bitcode(&bytes).unwrap();
    assert_eq!(module.functions(), ["add"]);
    assert!(module.ir().unwrap().contains("fadd double"));

    #[cfg(feature = "typed")]
    {
        f.write(
            "typed.js",
            "/** @param {number} x */\nfunction identity(x) { return x; }",
        );
        let out = f.run(&[
            "compile",
            "typed.js",
            "--backend",
            "llvm",
            "--llvm-function",
            "identity",
            "--llvm-params",
            "i32",
        ]);
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("requires F64"));
    }
}

#[cfg(feature = "py")]
#[test]
fn python_explicit_float_calls_keep_dynamic_guards_in_the_vm() {
    let Some(f) = Fixture::new("python-signature") else {
        return;
    };
    f.write(
        "move.py",
        "def move(x: float, y: float) -> float:\n    return x + y\nprint(move('a', 'b'))\n",
    );
    let args = [
        "compile",
        "move.py",
        "--backend",
        "llvm",
        "--llvm-function",
        "move",
    ];
    assert!(!f.run(&args).status.success());
    f.success(&[&args[..], &["--llvm-params", "f64,f64"]].concat());
    let m = Module::from_bitcode(&fs::read(f.0.join("move.bc")).unwrap()).unwrap();
    assert!(m.ir().unwrap().contains("fadd double"));
    let jit = m.jit().unwrap();
    // SAFETY: two native double arguments return a double.
    let update: extern "C" fn(f64, f64) -> f64 =
        unsafe { std::mem::transmute(jit.address("move").unwrap()) };
    assert_eq!(update(3.75, -1.5), 2.25);
    let (out, _) = f.success(&["--llvm", "move.py"]);
    assert_eq!(out.trim(), "ab");

    // Python division can raise even with known float parameter types.
    f.write("move.py", "def move(x, y):\n    return x / y\n");
    let err = f.run(&[&args[..], &["--llvm-params", "f64,f64"]].concat());
    assert!(!err.status.success());
}

#[cfg(any(feature = "js", feature = "luau", feature = "gdscript", feature = "py", feature = "pascal"))]
#[test]
fn standalone_record_uses_named_slots_on_every_source_frontend() {
    let Some(f) = Fixture::new("record-bindings") else {
        return;
    };
    for (entry, source) in [
        #[cfg(feature = "js")]
        ("body.js", "export function integrate(body) { body.x = body.x + body.speed; return body.x; }"),
        #[cfg(feature = "js")]
        ("body.ts", "export function integrate(body: {x: number, speed: number}): number { body.x = body.x + body.speed; return body.x; }"),
        #[cfg(feature = "luau")]
        ("body.lua", "local function integrate(body)\n body.x = body.x + body.speed\n return body.x\nend\nreturn integrate"),
        #[cfg(feature = "luau")]
        ("body.luau", "local function integrate(body: {x: number, speed: number}): number\n body.x = body.x + body.speed\n return body.x\nend\nreturn integrate"),
        #[cfg(feature = "gdscript")]
        ("body.gd", "extends Node\nstatic func integrate(body):\n    body.x = body.x + body.speed\n    return body.x\n"),
        #[cfg(feature = "py")]
        ("body.py", "def integrate(body):\n    body.x = body.x + body.speed\n    return body.x\n"),
        #[cfg(feature = "pascal")]
        ("body.pas", "program P;\ntype B = record x, speed: Double; end;\nfunction integrate(var body: B): Double;\nbegin body.x := body.x + body.speed; Result := body.x; end;\nbegin end."),
    ] {
        f.write(entry, source);
        f.record(entry);
    }
}

#[cfg(feature = "js")]
#[test]
fn standalone_record_cannot_escape_or_become_a_number() {
    let Some(f) = Fixture::new("record-errors") else {
        return;
    };
    let args = [
        "compile",
        "body.js",
        "--backend",
        "llvm",
        "--llvm-function",
        "integrate",
    ];
    f.write("body.js", "function integrate(body) { return body.x; }");
    for layout in ["", "x,x", "x,1bad", "y", "x,,y"] {
        assert!(
            !f.run(&[&args[..], &["--llvm-record", layout]].concat())
                .status
                .success(),
            "{layout:?}"
        );
    }
    assert!(!f
        .run(&[
            "compile",
            "body.js",
            "--backend",
            "llvm",
            "--llvm-record",
            "x"
        ])
        .status
        .success());
    for src in [
        "return body;",
        "return body + 1;",
        "return body.x + body;",
        "return body.x === body;",
        "return body.x | body;",
        "if (body) return body.x; return 0;",
        "body.x = body; return 1;",
        "body.x = true; return body.x;",
        "return body.other;",
        "return body.work();",
        "return 1;",
    ] {
        f.write("body.js", &format!("function integrate(body) {{ {src} }}"));
        assert!(
            !f.run(&[&args[..], &["--llvm-record", "x"]].concat())
                .status
                .success(),
            "{src}"
        );
    }
    #[cfg(feature = "typed")]
    {
        f.write(
            "body.js",
            "/** @param {number} body */\nfunction integrate(body) { return body.x; }",
        );
        let bad = f.run(&[&args[..], &["--llvm-record", "x"]].concat());
        assert!(!bad.status.success());
        assert!(String::from_utf8_lossy(&bad.stderr).contains("conflicts"));
    }
    #[cfg(feature = "pascal")]
    {
        f.write("copy.pas", "program P; type B = record x: Double; end;\nfunction integrate(body: B): Double;\nbegin body.x := 7.0; Result := body.x; end;\nbegin end.");
        let bad = f.run(&[
            "compile",
            "copy.pas",
            "--backend",
            "llvm",
            "--llvm-function",
            "integrate",
            "--llvm-record",
            "x",
        ]);
        assert!(!bad.status.success());
        assert!(String::from_utf8_lossy(&bad.stderr).contains("var record"));
    }
}

#[cfg(feature = "js")]
#[test]
fn standalone_record_flows_through_branches_with_scalar_arguments() {
    let Some(f) = Fixture::new("record-flow") else {
        return;
    };
    f.write("step.js", "export function step(a, delta) { const b = a; if (delta > 0) { b.x = a.x + delta; } return b.x; }");
    let (out, _) = f.success(&[
        "compile",
        "step.js",
        "--backend",
        "llvm",
        "--llvm-function",
        "step",
        "--llvm-record",
        "x",
        "--llvm-params",
        "f64",
    ]);
    assert!(out.contains("C ABI step(F64*, F64) -> F64"));
    let m = Module::from_bitcode(&fs::read(f.0.join("step.bc")).unwrap()).unwrap();
    let jit = m.jit().unwrap();
    // SAFETY: the C caller passes a live double pointer and a double.
    let step: extern "C" fn(*mut f64, f64) -> f64 =
        unsafe { std::mem::transmute(jit.address("step").unwrap()) };
    let mut x = 1.0;
    assert_eq!(step(&mut x, -1.0), 1.0);
    assert_eq!(step(&mut x, 0.125), 1.125);
    assert_eq!(x, 1.125);
}

#[cfg(feature = "js")]
#[test]
fn standalone_record_arguments_may_alias_and_cannot_escape() {
    let Some(f) = Fixture::new("record-pairs") else {
        return;
    };
    let base = [
        "compile",
        "pair.js",
        "--backend",
        "llvm",
        "--llvm-function",
        "step",
    ];
    let layout = ["--llvm-record", "speed,x"];
    let count = ["--llvm-record-count", "2"];
    let params = ["--llvm-params", "f64"];
    let args = [&base[..], &layout, &count, &params].concat();
    f.write(
        "pair.js",
        r#"export function step(a, b, delta) {
        const first = delta < 0 ? b : a;
        first.x = first.x + b.speed;
        b.x = b.x + delta;
        return a.x + b.x;
    }"#,
    );
    let (out, _) = f.success(&args);
    assert!(out.contains("C ABI step(F64*, F64*, F64) -> F64"), "{out}");
    let m = Module::from_bitcode(&fs::read(f.0.join("pair.bc")).unwrap()).unwrap();
    let jit = m.jit().unwrap();
    // SAFETY: both pointers cover the declared two doubles, including
    // when the same array is passed twice. No aliasing promises are made.
    let step: unsafe extern "C" fn(*mut f64, *mut f64, f64) -> f64 =
        unsafe { std::mem::transmute(jit.address("step").unwrap()) };
    let mut a = [11.0, -0.5, 2.0, 12.0];
    let mut b = [13.0, 3.0, 4.0, 14.0];
    let x = a[1..3].as_mut_ptr();
    let y = b[1..3].as_mut_ptr();
    assert_eq!(unsafe { step(x, y, 0.5) }, 9.5);
    assert_eq!(unsafe { step(x, y, -1.0) }, 11.5);
    assert_eq!(unsafe { step(x, x, 2.0) }, 13.0);
    assert_eq!(a, [11.0, -0.5, 6.5, 12.0]);
    assert_eq!(b, [13.0, 3.0, 6.5, 14.0]);

    for n in ["0", "4", "256", "-1", "two"] {
        let flags = ["--llvm-record-count", n];
        assert!(
            !f.run(&[&base[..], &layout, &flags, &params].concat())
                .status
                .success(),
            "{n}"
        );
    }
    assert!(!f
        .run(&[&base[..], &count, &params].concat())
        .status
        .success());
    for src in [
        "a.x = b;",
        "b.x = a;",
        "return b;",
        "return a.x + b;",
        "return delta.x;",
    ] {
        f.write(
            "pair.js",
            &format!("function step(a, b, delta) {{ {src} return a.x; }}"),
        );
        assert!(!f.run(&args).status.success(), "{src}");
    }
    #[cfg(feature = "typed")]
    {
        f.write(
            "pair.ts",
            "function step(a: { x: number }, b: number, delta: number) { return a.x + delta; }",
        );
        let mut typed = args.clone();
        typed[1] = "pair.ts";
        let bad = f.run(&typed);
        assert!(!bad.status.success());
        assert!(String::from_utf8_lossy(&bad.stderr).contains("parameter 2"));
    }
    #[cfg(feature = "pascal")]
    for second in ["var b: C", "b: B"] {
        f.write("pair.pas", &format!("program P; type B = record x: Double; end; C = record speed: Double; end;\nfunction step(var a: B; {second}; delta: Double): Double;\nbegin Result := a.x + delta; end;\nbegin end."));
        let mut pas = args.clone();
        pas[1] = "pair.pas";
        let bad = f.run(&pas);
        assert!(!bad.status.success());
        assert!(String::from_utf8_lossy(&bad.stderr).contains("var record"));
    }
}

// AOT field operations must use the current prototype's cache cells.
// Change slot order and then replace a data property with an accessor.
#[cfg(feature = "js")]
const FIELDS: &str = r#"
function move(p) {
    p.x = p.x + p.dx;
    return p.x;
}
const a = {x: 1, dx: 2};
const b = {dx: 3, x: 10};
for (let i = 0; i < 32; ++i) move(a);
for (let i = 0; i < 32; ++i) move(b);
let calls = 0;
Object.defineProperty(a, "dx", {get() { ++calls; return 5; }});
console.log(move(a), move(b), calls);
"#;

#[cfg(feature = "js")]
#[test]
fn property_caches_rebind_in_a_new_process() {
    let Some(f) = Fixture::new("fields") else {
        return;
    };
    f.write("fields.js", FIELDS);
    f.success(&["compile", "fields.js", "--backend", "llvm"]);
    for args in [
        &["--llvm-bitcode", "fields.bc", "fields.js"][..],
        &["--llvm", "fields.js"][..],
    ] {
        let (out, log) = f.success(args);
        assert_eq!(out.trim(), "70 109 1", "{log}");
        assert!(log.contains("move: installed LLVM code"), "{log}");
    }
}

#[cfg(feature = "js")]
#[test]
fn linked_library_needs_no_llvm_at_runtime() {
    let Some(f) = Fixture::new("linked") else {
        return;
    };
    if Command::new("clang").arg("--version").output().is_err() {
        return;
    }
    f.write("sum.js", &format!("{JS}\n{FIELDS}"));
    f.success(&[
        "compile",
        "sum.js",
        "--backend",
        "llvm",
        "--emit",
        "obj",
        "-o",
        "sum.o",
    ]);
    let library = lumen_os::dynlib::platform_file_name("sum");
    let mut link = Command::new("clang");
    link.current_dir(&f.0)
        .args(["-shared", "sum.o", "-o", &library]);
    let linked = common::output_within(link, Duration::from_secs(60));
    assert!(
        linked.status.success(),
        "{}",
        String::from_utf8_lossy(&linked.stderr)
    );
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_lumen-cli"));
    cmd.current_dir(&f.0)
        .args(["--llvm-library", &library, "sum.js"])
        .env("LUMEN_LLVM_LIB", "this-library-does-not-exist")
        .env("LUMEN_VM_JIT", "aot-only")
        .env("LUMEN_VM_JIT_LOG", "1");
    let run = common::output_within(cmd, Duration::from_secs(60));
    let log = String::from_utf8_lossy(&run.stderr);
    assert!(run.status.success(), "{log}");
    let stdout = String::from_utf8_lossy(&run.stdout).replace('\r', "");
    assert_eq!(stdout.trim(), "190\n70 109 1", "{log}");
    assert!(log.contains("sum: installed LLVM code"), "{log}");
    assert!(log.contains("move: installed LLVM code"), "{log}");
}

#[cfg(feature = "cil")]
#[path = "../../lumen-cil/tests/support/fixture.rs"]
mod managed;

#[cfg(feature = "cil")]
#[test]
fn managed_assembly() {
    let Some(f) = Fixture::new("cil") else { return };
    let Some(path) = managed::build_for_installed_sdk(
        "cil-cli-llvm",
        r#"sealed class Body { public double x; public double speed; }
        sealed class Other { public double speed; public double x; }
        struct Triple {
            public float X, Y, Z;
            public Triple(float x, float y, float z) { X = x; Y = y; Z = z; }
            public float Dot(Triple b) => X * b.X + Y * b.Y + Z * b.Z;
            [System.Runtime.CompilerServices.MethodImpl(System.Runtime.CompilerServices.MethodImplOptions.NoInlining)]
            private Triple Shift(Triple v, float dt) {
                X += dt * v.X;
                return new Triple(X, Y + dt * v.Y, Z + dt * v.Z);
            }
            public Triple Cross(Triple b) =>
                new Triple(Y * b.Z - Z * b.Y, Z * b.X - X * b.Z, X * b.Y - Y * b.X);
        }
        struct BodyState {
            public System.Numerics.Vector3 Position, Velocity;
            public float Mass;
        }
        struct HasObject { public object Obj; public int Num; }
        static class Buffer<T> where T : struct {
            [System.Runtime.CompilerServices.MethodImpl(System.Runtime.CompilerServices.MethodImplOptions.NoInlining)]
            public static T Replace<U>(ref T current, T updated, U unused) where U : struct {
                T old = current;
                current = updated;
                return old;
            }
        }
        class StrictInitialization {
            static StrictInitialization() { System.Console.WriteLine("initialized"); }
            public static int ReadInitialized(int x) => x + 1;
        }
        class Test {
        [System.Runtime.CompilerServices.UnsafeAccessor(System.Runtime.CompilerServices.UnsafeAccessorKind.Method, Name = "Shift")]
        public static extern Triple PrivateStep(ref Triple receiver, Triple v, float dt);
        [System.Runtime.CompilerServices.MethodImpl(System.Runtime.CompilerServices.MethodImplOptions.NoInlining)]
        static System.Numerics.Vector3 Separate(System.Numerics.Vector3 p, System.Numerics.Vector3 v, float dt)
            => p + v * dt;
        public static System.Numerics.Vector3 Step(System.Numerics.Vector3 p, System.Numerics.Vector3 v, float dt)
            => Separate(p, v, dt);
        public static void Simulate(ref BodyState body, float dt, int count) {
            for (int i = 0; i < count; ++i) {
                body.Position = Separate(body.Position, body.Velocity, dt);
                if (body.Position.Y < 0) body.Velocity.Y = -body.Velocity.Y;
            }
        }
        [System.Runtime.CompilerServices.MethodImpl(System.Runtime.CompilerServices.MethodImplOptions.NoInlining)]
        static void Set(ref Triple p, float y) { p.Y = y; }
        public static Triple Alias(Triple p, ref Triple a, ref Triple b) {
            Set(ref a, 17);
            p.X = Read(ref b);
            return p;
        }
        [System.Runtime.CompilerServices.MethodImpl(System.Runtime.CompilerServices.MethodImplOptions.NoInlining)]
        static T Copy<T>(T value) where T : struct => value;
        public static float GenericTail(float x) => Copy(x);
        public static float BranchTail(float x) {
            if (x >= 0) return x + 1;
            return Copy(-x);
        }
        public static float GenericStep(float x) {
            var a = Copy(new System.Numerics.Vector3(x, 4, 8));
            var b = Copy(new System.Numerics.Vector2(3, 5));
            var next = new System.Numerics.Vector3(Copy(x * 2), b.X, 2);
            var old = Buffer<System.Numerics.Vector3>.Replace(ref a, next, b);
            return old.X + a.X + a.Y + b.Y;
        }
        static float Unused<T>(float x) => x;
        public static float ManagedGeneric(float x) => Unused<string>(x);
        public static int UnsafeLayout(ref HasObject value) => value.Num;
        public static int Recursive(int n) => n > 0 ? 1 + Recursive(n - 1) : 0;
        public static float AreaSquared(float x, float y, float z) {
            var a = new Triple(x, y, z);
            var b = new Triple(2, -1, 3);
            var c = a.Cross(b);
            return c.Dot(c);
        }
        static System.Numerics.Vector3 Advance(System.Numerics.Vector3 p, System.Numerics.Vector3 velocity, float step)
            => p + velocity * step;
        public static float Update(float step, int count) {
            var p = new System.Numerics.Vector3(1, 2, 3);
            var axis = System.Numerics.Vector3.UnitY;
            for (int i = 0; i < count; ++i) p = Advance(p, axis, step);
            return p.Y;
        }
        public static float Integrate(float speed, float dt, int count) {
            var p = new System.Numerics.Vector3(1, 2, 3);
            var v = new System.Numerics.Vector3(speed, -0.5f, 0.25f);
            for (int i = 0; i < count; ++i) {
                p += v * dt;
                v -= p * dt;
            }
            return p.X - p.Y + p.Z + v.Y;
        }
        public static float Direction(float x, float y) {
            var unit = System.Numerics.Vector3.Normalize(new System.Numerics.Vector3(x, y, 0));
            return System.Numerics.Vector3.Reflect(unit, System.Numerics.Vector3.UnitY).Y;
        }
        public static float FrameworkArea(float x, float y, float z) {
            var a = new System.Numerics.Vector3(x, y, z);
            var b = new System.Numerics.Vector3(2, -1, 3);
            var c = System.Numerics.Vector3.Cross(a, b);
            return System.Numerics.Vector3.Dot(c, c);
        }
        [System.Runtime.CompilerServices.MethodImpl(System.Runtime.CompilerServices.MethodImplOptions.NoInlining)]
        static float Read(ref Triple value) => value.Y;
        public static double integrate(Body body) { body.x = body.x + body.speed; return body.x; }
        public static double Mixed(Body a, Other b) => a.x + b.speed;
        public static int Scale(int x, int y) => x * y + 3;
        public static int Flip(int x) => unchecked(-x);
        public static float Reverse(float x) => -x;
        public static int Narrow(int x) => unchecked((sbyte)x);
        public static int ToInteger(float x) => unchecked((int)x);
        public static float ToSingle(int x) => (float)x;
        public static double lumen_move(double position, double speed) {
            double next = position + speed;
            if (next >= 256) return next - 256;
            return next;
        }
        public static bool AtMost(double x, double y) => x <= y;
        public static bool AtLeast(double x, double y) => x >= y;
        public static int MinBits(int a, int b) => System.BitConverter.SingleToInt32Bits(
            System.MathF.Min(System.BitConverter.Int32BitsToSingle(a), System.BitConverter.Int32BitsToSingle(b)));
        public static long MaxBits(long a, long b) => System.BitConverter.DoubleToInt64Bits(
            System.Math.Max(System.BitConverter.Int64BitsToDouble(a), System.BitConverter.Int64BitsToDouble(b)));
        public static double Root(double x) => double.IsNaN(x) ? -1.0 : System.Math.Sqrt(System.Math.Abs(x));
        public static int Nonzero(int x) => x == 0 ? 7 : -3;
        public static long Sum(long n) {
            long s = 0;
            for (long i = 0; i < n; ++i) s += i;
            return s;
        }
        [System.Runtime.CompilerServices.MethodImpl(System.Runtime.CompilerServices.MethodImplOptions.NoInlining)]
        public static string Text() => "a\ud800\0\udfff";
        public static int Walk(int[] root, int left, int value) {
            if (left == 0) return root[0] + value;
            if (left == 64) System.GC.Collect();
            return Walk(root, left - 1, value + left);
        }
        [System.Runtime.CompilerServices.MethodImpl(System.Runtime.CompilerServices.MethodImplOptions.NoInlining)]
        public static int Guarded(int[] root, int count) {
            try {
                if (count < 0) return -1;
                if (count == 0) return root[0];
                if (count == 1) return 1;
                return Walk(root, count, 0);
            } finally { root[1]++; }
        }
        public static void Main() {
            var v = new Triple(1, 2, 3);
            var start = v;
            var moved = PrivateStep(ref start, v, 2);
            if (start.X != 3 || start.Y != 2 || moved.X != 3 || moved.Y != 6 || moved.Z != 9)
                throw new System.Exception();
            var position = new System.Numerics.Vector3(1, 0.25f, 0);
            var velocity = new System.Numerics.Vector3(1, -2, 3);
            var actor = new BodyState { Position = position, Velocity = velocity, Mass = 83 };
            Simulate(ref actor, 0.5f, 3);
            if (actor.Position.Y != 1.25f || actor.Velocity.Y != 2 || actor.Mass != 83
                || Step(position, velocity, 0.5f).Z != 1.5f) throw new System.Exception();
            if (Read(ref v) != 2 || AreaSquared(1, 2, 3) != 115 || FrameworkArea(1, 2, 3) != 115
                || Update(.25f, 4) != 3 || Direction(3, 4) != -.8f)
                throw new System.Exception();
            if (GenericStep(5) != 23 || ManagedGeneric(7) != 7 || GenericTail(4) != 4 ||
                BranchTail(-3) != 3 || BranchTail(2) != 3) throw new System.Exception();
            if (Flip(42) != -42 || Reverse(1.0f) != -1.0f) throw new System.Exception();
            if (lumen_move(255.5, 1) != 0.5 || AtMost(double.NaN, 1) || AtLeast(1, double.NaN))
                throw new System.Exception();
            if (MinBits(0, int.MinValue) != int.MinValue || MaxBits(long.MinValue, 0) != 0
                || Root(double.NaN) != -1 || Root(-4) != 2) throw new System.Exception();
            var root = new[] { 37, 0 };
            if (Guarded(root, 2048) != 2098213 || root[1] != 1
                || Guarded(root, 128) != 8293 || root[1] != 2) throw new System.Exception();
            for (int i = 0; i < 128; i++) {
                if (Guarded(root, -1) != -1 || Guarded(root, 0) != 37 || Guarded(root, 1) != 1)
                    throw new System.Exception();
            }
            if (root[1] != 386) throw new System.Exception();
            var text = Text();
            if (text.Length != 4 || text[1] != 0xd800 || text[2] != 0 || text[3] != 0xdfff ||
                !object.ReferenceEquals(text, Text())) throw new System.Exception();
            System.Console.WriteLine(Sum(20));
        }
    }"#,
    ) else { return };
    let dll = path.to_str().unwrap();
    f.check(dll, "Test::Sum", true);
    // The byref call keeps Main's frame alive. Its layout must resolve in
    // the loading process even when its index differs from the compiler's.
    for args in [
        &["--llvm-stats", "--llvm-bitcode", "app.bc", dll][..],
        &["--llvm", "--llvm-stats", dll][..],
    ] {
        let (output, log) = f.success(args);
        assert_eq!(output.trim(), "190");
        assert!(log.contains("Test::Main: installed LLVM code"), "{log}");
        assert_eq!(log.matches("Test::Main: entered LLVM code").count(), 1, "{log}");
        if args[0] == "--llvm" {
            // Text is a non-numeric helper called twice. Count one entry
            // whether Main enters it directly or via the interpreter.
            assert_eq!(log.matches("Test::Text: entered LLVM code").count(), 1, "{log}");
        }
        let summary = log.lines().find(|line| line.starts_with("[llvm-stats] ")).expect("execution counters");
        let counter = |name: &str| {
            summary.split_whitespace().find_map(|s| s.strip_prefix(name))
                .and_then(|n| n.parse::<u64>().ok()).unwrap()
        };
        assert!(counter("vm_entries=") > 0 && counter("numeric_sites=") > 0, "{log}");
        assert!(counter("numeric_calls=") >= 3, "{log}");
        // The native tail loop should not need one interpreter transfer
        // per recursive step, including across a managed collection.
        assert!(counter("tail_calls=") >= 2048, "{log}");
        // Every early return in Guarded shares its final landing, so
        // repeated cleanup should not cause a VM transfer per call.
        assert!(counter("resumed=") < 128, "{log}");
        assert_eq!(counter("numeric_attempts="), counter("numeric_calls=") + counter("numeric_fallbacks="));
        assert_eq!(counter("vm_entries="), counter("resumed=") + counter("completed=")
            + counter("guard_failures=") + counter("exceptions=") + counter("suspended="));
    }
    let jit = f.standalone(dll, "MinBits").jit().unwrap();
    // SAFETY: integer parameters and result carry raw single-precision bits.
    let min: extern "C" fn(u32, u32) -> u32 =
        unsafe { std::mem::transmute(jit.address("MinBits").unwrap()) };
    let nan = 0xffc0_1234;
    assert_eq!(min(0, 1 << 31), 1 << 31);
    assert_eq!(min(1 << 31, 0), 1 << 31);
    assert_eq!(min(nan, nan + 1), nan);
    assert_eq!(min(1, nan), nan);
    assert_eq!(min(2.0_f32.to_bits(), (-1.0_f32).to_bits()), (-1.0_f32).to_bits());
    let jit = f.standalone(dll, "MaxBits").jit().unwrap();
    // SAFETY: the corresponding 64-bit C ABI uses integer registers.
    let max: extern "C" fn(u64, u64) -> u64 =
        unsafe { std::mem::transmute(jit.address("MaxBits").unwrap()) };
    let nan = 0x7ff8_0123_4567_89ab;
    assert_eq!(max(1 << 63, 0), 0);
    assert_eq!(max(0, 1 << 63), 0);
    assert_eq!(max(nan, nan + 1), nan);
    assert_eq!(max(1, nan), nan);
    let jit = f.standalone(dll, "Root").jit().unwrap();
    // SAFETY: one double input and one double result.
    let root: extern "C" fn(f64) -> f64 =
        unsafe { std::mem::transmute(jit.address("Root").unwrap()) };
    assert_eq!(root(f64::NAN), -1.0);
    assert_eq!(root(-4.0), 2.0);
    // A terminal direct call has no ordinary continuation. It must return
    // independently even in a method with another, ordinary return path.
    for name in ["GenericTail", "BranchTail"] {
        let m = f.standalone(dll, name);
        let jit = m.jit().unwrap();
        // SAFETY: both entries accept and return one native f32.
        let tail: extern "C" fn(f32) -> f32 = unsafe { std::mem::transmute(jit.address(name).unwrap()) };
        for x in [-12.5_f32, -0.0, 0.0, 7.25] {
            let expected = if name == "GenericTail" { x } else if x >= 0.0 { x + 1.0 } else { -x };
            assert_eq!(tail(x).to_bits(), expected.to_bits(), "{name}({x})");
        }
    }
    // Three different native layouts share the same Copy<T> definition.
    // Replace<U> also needs its declaring type's argument and an aliased ref.
    let m = f.standalone(dll, "GenericStep");
    let ir = m.ir().unwrap();
    assert!(ir.contains("noinline") && !ir.contains("lumen_symbol_"), "{ir}");
    let jit = m.jit().unwrap();
    // SAFETY: GenericStep is a static method with one float input and result.
    let step: extern "C" fn(f32) -> f32 =
        unsafe { std::mem::transmute(jit.address("GenericStep").unwrap()) };
    for x in [-9.0, 0.0, 5.0, 17.25] {
        assert_eq!(step(x), x * 3.0 + 8.0);
    }
    // No original RVA. The accessor must generate a real unboxed body,
    // find its private callee and preserve both its receiver and return ABI.
    let jit = f.standalone(dll, "Test::PrivateStep").jit().unwrap();
    // SAFETY: two triples backed by three floats and a distinct output buffer.
    let private: extern "C" fn(*mut f32, *const f32, f32, *mut f32) =
        unsafe { std::mem::transmute(jit.address("PrivateStep").unwrap()) };
    let mut origin = [1.0, 2.0, 3.0];
    let velocity = [1.0, 2.0, 3.0];
    let mut moved = [0.0; 3];
    private(origin.as_mut_ptr(), velocity.as_ptr(), 2.0, moved.as_mut_ptr());
    assert_eq!(origin, [3.0, 2.0, 3.0]);
    assert_eq!(moved, [3.0, 6.0, 9.0]);

    let m = f.standalone(dll, "Test::Step");
    let ir = m.ir().unwrap();
    assert!(ir.contains("noinline") && ir.contains("call ") && ir.contains("@lumen_local_"), "{ir}");
    assert!(!ir.contains("lumen_symbol_") && !ir.contains("alloca "), "{ir}");
    let jit = m.jit().unwrap();
    // SAFETY: two borrowed input buffers contain three native floats, the
    // output has the same layout. The by-value input may alias the result.
    let advance: extern "C" fn(*const f32, *const f32, f32, *mut f32) =
        unsafe { std::mem::transmute(jit.address("Step").unwrap()) };
    let mut p = [1.0, 2.0, 3.0];
    let v = [2.0, -4.0, 6.0];
    advance(p.as_ptr(), v.as_ptr(), 0.25, p.as_mut_ptr());
    assert_eq!(p, [1.5, 1.0, 4.5]);
    advance(p.as_ptr(), v.as_ptr(), f32::NAN, p.as_mut_ptr());
    assert!(p.iter().all(|n| n.is_nan()));

    let jit = f.standalone(dll, "Simulate").jit().unwrap();
    // SAFETY: BodyState contains two vectors and one mass in storage order.
    let simulate: extern "C" fn(*mut f32, f32, i32) =
        unsafe { std::mem::transmute(jit.address("Simulate").unwrap()) };
    let mut body = [1.0, 0.25, 0.0, 1.0, -2.0, 3.0, 83.0];
    let initial = body;
    simulate(body.as_mut_ptr(), 1.0, 0);
    assert_eq!(body, initial);
    simulate(body.as_mut_ptr(), 0.5, 3);
    assert_eq!(body, [2.5, 1.25, 4.5, 1.0, 2.0, 3.0, 83.0]);

    let jit = f.standalone(dll, "Alias").jit().unwrap();
    // SAFETY: these four three-float arguments exercise by-value copies,
    // aliasing mutable borrows and a separate return buffer.
    let alias: extern "C" fn(*const f32, *mut f32, *mut f32, *mut f32) =
        unsafe { std::mem::transmute(jit.address("Alias").unwrap()) };
    let mut source = [1.0, 2.0, 3.0];
    let mut result = [0.0; 3];
    let raw = source.as_mut_ptr();
    alias(raw, raw, raw, result.as_mut_ptr());
    assert_eq!(source, [1.0, 17.0, 3.0]);
    assert_eq!(result, [17.0, 2.0, 3.0]);
    for (name, reason) in [
        ("Recursive", "recursive"),
        ("UnsafeLayout", "managed references"),
        ("ManagedGeneric", "managed storage"),
        ("ReadInitialized", "class initialization"),
    ] {
        let failed = f.run(&["compile", dll, "--backend", "llvm", "--llvm-function", name]);
        let log = String::from_utf8_lossy(&failed.stderr);
        assert!(!failed.status.success() && log.contains(reason), "{name}: {log}");
    }

    for method in ["AreaSquared", "FrameworkArea"] {
        let area = f.standalone(dll, &format!("Test::{method}")).jit().unwrap();
        // SAFETY: the C ABI exports have three single-precision inputs and one result.
        let area_squared: extern "C" fn(f32, f32, f32) -> f32 =
            unsafe { std::mem::transmute(area.address(method).unwrap()) };
        assert_eq!(area_squared(1.0, 2.0, 3.0), 115.0);
        assert_eq!(area_squared(2.0, -1.0, 3.0), 0.0);
        assert!(area_squared(f32::NAN, 1.0, 2.0).is_nan());
    }
    let jit = f.standalone(dll, "Test::Update").jit().unwrap();
    // SAFETY: the managed loop takes an R4 and an I4 and returns an R4.
    let update: extern "C" fn(f32, i32) -> f32 =
        unsafe { std::mem::transmute(jit.address("Update").unwrap()) };
    assert_eq!(update(0.5, 0), 2.0);
    assert_eq!(update(-0.25, 16), -2.0);
    assert!(update(f32::NAN, 1).is_nan());
    #[cfg(feature = "llvm-loop-simd")]
    {
        let target = Module::new("host").unwrap().host_triple();
        f.success(&[
            "compile", dll, "--backend", "llvm", "--llvm-function", "Test::Integrate",
            "--target", &target, "--llvm-opt", "speed", "-o", "integrate.bc",
        ]);
        let m = Module::from_bitcode(&fs::read(f.0.join("integrate.bc")).unwrap()).unwrap();
        let ir = m.ir().unwrap();
        if matches!(target.split('-').next(), Some("x86_64" | "aarch64")) {
            assert!(ir.contains(" x float>") && !ir.contains("alloca "), "{ir}");
        }
        let jit = m.jit().unwrap();
        // SAFETY: the public ABI is unchanged even on a packed target.
        let integrate: extern "C" fn(f32, f32, i32) -> f32 =
            unsafe { std::mem::transmute(jit.address("Integrate").unwrap()) };
        for steps in [-1, 0, 1, 31, 1000] {
            for dt in [0.125_f32, -0.0, -0.023] {
                let mut p = [1_f32, 2.0, 3.0];
                let mut v = [0.75_f32, -0.5, 0.25];
                for _ in 0..steps {
                    for i in 0..3 {
                        p[i] += v[i] * dt;
                        v[i] -= p[i] * dt;
                    }
                }
                let expected = p[0] - p[1] + p[2] + v[1];
                assert_eq!(integrate(0.75, dt, steps).to_bits(), expected.to_bits());
            }
        }
        assert!(integrate(f32::NAN, 1.0, 1).is_nan());
    }
    let m = f.standalone(dll, "Test::Direction");
    let ir = m.ir().unwrap();
    assert!(ir.contains("llvm.sqrt.f32") && !ir.contains("alloca "), "{ir}");
    let jit = m.jit().unwrap();
    // SAFETY: the managed direction helper takes two singles and returns one.
    let direction: extern "C" fn(f32, f32) -> f32 =
        unsafe { std::mem::transmute(jit.address("Direction").unwrap()) };
    assert_eq!(direction(3.0, 4.0), -0.8);
    assert!(direction(0.0, 0.0).is_nan());
    f.record(dll);
    let bad = f.run(&[
        "compile",
        dll,
        "--backend",
        "llvm",
        "--llvm-function",
        "Mixed",
        "--llvm-record",
        "x,speed",
        "--llvm-record-count",
        "2",
    ]);
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("same class"));
    let jit = f.standalone(dll, "Test::Scale").jit().unwrap();
    // SAFETY: the managed method has two I4 arguments and one I4 result.
    let scale: extern "C" fn(i32, i32) -> i32 =
        unsafe { std::mem::transmute(jit.address("Scale").unwrap()) };
    assert_eq!(scale(5, 6), 33);
    assert_eq!(scale(i32::MAX, 2), 1);
    let jit = f.standalone(dll, "Flip").jit().unwrap();
    // SAFETY: each signature here matches the corresponding method above.
    let flip: extern "C" fn(i32) -> i32 =
        unsafe { std::mem::transmute(jit.address("Flip").unwrap()) };
    assert_eq!(flip(i32::MIN), i32::MIN);
    assert_eq!(flip(-42), 42);
    let jit = f.standalone(dll, "Reverse").jit().unwrap();
    let reverse: extern "C" fn(f32) -> f32 =
        unsafe { std::mem::transmute(jit.address("Reverse").unwrap()) };
    assert_eq!(reverse(0.0).to_bits(), (-0.0f32).to_bits());
    let jit = f.standalone(dll, "Narrow").jit().unwrap();
    let narrow: extern "C" fn(i32) -> i32 =
        unsafe { std::mem::transmute(jit.address("Narrow").unwrap()) };
    assert_eq!(narrow(0x1ff), -1);
    let jit = f.standalone(dll, "ToInteger").jit().unwrap();
    let int: extern "C" fn(f32) -> i32 =
        unsafe { std::mem::transmute(jit.address("ToInteger").unwrap()) };
    assert_eq!(int(f32::NAN), 0);
    assert_eq!(int(f32::INFINITY), i32::MAX);
    assert_eq!(int(-0.75), 0);
    let jit = f.standalone(dll, "ToSingle").jit().unwrap();
    let single: extern "C" fn(i32) -> f32 =
        unsafe { std::mem::transmute(jit.address("ToSingle").unwrap()) };
    assert_eq!(single(16_777_217), 16_777_216.0);
    let m = f.standalone(dll, "lumen_move");
    let ir = m.ir().unwrap();
    assert!(ir.contains("fcmp ") && !ir.contains("call "), "{ir}");
    let jit = m.jit().unwrap();
    // SAFETY: the exported method takes two doubles and returns a double.
    let step: extern "C" fn(f64, f64) -> f64 =
        unsafe { std::mem::transmute(jit.address("lumen_move").unwrap()) };
    assert_eq!(step(255.5, 0.5), 0.0);
    assert_eq!(step(255.5, 1.0), 0.5);
    assert_eq!(step(256.0, -1.0e-12), 256.0 - 1.0e-12);
    assert!(step(f64::NAN, 1.0).is_nan());
    let jit = f.standalone(dll, "Nonzero").jit().unwrap();
    // The branch can also consume an arbitrary I4 parameter directly.
    let nonzero: extern "C" fn(i32) -> i32 =
        unsafe { std::mem::transmute(jit.address("Nonzero").unwrap()) };
    for x in [i32::MIN, -1, 0, 1, i32::MAX] {
        assert_eq!(nonzero(x), if x == 0 { 7 } else { -3 });
    }
    for name in ["AtMost", "AtLeast"] {
        let jit = f.standalone(dll, name).jit().unwrap();
        // SAFETY: the C ABI represents the CIL comparison result as i32.
        let compare: extern "C" fn(f64, f64) -> i32 =
            unsafe { std::mem::transmute(jit.address(name).unwrap()) };
        let values = [
            f64::NEG_INFINITY,
            -0.0,
            0.0,
            1.0,
            1.0 + 1e-12,
            f64::INFINITY,
            f64::NAN,
        ];
        for x in values {
            for y in values {
                let expected = if name == "AtMost" { x <= y } else { x >= y };
                assert_eq!(compare(x, y), i32::from(expected), "{name}({x}, {y})");
            }
        }
    }
    let jit = f.standalone(dll, "Test::Sum").jit().unwrap();
    // SAFETY: the method has an I8 argument and an I8 result.
    let sum: extern "C" fn(i64) -> i64 =
        unsafe { std::mem::transmute(jit.address("Sum").unwrap()) };
    for n in [-4, 0, 1, 20, 200_000] {
        assert_eq!(sum(n), (0..n).sum::<i64>());
    }
}

#[cfg(feature = "js")]
#[test]
fn vm_optimization_levels_apply_only_when_compiling() {
    let Some(f) = Fixture::new("opt-levels") else {
        return;
    };
    f.write("sum.js", JS);
    for (mode, level, expected) in [
        ("speed", None, Some("Speed")),
        ("size", None, Some("Size")),
        ("speed", Some("balanced"), Some("Balanced")),
        ("size", Some("fast"), Some("Fast")),
        ("none", Some("speed"), None),
    ] {
        let mut cmd = f.command(&["compile", "sum.js", "--backend", "llvm", "--llvm-opt", mode]);
        cmd.env("LUMEN_OPT_STATS", "1")
            .env_remove("LUMEN_OPT_LEVEL");
        if let Some(level) = level {
            cmd.env("LUMEN_OPT_LEVEL", level);
        }
        let run = common::output_within(cmd, Duration::from_secs(60));
        let log = String::from_utf8_lossy(&run.stderr);
        assert!(run.status.success(), "{log}");
        let passes: Vec<_> = log
            .lines()
            .filter(|s| s.starts_with("lumen-opt ") && s.contains("name=\"vm:sum\""))
            .filter_map(|s| s.split_whitespace().find_map(|p| p.strip_prefix("level=")))
            .collect();
        assert_eq!(passes, expected.as_slice(), "{mode} {level:?}: {log}");

        // A saved body is looked up by its input SSA and ABI, independently
        // of the optimization policy in the consuming process.
        let mut load = f.command(&["--llvm-bitcode", "sum.bc", "sum.js"]);
        load.env("LUMEN_OPT_LEVEL", "size");
        let run = common::output_within(load, Duration::from_secs(60));
        let log = String::from_utf8_lossy(&run.stderr);
        assert!(run.status.success(), "{log}");
        assert_eq!(String::from_utf8_lossy(&run.stdout).trim(), "190");
        assert!(log.contains("sum: installed LLVM code"), "{log}");
    }
}

#[cfg(feature = "js")]
#[test]
fn formats_options_and_stale_bitcode() {
    let Some(f) = Fixture::new("formats") else {
        return;
    };
    f.write("sum.js", JS);
    f.success(&["compile", "sum.js", "--backend=llvm"]);
    let bytes = fs::read(f.0.join("sum.bc")).unwrap();
    f.success(&[
        "compile",
        "sum.js",
        "--backend",
        "llvm",
        "--emit",
        "llvm-bc",
        "-o",
        "again.bc",
    ]);
    assert_eq!(bytes, fs::read(f.0.join("again.bc")).unwrap());
    if fs::hard_link(f.0.join("sum.js"), f.0.join("alias.bc")).is_ok() {
        f.success(&["compile", "sum.js", "--backend", "llvm", "-o", "alias.bc"]);
        assert_eq!(fs::read_to_string(f.0.join("sum.js")).unwrap(), JS);
        assert_eq!(bytes, fs::read(f.0.join("alias.bc")).unwrap());
    }
    f.success(&[
        "compile",
        "sum.js",
        "--backend",
        "llvm",
        "--emit",
        "llvm-ir",
        "--llvm-opt",
        "none",
    ]);
    let ir = fs::read_to_string(f.0.join("sum.ll")).unwrap();
    assert!(ir.contains("define ") && ir.contains("_sum_"));
    f.success(&[
        "compile",
        "sum.js",
        "--backend",
        "llvm",
        "--emit",
        "obj",
        "--llvm-opt",
        "size",
        "-o",
        "sum.o",
    ]);
    assert!(!fs::read(f.0.join("sum.o")).unwrap().is_empty());
    for args in [
        &["compile", "sum.js", "--backend", "llvm", "-o", "sum.js"][..],
        &["compile", "sum.js", "--backend", "llvm", "--exe"],
        &[
            "compile",
            "sum.js",
            "--backend",
            "llvm",
            "--target",
            "armv5te-none-eabi",
        ],
        &[
            "compile",
            "sum.js",
            "--backend",
            "llvm",
            "--llvm-cpu",
            "mpcore",
        ],
        &["compile", "sum.js", "--emit", "llvm-ir"],
        &[
            "compile",
            "sum.js",
            "--backend",
            "llvm",
            "--llvm-opt",
            "bogus",
        ],
        &["--llvm-bitcode", "sum.js", "sum.js"],
    ] {
        let result = f.run(args);
        assert_eq!(result.status.code(), Some(1), "{args:?} {result:?}");
    }
    assert_eq!(fs::read_to_string(f.0.join("sum.js")).unwrap(), JS);
    f.write("sum.js", &JS.replace("x += i", "x -= i"));
    let (out, log) = f.success(&["--llvm-bitcode", "sum.bc", "sum.js"]);
    assert_eq!(out.trim(), "-190");
    assert!(!log.contains("sum: installed LLVM code"), "{log}");
}

#[cfg(feature = "luau")]
#[test]
fn typed_parameters_bail_out_before_side_effects() {
    let Some(f) = Fixture::new("guards") else {
        return;
    };
    f.write("guard.luau", "local calls = 0\nlocal function id(n: number)\n calls += 1\n return n\nend\nprint(id(4))\nprint(id('dynamic'))\nprint(calls)");
    f.success(&["compile", "guard.luau", "--backend", "llvm"]);
    for args in [
        &["--llvm", "guard.luau"][..],
        &["--llvm-bitcode", "guard.bc", "guard.luau"],
    ] {
        let (out, log) = f.success(args);
        assert_eq!(out.trim(), "4\ndynamic\n2");
        assert!(log.contains("id: installed LLVM code"), "{log}");
    }
}
