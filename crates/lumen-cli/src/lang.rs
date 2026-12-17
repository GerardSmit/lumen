//! Which language a command line runs: `--lang`, else the script's extension, else its shebang
//! line, else the first enabled language. The command line handed on has `--lang` removed and, for Python and
//! Luau, the language-neutral spellings (`-e`, `run`, `repl`) mapped to that language's own.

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

    /// Detection includes unavailable languages so an input is never silently
    /// reinterpreted as the default frontend. Reject it before loading a backend.
    pub(crate) fn require_enabled(self) -> Result<(), String> {
        if LANGUAGES.iter().any(|&(built, _)| built == self) {
            Ok(())
        } else {
            Err(format!("built without {} support", self.name()))
        }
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
            "node" | "nodejs" | "deno" | "bun" | "tsx" | "ts-node" => Lang::Js,
            "lumen" | "lumen-cli" => return default_lang(),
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

/// The order also selects the default for stdin, expressions and files with no
/// recognizable extension. File detection still recognizes a missing frontend
/// so, for example, a .js file cannot fall through to a Python interpreter.
const LANGUAGES: &[(Lang, &str)] = &[
    #[cfg(feature = "js")]
    (Lang::Js, "js"),
    #[cfg(feature = "py")]
    (Lang::Py, "py"),
    #[cfg(feature = "luau")]
    (Lang::Luau, "luau"),
    #[cfg(feature = "gdscript")]
    (Lang::Gd, "gd"),
    #[cfg(feature = "pascal")]
    (Lang::Pascal, "pascal"),
    #[cfg(feature = "cil")]
    (Lang::Cil, "cs"),
];

fn default_lang() -> Option<Lang> {
    LANGUAGES.first().map(|&(lang, _)| lang)
}

type Action = fn(&[String]) -> Result<i32, String>;

struct Command {
    name: &'static str,
    requires: &'static str,
    action: Option<Action>,
}

// Keep disabled names reserved. An unavailable command must not be interpreted
// as a script in a different language. Only enabled handlers resolve symbols.
macro_rules! command {
    ($name:literal, $enabled:meta, $requires:literal, $run:path) => {
        Command {
            name: $name,
            requires: $requires,
            #[cfg($enabled)]
            action: Some(|args| $run(args).map(|()| 0)),
            #[cfg(not($enabled))]
            action: None,
        }
    };
}

const COMMANDS: &[Command] = &[
    command!("compile", any(feature = "aot", feature = "llvm"), "aot or llvm", crate::aot::compile),
    command!("target", all(feature = "aot", feature = "js"), "aot and js", crate::aot::write_target),
    command!("target-device", feature = "transport", "transport", crate::aot_transport::target_device),
    command!("upload", feature = "transport", "transport", crate::aot_transport::upload),
    command!("inventory", feature = "transport", "transport", crate::aot_transport::inventory),
    command!("pack-install", all(feature = "aot", feature = "js"), "aot and js", crate::aot::pack_install),
    command!("sign-native", feature = "signing", "signing", crate::aot::sign_native),
    command!("render", feature = "render", "render", crate::render::run),
    Command {
        name: "typed",
        requires: "js",
        #[cfg(feature = "js")]
        action: Some(|args| Ok(crate::typed::main(args.to_vec()))),
        #[cfg(not(feature = "js"))]
        action: None,
    },
];

/// What to run.
pub enum Selection {
    Run { lang: Lang, args: Vec<String> },
    Command { run: Action, args: Vec<String> },
    Help(Option<Lang>),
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
        let current = lang.or_else(default_lang);
        match a {
            "-h" | "--help" => s.help = true,
            "--version" => s.version = true,
            "-v" if current != Some(Lang::Py) => s.version = true,
            "-V" if current == Some(Lang::Py) => s.version = true,
            "-m" => s.module = true,
            _ => {}
        }
        s.args.push(a.to_string());
        let next = input.get(i + 1).map(String::as_str);
        let value = match a {
            "-e" | "--eval" | "-m" | "-X" | "-W" | "--framework" | "--godot-test" => true,
            "-c" if current == Some(Lang::Py) => true,
            #[cfg(feature = "js")]
            _ if current == Some(Lang::Js) => crate::options::takes_value(a, next),
            _ => false,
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
            || (current == Some(Lang::Py) && matches!(a, "-c" | "-e" | "--eval"))
            || (current == Some(Lang::Luau) && matches!(a, "-e" | "--eval"));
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
        if let Some(command) = COMMANDS.iter().find(|c| c.name == sub) {
            let run = command.action.ok_or_else(|| {
                format!("'{sub}' requires the {} feature", command.requires)
            })?;
            if s.lang.is_some_and(|lang| lang != Lang::Js) {
                return Err(format!("--lang selects a program to run. Use '{sub}' directly."));
            }
            return Ok(Selection::Command { run, args: s.args.split_off(1) });
        }
        if matches!(sub, "run" | "repl") {
            repl = sub == "repl";
            let mut rest = scan(&s.args[1..], s.lang)?;
            let resolved = rest.lang.or_else(|| script_lang(&rest)).or_else(default_lang);
            if resolved == Some(Lang::Js) {
                // The JS driver handles run/repl. Its option parser expects
                // the shared --lang option to have been removed.
                rest.lang = resolved;
                rest.args.insert(0, sub.to_owned());
            }
            s = rest;
        }
    }
    let lang = s.lang.or_else(|| script_lang(&s)).or_else(default_lang);
    if s.help {
        if let Some(l) = lang {
            l.require_enabled()?;
        }
        return Ok(Selection::Help(lang));
    }
    if s.version {
        return Ok(Selection::Version);
    }
    let lang = lang.ok_or("no language selected at build time (enable a frontend feature)")?;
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

fn compiled_in() -> Vec<&'static str> {
    LANGUAGES.iter().map(|&(_, name)| name).collect()
}

pub fn version_text(version: &str) -> String {
    format!("lumen {version}\nlanguages: {}", compiled_in().join(", "))
}

pub fn help_text(lang: Option<Lang>) -> String {
    use std::fmt::Write;

    let languages = compiled_in();
    let mut s = String::new();
    if let Some(default) = languages.first() {
        let _ = writeln!(
            s,
            "usage: lumen-cli [--lang {}] [options] [script [args...]]",
            languages.join("|")
        );
        let _ = writeln!(s, "  The script extension or #! line selects the language. Default is {default}.");
    } else {
        s.push_str("usage: lumen-cli [--help | --version]\n");
    }
    s.push_str("  -h, --help                       show this help\n  --version                        show the version and enabled languages\n");
    let commands = COMMANDS.iter().filter(|c| c.action.is_some()).map(|c| c.name).collect::<Vec<_>>();
    if !commands.is_empty() {
        let _ = writeln!(s, "  commands: {}", commands.join(", "));
    }
    if cfg!(feature = "aot") {
        let tiers = if cfg!(feature = "jit") { "bc|mc" } else { "bc" };
        let _ = writeln!(s, "  lumen-cli compile FILE [--tier {tiers}] [-o OUTPUT]");
    }
    if cfg!(feature = "llvm") {
        s.push_str(
            "  lumen-cli compile FILE --backend llvm [--emit llvm-bc|llvm-ir|obj] [-o OUTPUT]
  lumen-cli --llvm FILE            compile on first use with LLVM
  lumen-cli --llvm-stats --llvm FILE   report LLVM entries, exits and numeric calls
  lumen-cli --llvm-bitcode BC FILE use trusted LLVM bitcode with the original input
  lumen-cli --llvm-library LIB FILE use a trusted linked LLVM module without LLVM
",
        );
    }
    if cfg!(all(feature = "dap", any(feature = "py", feature = "luau"))) {
        s.push_str("  lumen-cli dap [--lang LANG] [--tcp host:port]   Debug Adapter Protocol server\n");
    }
    let _ = writeln!(s, "\nlanguages compiled in: {}", languages.join(", "));
    let Some(lang) = lang else { return s };
    s.push_str("\nShared VM environment\n");
    if cfg!(feature = "jit") {
        s.push_str(
            "  LUMEN_OPT_LEVEL=LEVEL            fast, balanced, speed or size
  LUMEN_OPT_STATS=1                report pass timings, IR counts and code size
",
        );
    }
    s.push_str("  LUMEN_VM_BC_DUMP=1               print folded bytecode and word counts\n");
    if matches!(lang, Lang::Js | Lang::Py | Lang::Luau) {
        s.push_str("  lumen-cli -e code [args...]      evaluate a string\n  lumen-cli - [args...]            run standard input\n");
        if lang != Lang::Js || cfg!(feature = "repl") {
            s.push_str("  lumen-cli repl                   start an interactive prompt\n");
        }
    }
    s.push_str(match lang {
        Lang::Js => "
JavaScript and TypeScript (--lang js)
  -p code, --input-type=module, --tier=interp|bytecode, --max-old-space-size=MB, --timeout=MS
",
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
C# (--lang cs)
  lumen-cli [--framework DIR | --trimmed] [--timeout=MS] app.dll [args...]
  lumen-cli --lang cs --icalls [FRAMEWORK_DIR]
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
        // Python and Luau treat arguments after -e as user arguments.
        if !matches!(default_lang(), Some(Lang::Py | Lang::Luau)) {
            assert_eq!(run(&["-e", "1", "--lang", "py"]).0, Lang::Py);
        }
        assert_eq!(
            run(&["run", "--lang", "js", "a.py", "--lang", "gd"]),
            (Lang::Js, vec!["run".into(), "a.py".into(), "--lang".into(), "gd".into()])
        );
        #[cfg(feature = "node")]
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
