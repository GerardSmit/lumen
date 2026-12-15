//! One CLI for every language: `--lang`, the extension and the shebang pick JS, Python or Luau;
//! files, `-e`, stdin, argv, exit codes and uncaught-error output follow each language.

use std::io::{Read, Write};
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
    let mut out = child.stdout.take().unwrap();
    let mut err = child.stderr.take().unwrap();
    let out_h = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = out.read_to_string(&mut s);
        s
    });
    let err_h = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = err.read_to_string(&mut s);
        s
    });
    let limit = Duration::from_secs(60);
    let status = lumen_os::child::wait_timeout(&mut child, limit, Duration::from_millis(10))
        .unwrap()
        .unwrap_or_else(|| panic!("lumen-cli {args:?} did not exit within {limit:?}"));
    Run {
        code: status.code(),
        out: out_h.join().unwrap().replace("\r\n", "\n"),
        err: err_h.join().unwrap().replace("\r\n", "\n"),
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
    fn javascript_only_commands_refuse_other_languages() {
        let r = run(&["--lang", "py", "compile", "x.py"]);
        assert_eq!(r.code, Some(2));
        assert!(
            r.err.contains("'compile' is a JavaScript-only command"),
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

#[test]
fn javascript_exit_codes_and_errors() {
    assert_eq!(run(&["-e", "process.exit(3)"]).code, Some(3));
    let r = run(&["-e", "throw new TypeError('boom')"]);
    assert_eq!(r.code, Some(1));
    assert!(r.err.contains("Uncaught TypeError: boom"), "{}", r.err);
}

#[test]
fn lang_overrides_the_extension_for_javascript() {
    let f = script("really-js.py", "console.log('js says', 1 + 1);\n");
    assert_eq!(ok(&run(&["--lang", "js", path(&f)])), "js says 2\n");
}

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
    let mut langs = vec!["js"];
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
    if cfg!(feature = "cil") {
        langs.push("cs");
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
