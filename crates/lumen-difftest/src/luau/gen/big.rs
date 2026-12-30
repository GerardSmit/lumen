//! Shapes that are large in one dimension: locals, upvalues, constants, statements, nesting.

use super::{wrap, Gen};

impl Gen {
    pub(super) fn big(&mut self) {
        if self.big_left == 0 || self.f.mult > 2 || !self.room(8) {
            return self.local_value();
        }
        self.big_left -= 1;
        self.f.cost = self.f.cost.saturating_add(self.f.mult.saturating_mul(500));
        // A function of its own: the shapes need its registers and locals to themselves.
        self.open("local function shape()");
        match self.rng.below(8) {
            n if self.huge && n % 2 == 0 => self.huge_constants(),
            _ if self.huge => self.huge_loop(),
            0 => self.big_locals(),
            1 => self.big_constants(),
            2 => self.big_body(),
            3 => self.deep_blocks(),
            4 => self.deep_expression(),
            5 => self.deep_tables(),
            6 => self.long_lists(),
            _ => self.big_upvalues(),
        }
        self.close("end");
        self.line("shape()");
    }

    /// Up to about 180 locals in one function.
    fn big_locals(&mut self) {
        let n = 120 + self.rng.below(61);
        self.open("local function many(p)");
        for i in 0..n {
            let value = if self.rng.chance(10) {
                format!("p + {i}")
            } else {
                wrap(i.to_string())
            };
            self.line(format!("local v{i}_ = {value}"));
        }
        for i in (0..n).step_by(7) {
            self.line(format!("v{i}_ = v{i}_ + v{}_", n - 1 - i));
        }
        self.line("local sum = 0");
        for chunk in (0..n).collect::<Vec<_>>().chunks(10) {
            let terms: Vec<String> = chunk.iter().map(|i| format!("v{i}_")).collect();
            self.line(format!("sum = sum + {}", terms.join(" + ")));
        }
        self.line(format!("return sum, v0_, v{}_", n - 1));
        self.close("end");
        let p = self.rng.below(100);
        self.line(format!("show(many({p}))"));
    }

    /// More upvalues than one byte of an older format or a small cache holds.
    fn big_upvalues(&mut self) {
        let n = 61 + self.rng.below(90);
        self.open("local function make()");
        for i in 0..n {
            self.line(format!("local u{i}_ = {}", wrap(i.to_string())));
        }
        self.open("local function inner(k)");
        self.open("return function()");
        self.line("local sum = k");
        for chunk in (0..n).collect::<Vec<_>>().chunks(10) {
            let terms: Vec<String> = chunk.iter().map(|i| format!("u{i}_")).collect();
            self.line(format!("sum = sum + {}", terms.join(" + ")));
        }
        for i in (0..n).step_by(3) {
            self.line(format!("u{i}_ = u{i}_ + 1"));
        }
        self.line("return sum");
        self.close("end");
        self.close("end");
        self.line(format!("return inner(1), function() return u0_, u{}_ end", n - 1));
        self.close("end");
        self.line("local f, g = make()");
        self.line("show(f(), g())");
        self.line("show(f(), g())");
    }

    /// More than 255 constants in one function.
    fn big_constants(&mut self) {
        let n = 260 + self.rng.below(100);
        self.open("local function constants(p)");
        self.line("local t, list = {}, {}");
        for i in 0..n {
            match self.rng.below(5) {
                0 => self.line(format!("t.key{i} = {i}.5")),
                1 => self.line(format!("list[#list + 1] = \"s{i}\"")),
                2 => self.line(format!("t[{}] = p + {}", i + 1000, i * 3 + 1)),
                3 => self.line(format!("t.key{i} = p < {i}.25")),
                _ => self.line(format!("t[\"k {i}\"] = {}", i + 70000)),
            }
        }
        let last = n - 1;
        self.line(format!("return t, list, t.key{last}, p + {n}.75, p == \"s{last}\", p * -{n}"));
        self.close("end");
        let p = self.rng.below(300);
        self.line(format!("show(constants({p}))"));
    }

    /// More constants in one function than 16 bits count.
    fn huge_constants(&mut self) {
        let n = 22_100 + self.rng.below(100);
        self.open("local function constants(p)");
        self.line("local t, s = {}, p");
        for i in (0..n).step_by(20) {
            let items: Vec<String> =
                (i..n.min(i + 20)).map(|i| format!("t[{i}] = {i}.25 s = s + {i}.5 t.k{i} = \"v{i}\"")).collect();
            self.line(items.join(" "));
        }
        self.line("for i = 1, 3 do s = s + 3.125 if s < 0 then t.never = 99.5 end t[i + 0.5] = \"late\" .. i end");
        let last = n - 1;
        self.line(format!("return t, s, t.k{last}, t[{last}], t[1.5], p == \"none\", p < {n}.75"));
        self.close("end");
        let p = self.rng.below(300);
        self.line(format!("show(select(2, constants({p})))"));
    }

    /// Loops and branches whose jumps are longer than 16 bits reach.
    fn huge_loop(&mut self) {
        let n = 11_000 + self.rng.below(100);
        let body = |own: &mut Gen| {
            for _ in (0..n).step_by(20) {
                let items: Vec<String> = (0..20)
                    .map(|_| match own.rng.below(3) {
                        0 => format!("a = a + b b = (b * {} + c) % 1009 c = c - a", own.rng.below(9)),
                        1 => format!("c = (c + a) % 1013 a = a - {} b = b + c", own.rng.below(9)),
                        _ => format!("b = c - b a = (a + {} * b) % 997 c = c + 1", own.rng.below(9)),
                    })
                    .collect();
                own.line(items.join(" "));
            }
        };
        self.open("local function far(n)");
        self.line("local a, b, c, i = 1, 2, 3, 0");
        let (head, tail) = [
            ("for j = 1, n do i = j", "end"),
            ("while i < n do i = i + 1", "end"),
            ("repeat i = i + 1", "until i >= n"),
            ("for _, j in ipairs({1, 2, 3, 4}) do i = i + j", "end"),
        ][self.rng.below(4)];
        self.open(head);
        self.open("if i % 2 == 0 then");
        body(self);
        self.close("end");
        self.line("if a < 0 then a = -a % 1019 end");
        self.close(tail);
        self.line("return a, b, c, i");
        self.close("end");
        let n = 1 + self.rng.below(6);
        self.line(format!("show(far({n}))"));
    }

    /// Hundreds of statements in one function.
    fn big_body(&mut self) {
        let n = 500 + self.rng.below(200);
        self.open("local function long(a, b)");
        self.line("local c, d, t, log = 0, 1, {}, {}");
        for i in 0..n {
            let k = 1 + self.rng.below(9);
            let text = match self.rng.below(9) {
                0 => format!("a = a + {k}"),
                1 => format!("b = (b * {k} + a) % 1009"),
                2 => format!("c = c + (a < b and {k} or -{k})"),
                3 => format!("d = math.abs(d - c) % 977 + {i}"),
                4 => format!("t[{k}] = (t[{k}] or 0) + d"),
                5 => format!("if c > d then c = c - d else c = c + {k} end"),
                6 => "a, b, c = b, c, a".to_string(),
                7 => format!("for j = 1, {k} do d = d + j end"),
                _ => "log[#log + 1] = a + b + c + d".to_string(),
            };
            self.line(text);
        }
        self.line("return a, b, c, d, #log, log[1], log[#log], t[1], t[9]");
        self.close("end");
        let (a, b) = (self.rng.below(50), self.rng.below(50));
        self.line(format!("show(long({a}, {b}))"));
    }

    fn deep_blocks(&mut self) {
        let n = 20 + self.rng.below(41);
        self.line("local total, hooks = 0, {}");
        let mut closes = Vec::new();
        for i in 0..n {
            let (head, tail) = match self.rng.below(6) {
                0 => ("do".to_string(), "end".to_string()),
                1 => ("if total >= 0 then".into(), "end".into()),
                2 => (format!("for j{i}_ = 1, 1 do"), "end".into()),
                3 => (format!("local w{i}_ = true while w{i}_ do w{i}_ = false"), "end".into()),
                4 => ("repeat".into(), "until true".into()),
                _ => ("if total < 0 then total = 0 else".into(), "end".into()),
            };
            self.open(head);
            self.line(format!("local d{i}_ = total + {i}"));
            self.line(format!("total = d{i}_"));
            if i % 7 == 0 {
                self.line(format!("hooks[#hooks + 1] = function() d{i}_ = d{i}_ + 1 return d{i}_ end"));
            }
            closes.push(tail);
        }
        for tail in closes.into_iter().rev() {
            self.close(tail);
        }
        self.line("show(total)");
        self.line("for i = 1, #hooks do show(hooks[i](), hooks[i]()) end");
    }

    fn deep_expression(&mut self) {
        let n = 20 + self.rng.below(41);
        self.open("local function deep(x, s)");
        let mut right = "x".to_string();
        let mut left = "x".to_string();
        let mut joined = "s".to_string();
        let mut calls = "x".to_string();
        let mut logic = "nil".to_string();
        for i in 0..n {
            let op = ["+", "-", "*"][self.rng.below(3)];
            right = format!("{i} {op} ({right})");
            left = format!("({left}) {op} {i}");
            joined = if self.rng.chance(50) {
                format!("{i} .. ({joined})")
            } else {
                format!("({joined}) .. s")
            };
            calls = format!("math.max({calls}, {i})");
            let join = ["and", "or"][self.rng.below(2)];
            logic = format!("({logic} {join} {i})");
        }
        self.line(format!("local a = {right}"));
        self.line(format!("local b = {left}"));
        self.line(format!("local c = {joined}"));
        self.line(format!("return a, b, cap(c), #c, {calls}, {logic}"));
        self.close("end");
        let x = wrap(self.rng.below(9).to_string());
        self.line(format!("show(deep({x}, \"z\"))"));
    }

    /// Nested constructors, chains of fields and of calls.
    fn deep_tables(&mut self) {
        let n = 10 + self.rng.below(31);
        let mut table = "{v = 0}".to_string();
        for i in 1..n {
            table = format!("{{v = {i}, next = {table}}}");
        }
        self.line(format!("local t = {table}"));
        self.line(format!("show(t{}.v)", ".next".repeat(n - 1)));
        self.line("local function f() return f end");
        self.line(format!("show(f{} == f)", "()".repeat(n)));
        let inner = self.rng.below(9);
        let nested = format!("{}{inner}{}", "{".repeat(n), "}".repeat(n));
        self.line(format!("local u = {nested}"));
        self.line(format!("show(u{})", "[1]".repeat(n)));
        self.line(format!("show(trap(pcall(function() return t{}.v end)))", ".next".repeat(n)));
    }

    /// Long constructors, argument lists and concatenations.
    fn long_lists(&mut self) {
        let n = 50 + self.rng.below(251);
        let items: Vec<String> = (0..n)
            .map(|i| match self.rng.below(8) {
                0 => format!("\"s{i}\""),
                1 => format!("k{i} = {i}"),
                2 => format!("{{{i}}}"),
                3 => format!("[{}] = {i}", i + 1000),
                _ => i.to_string(),
            })
            .collect();
        self.line(format!("local t = {{{}}}", items.join(", ")));
        self.line("local count = 0");
        self.line("for _ in pairs(t) do count = count + 1 end");
        self.line("show(count, t[1], t[2], t[50])");
        let numbers: Vec<String> = (0..n.min(200)).map(|i| i.to_string()).collect();
        self.line(format!("show(select(\"#\", {0}), math.max({0}))", numbers.join(", ")));
        let parts = 2 + self.rng.below(59);
        let concat: Vec<String> = (0..parts)
            .map(|i| if i % 3 == 0 { format!("\"p{i}\"") } else { wrap(i.to_string()) })
            .collect();
        self.line(format!("show({})", concat.join(" .. ")));
        let many = self.concat(parts, 0).text();
        self.line(format!("show(cap({many}))"));
    }
}
