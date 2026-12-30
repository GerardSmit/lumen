//! Statements: the choice of the next one, locals, assignments and control flow.

use super::{wrap, Feature, Gen, Sig, Ty, Var, MAX_DEPTH, MAX_MULT};

impl Gen {
    pub(super) fn stmt(&mut self) {
        self.budget = self.budget.saturating_sub(1);
        self.f.cost = self.f.cost.saturating_add(self.f.mult);
        let total: usize = self.weights.iter().map(|w| w.1).sum();
        if total == 0 || self.rng.chance(22) {
            return match self.rng.below(5) {
                0 => self.assign(),
                1 => self.show_stmt(),
                2 if self.depth > 0 => self.jump(),
                3 if self.f.in_coroutine => self.yield_stmt(),
                _ => self.local_value(),
            };
        }
        let mut at = self.rng.below(total);
        let mut feature = Feature::Call;
        for &(f, w) in &self.weights {
            if at < w {
                feature = f;
                break;
            }
            at -= w;
        }
        match feature {
            Feature::MultiLocal => self.multi_local(),
            Feature::MultiAssign => self.multi_assign(),
            Feature::Compound => self.compound(),
            Feature::If => self.if_stmt(),
            Feature::NumFor => self.num_for(),
            Feature::While => self.while_stmt(),
            Feature::Repeat => self.repeat_stmt(),
            Feature::Ipairs => self.ipairs(),
            Feature::Pairs => self.pairs(),
            Feature::Iterator => self.iterator(),
            Feature::Closures => self.closures(),
            Feature::Function => {
                if self.can_nest() && self.room(1) {
                    self.function();
                } else {
                    self.local_value();
                }
            }
            Feature::Call | Feature::Vararg | Feature::Bit32 => self.call_stmt(),
            Feature::Pcall => self.pcall(),
            Feature::Error => self.error(),
            Feature::TableOps => self.table_ops(),
            Feature::Metatable => self.metatable(),
            Feature::Coroutine => self.coroutine(),
            Feature::ManyLocals => self.many_locals(),
            Feature::Strings => self.strings(),
            Feature::Goto => self.goto(),
            Feature::Env => self.env(),
            Feature::Recursion => self.recursion(),
            Feature::Method => self.method(),
            Feature::Filter => self.filter(),
            Feature::Constructor => self.constructor(),
            Feature::Template => self.template(),
            Feature::Big => self.big(),
            Feature::Block => self.block(),
            Feature::Show => self.show_stmt(),
        }
    }

    /// Show a few values, with calls in the middle and at the end of the list.
    pub(super) fn show_stmt(&mut self) {
        let n = 1 + self.rng.below(4);
        let mut values = Vec::new();
        for _ in 0..n {
            values.push(match self.rng.below(6) {
                0 => self.num(3),
                1 => self.string(3),
                2 => self.boolean(3),
                3 => self.any_ex(3).text(),
                4 => match self.call(2) {
                    Some((call, _)) if self.rng.chance(40) => format!("({call})"),
                    Some((call, _)) => wrap(call),
                    None => self.num(3),
                },
                _ => self.open_values(2).unwrap_or_else(|| self.num(2)),
            });
        }
        self.line(format!("show({})", values.join(", ")));
    }

    /// Up to `n` more statements in a block of their own.
    pub(super) fn body(&mut self, n: usize) {
        let mark = self.enter_block();
        self.depth += 1;
        let n = 1 + self.rng.below(n);
        for _ in 0..n {
            if self.budget == 0 {
                break;
            }
            self.stmt();
        }
        self.depth -= 1;
        self.leave_block(mark);
    }

    pub(super) fn can_nest(&self) -> bool {
        self.depth < MAX_DEPTH && self.budget > 1
    }

    /// Open a loop of `n` iterations and run `rest` as its body.
    pub(super) fn loop_body(&mut self, n: u64) {
        let outer = self.f.mult;
        self.f.mult = outer.saturating_mul(n.max(1));
        self.f.cost = self.f.cost.saturating_add(self.f.mult);
        if self.luau() {
            self.f.loops.push(String::new());
            self.body(4);
        } else {
            let label = self.name("cont");
            self.f.loops.push(label.clone());
            self.open("do");
            self.body(4);
            self.close("end");
            self.line(format!("::{label}::"));
        }
        self.f.loops.pop();
        self.f.mult = outer;
    }

    pub(super) fn count(&mut self) -> u64 {
        let most = (MAX_MULT / self.f.mult).max(1);
        let n = if self.f.mult == 1 && self.rng.chance(20) {
            20 + self.rng.below(100)
        } else {
            1 + self.rng.below(6)
        };
        (n as u64).min(most)
    }

    pub(super) fn returned(&mut self, n: usize) -> String {
        let values: Vec<String> = (0..n).map(|_| self.num(2)).collect();
        if values.is_empty() {
            "return".into()
        } else {
            format!("return {}", values.join(", "))
        }
    }

    pub(super) fn jump(&mut self) {
        let cond = self.boolean(1);
        match self.f.loops.last().cloned() {
            Some(label) => {
                let jump = if self.rng.chance(50) {
                    "break".into()
                } else if label.is_empty() {
                    "continue".into()
                } else {
                    format!("goto {label}")
                };
                self.line(format!("if {cond} then {jump} end"));
            }
            None => {
                if let Some(n) = self.f.returns {
                    let r = self.returned(n);
                    self.line(format!("if {cond} then {r} end"));
                } else {
                    self.line(format!("show({cond})"));
                }
            }
        }
    }

    /// A type annotation for a local or a parameter, in Luau now and then.
    pub(super) fn annotation(&mut self, ty: Ty) -> &'static str {
        if !self.luau() || !self.rng.chance(12) {
            return "";
        }
        match ty {
            Ty::Num => [": number", ": number?", ": any", ": number | string"][self.rng.below(4)],
            Ty::Str => [": string", ": string?", ": any"][self.rng.below(3)],
            Ty::Bool => [": boolean", ": boolean | nil", ": unknown"][self.rng.below(3)],
            _ => ": any",
        }
    }

    pub(super) fn local_value(&mut self) {
        if !self.room(1) {
            return self.assign();
        }
        let (name, value, ty) = match self.rng.below(8) {
            0 => (self.name("s"), self.capped(3), Ty::Str),
            1 => (self.name("b"), self.boolean(3), Ty::Bool),
            _ => (self.name("n"), self.num(4), Ty::Num),
        };
        let note = self.annotation(ty);
        if self.depth == 0 && self.rng.chance(8) {
            let global = format!("g_{name}");
            self.line(format!("{global} = {value}"));
            self.scope.push(Var { name: global, ty, shared: true, assignable: true });
        } else if self.luau() && self.rng.chance(8) {
            self.line(format!("const {name}{note} = {value}"));
            self.declare_fixed(&name, ty);
        } else if self.rng.chance(6) {
            self.line(format!("local {name}{note}"));
            self.line(format!("{name} = {value}"));
            self.declare(&name, ty);
        } else {
            self.line(format!("local {name}{note} = {value}"));
            self.declare(&name, ty);
        }
    }

    pub(super) fn assign(&mut self) {
        let Some(i) = self.pick_assignable(|_| true) else {
            return self.show_stmt();
        };
        let value = match self.scope[i].ty {
            Ty::Str => self.capped(3),
            Ty::Bool => self.boolean(3),
            _ => self.num(4),
        };
        let name = self.name_of(i);
        self.line(format!("{name} = {value}"));
    }

    pub(super) fn multi_local(&mut self) {
        let n = 2 + self.rng.below(4);
        if !self.room(n) {
            return self.assign();
        }
        let names: Vec<String> = (0..n).map(|_| self.name("m")).collect();
        let (values, typed) = match self.call(3) {
            Some((call, min)) if self.rng.chance(70) => match self.rng.below(5) {
                0 => {
                    let first = self.num(2);
                    (format!("{first}, {call}"), 1 + min)
                }
                // Parenthesised and in the middle, a call gives exactly one value.
                1 => {
                    let last = self.num(2);
                    (format!("({call}), {last}"), if min > 0 { 2 } else { 0 })
                }
                _ => (wrap(call), min),
            },
            _ => {
                // Fewer or more values than targets.
                let m = 1 + self.rng.below(n + 2);
                let values: Vec<String> = (0..m).map(|_| self.num(2)).collect();
                (values.join(", "), m)
            }
        };
        self.line(format!("local {} = {values}", names.join(", ")));
        for (i, name) in names.iter().enumerate() {
            self.declare(name, if i < typed { Ty::Num } else { Ty::Any });
        }
    }

    pub(super) fn multi_assign(&mut self) {
        let mut targets: Vec<usize> = Vec::new();
        for _ in 0..3 {
            if let Some(i) = self.pick_assignable(|t| matches!(t, Ty::Num)) {
                if !targets.contains(&i) {
                    targets.push(i);
                }
            }
        }
        let mut names: Vec<String> = targets.iter().map(|&i| self.name_of(i)).collect();
        let list = self.table(|t| matches!(t, Ty::List));
        let rec = self.table(|t| matches!(t, Ty::Rec));
        if self.rng.chance(50) && names.len() >= 2 {
            let mut values: Vec<String> = targets.iter().map(|&i| self.read(i)).collect();
            values.rotate_left(1);
            return self.line(format!("{} = {}", names.join(", "), values.join(", ")));
        }
        if let Some(list) = list {
            let (t, k) = (self.name("tab"), self.name("key"));
            self.line(format!("local function {t}() show(\"t\") return {list} end"));
            self.line(format!("local function {k}(i) show(\"k\", i) return i end"));
            names.insert(0, format!("{t}()[{k}(1)]"));
            if self.rng.chance(50) {
                names.push(format!("{t}()[{k}(#{list} + 1)]"));
            }
        }
        if let Some(rec) = rec {
            names.push(format!("{rec}.{}", ["a", "b", "c"][self.rng.below(3)]));
        }
        if names.is_empty() {
            return self.local_value();
        }
        let mut values: Vec<String> = (0..names.len()).map(|_| self.num(2)).collect();
        if self.rng.chance(30) {
            values.extend(self.call(2).map(|c| wrap(c.0)));
        }
        // Real Luau may store into a local before it computes the values behind the first one.
        if self.luau() && values.iter().skip(1).any(|v| v.contains('(')) {
            let all = self.name("all");
            self.f.locals += 1;
            self.line(format!("local {all} = table.pack({})", values.join(", ")));
            values = (1..=names.len()).map(|i| format!("{all}[{i}]")).collect();
        }
        self.line(format!("{} = {}", names.join(", "), values.join(", ")));
    }

    pub(super) fn compound(&mut self) {
        let Some(i) = self.pick_assignable(|t| matches!(t, Ty::Num | Ty::Str)) else {
            return self.local_value();
        };
        let name = self.name_of(i);
        if matches!(self.scope[i].ty, Ty::Str) {
            let v = self.string(2);
            if self.luau() {
                self.line(format!("{name} ..= {v}"));
                self.line(format!("{name} = cap({name})"));
            } else {
                self.line(format!("{name} = cap({name} .. ({v}))"));
            }
            return;
        }
        let ops: &[&str] = if self.luau() {
            &["+", "-", "*", "/", "//", "%", "^"]
        } else {
            &["+", "-", "*", "/", "%", "^"]
        };
        let op = ops[self.rng.below(ops.len())];
        let v = self.num(3);
        let target = match self.table(|t| matches!(t, Ty::Rec)) {
            Some(rec) if self.rng.chance(30) => format!("{rec}.{}", ["a", "b"][self.rng.below(2)]),
            _ => match self.table(|t| matches!(t, Ty::List)) {
                Some(list) if self.rng.chance(15) => {
                    self.line(format!("{list}[1] = num({list}[1])"));
                    format!("{list}[1]")
                }
                _ => name,
            },
        };
        if self.luau() {
            // Real Luau rounds a remainder once or twice, as its compiler liked: with numbers that are
            // exact both ways it does not matter.
            let v = match op {
                "%" => format!("near({v})"),
                "^" => super::expr::exponent(&v),
                _ => v,
            };
            if op == "%" {
                self.line(format!("{target} = near({target})"));
            }
            self.line(format!("{target} {op}= {v}"));
        } else {
            self.line(format!("{target} = {target} {op} ({v})"));
        }
    }

    pub(super) fn if_stmt(&mut self) {
        if !self.can_nest() {
            return self.assign();
        }
        let c = if self.rng.chance(15) { self.any_ex(3).text() } else { self.boolean(3) };
        self.open(format!("if {c} then"));
        self.body(3);
        while self.rng.chance(20) {
            let c = self.boolean(2);
            self.indent -= 1;
            self.open(format!("elseif {c} then"));
            self.body(2);
        }
        if self.rng.chance(40) {
            self.indent -= 1;
            self.open("else");
            self.body(3);
        }
        self.close("end");
    }

    /// A `do` block with locals that shadow others, and comments in between.
    pub(super) fn block(&mut self) {
        if !self.can_nest() || !self.room(2) {
            return self.assign();
        }
        self.open("do");
        let mark = self.enter_block();
        if let Some(i) = self.pick(|v| matches!(v.ty, Ty::Num)) {
            let name = self.name_of(i);
            let comment = ["", " --[[ c ]]", " --[==[ ]] ]==]", " -- end"][self.rng.below(4)];
            self.line(format!("local {name} = {name}{comment}"));
            self.f.locals += 1;
            self.declare(&name, Ty::Num);
            // A function may see both entries under the one name, so neither may be wrapped.
            self.scope[i].shared = true;
            if let Some(v) = self.scope.last_mut() {
                v.shared = true;
            }
        }
        self.body(4);
        self.leave_block(mark);
        self.close("end");
    }

    pub(super) fn num_for(&mut self) {
        if !self.can_nest() || self.f.loops.len() >= 4 || !self.room(4) {
            return self.assign();
        }
        let n = self.count();
        let i = self.name("i");
        let (range, turns) = match self.rng.below(9) {
            0 => (format!("{}, 1, {}", wrap(n.to_string()), wrap("-1")), n),
            1 => (format!("1, {}, 0.5", wrap(n.to_string())), n * 2),
            2 => (format!("{}, 0, -0.25", wrap(n.min(20).to_string())), n.min(20) * 4 + 1),
            // Lua 5.2 starts at `start - step + step`, which is rounded.
            3 => {
                let (start, step) = if self.luau() { ("0.1", "0.7") } else { ("0.5", "0.75") };
                (format!("{start}, {}, {}", wrap(n.to_string()), wrap(step)), n * 2)
            }
            4 => (format!("-{n}, {}, 3", wrap(n.to_string())), n),
            5 => {
                let big = ["2147483646", "4294967295", "9007199254740800", "-2147483649"][self.rng.below(4)];
                (format!("{}, {big} + {n}", wrap(big)), n + 1)
            }
            _ => match self.table(|t| matches!(t, Ty::List)) {
                Some(t) if self.rng.chance(30) => (format!("1, math.min(#{t}, {n})"), n),
                _ => (format!("{}, {}", wrap("1"), wrap(n.to_string())), n),
            },
        };
        self.open(format!("for {i} = {range} do"));
        let mark = self.enter_block();
        self.declare_fixed(&i, Ty::Num);
        self.loop_body(turns);
        self.leave_block(mark);
        self.close("end");
    }

    pub(super) fn while_stmt(&mut self) {
        if !self.can_nest() || self.f.loops.len() >= 4 || !self.room(2) {
            return self.assign();
        }
        let n = self.count();
        let c = self.name("c");
        self.line(format!("local {c} = 0"));
        self.declare_fixed(&c, Ty::Num);
        let extra = if self.rng.chance(30) {
            format!(" and ({})", self.boolean(1))
        } else {
            String::new()
        };
        self.open(format!("while {c} < {}{extra} do", wrap(n.to_string())));
        self.line(format!("{c} = {c} + 1"));
        self.loop_body(n);
        self.close("end");
    }

    pub(super) fn repeat_stmt(&mut self) {
        if !self.can_nest() || self.f.loops.len() >= 4 || !self.room(3) {
            return self.assign();
        }
        let n = self.count();
        let c = self.name("c");
        let d = self.name("done");
        self.line(format!("local {c} = 0"));
        self.declare_fixed(&c, Ty::Num);
        self.open("repeat");
        let mark = self.enter_block();
        self.line(format!("{c} = {c} + 1"));
        // In front of the body: `continue` may not skip a local that the condition reads.
        self.line(format!("local {d} = {c} >= {}", wrap(n.to_string())));
        self.declare_fixed(&d, Ty::Bool);
        self.loop_body(n);
        let extra = if self.rng.chance(30) {
            format!(" or ({})", self.boolean(1))
        } else {
            String::new()
        };
        self.leave_block(mark);
        self.close(format!("until {d}{extra}"));
    }

    pub(super) fn ipairs(&mut self) {
        if !self.can_nest() || self.f.loops.len() >= 4 || !self.room(6) {
            return self.assign();
        }
        let Some(list) = self.some_list() else { return };
        // The source is a call, so that the iteration starts from one.
        let get = self.name("get");
        self.line(format!("local function {get}(t) return t end"));
        let (i, v) = (self.name("i"), self.name("v"));
        let source = if self.rng.chance(50) { format!("{get}({list})") } else { list.clone() };
        // A copy keeps the loop finite when its body appends to the list.
        let copy = format!("{{table.unpack({source}, 1, math.min(#{list}, 8))}}");
        let source = if self.luau() && self.rng.chance(30) { copy } else { format!("ipairs({copy})") };
        self.open(format!("for {i}, {v} in {source} do"));
        let mark = self.enter_block();
        self.declare_fixed(&i, Ty::Num);
        self.declare_fixed(&v, Ty::Num);
        self.loop_body(8);
        self.leave_block(mark);
        self.close("end");
    }

    pub(super) fn pairs(&mut self) {
        if !self.room(6) {
            return self.assign();
        }
        let Some(rec) = self.some_rec() else { return };
        let (keys, k, v) = (self.name("keys"), self.name("k"), self.name("v"));
        self.line(format!("local {keys} = {{}}"));
        let source = match self.rng.below(4) {
            0 => format!("next, {rec}"),
            1 => format!("next, {rec}, nil"),
            2 if self.luau() => rec,
            _ => format!("pairs({rec})"),
        };
        self.open(format!("for {k}, {v} in {source} do"));
        self.line(format!("{keys}[#{keys} + 1] = {k} .. \"=\" .. fmt({v}, 0)"));
        self.close("end");
        self.line(format!("table.sort({keys})"));
        self.declare(&keys, Ty::Strs);
    }

    pub(super) fn iterator(&mut self) {
        if !self.can_nest() || self.f.loops.len() >= 4 || !self.room(12) {
            return self.assign();
        }
        let n = self.count().min(8);
        let vars = 1 + self.rng.below(6);
        let values = 1 + self.rng.below(6);
        let results = |i: &str| {
            (0..values)
                .map(|k| match k {
                    0 => i.to_string(),
                    k => format!("{i} * {k} + 1"),
                })
                .collect::<Vec<_>>()
                .join(", ")
        };
        let names: Vec<String> = (0..vars).map(|_| self.name("it")).collect();
        let bound = wrap(n.to_string());
        let source = match self.rng.below(5) {
            0 | 1 => {
                let it = self.name("iter");
                self.open(format!("local function {it}(n, i)"));
                self.line("if i >= n then return nil end");
                self.line("i = i + 1");
                self.line(format!("return {}", results("i")));
                self.close("end");
                match self.rng.below(3) {
                    0 => format!("{it}, {bound}, 0"),
                    1 => {
                        let get = self.name("get");
                        self.line(format!("local function {get}() return {it}, {bound}, 0 end"));
                        format!("{get}()")
                    }
                    _ => {
                        let get = self.name("get");
                        self.line(format!("local function {get}(f, n) return f, n, 0 end"));
                        let count = self.name("count");
                        self.line(format!("local function {count}() return {it}, {bound} end"));
                        format!("{get}({count}())")
                    }
                }
            }
            2 | 3 => {
                let mk = self.name("mk");
                self.open(format!("local function {mk}(n)"));
                self.line("local i = 0");
                self.open("return function()");
                self.line("if i >= n then return nil end");
                self.line("i = i + 1");
                self.line(format!("return {}", results("i")));
                self.close("end");
                self.close("end");
                format!("{mk}({bound})")
            }
            _ => format!(
                "coroutine.wrap(function() for i = 1, {bound} do coroutine.yield({}) end end)",
                results("i")
            ),
        };
        self.open(format!("for {} in {source} do", names.join(", ")));
        let mark = self.enter_block();
        for (k, name) in names.iter().enumerate() {
            self.declare_fixed(name, if k < values { Ty::Num } else { Ty::Any });
        }
        self.loop_body(n);
        self.leave_block(mark);
        self.close("end");
    }

    pub(super) fn goto(&mut self) {
        if self.luau() {
            return self.jump();
        }
        if !self.can_nest() || !self.room(2) {
            return self.assign();
        }
        if self.rng.chance(50) && self.f.loops.len() < 4 {
            let n = self.count();
            let (c, back) = (self.name("c"), self.name("back"));
            self.line(format!("local {c} = 0"));
            self.declare_fixed(&c, Ty::Num);
            self.line(format!("::{back}::"));
            self.line(format!("{c} = {c} + 1"));
            let outer = self.f.mult;
            self.f.mult = outer.saturating_mul(n);
            self.open("do");
            self.body(4);
            self.close("end");
            self.f.mult = outer;
            self.line(format!("if {c} < {} then goto {back} end", wrap(n.to_string())));
        } else {
            let out = self.name("out");
            self.open("do");
            let mark = self.enter_block();
            self.body(2);
            self.open("do");
            let c = self.boolean(2);
            self.line(format!("if {c} then goto {out} end"));
            self.body(3);
            self.close("end");
            self.body(2);
            self.leave_block(mark);
            self.close("end");
            self.line(format!("::{out}::"));
            if self.rng.chance(20) {
                self.line(";");
            }
        }
    }

    pub(super) fn call_stmt(&mut self) {
        let Some((call, min)) = self.call(4) else {
            if self.can_nest() && self.room(1) {
                self.function();
            } else {
                self.local_value();
            }
            return;
        };
        match self.rng.below(4) {
            0 => self.line(call),
            1 => self.line(format!("show({call})")),
            2 if min > 0 => match self.pick_assignable(|t| matches!(t, Ty::Num)) {
                Some(i) => {
                    let name = self.name_of(i);
                    self.line(format!("{name} = {call}"));
                }
                None => self.line(format!("show({call})")),
            },
            _ => {
                if !self.room(1) {
                    return self.line(format!("show(select(\"#\", {call}))"));
                }
                if self.rng.chance(50) {
                    let t = self.name("res");
                    self.line(format!("local {t} = {{{}}}", wrap(call)));
                    self.declare(&t, Ty::List);
                } else {
                    let t = self.name("res");
                    self.line(format!("local {t} = select(\"#\", {call})"));
                    self.declare(&t, Ty::Num);
                }
            }
        }
    }

    /// A function that was declared is called like any other of the program.
    pub(super) fn declare_function(&mut self, name: &str, params: usize, min: usize, cost: u64) {
        self.declare_fixed(name, Ty::Fun(Sig { params, min, cost }));
    }
}
