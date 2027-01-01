#[path = "../../../tests/incremental/runner.rs"]
mod runner;
use lumen_py::incremental::Python;

fn python(group: &str) {
    runner::suite(
        "python",
        group,
        |mode| {
            assert!(mode.is_none(), "unexpected grammar mode {mode:?}");
            Python
        },
        |f| {
            format!(
                "{:?}",
                (
                    f.is_async(),
                    f.is_method(),
                    f.parameters().collect::<Vec<_>>(),
                    f.statements().collect::<Vec<_>>()
                )
            )
        },
    );
}

runner::cases!(python, python);
