//! Language selection, disabled features, stdin, argv and exit status in the
//! default CLI and individual frontend builds.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

struct Run {
    code: Option<i32>,
    out: String,
    err: String,
}

fn script(name: &str, src: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("lumen-cli-langs-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    std::fs::write(&path, src).unwrap();
    path
}

fn run_with(args: &[&str], stdin: Option<&str>) -> Run {
    let mut child = Command::new(env!("CARGO_BIN_EXE_lumen-cli"))
        .args(args)
        .env_remove("NODE_OPTIONS")
        .env_remove("LUMEN_TIMEOUT_MS")
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn lumen-cli");
    if let Some(input) = stdin {
        let mut pipe = child.stdin.take().unwrap();
        pipe.write_all(input.as_bytes()).unwrap();
    }
    let output = lumen_os::child::output_timeout(child, Duration::from_secs(60))
        .unwrap_or_else(|error| panic!("lumen-cli {args:?} failed: {error}"));
    Run {
        code: output.status.code(),
        out: String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n"),
        err: String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n"),
    }
}

fn run(args: &[&str]) -> Run {
    run_with(args, None)
}

fn ok(r: &Run) -> &str {
    assert_eq!(r.code, Some(0), "stdout: {}\nstderr: {}", r.out, r.err);
    &r.out
}

fn path(p: &PathBuf) -> &str {
    p.to_str().unwrap()
}

#[cfg(feature = "node")]
#[test]
fn javascript_from_a_file_eval_and_stdin() {
    let f = script(
        "hello.js",
        "console.log('js', process.argv.slice(2).join(','));\n",
    );
    assert_eq!(ok(&run(&[path(&f), "a", "b"])), "js a,b\n");
    assert_eq!(ok(&run(&["-e", "console.log(6 * 7)"])), "42\n");
    assert_eq!(
        ok(&run_with(&["-"], Some("console.log('from stdin')\n"))),
        "from stdin\n"
    );
}

#[cfg(feature = "py")]
mod python {
    use super::*;

    #[test]
    fn from_a_file_eval_and_stdin() {
        let f = script("hello.py", "import sys\nprint('py', sys.argv[1:])\n");
        assert_eq!(ok(&run(&[path(&f), "a", "b"])), "py ['a', 'b']\n");
        assert_eq!(ok(&run(&["--lang", "py", "-e", "print(6 * 7)"])), "42\n");
        assert_eq!(
            ok(&run(&[
                "--lang=python",
                "-c",
                "import sys; print(sys.argv)",
                "x"
            ])),
            "['-c', 'x']\n"
        );
        assert_eq!(
            ok(&run_with(
                &["--lang", "py", "-", "q"],
                Some("import sys\nprint('stdin', sys.argv)\n")
            )),
            "stdin ['-', 'q']\n"
        );
        assert_eq!(
            ok(&run_with(&["--lang", "py"], Some("print('piped')\n"))),
            "piped\n"
        );
    }

    #[test]
    fn argv_zero_is_the_script() {
        let f = script(
            "argv.py",
            "import sys\nprint(sys.argv[0].endswith('argv.py'), sys.argv[1:])\n",
        );
        assert_eq!(
            ok(&run(&[path(&f), "--lang", "js", "-e"])),
            "True ['--lang', 'js', '-e']\n"
        );
    }

    #[test]
    fn exit_codes_and_tracebacks() {
        assert_eq!(
            run(&["--lang", "py", "-c", "import sys; sys.exit(3)"]).code,
            Some(3)
        );
        let r = run(&[
            "--lang",
            "py",
            "-c",
            "def f():\n    raise ValueError('boom')\nf()",
        ]);
        assert_eq!(r.code, Some(1));
        assert!(
            r.err.starts_with("Traceback (most recent call last):\n"),
            "{}",
            r.err
        );
        assert!(
            r.err.contains("  File \"<string>\", line 2, in f\n"),
            "{}",
            r.err
        );
        assert!(r.err.ends_with("ValueError: boom\n"), "{}", r.err);
    }

    #[test]
    fn module_flag() {
        ok(&run(&["-m", "keyword"]));
        let r = run(&["-m", "lumen_no_such_module", "--help"]);
        assert_eq!(r.code, Some(1));
        assert!(
            r.err.contains("No module named lumen_no_such_module"),
            "{}",
            r.err
        );
    }

    #[test]
    fn repl_runs_statements_and_prints_expressions() {
        let input = "x = 6\nx * 7\nfor i in range(2):\n    print(i)\n\nimport sys; sys.exit(5)\n";
        let r = run_with(&["--lang", "py", "repl"], Some(input));
        assert_eq!(r.code, Some(5), "{}", r.err);
        assert!(r.out.contains("42\n"), "{}", r.out);
        assert!(r.out.contains("0\n1\n"), "{}", r.out);
    }

    #[test]
    fn shebang_without_extension() {
        let f = script(
            "pytool",
            "#!/usr/bin/env python3\nprint('shebang', 1 + 1)\n",
        );
        assert_eq!(ok(&run(&[path(&f)])), "shebang 2\n");
    }

    #[test]
    fn compile_is_a_driver_command() {
        let r = run(&["--lang", "py", "compile", "x.py"]);
        assert_eq!(r.code, Some(2));
        assert!(
            r.err.contains(if cfg!(any(feature = "aot", feature = "llvm")) {
                "Use 'compile' directly"
            } else {
                "'compile' requires"
            }),
            "{}",
            r.err
        );
    }
}

#[cfg(feature = "luau")]
mod luau {
    use super::*;

    #[test]
    fn from_a_file_eval_and_stdin() {
        let f = script(
            "hello.luau",
            "local a, b = ...\nprint('luau', a, b, arg[1], #arg)\n",
        );
        assert_eq!(ok(&run(&[path(&f), "x", "y"])), "luau\tx\ty\tx\t2\n");
        assert_eq!(
            ok(&run(&["--lang", "luau", "-e", "print(6 * 7, ...)", "z"])),
            "42\tz\n"
        );
        assert_eq!(
            ok(&run_with(
                &["--lang", "lua", "-"],
                Some("print('from stdin')\n")
            )),
            "from stdin\n"
        );
        let lua = script("old.lua", "print(_VERSION)\n");
        assert_eq!(ok(&run(&[path(&lua)])), "Luau\n");
    }

    #[test]
    fn exit_codes_and_tracebacks() {
        assert_eq!(run(&["--lang", "luau", "-e", "os.exit(3)"]).code, Some(3));
        assert_eq!(
            run(&["--lang", "luau", "-e", "os.exit(true)"]).code,
            Some(0)
        );
        let r = run(&[
            "--lang",
            "luau",
            "-e",
            "local function f() error('boom') end\nf()",
        ]);
        assert_eq!(r.code, Some(1));
        assert!(
            r.err.starts_with("(command line):1: boom\nstacktrace:\n"),
            "{}",
            r.err
        );
        assert!(r.err.contains("[C] function error\n"), "{}", r.err);
    }

    #[test]
    fn disasm() {
        let f = script("dis.luau", "return 1 + 2\n");
        let r = run(&["--disasm", path(&f)]);
        assert!(ok(&r).starts_with("function "), "{}", r.out);
    }

    #[test]
    fn repl_prints_results() {
        let input =
            "x = 6\nx * 7\nfunction f()\nreturn 'ok'\nend\nf()\nerror('e')\nprint('after')\n";
        let r = run_with(&["--lang", "luau", "repl"], Some(input));
        assert_eq!(r.code, Some(0), "{}", r.err);
        assert!(r.out.contains("42\n"), "{}", r.out);
        assert!(r.out.contains("ok\n"), "{}", r.out);
        assert!(r.out.contains("after\n"), "{}", r.out);
        assert!(r.err.contains("stdin:1: e\n"), "{}", r.err);
    }

    #[test]
    fn shebang_without_extension() {
        let f = script("luatool", "#!/usr/bin/env lua\nprint('shebang', 1 + 1)\n");
        assert_eq!(ok(&run(&[path(&f)])), "shebang\t2\n");
    }

    #[test]
    fn lang_overrides_the_extension() {
        let f = script("really-luau.js", "print('luau says', 1 + 1)\n");
        assert_eq!(ok(&run(&["--lang", "luau", path(&f)])), "luau says\t2\n");
    }

    #[test]
    fn timeout_stops_loops_and_recursion() {
        let fib = "local function fib(n) if n < 2 then return n end return fib(n - 1) + fib(n - 2) end\n";
        for body in ["while true do end", "print(fib(60))"] {
            let src = format!("{fib}print('start')\n{body}\n");
            assert_times_out(&["--lang", "luau", "--timeout=300", "-e", src.as_str()], "lumen-luau");
        }
    }
}

/// The run stops at its `--timeout=300`: status 124, what it printed before, the CLI's message,
/// all well within the time a run without the limit would take.
#[cfg(any(feature = "luau", feature = "gdscript"))]
fn assert_times_out(args: &[&str], prog: &str) {
    let started = std::time::Instant::now();
    let r = run(args);
    assert_eq!(r.code, Some(124), "{args:?}\nstdout: {}\nstderr: {}", r.out, r.err);
    assert_eq!(r.out, "start\n", "{args:?}");
    assert!(
        r.err.contains(&format!("{prog}: script timed out after 300 ms")),
        "{args:?}: {}",
        r.err
    );
    assert!(started.elapsed() < Duration::from_secs(5), "{args:?} took {:?}", started.elapsed());
}

#[cfg(feature = "gdscript")]
mod gdscript {
    use super::*;

    #[test]
    fn runs_the_entry_method() {
        let file = script("answer.gd", "func main():\n\tprint(6 * 7)\n");
        assert_eq!(ok(&run(&[path(&file)])), "42\n");
    }

    #[test]
    fn timeout_stops_loops_and_recursion() {
        let fib = "func fib(n):\n\tif n < 2:\n\t\treturn n\n\treturn fib(n - 1) + fib(n - 2)\n";
        let bodies = [
            ("timeout-spin.gd", "\tvar i = 0\n\twhile true:\n\t\ti += 1\n"),
            ("timeout-fib.gd", "\tprint(fib(60))\n"),
        ];
        for (name, body) in bodies {
            let f = script(name, &format!("{fib}\nfunc main():\n\tprint(\"start\")\n{body}"));
            assert_times_out(&["--timeout=300", path(&f)], "lumen-gdscript");
        }
    }
}

#[cfg(feature = "pascal")]
#[test]
fn pascal_program_and_check_only() {
    let file = script("answer.pas", "program Answer; begin WriteLn(IntToStr(6 * 7)); end.\n");
    assert_eq!(ok(&run(&[path(&file)])), "42\n");
    assert_eq!(ok(&run(&["--lang", "pascal", "--check", path(&file)])), "");
}

#[cfg(feature = "node")]
#[test]
fn javascript_exit_codes_and_errors() {
    assert_eq!(run(&["-e", "process.exit(3)"]).code, Some(3));
    let r = run(&["-e", "throw new TypeError('boom')"]);
    assert_eq!(r.code, Some(1));
    assert!(r.err.contains("Uncaught TypeError: boom"), "{}", r.err);
}

#[cfg(feature = "js")]
#[test]
fn lang_overrides_the_extension_for_javascript() {
    let f = script("really-js.py", "console.log('js says', 1 + 1);\n");
    assert_eq!(ok(&run(&["--lang", "js", path(&f)])), "js says 2\n");
}

#[cfg(feature = "js")]
#[test]
fn javascript_shebang_without_extension() {
    let f = script(
        "jstool",
        "#!/usr/bin/env node\nconsole.log('node shebang');\n",
    );
    assert_eq!(ok(&run(&[path(&f)])), "node shebang\n");
}

#[test]
fn help_and_version_list_the_compiled_languages() {
    let mut langs = Vec::new();
    if cfg!(feature = "js") {
        langs.push("js");
    }
    if cfg!(feature = "py") {
        langs.push("py");
    }
    if cfg!(feature = "luau") {
        langs.push("luau");
    }
    if cfg!(feature = "gdscript") {
        langs.push("gd");
    }
    if cfg!(feature = "pascal") {
        langs.push("pascal");
    }
    let r = run(&["--version"]);
    assert!(
        ok(&r).contains(&format!("languages: {}\n", langs.join(", "))),
        "{}",
        r.out
    );
    let r = run(&["--help"]);
    assert!(
        ok(&r).contains(&format!("languages compiled in: {}\n", langs.join(", "))),
        "{}",
        r.out
    );
}

#[test]
fn unknown_language() {
    let r = run(&["--lang", "cobol", "-e", "1"]);
    assert_eq!(r.code, Some(2));
    assert!(r.err.contains("unknown language 'cobol'"), "{}", r.err);
}

#[cfg(not(feature = "py"))]
#[test]
fn python_left_out_of_the_build() {
    let r = run(&["--lang", "py", "-e", "print(1)"]);
    assert_eq!(r.code, Some(2));
    assert!(r.err.contains("built without Python support"), "{}", r.err);
}

#[cfg(not(feature = "luau"))]
#[test]
fn luau_left_out_of_the_build() {
    let f = script("left-out.luau", "print(1)\n");
    let r = run(&[path(&f)]);
    assert_eq!(r.code, Some(2));
    assert!(r.err.contains("built without Luau support"), "{}", r.err);
}

#[cfg(not(feature = "js"))]
#[test]
fn no_javascript_frontend_or_host_commands() {
    let path = script("disabled.mjs", "throw Error('must never run')");
    for args in [
        &["--lang", "js", "-e", "1"][..],
        &["--lang", "js", "--help"],
        &[path.to_str().unwrap()],
    ] {
        let r = run(args);
        assert_eq!(r.code, Some(2));
        assert!(r.err.contains("built without JavaScript support"), "{}", r.err);
    }
    for cmd in ["typed", "render"] {
        let r = run(&[cmd]);
        assert_eq!(r.code, Some(2));
        assert!(r.err.contains("requires"), "{}", r.err);
    }
    let help = run(&["--help"]);
    assert!(!ok(&help).contains("JavaScript"));
    #[cfg(feature = "llvm")]
    {
        let r = run(&["compile", path.to_str().unwrap(), "--backend", "llvm"]);
        assert_eq!(r.code, Some(1));
        assert!(r.err.contains("built without JavaScript support"), "{}", r.err);
    }
}

#[cfg(feature = "js")]
#[test]
fn js_module_preload_returns_to_the_entry_point() {
    let preload = script("preload.mjs", "globalThis.factor = 6;");
    let entry = script("main.mjs", "console.log(globalThis.factor * 7);");
    let preload = path(&preload).replace('\\', "/");
    assert_eq!(ok(&run(&["run", "--lang", "js", "--import", &preload, path(&entry)])), "42\n");
}

#[cfg(all(feature = "js", not(feature = "node")))]
#[test]
fn plain_js_can_print_and_load_es_modules_without_node_globals() {
    assert_eq!(ok(&run(&["-p", "6 * 7"])), "42\n");
    let r = run_with(
        &["--input-type=module", "-"],
        Some("console.log(typeof process, typeof require, typeof module);\n"),
    );
    assert_eq!(ok(&r), "undefined undefined undefined\n");
}


#[cfg(all(feature = "js", not(feature = "node")))]
#[test]
fn script_and_module_entries_without_node() {
    let source = script("plain.js", "console.log(typeof process, typeof require, 'export');");
    assert_eq!(ok(&run(&[path(&source)])), "undefined undefined export\n");
    script("value.js", "export const n = 7;");
    for (name, body) in [
        ("importer.js", "/* front */ import { n } from './value.js'; console.log(n * 6);"),
        ("caller.ts", "import { n } from './value.js'; const scale: number = 6; console.log(n * scale);"),
        ("plain.ts", "const value: number = 7; console.log(value * 6);"),
    ] {
        let entry = script(name, body);
        assert_eq!(ok(&run(&["--check", path(&entry)])), "");
        assert_eq!(ok(&run(&[path(&entry)])), "42\n");
    }
}

/// `--permission` and what it takes away, with the same options in every language.
mod permission {
    use super::*;

    #[cfg(feature = "luau")]
    #[test]
    fn luau() {
        let module = script("perm_mod.luau", "return 'module'\n");
        let f = script("perm.luau", "print(pcall(require, 'perm_mod'))\n");
        assert_eq!(ok(&run(&[path(&f)])), "true\tmodule\n");
        let denied = run(&["--permission", path(&f)]);
        assert!(ok(&denied).starts_with("false\t"), "{}", denied.out);
        let read = format!("--allow-fs-read={}", path(&module));
        assert_eq!(ok(&run(&["--permission", &read, path(&f)])), "true\tmodule\n");
        let r = run(&["--allow-net", path(&f)]);
        assert_eq!(r.code, Some(2));
        assert!(r.err.contains("--permission is required for --allow-net"), "{}", r.err);
    }

    #[cfg(feature = "pascal")]
    #[test]
    fn pascal() {
        let f = script(
            "perm.pas",
            "var l: TStringList;\nbegin\n  l := TStringList.Create;\n  try l.LoadFromFile('perm_data.txt'); WriteLn(l[0]); except WriteLn('denied'); end;\nend.\n",
        );
        let data = script("perm_data.txt", "data\n");
        let dir = data.parent().unwrap().to_path_buf();
        let run_in = |args: &[&str]| {
            let out = Command::new(env!("CARGO_BIN_EXE_lumen-cli")).args(args).current_dir(&dir).output().unwrap();
            String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n")
        };
        assert_eq!(run_in(&[path(&f)]), "data\n");
        assert_eq!(run_in(&["--permission", path(&f)]), "denied\n");
        let read = format!("--allow-fs-read={}", dir.display());
        assert_eq!(run_in(&["--permission", &read, path(&f)]), "data\n");

        // The compiler reads the files a script names for it under the same rules.
        let include = script("perm_inc.inc", "WriteLn('included');\n");
        let f = script("perm_inc.pas", &format!("begin\n  {{$I {}}}\nend.\n", path(&include)));
        assert_eq!(ok(&run(&[path(&f)])), "included\n");
        assert_eq!(run(&["--permission", path(&f)]).code, Some(1));
        let read = format!("--allow-fs-read={}", path(&include));
        assert_eq!(ok(&run(&["--permission", &read, path(&f)])), "included\n");
    }

    #[cfg(feature = "gdscript")]
    #[test]
    fn gdscript() {
        let other = script("perm_other.gd", "static func name():\n\treturn 'other'\n");
        let f = script("perm.gd", "func main():\n\tprint(load('res://perm_other.gd').name())\n");
        assert_eq!(ok(&run(&[path(&f)])), "other\n");
        let denied = run(&["--permission", path(&f)]);
        assert!(!denied.out.contains("other"), "{}", denied.out);
        let read = format!("--allow-fs-read={}", path(&other));
        assert_eq!(ok(&run(&["--permission", &read, path(&f)])), "other\n");
    }

    #[cfg(feature = "node")]
    #[test]
    fn javascript() {
        let data = script("perm_js.txt", "data");
        let f = script(
            "perm.js",
            &format!(
                "const tried = (f) => {{ try {{ return String(f()); }} catch (e) {{ return e.code; }} }};
                 console.log(tried(() => require('fs').readFileSync({:?}, 'utf8')),
                   tried(() => require('child_process').execSync('echo hi').toString().trim()),
                   tried(() => new (require('node:sqlite').DatabaseSync)(':memory:').constructor.name));",
                path(&data)
            ),
        );
        assert_eq!(ok(&run(&[path(&f)])), "data hi DatabaseSync\n");
        let denied = "ERR_ACCESS_DENIED";
        assert_eq!(ok(&run(&["--permission", path(&f)])), format!("{denied} {denied} {denied}\n"));
        let read = format!("--allow-fs-read={}", path(&data));
        assert_eq!(
            ok(&run(&["--permission", &read, "--allow-child-process", path(&f)])),
            format!("data hi {denied}\n")
        );
        // What is below a folder, however the platform writes that; not a folder that only starts like it.
        let folder = std::path::absolute(data.parent().unwrap()).unwrap();
        for (allowed, data) in [(folder.clone(), "data"), (folder.join("*"), "data"), (folder.join("perm"), denied)] {
            let read = format!("--allow-fs-read={}", path(&allowed));
            assert_eq!(ok(&run(&["--permission", &read, path(&f)])), format!("{data} {denied} {denied}\n"));
        }
    }

    /// Node hands a refusal to the callback at once, except where it throws.
    #[cfg(feature = "node")]
    #[test]
    fn javascript_callbacks() {
        let f = script(
            "perm_callback.js",
            "const fs = require('fs'), out = [];
             for (const [name, ...args] of [['lstat', 'x'], ['open', 'x', 'w'], ['realpath', 'x'], ['symlink', 'x', 'y'],
                 ['writeFile', 'x', ''], ['readlink', 'x'], ['mkdir', 'x']]) {
               try { fs[name](...args, (e) => out.push(name + ' ' + e.code)); } catch (e) { out.push(name + ' threw ' + e.code); }
             }
             console.log(out.join());
             fs.createReadStream('x').on('error', (e) => console.log(e.code));",
        );
        let denied = "ERR_ACCESS_DENIED";
        assert_eq!(
            ok(&run(&["--permission", path(&f)])),
            format!(
                "lstat {denied},open {denied},realpath {denied},symlink {denied},writeFile {denied},readlink threw {denied},mkdir threw {denied}\n{denied}\n"
            )
        );
    }

    #[cfg(feature = "py")]
    #[test]
    fn python() {
        let data = script("perm_py.txt", "data");
        let f = script(
            "perm.py",
            &format!(
                "import os\n\
                 def tried(f):\n    try: return f()\n    except PermissionError: return 'denied'\n    except OSError: return 'missing'\n\
                 print(tried(lambda: open({:?}).read()), tried(lambda: os.system('exit 0')), len(os.environ) > 0)\n",
                path(&data)
            ),
        );
        assert_eq!(ok(&run(&[path(&f)])), "data 0 True\n");
        assert_eq!(ok(&run(&["--permission", path(&f)])), "denied denied False\n");
        let read = format!("--allow-fs-read={}", path(&data));
        assert_eq!(ok(&run(&["--permission", &read, "--allow-system", path(&f)])), "data denied True\n");
    }
}
