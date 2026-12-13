use std::path::Path;
use std::process::{Command, Output};

fn cli(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_lumen-cli"))
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap()
}

fn success(out: Output) -> String {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

#[cfg(any(windows, target_os = "linux"))]
#[test]
fn standalone_runs_without_sources_and_owns_its_arguments() {
    let dir = std::env::temp_dir().join(format!("lumen-standalone-cli-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(
        dir.join("app.js"),
        "console.log(42); console.log(process.argv[2]);",
    )
    .unwrap();
    let name = if cfg!(windows) { "app.exe" } else { "app" };
    success(cli(
        &dir,
        &["compile", "app.js", "--script", "--exe", "-o", name],
    ));
    std::fs::remove_file(dir.join("app.js")).unwrap();
    let output = Command::new(dir.join(name))
        .current_dir(&dir)
        .arg("compile")
        .output()
        .unwrap();
    assert_eq!(success(output).replace('\r', ""), "42\ncompile\n");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn compiles_and_runs_bundled_typescript_without_source_files() {
    let dir = std::env::temp_dir().join(format!("lumen-aot-cli-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("value.mts"), "export const value: number = 41;").unwrap();
    std::fs::write(
        dir.join("app.mts"),
        "import {value} from './value.mts'; class Box { constructor(v) { this.value = v; } } console.log(new Box(value + 1).value);",
    )
    .unwrap();
    success(cli(&dir, &["target", "device.target"]));
    success(cli(
        &dir,
        &[
            "compile",
            "app.mts",
            "--tier",
            "bc",
            "--target",
            "device.target",
        ],
    ));
    let first = std::fs::read(dir.join("app.lbc")).unwrap();
    success(cli(
        &dir,
        &["compile", "app.mts", "--tier", "bc", "-o", "second.lbc"],
    ));
    assert_eq!(
        first,
        std::fs::read(dir.join("second.lbc")).unwrap(),
        "non-deterministic blob"
    );
    success(cli(
        &dir,
        &[
            "compile",
            "app.mts",
            "--profile",
            "nojit",
            "--compression",
            "false",
            "-o",
            "uncompressed.lbc",
        ],
    ));
    assert_eq!(
        success(cli(&dir, &["run", "uncompressed.lbc"])).trim(),
        "42"
    );
    assert!(!cli(&dir, &["compile", "app.mts", "-o", "app.mts"])
        .status
        .success());
    assert!(!cli(&dir, &["compile", "app.mts", "-o", "value.mts"])
        .status
        .success());
    success(cli(&dir, &["compile", "app.mts", "--tier", "mc"]));
    assert_eq!(success(cli(&dir, &["run", "app.lmc"])).trim(), "42");
    std::fs::remove_file(dir.join("value.mts")).unwrap();
    std::fs::remove_file(dir.join("app.mts")).unwrap();
    assert_eq!(success(cli(&dir, &["run", "app.lbc"])).trim(), "42");
    assert_eq!(success(cli(&dir, &["app.lbc"])).trim(), "42");
    std::fs::write(dir.join("bad.lbc"), &first[..first.len() - 1]).unwrap();
    assert!(!cli(&dir, &["run", "bad.lbc"]).status.success());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn runtime_import_union_deduplicates_and_rejects_abi_conflicts() {
    use lumen_common::aot::{
        self,
        native_data::{FunctionEntry, Import},
        Section,
    };
    let dir = std::env::temp_dir().join(format!("lumen-runtime-imports-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let write = |name: &str, signature| {
        let imports = [Import {
            module: "bitnest:net",
            name: "send",
            signature_hash: signature,
        }];
        let data = aot::native_data::encode_with_imports(
            &[FunctionEntry { offset: 0, len: 4 }],
            &imports,
            b"fixture",
            4,
        )
        .unwrap();
        let blob = aot::encode_native(
            aot::Language::JavaScript,
            42,
            aot::version_bytes("0.1.0"),
            &[
                Section {
                    kind: aot::SEC_NATIVE_CODE,
                    flags: 0,
                    data: b"code",
                },
                Section {
                    kind: aot::SEC_NATIVE_DATA,
                    flags: 0,
                    data: &data,
                },
                Section {
                    kind: aot::SEC_NATIVE_GOT_RELOCS,
                    flags: 0,
                    data: &[],
                },
            ],
        )
        .unwrap();
        std::fs::write(dir.join(name), blob).unwrap();
    };
    write("first.lmc", 1);
    write("second.lmc", 1);
    write("conflict.lmc", 2);
    let output = success(cli(&dir, &["runtime-imports", "first.lmc", "second.lmc"]));
    let json: serde_json::Value = serde_json::from_str(&output).unwrap();
    assert_eq!(json["imports"].as_array().unwrap().len(), 1);
    assert_eq!(json["imports"][0]["module"], "bitnest:net");
    assert_eq!(json["imports"][0]["signatureHash"], "0000000000000001");
    assert!(
        !cli(&dir, &["runtime-imports", "first.lmc", "conflict.lmc"])
            .status
            .success()
    );
    for name in ["first.lmc", "second.lmc", "conflict.lmc"] {
        std::fs::remove_file(dir.join(name)).unwrap();
    }
    std::fs::remove_dir(dir).unwrap();
}

/// JavaScript on the shared loop: its AOT-BC image holds the chunks' prototype images and its
/// AOT-MC image the shared JIT's machine code; both run like the source, with the source gone,
/// and the legacy loop runs them as bytecode.
#[cfg(feature = "shared-loop")]
#[test]
fn js_images_run_on_the_shared_loop() {
    let dir = std::env::temp_dir().join(format!("lumen-aot-js-shared-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(
        dir.join("app.js"),
        "function fib(n) { return n < 2 ? n : fib(n - 1) + fib(n - 2); }\n\
         class P { constructor(x) { this.x = x; } get double() { return this.x * 2; } }\n\
         function sum(n) { let s = 0; for (let i = 0; i < n; i++) s += i * 0.5; return s; }\n\
         const t = [1, 2, 3].map(v => `v${v}`).join(',');\n\
         console.log(fib(15), sum(3000), new P(4).double, 2n ** 70n, t, /a(b+)/.exec('xabbby')[1]);\n",
    )
    .unwrap();
    let run = |shared: bool, args: &[&str]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_lumen-cli"));
        command.current_dir(&dir).args(args).env("LUMEN_VM_JIT_LOG", "1");
        if shared {
            command.env("LUMEN_JS_LOOP", "shared");
        } else {
            command.env_remove("LUMEN_JS_LOOP");
        }
        command.output().unwrap()
    };
    let want = success(run(true, &["app.js"]));
    let mut sizes = Vec::new();
    for tier in ["bc", "mc"] {
        let image = format!("app.{tier}.l{tier}");
        success(run(true, &["compile", "app.js", "--script", "--tier", tier, "-o", &image]));
        sizes.push(std::fs::metadata(dir.join(&image)).unwrap().len());
        let moved = dir.join("app.js.hidden");
        std::fs::rename(dir.join("app.js"), &moved).unwrap();
        for shared in [true, false] {
            let out = run(shared, &[&image]);
            let log = String::from_utf8_lossy(&out.stderr).into_owned();
            assert!(!log.contains("not loaded"), "{tier} shared={shared}: {log}");
            assert_eq!(success(out), want, "{tier} shared={shared}");
        }
        std::fs::rename(&moved, dir.join("app.js")).unwrap();
    }
    assert!(sizes[1] > sizes[0], "the machine code is stored in the AOT-MC image: {sizes:?}");
    std::fs::remove_dir_all(dir).unwrap();
}

/// Every shared-VM language: compile to each image tier, hide the source, and run the image
/// with the output of the source run.
#[test]
fn shared_vm_images_run_like_their_sources() {
    let dir = std::env::temp_dir().join(format!("lumen-aot-vm-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let sources: &[(&str, &str, &[&str])] = &[
        (
            "app.luau",
            "local function fib(n) if n < 2 then return n end return fib(n-1) + fib(n-2) end\nlocal t = {}\nfor i = 1, 2000 do t[i] = i * 0.5 end\nlocal p = {x = 3}\nlocal s = 0\nfor i = 1, #t do s = s + t[i] + p.x end\nprint(fib(15), s, pcall(error, 'e'), ...)\n",
            &["bc", "mc"],
        ),
        (
            "app.gd",
            "extends RefCounted\nconst K = [1, 2]\nfunc fib(n: int) -> int:\n\tif n < 2:\n\t\treturn n\n\treturn fib(n - 1) + fib(n - 2)\nfunc main():\n\tvar s := 0.0\n\tfor i in range(2000):\n\t\ts += i * 0.5\n\tprint(fib(15), \" \", s, \" \", K, \" \", Vector2(1, 2))\n",
            &["bc", "mc"],
        ),
        (
            "app.py",
            "import sys\nclass P:\n    def __init__(self, x): self.x = x\nprint(sum(i * i for i in range(100)), P(2).x, 2 ** 70, sys.argv[1:])\n",
            &["bc"],
        ),
    ];
    for (name, src, tiers) in sources {
        std::fs::write(dir.join(name), src).unwrap();
        // GDScript scripts take no command-line arguments.
        let arg: &[&str] = if name.ends_with(".gd") { &[] } else { &["a"] };
        let want = success(cli(&dir, &[&[*name][..], arg].concat()));
        for tier in *tiers {
            let out = format!("{name}.{tier}.l{tier}");
            success(cli(&dir, &["compile", name, "--tier", tier, "-o", &out]));
            let moved = dir.join(format!("{name}.hidden"));
            std::fs::rename(dir.join(name), &moved).unwrap();
            assert_eq!(success(cli(&dir, &[&[out.as_str()][..], arg].concat())), want, "{name} --tier {tier}");
            std::fs::rename(&moved, dir.join(name)).unwrap();
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}