//! Edit-loop probe: how long does rust-analyzer's front end (type inference + MIR lowering)
//! take to re-check a workspace after a one-line edit, compared with cargo's rebuild?
//!
//! usage: ra_edit <workspace root>

use std::path::{Path, PathBuf};
use std::time::Instant;

use ra_ap_hir::db::HirDatabase;
use ra_ap_hir::{AssocItem, Crate, DefWithBody, ModuleDef};
use ra_ap_ide::AnalysisHost;
use ra_ap_ide_db::ChangeWithProcMacros;
use ra_ap_load_cargo::{load_workspace_at, LoadCargoConfig, ProcMacroServerChoice};
use ra_ap_paths::AbsPathBuf;
use ra_ap_project_model::{CargoConfig, RustLibSource};
use ra_ap_vfs::{Vfs, VfsPath};

struct Body {
    def: DefWithBody,
    module: String,
    name: String,
}

fn collect(db: &dyn HirDatabase) -> Vec<Body> {
    ra_ap_hir::attach_db(db, || collect_attached(db))
}

fn collect_attached(db: &dyn HirDatabase) -> Vec<Body> {
    let mut out = Vec::new();
    let mut push = |def: DefWithBody| {
        let module = def.module(db).name(db).map(|n| n.as_str().to_owned()).unwrap_or_default();
        let name = def.name(db).map(|n| n.as_str().to_owned()).unwrap_or_default();
        out.push(Body { def, module, name });
    };
    for krate in Crate::all(db) {
        if !krate.origin(db).is_local() {
            continue;
        }
        for module in krate.modules(db) {
            for decl in module.declarations(db) {
                if let Some(def) = decl.as_def_with_body() {
                    push(def);
                }
                if let ModuleDef::Trait(t) = decl {
                    for item in t.items(db) {
                        if let AssocItem::Function(f) = item {
                            push(f.into());
                        }
                    }
                }
            }
            for imp in module.impl_defs(db) {
                for item in imp.items(db) {
                    match item {
                        AssocItem::Function(f) => push(f.into()),
                        AssocItem::Const(c) => push(c.into()),
                        AssocItem::TypeAlias(_) => {}
                    }
                }
            }
        }
    }
    out
}

#[derive(Default)]
struct Pass {
    bodies: usize,
    exprs: usize,
    unknown: usize,
    mir_ok: usize,
    infer_s: f64,
    mir_s: f64,
}

fn check(db: &dyn HirDatabase, bodies: &[Body]) -> Pass {
    ra_ap_hir::attach_db(db, || check_attached(db, bodies))
}

fn check_attached(db: &dyn HirDatabase, bodies: &[Body]) -> Pass {
    let mut p = Pass { bodies: bodies.len(), ..Pass::default() };
    let t = Instant::now();
    for b in bodies {
        for ty in b.def.expression_types(db) {
            p.exprs += 1;
            if ty.is_unknown() {
                p.unknown += 1;
            }
        }
    }
    p.infer_s = t.elapsed().as_secs_f64();
    let t = Instant::now();
    for b in bodies {
        if b.def.run_mir_body(db).is_ok() {
            p.mir_ok += 1;
        }
    }
    p.mir_s = t.elapsed().as_secs_f64();
    p
}

fn mir_failures(db: &dyn HirDatabase, bodies: &[Body]) {
    ra_ap_hir::attach_db(db, || mir_failures_attached(db, bodies))
}

fn mir_failures_attached(db: &dyn HirDatabase, bodies: &[Body]) {
    let mut kinds: std::collections::BTreeMap<String, (usize, String)> = Default::default();
    for b in bodies {
        if let Err(e) = b.def.run_mir_body(db) {
            let text = format!("{e:?}");
            let kind: String = text.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
            let entry = kinds.entry(kind).or_insert((0, String::new()));
            entry.0 += 1;
            if entry.1.is_empty() {
                entry.1 = format!("{}::{}: {}", b.module, b.name, text.chars().take(160).collect::<String>());
            }
        }
    }
    let mut sorted: Vec<_> = kinds.into_iter().collect();
    sorted.sort_by(|a, b| b.1 .0.cmp(&a.1 .0));
    println!("MIR lowering failures by kind:");
    for (kind, (n, example)) in sorted {
        println!("  {n:>6}  {kind:<28} e.g. {example}");
    }
}

fn report(label: &str, p: &Pass) {
    println!(
        "{label:<44} bodies {:>6}  infer {:>8.3}s  mir {:>8.3}s  unknown {:>5.2}% of {} exprs  mir ok {:>5.1}%",
        p.bodies,
        p.infer_s,
        p.mir_s,
        100.0 * p.unknown as f64 / p.exprs.max(1) as f64,
        p.exprs,
        100.0 * p.mir_ok as f64 / p.bodies.max(1) as f64,
    );
}

fn file_id(vfs: &Vfs, path: &Path) -> ra_ap_vfs::FileId {
    let abs = AbsPathBuf::assert_utf8(path.to_path_buf());
    vfs.file_id(&VfsPath::from(abs)).unwrap_or_else(|| panic!("{} not in VFS", path.display())).0
}

struct Edit {
    label: &'static str,
    file: PathBuf,
    old: &'static str,
    new: &'static str,
    target: Option<(&'static str, &'static str)>,
}

/// Run every `#[test]` of one crate through rust-analyzer's MIR interpreter.
fn run_tests(db: &dyn HirDatabase, crate_name: &str) {
    ra_ap_hir::attach_db(db, || {
        let mut tests = Vec::new();
        for krate in Crate::all(db) {
            let name = krate.display_name(db).map(|n| n.to_string()).unwrap_or_default();
            if name != crate_name {
                continue;
            }
            for module in krate.modules(db) {
                for decl in module.declarations(db) {
                    if let ModuleDef::Function(f) = decl {
                        if f.is_test(db) {
                            let m = module.name(db).map(|n| n.as_str().to_owned()).unwrap_or_default();
                            tests.push((format!("{m}::{}", f.name(db).as_str()), f));
                        }
                    }
                }
            }
        }
        println!("{} tests in {crate_name}", tests.len());
        let (mut pass, mut fail, mut error, mut crash) = (0, 0, 0, 0);
        let mut reasons: std::collections::BTreeMap<String, usize> = Default::default();
        let total = Instant::now();
        let mut slowest: Vec<(f64, String)> = Vec::new();
        for (name, f) in &tests {
            let t = Instant::now();
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f.eval(db, |_, _| String::new())));
            let dt = t.elapsed().as_secs_f64();
            slowest.push((dt, name.clone()));
            let key = match r {
                Ok(Ok(text)) if text.starts_with("pass") => {
                    pass += 1;
                    continue;
                }
                Ok(Ok(text)) => {
                    fail += 1;
                    format!("fail: {}", text.lines().skip(1).map(str::trim).filter(|l| !l.is_empty() && !l.starts_with("at ") && !l.starts_with("In ")).take(1).collect::<Vec<_>>().join(" | ").chars().take(110).collect::<String>())
                }
                Ok(Err(e)) => {
                    error += 1;
                    let s = format!("{e:?}");
                    format!("error: {}", s.chars().take(90).collect::<String>())
                }
                Err(_) => {
                    crash += 1;
                    "interpreter panicked".to_owned()
                }
            };
            *reasons.entry(key).or_default() += 1;
        }
        println!(
            "pass {pass}, fail {fail}, lowering/eval error {error}, interpreter panic {crash}; total {:.2}s",
            total.elapsed().as_secs_f64()
        );
        let mut sorted: Vec<_> = reasons.into_iter().collect();
        sorted.sort_by(|a, b| b.1.cmp(&a.1));
        for (k, n) in sorted.iter().take(15) {
            println!("  {n:>5}  {k}");
        }
        slowest.sort_by(|a, b| b.0.total_cmp(&a.0));
        for (dt, name) in slowest.iter().take(5) {
            println!("  slow: {dt:>7.3}s  {name}");
        }
    });
}

fn main() {
    let root = PathBuf::from(std::env::args().nth(1).expect("workspace root"));
    let test_crate = match (std::env::args().nth(2).as_deref(), std::env::args().nth(3)) {
        (Some("--tests"), Some(name)) => Some(name),
        _ => None,
    };
    let cargo = CargoConfig {
        sysroot: Some(RustLibSource::Discover),
        set_test: test_crate.is_some(),
        ..CargoConfig::default()
    };
    let load = LoadCargoConfig {
        load_out_dirs_from_check: true,
        with_proc_macro_server: ProcMacroServerChoice::Sysroot,
        prefill_caches: false,
        num_worker_threads: 6,
        proc_macro_processes: 1,
    };

    let t = Instant::now();
    let (db, vfs, _proc_macros) = load_workspace_at(&root, &cargo, &load, &|_| {}).expect("load");
    println!("load workspace (cargo metadata, build scripts, proc macros, VFS): {:.2}s", t.elapsed().as_secs_f64());
    let mut host = AnalysisHost::with_database(db);
    if let Some(name) = test_crate {
        run_tests(host.raw_database(), &name);
        return;
    }

    let t = Instant::now();
    let bodies = collect(host.raw_database());
    println!("collect bodies (name resolution, item trees): {:.2}s, {} bodies", t.elapsed().as_secs_f64(), bodies.len());
    report("cold: every workspace body", &check(host.raw_database(), &bodies));
    report("warm, no edit: re-validate every body", &check(host.raw_database(), &bodies));
    mir_failures(host.raw_database(), &bodies);

    let edits = [
        Edit {
            label: "ember-core body edit (DebugName::clear)",
            file: root.join("crates/ember-core/src/debug_name.rs"),
            old: "    pub(crate) fn clear(&mut self) {\n        self.present = false;",
            new: "    pub(crate) fn clear(&mut self) {\n        self.present = false;\n        std::hint::black_box(0u8);",
            target: Some(("debug_name", "clear")),
        },
        Edit {
            label: "ember leaf body edit (stats::write_json)",
            file: root.join("crates/ember/src/stats.rs"),
            old: "wrote frame stats to {}",
            new: "wrote frame stats to: {}",
            target: Some(("stats", "write_json")),
        },
        Edit {
            label: "ember-core interface edit (new pub fn)",
            file: root.join("crates/ember-core/src/debug_name.rs"),
            old: "#[derive(Default)]\npub(crate) struct DebugName {",
            new: "pub fn lumen_probe() -> u32 {\n    1\n}\n\n#[derive(Default)]\npub(crate) struct DebugName {",
            target: None,
        },
    ];

    for e in &edits {
        let original = std::fs::read_to_string(&e.file).expect("read");
        let original = original.replace("\r\n", "\n");
        assert_eq!(original.matches(e.old).count(), 1, "{}: edit anchor must match once", e.label);
        let id = file_id(&vfs, &e.file);
        for (phase, text) in [("edit", original.replacen(e.old, e.new, 1)), ("revert", original.clone())] {
            let mut change = ChangeWithProcMacros::default();
            change.change_file(id, Some(text));
            let t = Instant::now();
            host.apply_change(change);
            let apply_s = t.elapsed().as_secs_f64();

            let t = Instant::now();
            let bodies = collect(host.raw_database());
            let collect_s = t.elapsed().as_secs_f64();

            if let Some((module, name)) = e.target {
                let mine: Vec<Body> = bodies
                    .iter()
                    .filter(|b| b.module == module && b.name == name)
                    .map(|b| Body { def: b.def, module: b.module.clone(), name: b.name.clone() })
                    .collect();
                report(&format!("{} [{phase}] edited fn only", e.label), &check(host.raw_database(), &mine));
            }
            let all = check(host.raw_database(), &bodies);
            println!("  apply change {apply_s:.3}s, re-collect bodies {collect_s:.3}s");
            report(&format!("{} [{phase}] re-validate all", e.label), &all);
        }
    }
}
