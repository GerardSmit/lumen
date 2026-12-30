/// Which language a program is written in, and so which program it is compared with.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Flavor {
    /// Luau as upstream's `luau` runs it.
    Luau,
    /// Lua as PUC Lua 5.2 runs it; Lumen runs it after `open_lua`.
    Lua52,
}

impl Flavor {
    pub const fn name(self) -> &'static str {
        match self {
            Flavor::Luau => "luau",
            Flavor::Lua52 => "lua52",
        }
    }

    pub fn parse(name: &str) -> Option<Flavor> {
        [Flavor::Luau, Flavor::Lua52].into_iter().find(|f| f.name() == name)
    }
}
