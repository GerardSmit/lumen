//! Programs of a fixed shape with random constants and statements inside.
//!
//! A template file holds blocks that start with `--@ name`. In a block, `$n` and `$m` are small
//! integers (the same throughout the block), `$a` `$b` `$c` number constants, `$s` `$t` string
//! literals, `$x` a number expression, `$q` a boolean expression and a line `$$` random
//! statements. A block runs in a `do` block of its own.

use super::{wrap, Flavor, Gen};

const COMMON: &str = include_str!("common.lua");
const LANGUAGE: &str = include_str!("language.lua");
const LUAU: &str = include_str!("luau.lua");
const LUA52: &str = include_str!("lua52.lua");

/// Blocks with metamethods that yield. Lua 5.2 lets them, and Lumen does not yet.
const YIELDING_METAMETHODS: [&str; 2] = ["boundaries", "yieldmeta"];

/// The bodies of the blocks of the templates of `flavor`.
fn blocks(flavor: Flavor) -> Vec<&'static str> {
    let own = match flavor {
        Flavor::Luau => LUAU,
        Flavor::Lua52 => LUA52,
    };
    [COMMON, LANGUAGE, own]
        .into_iter()
        .flat_map(|file| file.split("--@ ").skip(1))
        .filter_map(|block| block.split_once('\n'))
        .filter(|(name, _)| flavor == Flavor::Luau || !YIELDING_METAMETHODS.contains(&name.trim()))
        .map(|(_, body)| body)
        .collect()
}

impl Gen {
    pub(super) fn template(&mut self) {
        if self.in_template || self.templates_left == 0 || self.f.mult > 4 || !self.room(50) {
            return self.local_value();
        }
        self.templates_left -= 1;
        self.in_template = true;
        let all = blocks(self.flavor);
        // The templates of one flavor alone are few, so they are picked more often.
        let common = blocks(self.flavor).len() - self.own_blocks();
        let index = if self.rng.chance(35) {
            common + self.rng.below(all.len() - common)
        } else {
            self.rng.below(all.len())
        };
        let n = (2 + self.rng.below(7)).to_string();
        let m = (2 + self.rng.below(7)).to_string();

        let cost = self.f.mult.saturating_mul(100);
        self.f.cost = self.f.cost.saturating_add(cost);
        self.open("do");
        let locals = self.f.locals;
        let in_coroutine = self.f.in_coroutine;
        let state = self.enter_func(false, false, 0, self.f.mult.saturating_mul(10));
        self.f.returns = None;
        self.f.locals = locals + 40;
        for line in all[index].lines() {
            if line.trim() == "$$" {
                if self.budget > 0 {
                    self.body(3);
                }
                continue;
            }
            let text = self.fill(line, &n, &m);
            self.line(text);
        }
        let cost = self.leave_func(state);
        self.f.cost = self.f.cost.saturating_add(cost);
        self.f.in_coroutine = in_coroutine;
        self.close("end");
        self.in_template = false;
    }

    fn own_blocks(&self) -> usize {
        let own = match self.flavor {
            Flavor::Luau => LUAU,
            Flavor::Lua52 => LUA52,
        };
        own.split("--@ ").count() - 1
    }

    fn fill(&mut self, line: &str, n: &str, m: &str) -> String {
        let mut out = String::new();
        let mut rest = line;
        while let Some(at) = rest.find('$') {
            out.push_str(&rest[..at]);
            rest = &rest[at + 1..];
            let value = match rest.chars().next() {
                Some('n') => n.to_string(),
                Some('m') => m.to_string(),
                Some('a' | 'b' | 'c') => self.constant(),
                Some('s' | 't') => self.literal(),
                Some('x') => self.num_atom(2),
                Some('q') => wrap(format!("({})", self.boolean(2))),
                _ => {
                    out.push('$');
                    continue;
                }
            };
            out.push_str(&value);
            rest = &rest[1..];
        }
        out.push_str(rest);
        out
    }
}
