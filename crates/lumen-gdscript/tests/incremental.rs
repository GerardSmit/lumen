#[path = "../../../tests/incremental/runner.rs"]
mod runner;
use lumen_gdscript::incremental::GdScript;

fn gdscript(group: &str) {
    runner::suite(
        "gdscript",
        group,
        |mode| {
            assert!(mode.is_none(), "unexpected grammar mode {mode:?}");
            GdScript
        },
        |f| {
            format!(
                "{:?}",
                (f.is_static(), f.parameters().collect::<Vec<_>>(), f.statement_lines().collect::<Vec<_>>())
            )
        },
    );
}

runner::cases!(gdscript, gdscript);
