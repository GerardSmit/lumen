//! Random Luau and Lua 5.2 programs. They are deterministic, stay within the language's limits and
//! keep a rough type for every variable, so that most of them run to their end.
//!
//! Subexpressions that the opaque form hides from the optimizer are written between the comments
//! [`OPEN`] and [`CLOSE`]: the program as written is the plain form, and [`opaque`] turns the
//! comments into calls of `id`. Both forms come from the same text and have the same lines. The
//! markers only go around primary or parenthesised expressions, so that `id(..)` cannot change
//! precedence.
//!
//! Two forms only mean the same if wrapping a variable cannot move the time it is read. A variable
//! that a function other than its own may assign (`shared`) is therefore never wrapped by itself,
//! and functions assign no other variables of their surroundings. `shared + call()` is generated
//! for both flavors: Lua 5.2 and Luau both read a local operand after the call and an upvalue or a
//! global before it.

mod big;
mod blocks;
mod expr;
mod stmt;
mod templates;

use std::fmt::Write as _;

pub use super::flavor::Flavor;
use crate::common::Rng;

const OPEN: &str = "--[[<]]";
const CLOSE: &str = "--[[>]]";

const PRELUDE: &str = include_str!("gen/prelude.lua");
/// The locals that [`PRELUDE`] declares in the main chunk.
const PRELUDE_LOCALS: usize = 13;
const MAX_LOCALS: usize = 150;
/// The outer variables that a function may use, well below its limit of upvalues with the
/// prelude's.
const WINDOW: usize = 20;
/// The most statements and calls that one function may stand for.
const MAX_COST: u64 = 4000;
const MAX_MULT: u64 = 600;
const MAX_DEPTH: usize = 7;

/// How a program is to be run, written in its first line.
#[derive(Clone, Copy, Debug)]
pub struct Header {
    pub flavor: Flavor,
    pub slice: u64,
}

impl Header {
    pub fn parse(src: &str) -> Header {
        let line = src.lines().next().unwrap_or_default();
        let field = |name: &str| line.split_whitespace().find_map(|w| w.strip_prefix(name));
        Header {
            flavor: field("flavor=").and_then(Flavor::parse).unwrap_or(Flavor::Luau),
            slice: field("slice=").and_then(|v| v.parse().ok()).unwrap_or(300).max(1),
        }
    }
}

/// The lines in front of the generated statements, which the minimizer keeps.
pub fn head_lines(flavor: Flavor) -> usize {
    PRELUDE.lines().count() + 1 + usize::from(flavor == Flavor::Luau)
}

/// The form of `src` that hides constants and types from the optimizer.
pub fn opaque(src: &str) -> String {
    src.replace(OPEN, "id(").replace(CLOSE, ")")
}

#[derive(Clone, Copy)]
struct Sig {
    params: usize,
    /// How many values every call returns at least.
    min: usize,
    cost: u64,
}

#[derive(Clone, Copy)]
enum Ty {
    Num,
    Str,
    Bool,
    /// An array of numbers without holes.
    List,
    /// An array of strings without holes.
    Strs,
    /// A table with the number fields `a` to `e`.
    Rec,
    /// A table made by `obj`.
    Obj,
    /// A table with a number `v`, a method `m` and a function `f`.
    Host(Sig),
    Fun(Sig),
    Any,
}

struct Var {
    name: String,
    ty: Ty,
    shared: bool,
    assignable: bool,
}

struct Func {
    /// Where its own variables start in `scope`.
    base: usize,
    /// The outer variables it may use.
    window: Vec<usize>,
    locals: usize,
    cost: u64,
    mult: u64,
    vararg: bool,
    in_coroutine: bool,
    /// The values that each `return` gives at least; `None` where there is no `return`.
    returns: Option<usize>,
    /// The label that `continue` goes to in each loop (empty in Luau).
    loops: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Feature {
    MultiLocal,
    MultiAssign,
    Compound,
    If,
    NumFor,
    While,
    Repeat,
    Ipairs,
    Pairs,
    Iterator,
    Closures,
    Function,
    Call,
    Pcall,
    Error,
    TableOps,
    Metatable,
    Coroutine,
    ManyLocals,
    Strings,
    Goto,
    Env,
    Vararg,
    Recursion,
    Method,
    Bit32,
    Filter,
    Constructor,
    Template,
    Big,
    Block,
    Show,
}

const FEATURES: [(Feature, usize); 32] = [
    (Feature::MultiLocal, 6),
    (Feature::MultiAssign, 5),
    (Feature::Compound, 4),
    (Feature::If, 7),
    (Feature::NumFor, 6),
    (Feature::While, 3),
    (Feature::Repeat, 3),
    (Feature::Ipairs, 5),
    (Feature::Pairs, 2),
    (Feature::Iterator, 4),
    (Feature::Closures, 4),
    (Feature::Function, 9),
    (Feature::Call, 9),
    (Feature::Pcall, 3),
    (Feature::Error, 2),
    (Feature::TableOps, 6),
    (Feature::Metatable, 3),
    (Feature::Coroutine, 3),
    (Feature::ManyLocals, 1),
    (Feature::Strings, 5),
    (Feature::Goto, 4),
    (Feature::Env, 2),
    (Feature::Vararg, 3),
    (Feature::Recursion, 2),
    (Feature::Method, 3),
    (Feature::Bit32, 2),
    (Feature::Filter, 3),
    (Feature::Constructor, 3),
    (Feature::Template, 12),
    (Feature::Big, 1),
    (Feature::Block, 2),
    (Feature::Show, 6),
];

struct Gen {
    rng: Rng,
    flavor: Flavor,
    weights: Vec<(Feature, usize)>,
    out: String,
    indent: usize,
    scope: Vec<Var>,
    names: u32,
    /// Statements that are still to be written.
    budget: usize,
    depth: usize,
    /// The templates and large shapes that may still be written.
    templates_left: usize,
    big_left: usize,
    /// The large shape is one past what the operands of single instructions hold.
    huge: bool,
    in_template: bool,
    f: Func,
}

fn wrap(s: impl AsRef<str>) -> String {
    format!("{OPEN}{}{CLOSE}", s.as_ref())
}

/// The program of `seed`.
pub fn generate(flavor: Flavor, seed: u64) -> String {
    let mut rng = Rng::new(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0x5851_F42D_4C95_7F2D);
    for _ in 0..4 {
        rng.next();
    }
    let slice = [50, 300, 2_000, 20_000][rng.below(4)];
    let mut weights = Vec::new();
    for (feature, weight) in FEATURES {
        if !rng.chance(33) {
            weights.push((feature, 1 + rng.below(weight * 2)));
        }
    }
    let budget = match rng.below(4) {
        0 => 3 + rng.below(8),
        1 => 10 + rng.below(20),
        2 => 30 + rng.below(30),
        _ => 60 + rng.below(61),
    };
    let templates_left = rng.below(5);
    let big_left = usize::from(rng.chance(25));
    let huge = big_left > 0 && rng.chance(15);
    let mut out = format!("--difftest flavor={} seed={seed} slice={slice}\n", flavor.name());
    if flavor == Flavor::Luau {
        const MODES: [&str; 7] = [
            "--",
            "--!strict",
            "--!nonstrict",
            "--!native",
            "--!optimize 0",
            "--!optimize 1",
            "--!optimize 2",
        ];
        out.push_str(MODES[rng.below(MODES.len())]);
        out.push('\n');
    }
    let own = if flavor == Flavor::Luau { "e" } else { "own" };
    out.push_str(&PRELUDE.replace("OWN_MESSAGE", own));
    let mut g = Gen {
        rng,
        flavor,
        weights,
        out,
        indent: 0,
        scope: Vec::new(),
        names: 0,
        budget,
        depth: 0,
        templates_left,
        big_left,
        huge,
        in_template: false,
        f: Func {
            base: 0,
            window: Vec::new(),
            locals: PRELUDE_LOCALS,
            cost: 0,
            mult: 1,
            vararg: true,
            in_coroutine: false,
            returns: None,
            loops: Vec::new(),
        },
    };
    while g.budget > 0 {
        g.stmt();
    }
    // Every program has at least one template, so that short runs still cover them all.
    if g.templates_left > 0 {
        g.template();
    }
    g.finish();
    g.out
}

impl Gen {
    fn luau(&self) -> bool {
        self.flavor == Flavor::Luau
    }

    fn line(&mut self, text: impl AsRef<str>) {
        for _ in 0..self.indent {
            self.out.push_str("  ");
        }
        self.out.push_str(text.as_ref());
        self.out.push('\n');
    }

    fn open(&mut self, text: impl AsRef<str>) {
        self.line(text);
        self.indent += 1;
    }

    fn close(&mut self, text: impl AsRef<str>) {
        self.indent -= 1;
        self.line(text);
    }

    fn name(&mut self, prefix: &str) -> String {
        self.names += 1;
        // Nearly every name becomes a local, also those of helpers that `scope` does not list.
        self.f.locals += 1;
        format!("{prefix}{}", self.names)
    }

    fn room(&self, n: usize) -> bool {
        self.f.locals + n + 6 < self.most_locals()
    }

    fn most_locals(&self) -> usize {
        // Every `for` of Lua 5.2 has three more.
        if self.luau() { MAX_LOCALS } else { MAX_LOCALS - 30 }
    }

    fn declare(&mut self, name: &str, ty: Ty) {
        let value = matches!(ty, Ty::Num | Ty::Str | Ty::Bool);
        let shared = value && self.rng.chance(20);
        self.scope.push(Var {
            name: name.into(),
            ty,
            shared,
            assignable: value,
        });
    }

    fn declare_fixed(&mut self, name: &str, ty: Ty) {
        self.declare(name, ty);
        if let Some(v) = self.scope.last_mut() {
            v.assignable = false;
            v.shared = false;
        }
    }

    fn enter_block(&self) -> (usize, usize) {
        (self.scope.len(), self.f.locals)
    }

    fn leave_block(&mut self, (len, locals): (usize, usize)) {
        self.scope.truncate(len);
        self.f.locals = locals;
    }

    fn visible(&self) -> impl Iterator<Item = usize> + '_ {
        self.f.window.iter().copied().chain(self.f.base..self.scope.len())
    }

    fn pick(&mut self, wanted: impl Fn(&Var) -> bool) -> Option<usize> {
        let found: Vec<usize> = self.visible().filter(|&i| wanted(&self.scope[i])).collect();
        (!found.is_empty()).then(|| found[self.rng.below(found.len())])
    }

    fn pick_assignable(&mut self, wanted: impl Fn(Ty) -> bool) -> Option<usize> {
        let base = self.f.base;
        let found: Vec<usize> = self
            .visible()
            .filter(|&i| {
                let v = &self.scope[i];
                v.assignable && wanted(v.ty) && (i >= base || v.shared)
            })
            .collect();
        (!found.is_empty()).then(|| found[self.rng.below(found.len())])
    }

    fn read(&self, i: usize) -> String {
        let v = &self.scope[i];
        if v.shared {
            v.name.clone()
        } else {
            wrap(&v.name)
        }
    }

    fn name_of(&self, i: usize) -> String {
        self.scope[i].name.clone()
    }

    fn table(&mut self, wanted: impl Fn(Ty) -> bool) -> Option<String> {
        self.pick(|v| wanted(v.ty)).map(|i| self.name_of(i))
    }

    fn on(&self, f: Feature) -> bool {
        self.weights.iter().any(|w| w.0 == f)
    }

    /// Whether a call of `sig` fits into the cost of the function, and counts it.
    fn pay(&mut self, sig: Sig) -> bool {
        let cost = self.f.mult.saturating_mul(sig.cost);
        let fits = self.f.cost.saturating_add(cost) <= MAX_COST;
        if fits {
            self.f.cost += cost;
        }
        fits
    }

    /// Show every variable that is still in scope.
    fn finish(&mut self) {
        let names: Vec<String> = self.scope.iter().map(|v| v.name.clone()).collect();
        for chunk in names.chunks(8) {
            let _ = writeln!(self.out, "show({})", chunk.join(", "));
        }
    }
}
