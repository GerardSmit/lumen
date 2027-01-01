#[path = "../../../tests/incremental/runner.rs"]
mod runner;
use lumen_js::incremental::JavaScript;

fn javascript(group: &str) {
    runner::suite(
        "javascript",
        group,
        |mode| match mode {
            None | Some("script") => JavaScript::Script,
            Some("module") => JavaScript::Module,
            Some("jsx") => JavaScript::Jsx,
            _ => panic!("unknown JavaScript mode {mode:?}"),
        },
        |f| {
            format!(
                "{:?}",
                (
                    f.parameter_count(),
                    f.statement_count(),
                    f.is_class(),
                    f.class_member_count(),
                    f.is_strict(),
                    f.is_arrow(),
                    f.is_async(),
                    f.is_generator(),
                    f.is_exported(),
                    f.is_default_export()
                )
            )
        },
    );
}

#[cfg(feature = "typed")]
fn typescript(group: &str) {
    use lumen_js::typescript::Lang;
    runner::suite(
        "typescript",
        group,
        |mode| match mode {
            None | Some("ts") => Lang::Ts,
            Some("jsdoc") => Lang::Js,
            _ => panic!("unknown TypeScript mode {mode:?}"),
        },
        |f| {
            format!(
                "{:?}",
                (
                    f.kind(),
                    f.is_async(),
                    f.is_generator(),
                    f.is_static(),
                    f.is_exported(),
                    f.parameters().collect::<Vec<_>>(),
                    f.statement_count()
                )
            )
        },
    );
}

runner::cases!(javascript, javascript);
#[cfg(feature = "typed")]
runner::cases!(typescript, typescript);
