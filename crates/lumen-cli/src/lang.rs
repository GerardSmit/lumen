//! Which language a command line runs: `--lang`, else the script's extension, else its shebang
//! line, else JavaScript. The command line handed on has `--lang` removed and, for Python and
//! Luau, the language-neutral spellings (`-e`, `run`, `repl`) mapped to that language's own.

use crate::options;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lang {
    Js,
    Py,
    Luau,
    Gd,
    Pascal,
    Cil,
}

impl Lang {
    pub fn name(self) -> &'static str {
        match self {
            Lang::Js => "JavaScript",
            Lang::Py => "Python",
            Lang::Luau => "Luau",
            Lang::Gd => "GDScript",
            Lang::Pascal => "Pascal Script",
            Lang::Cil => "C# (IL)",
        }
    }

    pub fn parse(s: &str) -> Option<Lang> {
        Some(match s.to_ascii_lowercase().as_str() {
            "js" | "javascript" | "ts" | "typescript" | "node" => Lang::Js,
            "py" | "python" | "python3" => Lang::Py,
            "luau" | "lua" => Lang::Luau,
            "gd" | "gdscript" => Lang::Gd,
            "pas" | "pascal" => Lang::Pascal,
            "cs" | "cil" | "csharp" | "dotnet" => Lang::Cil,
            _ => return None,
        })
    }

    pub(crate) fn from_extension(path: &str) -> Option<Lang> {
        let ext = std::path::Path::new(path)
            .extension()?
            .to_str()?
            .to_ascii_lowercase();
        Some(match ext.as_str() {
            "js" | "mjs" | "cjs" | "ts" | "mts" | "cts" | "jsx" | "tsx" => Lang::Js,
            "py" => Lang::Py,
            "luau" | "lua" => Lang::Luau,
            "gd" => Lang::Gd,
            "pas" => Lang::Pascal,
            "dll" => Lang::Cil,
            "lbc" | "lmc" => return Lang::of_image(path),
            _ => return None,
        })
    }

    /// The language an AOT image was compiled from: a shared-VM bytecode image names it in its
    /// manifest, a native image in its header; anything else is a JS blob.
    fn of_image(path: &str) -> Option<Lang> {
        use lumen_common::aot::{vm_image, Language};
        let bytes = std::fs::read(path).ok()?;
        let language = vm_image::image_language(&bytes).unwrap_or(Language::JavaScript);
        Some(match language {
            Language::JavaScript => Lang::Js,
            Language::Python => Lang::Py,
            Language::Luau => Lang::Luau,
            Language::GDScript => Lang::Gd,
        })
    }

    /// The language of a `#!` line: the interpreter's name (through `env`), less any version.
    fn from_shebang(line: &str) -> Option<Lang> {
        let mut words = line.strip_prefix("#!")?.split_whitespace();
        let mut prog = words.next()?;
        if prog.rsplit('/').next() == Some("env") {
            prog = words.find(|w| !w.starts_with('-'))?;
        }
        let base = prog.rsplit(['/', '\\']).next()?;
        let base = base.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.' || c == '-');
        Some(match base {
            "node" | "nodejs" | "deno" | "bun" | "tsx" | "ts-node" | "lumen" | "lumen-cli" => {
                Lang::Js
            }
            "python" | "pypy" | "lumen-py" => Lang::Py,
            "lua" | "luau" | "luajit" | "lumen-luau" => Lang::Luau,
            _ => return None,
        })
    }

    fn of_script(path: &str) -> Option<Lang> {
        Lang::from_extension(path).or_else(|| {
            let mut head = [0u8; 256];
            let n = std::io::Read::read(&mut std::fs::File::open(path).ok()?, &mut head).ok()?;
            let line = head[..n].split(|&b| b == b'\n').next()?;
            Lang::from_shebang(std::str::from_utf8(line).ok()?)
        })
    }
}

/// The command lines only the JavaScript side has.
const JS_SUBCOMMANDS: &[&str] = &[
    "compile",
    "target",
    "target-device",
    "upload",
    "inventory",
    "pack-install",
    "sign-native",
    "render",
    "typed",
];

/// What to run.
pub enum Selection {
    Run { lang: Lang, args: Vec<String> },
    Help(Lang),
    Version,
}

/// The options before the script: `--lang` taken out, and the first positional argument.
struct Scan {
    lang: Option<Lang>,
    args: Vec<String>,
    /// Index in `args` of the first positional argument (the script or a subcommand).
    positional: Option<usize>,
    help: bool,
    version: bool,
    module: bool,
}

fn scan(input: &[String], mut lang: Option<Lang>) -> Result<Scan, String> {
    let mut s = Scan {
        lang: None,
        args: Vec::new(),
        positional: None,
        help: false,
        version: false,
        module: false,
    };
    let mut i = 0;
    while i < input.len() {
        let a = input[i].as_str();
        if a == "--lang" || a.starts_with("--lang=") {
            let value = match a.strip_prefix("--lang=") {
                Some(v) => v,
                None => {
                    i += 1;
                    input
                        .get(i)
                        .map(String::as_str)
                        .ok_or("--lang requires an argument (js|py|luau|gd|pascal|cs)")?
                }
            };
            lang = Some(
                Lang::parse(value)
                    .ok_or_else(|| format!("unknown language '{value}' (js|py|luau|gd|pascal|cs)"))?,
            );
            i += 1;
            continue;
        }
        if a == "--" || a == "-" || !a.starts_with('-') {
            if !a.starts_with('-') {
                s.positional = Some(s.args.len());
            } else if a == "--" && i + 1 < input.len() {
                s.positional = Some(s.args.len() + 1);
            }
            s.args.extend(input[i..].iter().cloned());
            break;
        }
        match a {
            "-h" | "--help" => s.help = true,
            "--version" => s.version = true,
            "-v" if lang.unwrap_or(Lang::Js) == Lang::Js => s.version = true,
            "-V" if lang == Some(Lang::Py) => s.version = true,
            "-m" => s.module = true,
            _ => {}
        }
        s.args.push(a.to_string());
        let next = input.get(i + 1).map(String::as_str);
        let py_value = matches!(a, "-m" | "-X" | "-W") || (a == "-c" && lang == Some(Lang::Py));
        let value = match lang {
            Some(Lang::Luau) => a == "-e" || a == "--eval",
            Some(Lang::Py) => py_value || a == "-e" || a == "--eval",
            _ => py_value || options::takes_value(a, next),
        };
        if value {
            if let Some(n) = next {
                s.args.push(n.to_string());
                i += 1;
            }
        }
        i += 1;
        // Python's `-m`/`-c`/`-e` and Luau's `-e` end the options: the rest is the program's argv.
        let ends_options = a == "-m"
            || (lang == Some(Lang::Py) && matches!(a, "-c" | "-e" | "--eval"))
            || (lang == Some(Lang::Luau) && matches!(a, "-e" | "--eval"));
        if ends_options {
            s.args.extend(input[i.min(input.len())..].iter().cloned());
            break;
        }
    }
    s.lang = lang;
    Ok(s)
}

/// Decide what the command line `args` (after the executable name) runs.
pub fn select(args: &[String]) -> Result<Selection, String> {
    let mut s = scan(args, None)?;
    let mut repl = false;
    if s.positional == Some(0) {
        let sub = s.args[0].as_str();
        if JS_SUBCOMMANDS.contains(&sub) {
            if let Some(l) = s.lang.filter(|&l| l != Lang::Js) {
                return Err(format!(
                    "'{sub}' is a JavaScript-only command; it does not apply to {}",
                    l.name()
                ));
            }
            return Ok(Selection::Run {
                lang: Lang::Js,
                args: s.args,
            });
        }
        if matches!(sub, "run" | "repl") && s.lang != Some(Lang::Js) {
            let rest = scan(&s.args[1..], s.lang)?;
            let resolved = rest.lang.or_else(|| script_lang(&rest)).unwrap_or(Lang::Js);
            if resolved != Lang::Js {
                repl = sub == "repl";
                s = rest;
            }
        }
    }
    let lang = s.lang.or_else(|| script_lang(&s)).unwrap_or(Lang::Js);
    if s.help {
        return Ok(Selection::Help(lang));
    }
    if s.version {
        return Ok(Selection::Version);
    }
    let mut args = s.args;
    let end = s.positional.unwrap_or(args.len()).min(args.len());
    match lang {
        Lang::Js => {}
        Lang::Py => {
            for a in &mut args[..end] {
                if a == "-e" || a == "--eval" {
                    *a = "-c".to_string();
                }
            }
            if repl {
                args.insert(0, "-i".to_string());
            }
        }
        Lang::Luau => {
            if repl {
                args.insert(0, "--repl".to_string());
            }
        }
        Lang::Gd | Lang::Pascal | Lang::Cil => {}
    }
    Ok(Selection::Run { lang, args })
}

/// The language the scanned command line implies: `-m` is Python's, else the script's.
fn script_lang(s: &Scan) -> Option<Lang> {
    if s.module {
        return Some(Lang::Py);
    }
    let script = s.args.get(s.positional?)?;
    Lang::of_script(script)
}

/// The languages this build runs.
pub fn compiled_in() -> Vec<&'static str> {
    let mut v = vec!["js"];
    if cfg!(feature = "py") {
        v.push("py");
    }
    if cfg!(feature = "luau") {
        v.push("luau");
    }
    if cfg!(feature = "gdscript") {
        v.push("gd");
    }
    if cfg!(feature = "pascal") {
        v.push("pascal");
    }
    if cfg!(feature = "cil") {
        v.push("cs");
    }
    v
}

pub fn version_text(version: &str) -> String {
    format!("lumen {version}\nlanguages: {}", compiled_in().join(", "))
}

pub fn help_text(lang: Lang) -> String {
    let mut s = format!(
        "usage: lumen-cli [--lang js|py|luau|gd|pascal|cs] [options] [script [args...] | -e code | - [args...]]

  lumen-cli script.ext [args...]   run a script; the extension picks the language
                                   (.js .mjs .cjs .ts .mts .cts .jsx .tsx: js, .py: py,
                                   .luau .lua: luau, .gd: gd, .pas: pascal, .dll: cs), else its #! line, else js
  lumen-cli -e code [args...]      evaluate a string (-c too with --lang py)
  lumen-cli - [args...]            run standard input
  lumen-cli [repl]                 interactive prompt (stdin a terminal), else run stdin
  lumen-cli compile FILE --backend llvm [--emit llvm-bc|llvm-ir|obj] [-o OUTPUT]
  lumen-cli --llvm FILE            compile on first use with LLVM
  lumen-cli --llvm-bitcode BC FILE use trusted LLVM bitcode with the original input
  lumen-cli --llvm-library LIB FILE use a trusted linked LLVM module without LLVM
  lumen-cli dap [--lang luau] [--tcp host:port]
                                   Debug Adapter Protocol server (docs/debugging.md)
  --lang js|py|luau|gd|pascal|cs   choose the language (aliases: javascript, ts, python, lua,
                                   gdscript, pas, cil, csharp);
                                   applies to -e, stdin and the prompt too (default js)
  -h, --help                       this help;  --version  the version and languages

Shared VM environment
  LUMEN_OPT_LEVEL=LEVEL            fast, balanced, speed or size
                                   JIT defaults to balanced, native images to size
  LUMEN_OPT_STATS=1                report pass timings, IR counts and code size
  LUMEN_VM_BC_DUMP=1               print folded bytecode and word counts

languages compiled in: {}
",
        compiled_in().join(", ")
    );
    s.push_str(match lang {
        Lang::Js => {
            "
JavaScript (Node-compatible options, e.g. -p code, -r module, --input-type=module,
  --tier=interp|bytecode, --max-old-space-size=MB, --timeout=MS):
  lumen-cli target | upload | ... | typed | render   JavaScript-only commands
"
        }
        Lang::Py => {
            "
Python (--lang py): -c command, -m module [args], -X int_max_str_digits=N,
  --timeout=MS, --max-memory=MB
"
        }
        Lang::Luau => {
            "
Luau (--lang luau): --disasm script (print the bytecode); script arguments are `...` and `arg`
"
        }
        Lang::Gd => {
            "
GDScript (--lang gd): runs the script's `main()` (or `test()`) function; --godot-test root
  script.gd runs a script as Godot's GDScript test runner does
"
        }
        Lang::Pascal => {
            "
Pascal Script (--lang pascal): [--timeout=MS] [--check] script.pas [Procedure [args...]] runs the
  main block, then the named procedure with the arguments; units of `uses` load from the
  script's directory
"
        }
        Lang::Cil => {
            "
C# (--lang cs): runs the entry point of a .NET assembly built by the SDK (app.dll)
"
        }
    });
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(args: &[&str]) -> (Lang, Vec<String>) {
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        match select(&args).unwrap() {
            Selection::Run { lang, args } => (lang, args),
            _ => panic!("not a run"),
        }
    }

    #[test]
    fn extension_picks_the_language() {
        assert_eq!(run(&["a.py", "x"]).0, Lang::Py);
        assert_eq!(run(&["a.lua"]).0, Lang::Luau);
        assert_eq!(run(&["a.gd"]).0, Lang::Gd);
        assert_eq!(run(&["a.pas"]).0, Lang::Pascal);
        assert_eq!(run(&["a.tsx"]).0, Lang::Js);
        assert_eq!(run(&["--tier=interp", "a.mjs"]).0, Lang::Js);
    }

    #[test]
    fn lang_overrides_and_is_removed() {
        assert_eq!(
            run(&["--lang", "luau", "a.py", "--lang"]),
            (Lang::Luau, vec!["a.py".into(), "--lang".into()])
        );
        assert_eq!(
            run(&["--lang=python", "-e", "1"]),
            (Lang::Py, vec!["-c".into(), "1".into()])
        );
        assert_eq!(run(&["-e", "1", "--lang", "py"]).0, Lang::Py);
        assert_eq!(run(&["-r", "x.py", "a.js"]).0, Lang::Js);
    }

    #[test]
    fn shebangs() {
        assert_eq!(
            Lang::from_shebang("#!/usr/bin/env python3\n"),
            Some(Lang::Py)
        );
        assert_eq!(
            Lang::from_shebang("#!/usr/bin/env -S node --flag"),
            Some(Lang::Js)
        );
        assert_eq!(
            Lang::from_shebang("#!/usr/local/bin/lua5.1"),
            Some(Lang::Luau)
        );
        assert_eq!(Lang::from_shebang("#!/bin/sh"), None);
    }

    #[test]
    fn subcommands() {
        assert_eq!(run(&["run", "a.py"]), (Lang::Py, vec!["a.py".into()]));
        assert_eq!(
            run(&["run", "a.js"]),
            (Lang::Js, vec!["run".into(), "a.js".into()])
        );
        assert_eq!(
            run(&["--lang", "py", "repl"]),
            (Lang::Py, vec!["-i".into()])
        );
        assert!(select(&["--lang".into(), "py".into(), "compile".into()]).is_err());
        assert_eq!(run(&["-m", "json.tool"]).0, Lang::Py);
        assert_eq!(
            run(&["-m", "calendar", "--help"]),
            (
                Lang::Py,
                vec!["-m".into(), "calendar".into(), "--help".into()]
            )
        );
        assert_eq!(
            run(&["--lang", "luau", "-e", "x", "--lang", "py"]).1,
            vec!["-e".to_string(), "x".into(), "--lang".into(), "py".into()]
        );
    }
}
