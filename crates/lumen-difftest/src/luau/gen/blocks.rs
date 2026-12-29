//! Functions, closures, coroutines, errors and tables.

use super::{wrap, Func, Gen, Sig, Ty, WINDOW};

impl Gen {
    /// Start a function: its locals and what it sees of the surroundings.
    pub(super) fn enter_func(&mut self, vararg: bool, in_coroutine: bool, returns: usize, mult: u64) -> (Func, usize) {
        let mut outer: Vec<usize> = self.visible().collect();
        while outer.len() > WINDOW {
            outer.swap_remove(self.rng.below(outer.len()));
        }
        outer.sort_unstable();
        let mark = self.scope.len();
        let f = Func {
            base: mark,
            window: outer,
            locals: 0,
            cost: 0,
            mult,
            vararg,
            in_coroutine,
            returns: Some(returns),
            loops: Vec::new(),
        };
        self.depth += 1;
        (std::mem::replace(&mut self.f, f), mark)
    }

    /// End a function and give the cost of what it ran.
    pub(super) fn leave_func(&mut self, (outer, mark): (Func, usize)) -> u64 {
        self.depth -= 1;
        self.scope.truncate(mark);
        std::mem::replace(&mut self.f, outer).cost
    }

    /// The parameters, the statements and the last `return` of a function that has been opened.
    /// Returns how many values it gives at least.
    fn func_body(&mut self, params: &[String], returns: usize) -> usize {
        for p in params {
            let default = self.rng.below(9);
            self.line(format!("if {p} == nil then {p} = {default} end"));
            self.declare(p, Ty::Num);
        }
        if self.f.vararg {
            match self.rng.below(4) {
                0 => {
                    let t = self.name("va");
                    self.line(format!("local {t} = {{...}}"));
                    self.declare(&t, Ty::List);
                }
                1 => {
                    let t = self.name("va");
                    self.line(format!("local {t} = table.pack(...)"));
                    self.line(format!("show({t}.n, table.unpack({t}, 1, {t}.n))"));
                }
                2 => self.line("show(select(\"#\", ...), ...)"),
                _ => {}
            }
        }
        if self.budget > 0 {
            self.body(5);
        }
        let mut min = returns;
        match self.rng.below(5) {
            0 if self.f.vararg => {
                if returns == 0 {
                    self.line("return ...");
                } else {
                    let first = self.returned(returns);
                    self.line(format!("{first}, ..."));
                }
            }
            1 | 2 => match self.call(2) {
                Some((call, m)) => {
                    let keep = returns.min(2);
                    if keep == 0 {
                        self.line(format!("return {call}"));
                    } else {
                        let first = self.returned(keep);
                        self.line(format!("{first}, {call}"));
                    }
                    min = returns.min(keep + m);
                }
                None => {
                    let r = self.returned(returns);
                    self.line(r);
                }
            },
            _ => {
                let r = self.returned(returns);
                self.line(r);
            }
        }
        min
    }

    /// Define a function and give its name and signature.
    pub(super) fn function(&mut self) -> Sig {
        let nparams = match self.rng.below(100) {
            0..=79 => self.rng.below(4),
            80..=96 => self.rng.below(9),
            _ => 10 + self.rng.below(20),
        };
        let vararg = self.on(super::Feature::Vararg) && self.rng.chance(30);
        let returns = self.rng.below(6).min(if self.rng.chance(50) { 1 } else { 5 });
        let name = self.name("f");
        let params: Vec<String> = (0..nparams).map(|_| self.name("p")).collect();
        let mut list: Vec<String> = params
            .iter()
            .map(|p| {
                let note = self.annotation(Ty::Num);
                format!("{p}{note}")
            })
            .collect();
        if vararg {
            let typed = self.luau() && self.rng.chance(15);
            list.push(if typed { "...: number".into() } else { "...".into() });
        }
        let mut generics = "";
        let mut result = "";
        if self.luau() {
            if self.rng.chance(6) {
                generics = ["<T>", "<T, U...>"][self.rng.below(2)];
            }
            if self.rng.chance(8) {
                result = [": ...any", ": ...number"][self.rng.below(2)];
            }
        }
        if self.rng.chance(75) || !generics.is_empty() {
            // Attributes may not stand in front of a `local` that is assigned a function.
            if self.luau() && self.rng.chance(6) {
                self.line("@native");
            }
            self.open(format!("local function {name}{generics}({}){result}", list.join(", ")));
        } else {
            self.open(format!("local {name} = function({}){result}", list.join(", ")));
        }
        let state = self.enter_func(vararg, false, returns, 1);
        let min = self.func_body(&params, returns);
        let cost = self.leave_func(state);
        self.close("end");
        let sig = Sig { params: nparams, min, cost: cost + 2 };
        self.declare_fixed(&name, Ty::Fun(sig));
        sig
    }

    pub(super) fn closures(&mut self) {
        if !self.can_nest() || !self.room(8) {
            return self.assign();
        }
        match self.rng.below(3) {
            0 => {
                let n = self.count().min(6);
                let (fs, acc, i) = (self.name("fs"), self.name("acc"), self.name("i"));
                self.line(format!("local {fs} = {{}}"));
                let start = self.num(1);
                self.line(format!("local {acc} = {start}"));
                self.open(format!("for {i} = 1, {} do", wrap(n.to_string())));
                let y = self.name("y");
                self.line(format!("local {y} = {i} * 2"));
                let x = self.name("x");
                self.open(format!("{fs}[#{fs} + 1] = function({x})"));
                self.line(format!("{acc} = {acc} + {i} + num({x})"));
                self.line(format!("{y} = {y} + 1"));
                self.line(format!("return {acc}, {y}, {i}"));
                self.close("end");
                if self.rng.chance(40) {
                    let stop = 1 + self.rng.below(n as usize);
                    self.line(format!("if {i} == {stop} then break end"));
                }
                self.close("end");
                for _ in 0..1 + self.rng.below(3) {
                    let k = 1 + self.rng.below(n as usize);
                    let a = self.num(1);
                    self.line(format!("show({fs}[{k}] and {fs}[{k}]({a}))"));
                }
                self.line(format!("show({acc})"));
            }
            1 => {
                let (mk, c, x, g) = (self.name("mk"), self.name("c"), self.name("x"), self.name("g"));
                self.open(format!("local function {mk}({c})"));
                self.line(format!("{c} = num({c})"));
                self.open(format!("return function({x})"));
                self.line(format!("{c} = {c} + num({x})"));
                self.line(format!("return {c}"));
                self.close("end");
                self.close("end");
                let a = self.num(2);
                self.line(format!("local {g} = {mk}({a})"));
                self.declare_function(&g, 1, 1, 3);
            }
            _ => {
                let names: Vec<String> = (0..2 + self.rng.below(5)).map(|_| self.name("d")).collect();
                let mut cost = 2;
                for name in &names {
                    let p = self.name("p");
                    self.open(format!("local function {name}({p})"));
                    self.line(format!("if {p} == nil then {p} = 1 end"));
                }
                for k in (0..names.len()).rev() {
                    // No calls: their cost would not be part of the closure's.
                    let p = self.num(0);
                    if k + 1 < names.len() {
                        self.line(format!("return ({}({p}))", names[k + 1]));
                    } else {
                        self.line(format!("return {p}"));
                    }
                    self.close("end");
                    cost += 1;
                }
                self.declare_function(&names[0], 1, 1, cost);
            }
        }
    }

    pub(super) fn pcall(&mut self) {
        if !self.room(2) {
            return self.assign();
        }
        let (ok, r) = (self.name("ok"), self.name("r"));
        let fun = self.pick(|v| matches!(v.ty, Ty::Fun(_)));
        match fun {
            Some(i) if self.rng.chance(50) => {
                let Ty::Fun(sig) = self.scope[i].ty else { return };
                if !self.pay(sig) {
                    return self.assign();
                }
                let args = self.args(sig.params, 2);
                let name = self.name_of(i);
                let comma = if args.is_empty() { "" } else { ", " };
                let call = if self.rng.chance(25) {
                    format!("xpcall({name}, say{comma}{args})")
                } else {
                    format!("pcall({name}{comma}{args})")
                };
                self.line(format!("local {ok}, {r} = trap({call})"));
            }
            _ => {
                if !self.can_nest() {
                    return self.assign();
                }
                let handled = self.rng.chance(20);
                let call = if handled { "xpcall" } else { "pcall" };
                self.open(format!("local {ok}, {r} = trap({call}(function()"));
                let state = self.enter_func(false, self.f.in_coroutine, 1, self.f.mult);
                self.body(4);
                let e = self.num(2);
                self.line(format!("return {e}"));
                let cost = self.leave_func(state);
                self.f.cost = self.f.cost.saturating_add(cost);
                self.close(if handled {
                    "end, function(e) say(e) return \"handled\" end))"
                } else {
                    "end))"
                });
            }
        }
        self.line(format!("show({ok}, {r})"));
        self.declare(&ok, Ty::Bool);
        self.declare(&r, Ty::Any);
    }

    pub(super) fn error(&mut self) {
        // The statements are put into a function of their own.
        let vararg = std::mem::replace(&mut self.f.vararg, false);
        let raise = match self.rng.below(12) {
            0 => "error(\"E:x\")".into(),
            1 => format!("error({{code = {}}})", self.num(2)),
            2 => "error(\"E:plain\", 0)".into(),
            3 => format!("error({}, 0)", self.num(2)),
            4 => format!("local z = nil return z + {}", self.num(1)),
            5 => format!("local z = nil return z.field, {}", self.num(1)),
            6 => format!("error(\"E:level\", {})", 1 + self.rng.below(3)),
            7 => format!("error({})", ["nil", "true", "false", "print"][self.rng.below(4)]),
            8 => format!("assert({}, \"E:asserted\")", self.boolean(1)),
            9 => format!("assert({})", self.boolean(1)),
            10 => "local z = {} z.a.b = 1".into(),
            _ => format!("return {{}} .. {}", self.string(1)),
        };
        if self.rng.chance(2) && self.depth == 0 && self.budget < 3 {
            self.line(format!("do {raise} end"));
        } else if self.rng.chance(50) {
            let c = self.boolean(2);
            self.line(format!("show(trap(pcall(function() if {c} then {raise} end return 1 end)))"));
        } else {
            self.line(format!("show(trap(pcall(function() {raise} end)))"));
        }
        self.f.vararg = vararg;
    }

    /// A list of numbers, made if there is none.
    pub(super) fn some_list(&mut self) -> Option<String> {
        if self.rng.chance(60) {
            if let Some(t) = self.table(|t| matches!(t, Ty::List)) {
                return Some(t);
            }
        }
        if !self.room(1) {
            return None;
        }
        let t = self.name("list");
        let n = self.rng.below(6);
        let mut items: Vec<String> = (0..n).map(|_| self.num(2)).collect();
        if self.rng.chance(30) {
            items.extend(self.open_values(2));
        }
        self.line(format!("local {t} = {{{}}}", items.join(", ")));
        self.declare(&t, Ty::List);
        Some(t)
    }

    pub(super) fn some_rec(&mut self) -> Option<String> {
        if self.rng.chance(60) {
            if let Some(t) = self.table(|t| matches!(t, Ty::Rec)) {
                return Some(t);
            }
        }
        if !self.room(1) {
            return None;
        }
        let t = self.name("rec");
        let fields: Vec<String> = ["a", "b", "c", "d", "e"].iter().map(|k| format!("{k} = {}", self.num(1))).collect();
        self.line(format!("local {t} = {{{}}}", fields.join(", ")));
        self.declare(&t, Ty::Rec);
        Some(t)
    }

    pub(super) fn table_ops(&mut self) {
        let Some(list) = self.some_list() else { return };
        match self.rng.below(9) {
            0 => {
                let v = self.num(3);
                self.line(format!("table.insert({list}, {v})"));
            }
            1 => {
                let v = self.num(2);
                let at = if self.rng.chance(50) { "1".to_string() } else { format!("#{list} + 1") };
                self.line(format!("table.insert({list}, {at}, {v})"));
            }
            2 => self.line(format!("show(table.remove({list}))")),
            3 => self.line(format!("if #{list} > 0 then show(table.remove({list}, 1)) end")),
            4 => {
                // Equal values, signed zeros and nan could be ordered in more than one way.
                let order = if self.rng.chance(50) { "<" } else { ">" };
                self.line(format!(
                    "do local t = clean({list}) table.sort(t, function(a, b) return a {order} b end) show(t) end"
                ));
            }
            5 => {
                let v = self.num(2);
                // The value may shorten the list, and the length of a list with a hole is any of its ends.
                self.line(format!("do local item = {v} {list}[#{list} + 1] = item end"));
            }
            6 => self.line(format!("show(table.concat({list}, \";\", 1, math.min(#{list}, 9)))")),
            7 => self.line(format!("do local t = table.pack(table.unpack({list}, 1, math.min(#{list}, 6))) show(t.n, t) end")),
            _ => self.line(format!("show(unpack({list}, 1, math.min(#{list}, 6)))")),
        }
    }

    pub(super) fn metatable(&mut self) {
        let existing = self.table(|t| matches!(t, Ty::Obj));
        match existing {
            Some(o) if self.rng.chance(70) => {
                let v = self.num(2);
                match self.rng.below(6) {
                    0 => {
                        let b = self.num(1);
                        self.line(format!("show({o}({v}, {b}))"));
                    }
                    1 => {
                        let k = self.name("field");
                        self.line(format!("{o}.{k} = {v}"));
                        self.line(format!("show({o}.{k}, {o}.other)"));
                    }
                    2 => self.line(format!("show({o} + {v}, #{o})")),
                    3 => self.line(format!("show({o} .. \"x\", \"y\" .. {o})")),
                    4 => self.line(format!("show({o} <= {o}, {o} >= {o}, {o} == {o})")),
                    _ => self.line(format!("{o}.v = {v}")),
                }
            }
            _ => {
                if !self.room(1) {
                    return self.assign();
                }
                let o = self.name("o");
                let v = self.num(2);
                let mt = if self.rng.chance(60) { "MT" } else { "MT2" };
                self.line(format!("local {o} = obj({v}, {mt})"));
                self.declare(&o, Ty::Obj);
            }
        }
    }

    pub(super) fn yield_stmt(&mut self) {
        let n = self.rng.below(4);
        let values: Vec<String> = (0..n).map(|_| self.num(2)).collect();
        let call = format!("coroutine.yield({})", values.join(", "));
        if self.rng.chance(50) && self.room(2) {
            let (a, b) = (self.name("y"), self.name("y"));
            self.line(format!("local {a}, {b} = {call}"));
            self.line(format!("{a}, {b} = num({a}), num({b})"));
            self.declare(&a, Ty::Num);
            self.declare(&b, Ty::Num);
        } else {
            self.line(call);
        }
    }

    pub(super) fn coroutine(&mut self) {
        if !self.can_nest() || !self.room(2) {
            return self.assign();
        }
        let co = self.name("co");
        let wrapped = self.rng.chance(50);
        let params: Vec<String> = (0..self.rng.below(3)).map(|_| self.name("p")).collect();
        let make = if wrapped { "coroutine.wrap" } else { "coroutine.create" };
        self.open(format!("local {co} = {make}(function({})", params.join(", ")));
        let returns = self.rng.below(3);
        let state = self.enter_func(false, true, returns, self.f.mult);
        for p in &params {
            self.line(format!("if {p} == nil then {p} = 1 end"));
            self.declare(p, Ty::Num);
        }
        self.yield_stmt();
        if self.rng.chance(30) && self.room(2) {
            let (a, b) = (self.num(1), self.num(1));
            self.open("show(trap(pcall(function()");
            self.line(format!("local q = coroutine.yield({a})"));
            self.line(format!("show(q, coroutine.yield({b}))"));
            self.close("end)))");
        }
        self.body(4);
        self.yield_stmt();
        let r = self.returned(returns);
        self.line(r);
        let cost = self.leave_func(state);
        self.f.cost = self.f.cost.saturating_add(cost);
        self.close("end)");
        for _ in 0..1 + self.rng.below(5) {
            let args: Vec<String> = (0..self.rng.below(3)).map(|_| self.num(1)).collect();
            let comma = if args.is_empty() { "" } else { ", " };
            let args = args.join(", ");
            if wrapped {
                self.line(format!("show(trap(pcall({co}{comma}{args})))"));
            } else {
                self.line(format!("show(trap(coroutine.resume({co}{comma}{args})))"));
                self.line(format!("show(coroutine.status({co}))"));
            }
        }
    }

    pub(super) fn many_locals(&mut self) {
        let free = self.most_locals().saturating_sub(self.f.locals + 16);
        if free < 8 {
            return self.assign();
        }
        let k = 8 + self.rng.below(free - 7);
        let mut names = Vec::new();
        while names.len() < k {
            let n = self.name("l");
            if names.len() + 3 <= k && self.rng.chance(15) {
                if let Some((call, min)) = self.call(2) {
                    let (b, c) = (self.name("l"), self.name("l"));
                    self.line(format!("local {n}, {b}, {c} = {}", wrap(call)));
                    for (i, name) in [n, b, c].into_iter().enumerate() {
                        self.declare(&name, if i < min { Ty::Num } else { Ty::Any });
                        if i < min {
                            names.push(name);
                        }
                    }
                    continue;
                }
            }
            let value = if self.rng.chance(70) {
                wrap(names.len().to_string())
            } else {
                self.num(2)
            };
            self.line(format!("local {n} = {value}"));
            self.declare(&n, Ty::Num);
            names.push(n);
            if self.f.locals + 16 >= self.most_locals() {
                break;
            }
        }
        for _ in 0..self.rng.below(4) {
            self.call_stmt();
        }
        let sum = self.name("sum");
        self.line(format!("local {sum} = 0"));
        for chunk in names.chunks(8) {
            self.line(format!("{sum} = {sum} + {}", chunk.join(" + ")));
        }
        self.declare(&sum, Ty::Num);
    }

    pub(super) fn strings(&mut self) {
        match self.rng.below(6) {
            0 => {
                let (s, i) = (self.string(2), self.rng.below(6));
                self.line(format!("show(string.byte({s}, 1, {i}))"));
            }
            1 => {
                let (s, p) = (self.string(2), self.literal());
                self.line(format!("show(string.find({s}, {p}, 1, true))"));
            }
            2 => {
                let s = self.string(4);
                self.line(format!("show({s})"));
            }
            3 => {
                const PATTERNS: &[&str] = &["%a+", "%d", "(%w)(%w)", ".", "%s*", "[^,]+", "^%a*", "b?", "(a.-)c"];
                let p = PATTERNS[self.rng.below(PATTERNS.len())];
                let s = self.string(3);
                let t = self.string(1);
                self.line(format!("show(string.match({s}, \"{p}\"), string.find({t}, \"{p}\"))"));
                self.line(format!("show((string.gsub({s}, \"{p}\", \"<%0>\", 5)))"));
            }
            _ => {
                if !self.room(1) {
                    return self.assign();
                }
                let n = self.name("s");
                let v = self.capped(4);
                self.line(format!("local {n} = {v}"));
                self.declare(&n, Ty::Str);
            }
        }
    }

    /// Strings picked out of a list that a method returns, with calls as arguments of calls.
    pub(super) fn filter(&mut self) {
        if !self.room(10) || self.f.loops.len() >= 4 {
            return self.assign();
        }
        let (env, p, out, v) = (self.name("env"), self.name("pre"), self.name("out"), self.name("v"));
        let vararg = std::mem::replace(&mut self.f.vararg, false);
        let items: Vec<String> = (0..1 + self.rng.below(5))
            .map(|i| {
                if i % 2 == 0 {
                    format!("\"ab{i}\"")
                } else {
                    self.string(2)
                }
            })
            .collect();
        self.f.vararg = vararg;
        self.line(format!("local {env} = {{}}"));
        self.line(format!("function {env}.t() return {{{}}} end", items.join(", ")));
        let prefix = self.literal();
        self.line(format!("local {p} = {prefix}"));
        self.line(format!("local {out} = {{}}"));
        self.open(format!("for _, {v} in ipairs({env}.t()) do"));
        self.open(format!("if string.sub({v}, 1, #{p}) == {p} then"));
        self.line(format!("table.insert({out}, (string.sub({v}, #{p} + 1)))"));
        if self.can_nest() {
            self.indent -= 1;
            self.open("else");
            let mark = self.enter_block();
            self.declare_fixed(&v, Ty::Str);
            self.loop_body(5);
            self.leave_block(mark);
        }
        self.close("end");
        self.close("end");
        self.declare(&out, Ty::Strs);
        self.line(format!("show({out})"));
    }

    pub(super) fn constructor(&mut self) {
        if !self.room(1) {
            return self.assign();
        }
        let t = self.name("con");
        let mut fields = Vec::new();
        for i in 0..self.rng.below(7) {
            fields.push(match self.rng.below(5) {
                0 => self.num(2),
                1 => format!("x{i} = {}", self.num(2)),
                2 => format!("[\"k\" .. {i}] = {}", self.string(2)),
                3 => format!("{{{}, {}}}", self.num(1), self.string(1)),
                _ => format!("[ {} ] = {}", self.string(1), self.num(2)),
            });
        }
        if self.rng.chance(50) {
            fields.extend(self.open_values(3));
        }
        let sep = if self.rng.chance(15) { "; " } else { ", " };
        let trail = if !fields.is_empty() && self.rng.chance(10) { "," } else { "" };
        self.line(format!("local {t} = {{{}{trail}}}", fields.join(sep)));
        self.line(format!("show({t})"));
        self.declare(&t, Ty::Any);
    }

    pub(super) fn env(&mut self) {
        if self.luau() {
            return self.local_value();
        }
        if !self.room(2) {
            return self.assign();
        }
        let (x, y) = (self.num(2), self.num(1));
        if self.rng.chance(50) {
            self.open("do");
            self.line(format!("local _ENV = setmetatable({{x = {x}}}, {{__index = _G}})"));
            self.line(format!("x = x + math.abs({y})"));
            self.line("y = x * 2");
            self.line("show(x, y, rawget(_ENV, \"y\"), rawget(_ENV, \"show\"))");
            self.open("local function read(k)");
            self.line("x = x + k");
            self.line("return x, y");
            self.close("end");
            self.line("show(read(1))");
            self.close("end");
        } else {
            let f = self.name("fenv");
            self.open(format!("local function {f}(_ENV, a)"));
            self.line("z = x + y");
            self.line("return z + num(a), x");
            self.close("end");
            let a = self.num(1);
            self.line(format!("show({f}({{x = {x}, y = {y}}}, {a}))"));
        }
    }

    pub(super) fn recursion(&mut self) {
        if !self.room(1) {
            return self.assign();
        }
        let name = self.name("rec_f");
        let branching = 1 + self.rng.below(2);
        let depth = 2 + self.rng.below(if branching == 1 { 30 } else { 5 });
        let cost = if branching == 1 { depth as u64 } else { 1 << depth };
        self.open(format!("local function {name}(n, a)"));
        self.line("n, a = num(n), num(a)");
        self.line(format!("if n <= 0 or n > {depth} then return a, n end"));
        let e = self.rng.below(9);
        match (branching, self.rng.below(3)) {
            (1, 0) => self.line(format!("return {name}(n - 1, a + {e})")),
            (1, 1) => {
                self.line(format!("local x, y = {name}(n - 1, a + n)"));
                self.line(format!("return x + {e}, y"));
            }
            (1, _) => self.line(format!("return n, {name}(n - 1, near(a) * 2 % 1000)")),
            _ => self.line(format!(
                "return ({name}(n - 1, a + 1)) + ({name}(n - 1, a + {e})), n"
            )),
        }
        self.close("end");
        // The first parameter bounds the depth: callers pass any number.
        let entry = self.name("f");
        self.line(format!(
            "local function {entry}(a) return {name}({}, a) end",
            wrap(depth.to_string())
        ));
        self.declare_function(&entry, 1, 1, cost + 2);
    }

    pub(super) fn method(&mut self) {
        if !self.can_nest() || !self.room(1) {
            return self.assign();
        }
        let t = self.name("h");
        let v = self.num(2);
        self.line(format!("local {t} = {{v = {v}}}"));
        let params: Vec<String> = (0..self.rng.below(4)).map(|_| self.name("p")).collect();
        let returns = 1 + self.rng.below(2);
        self.open(format!("function {t}:m({})", params.join(", ")));
        let state = self.enter_func(false, false, returns, 1);
        self.line("show(self.v)");
        let min = self.func_body(&params, returns);
        let cost = self.leave_func(state);
        self.close("end");
        self.line(format!("function {t}.f(...) return {t}:m(...) end"));
        self.declare_fixed(&t, Ty::Host(Sig { params: params.len(), min, cost: cost + 4 }));
    }
}
