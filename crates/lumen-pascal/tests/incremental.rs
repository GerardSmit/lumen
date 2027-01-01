#[path = "../../../tests/incremental/runner.rs"]
mod runner;
use lumen_pascal::incremental::Pascal;

fn pascal(group: &str) {
    runner::suite(
        "pascal",
        group,
        |mode| {
            assert!(mode.is_none(), "unexpected grammar mode {mode:?}");
            Pascal
        },
        |f| format!("{:?}", (f.is_function(), f.parameter_count(), f.statement_count())),
    );
}

runner::cases!(pascal, pascal);
