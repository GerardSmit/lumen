//! Line programs that call every library function and apply every operator, each case on a line
//! of its own that prints all it gets back.

mod library;
mod limits;
mod patterns;
mod operators;
mod runtime;
mod strings;
mod tables;
mod values;

pub(super) use values::quote;

use std::fmt::Write as _;
use std::sync::OnceLock;

use super::flavor::Flavor;
use crate::common::Rng;

const PRELUDE: &str = include_str!("calls/prelude.lua");

fn choose(cx: &mut Cx, list: &[&str]) -> String {
    values::pick(&mut cx.rng, list).to_string()
}

/// What the generators of one program share.
struct Cx {
    rng: Rng,
    flavor: Flavor,
    /// Makes the names of globals different from case to case.
    serial: usize,
}

impl Cx {
    fn luau(&self) -> bool {
        self.flavor == Flavor::Luau
    }

    fn fresh(&mut self) -> usize {
        self.serial += 1;
        self.serial
    }
}

/// The library functions that the cases of `flavor` call.
pub fn covered(flavor: Flavor) -> &'static [&'static str] {
    static LUAU: OnceLock<Vec<&str>> = OnceLock::new();
    static LUA52: OnceLock<Vec<&str>> = OnceLock::new();
    let names = match flavor {
        Flavor::Luau => &LUAU,
        Flavor::Lua52 => &LUA52,
    };
    names.get_or_init(|| library::LIBRARY.iter().filter(|e| e.has(flavor)).map(|e| e.name).collect())
}

pub fn left_out(flavor: Flavor) -> &'static [&'static str] {
    match flavor {
        Flavor::Luau => &[],
        Flavor::Lua52 => library::LEFT_OUT,
    }
}

/// One case: its label and the body of its function.
fn case(cx: &mut Cx, entries: &[&library::Entry]) -> (String, String) {
    match cx.rng.below(100) {
        0..=44 => {
            let entry = entries[cx.rng.below(entries.len())];
            let body = match entry.call {
                library::Call::Sig(sig) => library::call(cx, entry.name, sig),
                library::Call::Custom(f) => f(cx),
                library::Call::Named(f) => f(cx, entry.name),
            };
            (entry.name.to_string(), body)
        }
        45..=66 => strings::deep(cx),
        67..=76 => tables::deep(cx),
        77..=81 => runtime::deep(cx),
        82..=85 => limits::any(cx),
        _ => operators::deep(cx),
    }
}

pub fn generate(flavor: Flavor, seed: u64) -> String {
    let mut rng = Rng::new(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0xC2B2_AE3D_27D4_EB4F);
    for _ in 0..4 {
        rng.next();
    }
    let mut cx = Cx { rng, flavor, serial: 0 };
    let entries: Vec<_> = library::LIBRARY.iter().filter(|e| e.has(flavor)).collect();
    let mut out = format!(
        "--difftest flavor={} seed={seed} kind=calls slice=300\nlocal STRIP = {}\n{PRELUDE}",
        flavor.name(),
        flavor == Flavor::Lua52,
    );
    let cases = 80 + cx.rng.below(71);
    for n in 1..=cases {
        let (label, body) = case(&mut cx, &entries);
        let label: String = label
            .chars()
            .map(|c| if c == '"' || c == '\\' || !(' '..='~').contains(&c) { '?' } else { c })
            .collect();
        debug_assert!(!body.contains('\n'));
        writeln!(out, "case({n}, \"{label}\", function() {body} end)").unwrap();
    }
    out
}
