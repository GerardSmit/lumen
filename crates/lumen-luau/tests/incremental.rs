#[path = "../../../tests/incremental/runner.rs"]
mod runner;
use lumen_luau::incremental::Luau;

fn dialect(group: &str, name: &str, dialect: Luau) {
    runner::suite(
        name,
        group,
        |mode| {
            assert!(mode.is_none(), "choose the dialect through the suite directory");
            dialect
        },
        |f| {
            format!(
                "{:?}",
                (f.parameters().collect::<Vec<_>>(), f.captures().collect::<Vec<_>>(), f.is_variadic())
            )
        },
    );
}

runner::cases!(lua, dialect, "lua", super::Luau::Lua);
runner::cases!(luau, dialect, "luau", super::Luau::Luau);
