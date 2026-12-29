//! Expressions: operator trees printed with as few parentheses as their precedence allows.

use super::{wrap, Feature, Gen, Sig, Ty};

const OR: u8 = 1;
const AND: u8 = 2;
const CMP: u8 = 3;
const CONCAT: u8 = 5;
const ADD: u8 = 6;
const MUL: u8 = 7;
const UNARY: u8 = 8;
const POW: u8 = 9;
const ATOM: u8 = 10;

/// Real Luau takes the square root for a constant exponent of a half, which differs from the power
/// for `-inf` and `-0`.
pub(super) fn exponent(text: &str) -> String {
    match text.trim() {
        "2" => "2".into(),
        text => format!("num({text})"),
    }
}

/// An expression and the precedence of its outermost operator.
pub(super) struct Ex {
    s: String,
    prec: u8,
}

impl Ex {
    pub(super) fn atom(s: impl Into<String>) -> Ex {
        Ex { s: s.into(), prec: ATOM }
    }

    /// The text as it may stand on its own: as an argument or in a list.
    pub(super) fn text(self) -> String {
        self.s
    }
}

fn right_assoc(prec: u8) -> bool {
    prec == CONCAT || prec == POW
}

impl Gen {
    fn operand(&mut self, x: Ex, needs: bool) -> String {
        if needs || (x.prec < ATOM && self.rng.chance(8)) {
            format!("({})", x.s)
        } else {
            x.s
        }
    }

    fn bin(&mut self, op: &str, prec: u8, l: Ex, r: Ex) -> Ex {
        let left = l.prec < prec || (l.prec == prec && right_assoc(prec));
        // A unary operator may follow `^` as it is.
        let right = !(prec == POW && r.prec == UNARY) && (r.prec < prec || (r.prec == prec && !right_assoc(prec)));
        let l = self.operand(l, left);
        let r = self.operand(r, right);
        Ex { s: format!("{l} {op} {r}"), prec }
    }

    fn unary(&mut self, op: &str, x: Ex) -> Ex {
        let needs = x.prec < UNARY;
        let x = self.operand(x, needs);
        // `--` would start a comment, also in front of a marker.
        let gap = if op == "-" && x.starts_with('-') { " " } else { "" };
        Ex { s: format!("{op}{gap}{x}"), prec: UNARY }
    }

    /// Sometimes hide a whole operator expression from the optimizer.
    fn hide(&mut self, x: Ex) -> Ex {
        if x.prec < ATOM && self.rng.chance(12) {
            Ex::atom(format!("({})", wrap(x.s)))
        } else {
            x
        }
    }

    pub(super) fn constant(&mut self) -> String {
        const NUMS: &[&str] = &[
            "0",
            "1",
            "2",
            "3",
            "7",
            "100",
            "(-1)",
            "(-0)",
            "0.5",
            ".5",
            "5.",
            "3.14e+1",
            "1E-2",
            "1e9",
            "0x1F",
            "0xff",
            "0x7fffffff",
            "2147483647",
            "2147483648",
            "4294967295",
            "4294967296",
            "9007199254740991",
            "9007199254740992",
            "1e15",
            "1e100",
            "(0/0)",
            "(1/0)",
            "(-1/0)",
            "math.huge",
            "math.pi",
        ];
        let n = if self.rng.chance(55) {
            self.rng.below(12).to_string()
        } else if self.rng.chance(12) {
            let special: &[&str] = if self.luau() {
                &["1_000", "0b101", "0B11_0", "0X_F", "1_0.5"]
            } else {
                &["0x.8p1", "0xA.8", "0x1p4", "0x10P-2", "0X1.8"]
            };
            special[self.rng.below(special.len())].into()
        } else {
            match NUMS[self.rng.below(NUMS.len())] {
                // The build of the reference decides about the remainder of a number this large.
                "1e100" if self.luau() => "1e15".into(),
                n => n.into(),
            }
        };
        wrap(n)
    }

    pub(super) fn literal(&mut self) -> String {
        const STRS: &[&str] = &[
            "\"\"",
            "\"a\"",
            "\"b\"",
            "\"ab\"",
            "\"abc\"",
            "\"xy\"",
            "\"Hello\"",
            "\"a,b,c\"",
            "\"  \"",
            "\"0\"",
            "\"12\"",
            "'q\"uote'",
            "\"tab\\there\"",
            "\"\\65\\x42\\n\"",
            "\"%d\"",
            "[[long]]",
            "[==[a]]b]==]",
        ];
        wrap(STRS[self.rng.below(STRS.len())])
    }

    /// The arguments of a call: numbers, the last one possibly passing on several values.
    pub(super) fn args(&mut self, n: usize, d: u32) -> String {
        let mut args: Vec<String> = (0..n).map(|_| self.num(d.saturating_sub(1).min(2))).collect();
        if n < 8 && self.rng.chance(30) {
            if let Some(open) = self.open_values(d) {
                args.push(open);
            }
        }
        args.join(", ")
    }

    /// An expression that may stand for any number of numbers.
    pub(super) fn open_values(&mut self, d: u32) -> Option<String> {
        match self.rng.below(5) {
            0 if self.f.vararg => Some(wrap("...")),
            1 => {
                let list = self.table(|t| matches!(t, Ty::List))?;
                let unpack = if self.rng.chance(50) { "table.unpack" } else { "unpack" };
                Some(wrap(format!("{unpack}({list}, 1, math.min(#{list}, 5))")))
            }
            _ => self.call(d.saturating_sub(1)).map(|(c, _)| wrap(c)),
        }
    }

    /// A call of a function of the program, with all the values it returns, and how many that are
    /// at least.
    pub(super) fn call(&mut self, d: u32) -> Option<(String, usize)> {
        let i = self.pick(|v| matches!(v.ty, Ty::Fun(_) | Ty::Host(_)))?;
        let (sig, host): (Sig, bool) = match self.scope[i].ty {
            Ty::Fun(s) => (s, false),
            Ty::Host(s) => (s, true),
            _ => return None,
        };
        if !self.pay(sig) {
            return None;
        }
        let n = if self.rng.chance(70) { sig.params } else { self.rng.below(9) };
        let args = if d == 0 {
            (0..n).map(|_| self.constant()).collect::<Vec<_>>().join(", ")
        } else {
            self.args(n, d)
        };
        let name = self.name_of(i);
        let callee = match host {
            false => name,
            true if self.rng.chance(60) => format!("{name}:m"),
            true => format!("{name}.f"),
        };
        Some((format!("{callee}({args})"), sig.min))
    }

    /// A call as exactly one number.
    fn one_call(&mut self, d: u32) -> Option<String> {
        let (call, min) = self.call(d)?;
        Some(if min == 0 {
            format!("num(({call}))")
        } else {
            format!("({call})")
        })
    }

    /// A number: exactly one value. `and`, `or` and `..` are parenthesised, so that an arithmetic
    /// operator may be written next to it.
    pub(super) fn num(&mut self, d: u32) -> String {
        let x = self.num_ex(d);
        if x.prec < ADD {
            format!("({})", x.s)
        } else {
            x.s
        }
    }

    /// A number as a primary expression.
    pub(super) fn num_atom(&mut self, d: u32) -> String {
        let x = self.num_ex(d);
        if x.prec < ATOM {
            format!("({})", x.s)
        } else {
            x.s
        }
    }

    /// An integer from 1 to `n`.
    pub(super) fn index(&mut self, d: u32, n: usize) -> String {
        format!("int({}, {n})", self.num(d))
    }

    fn num_leaf(&mut self) -> Ex {
        match self.rng.below(8) {
            0 => Ex::atom(self.constant()),
            1 if self.rng.chance(30) => Ex { s: format!("-{}", self.rng.below(4)), prec: UNARY },
            1 => Ex::atom(self.constant()),
            2 => match self.table(|t| matches!(t, Ty::List | Ty::Strs)) {
                Some(t) => {
                    let name = Ex::atom(wrap(t));
                    self.unary("#", name)
                }
                None => Ex::atom(self.constant()),
            },
            3 => match self.table(|t| matches!(t, Ty::Rec)) {
                Some(t) => {
                    let k = ["a", "b", "c", "d", "e"][self.rng.below(5)];
                    Ex::atom(wrap(format!("{t}.{k}")))
                }
                None => Ex::atom(self.constant()),
            },
            _ => match self.pick(|v| matches!(v.ty, Ty::Num)) {
                Some(i) => Ex::atom(self.read(i)),
                None => Ex::atom(self.constant()),
            },
        }
    }

    pub(super) fn num_ex(&mut self, d: u32) -> Ex {
        if d == 0 || self.rng.chance(25) {
            return self.num_leaf();
        }
        let d = d - 1;
        let x = match self.rng.below(22) {
            0..=6 => {
                let ops: &[(&str, u8)] = if self.luau() {
                    &[("+", ADD), ("-", ADD), ("*", MUL), ("/", MUL), ("%", MUL), ("^", POW), ("//", MUL)]
                } else {
                    &[("+", ADD), ("-", ADD), ("*", MUL), ("/", MUL), ("%", MUL), ("^", POW)]
                };
                let (op, prec) = ops[self.rng.below(ops.len())];
                let l = self.num_ex(d);
                let r = self.num_ex(d);
                if op == "%" && self.luau() {
                    return Ex { s: format!("near({}) % near({})", l.s, r.s), prec };
                }
                if op == "^" && self.luau() {
                    return Ex { s: format!("({}) ^ {}", l.s, exponent(&r.s)), prec };
                }
                self.bin(op, prec, l, r)
            }
            7 => {
                let x = self.num_ex(d);
                self.unary("-", x)
            }
            8 | 9 => match self.one_call(d + 1) {
                Some(c) => Ex::atom(c),
                None => self.num_ex(d),
            },
            10 => {
                let f = ["math.max", "math.min"][self.rng.below(2)];
                let a = self.num(d);
                let b = self.num(d);
                Ex::atom(match self.rng.chance(30).then(|| self.open_values(d)).flatten() {
                    Some(rest) => format!("{f}({a}, {b}, {rest})"),
                    None => format!("{f}({a}, {b})"),
                })
            }
            11 => {
                let f = ["math.floor", "math.abs", "math.ceil", "math.sqrt"][self.rng.below(4)];
                Ex::atom(format!("{f}({})", self.num(d)))
            }
            12 if self.f.vararg => Ex::atom(if self.rng.chance(50) {
                "select(\"#\", ...)".into()
            } else {
                format!("num((select({}, ...)))", 1 + self.rng.below(4))
            }),
            12 => {
                let n = 1 + self.rng.below(3);
                Ex::atom(format!("select(\"#\", {})", self.args(n, d)))
            }
            13 => {
                let c = self.bool_ex(d);
                let a = self.num_ex(d);
                let b = self.num_ex(d);
                if self.luau() && self.rng.chance(50) {
                    Ex::atom(format!("(if {} then {} else {})", c.s, a.s, b.s))
                } else {
                    let both = self.bin("and", AND, c, a);
                    self.bin("or", OR, both, b)
                }
            }
            14 => {
                let s = self.string_atom(d);
                self.unary("#", s)
            }
            15 => Ex::atom(format!("num((string.byte({}, {})))", self.string(d), 1 + self.rng.below(3))),
            16 if self.on(Feature::Bit32) => Ex::atom(self.bit32(d)),
            17 => {
                // A string that is converted to a number.
                const STRS: &[&str] = &["\"10\"", "\"0x10\"", "\" 3 \"", "\"1e2\"", "\"2.5\"", "\"-1\""];
                let s = Ex::atom(wrap(STRS[self.rng.below(STRS.len())]));
                let r = self.num_ex(d);
                let (op, prec) = [("+", ADD), ("*", MUL), ("-", ADD)][self.rng.below(3)];
                if self.rng.chance(50) {
                    self.bin(op, prec, s, r)
                } else {
                    self.bin(op, prec, r, s)
                }
            }
            18 if self.luau() => Ex::atom(format!("({} :: number)", self.num(d))),
            _ => match self.table(|t| matches!(t, Ty::List)) {
                Some(t) => Ex::atom(format!("num({t}[{}])", 1 + self.rng.below(4))),
                None => match self.table(|t| matches!(t, Ty::Obj)) {
                    Some(o) => match self.rng.below(3) {
                        0 => {
                            let r = self.num_ex(d);
                            self.bin("+", ADD, Ex::atom(o), r)
                        }
                        1 => self.unary("#", Ex::atom(o)),
                        _ => Ex::atom(format!("num({o}.b)")),
                    },
                    None => self.num_ex(d),
                },
            },
        };
        self.hide(x)
    }

    pub(super) fn bit32(&mut self, d: u32) -> String {
        // Out of range and non-finite operands convert differently from platform to platform.
        let a = self.index(d, 1_000_003);
        match self.rng.below(6) {
            0 => {
                let f = ["band", "bor", "bxor"][self.rng.below(3)];
                format!("bit32.{f}({a}, {})", self.index(d, 1_000_003))
            }
            1 => format!("bit32.bnot({a})"),
            2 => {
                let f = ["lshift", "rshift", "arshift", "lrotate", "rrotate"][self.rng.below(5)];
                format!("bit32.{f}({a}, {})", self.rng.below(33))
            }
            3 => format!("bit32.extract({a}, {}, {})", self.rng.below(16), 1 + self.rng.below(16)),
            4 => format!("bit32.replace({a}, {}, {}, 4)", self.rng.below(16), self.rng.below(28)),
            _ => format!("(bit32.btest({a}, {}) and 1 or 0)", self.index(d, 255)),
        }
    }

    pub(super) fn boolean(&mut self, d: u32) -> String {
        self.bool_ex(d).text()
    }

    fn compare(&mut self, l: Ex, r: Ex) -> Ex {
        let op = ["<", "<=", ">", ">=", "==", "~="][self.rng.below(6)];
        self.bin(op, CMP, l, r)
    }

    /// An expression whose value is `true` or `false`.
    fn bool_ex(&mut self, d: u32) -> Ex {
        if d == 0 {
            return match self.pick(|v| matches!(v.ty, Ty::Bool)) {
                Some(i) if self.rng.chance(60) => Ex::atom(self.read(i)),
                _ => {
                    let l = self.num_leaf();
                    let r = self.num_leaf();
                    self.compare(l, r)
                }
            };
        }
        let d = d - 1;
        let x = match self.rng.below(11) {
            0..=2 => {
                let l = self.num_ex(d);
                let r = self.num_ex(d);
                self.compare(l, r)
            }
            3 => {
                let l = self.str_ex(d);
                let r = self.str_ex(d);
                self.compare(l, r)
            }
            4 => {
                let x = self.bool_ex(d);
                self.unary("not ", x)
            }
            5 => {
                let l = self.bool_ex(d);
                let r = self.bool_ex(d);
                if self.rng.chance(50) {
                    self.bin("and", AND, l, r)
                } else {
                    self.bin("or", OR, l, r)
                }
            }
            6 => match self.table(|t| matches!(t, Ty::Obj)) {
                Some(a) => {
                    let b = self.table(|t| matches!(t, Ty::Obj)).unwrap_or_else(|| a.clone());
                    let op = ["==", "<", "~=", "<=", ">"][self.rng.below(5)];
                    self.bin(op, CMP, Ex::atom(a), Ex::atom(b))
                }
                None => self.bool_ex(d),
            },
            7 => {
                // A chain of comparisons: the results compare for equality.
                let l = self.bool_ex(d);
                let r = self.bool_ex(d);
                let op = ["==", "~="][self.rng.below(2)];
                self.bin(op, CMP, l, r)
            }
            8 => {
                let l = self.any_ex(d);
                let r = self.any_ex(d);
                let op = ["==", "~="][self.rng.below(2)];
                self.bin(op, CMP, l, r)
            }
            9 => Ex::atom(format!("rawequal({}, {})", self.any_ex(d).s, self.any_ex(d).s)),
            _ => self.bool_ex(0),
        };
        self.hide(x)
    }

    /// Any value but a table or a function, for the value semantics of `and`, `or` and `not`.
    pub(super) fn any_ex(&mut self, d: u32) -> Ex {
        if d == 0 || self.rng.chance(35) {
            return match self.rng.below(7) {
                0 => Ex::atom(wrap("nil")),
                1 => Ex::atom(wrap("false")),
                2 => Ex::atom(wrap("true")),
                3 => Ex::atom(self.literal()),
                4 => match self.pick(|v| matches!(v.ty, Ty::Num | Ty::Str | Ty::Bool)) {
                    Some(i) => Ex::atom(self.read(i)),
                    None => Ex::atom(self.constant()),
                },
                _ => self.num_leaf(),
            };
        }
        let d = d - 1;
        let x = match self.rng.below(8) {
            0..=4 => {
                let l = self.any_ex(d);
                let r = self.any_ex(d);
                if self.rng.chance(50) {
                    self.bin("and", AND, l, r)
                } else {
                    self.bin("or", OR, l, r)
                }
            }
            5 => {
                let x = self.any_ex(d);
                self.unary("not ", x)
            }
            6 => self.bool_ex(d),
            _ => self.num_ex(d),
        };
        self.hide(x)
    }

    /// A string that can be indexed with `:` or `#` as it is.
    pub(super) fn string_atom(&mut self, d: u32) -> Ex {
        Ex::atom(format!("({})", self.string(d.min(1))))
    }

    pub(super) fn string(&mut self, d: u32) -> String {
        self.str_ex(d).text()
    }

    fn str_leaf(&mut self) -> Ex {
        match self.pick(|v| matches!(v.ty, Ty::Str)) {
            Some(i) if self.rng.chance(60) => Ex::atom(self.read(i)),
            _ => Ex::atom(self.literal()),
        }
    }

    /// A chain of `n` concatenations of strings and numbers, grouped to the left or the right.
    pub(super) fn concat(&mut self, n: usize, d: u32) -> Ex {
        let mut parts: Vec<Ex> = (0..n)
            .map(|_| if self.rng.chance(60) { self.str_ex(d) } else { self.num_ex(d) })
            .collect();
        let mut x = parts.pop().unwrap_or_else(|| self.str_leaf());
        while let Some(l) = parts.pop() {
            x = if self.rng.chance(90) {
                self.bin("..", CONCAT, l, x)
            } else {
                self.bin("..", CONCAT, x, l)
            };
        }
        x
    }

    fn str_ex(&mut self, d: u32) -> Ex {
        if d == 0 || self.rng.chance(30) {
            return self.str_leaf();
        }
        let d = d - 1;
        let x = match self.rng.below(13) {
            0..=2 => {
                let n = match self.rng.below(100) {
                    0..=79 => 2 + self.rng.below(3),
                    80..=97 => 2 + self.rng.below(11),
                    _ => 20 + self.rng.below(41),
                };
                self.concat(n, if n > 12 { 0 } else { d.min(1) })
            }
            3 => {
                let s = self.string(d);
                Ex::atom(format!("string.sub({s}, {}, {})", self.rng.below(9) as i64 - 3, self.rng.below(12) as i64 - 3))
            }
            4 => Ex::atom(format!("{}:rep({})", self.string_atom(d).s, self.rng.below(4))),
            5 => {
                let f = ["upper", "lower", "reverse"][self.rng.below(3)];
                Ex::atom(format!("{}:{f}()", self.string_atom(d).s))
            }
            6 => Ex::atom(match self.rng.below(5) {
                0 => format!("string.format(\"%.14g|%s\", {}, {})", self.num(d), self.string(d)),
                1 => format!("string.format(\"%5.1f|%-6s|%+d\", {}, {}, {})", self.index(d, 1000), self.string(d), self.index(d, 1000)),
                2 => format!("string.format(\"%x %X %o\", {0}, {0}, {0})", self.index(0, 100_000)),
                3 => format!("string.format(\"%q\", {})", self.string(d)),
                _ => format!("string.format(\"%03d%%%c\", {}, {})", self.index(d, 500), self.rng.below(26) + 97),
            }),
            7 => match self.table(|t| matches!(t, Ty::List | Ty::Strs)) {
                Some(t) => Ex::atom(format!("table.concat({t}, \",\", 1, math.min(#{t}, 8))")),
                None => self.str_leaf(),
            },
            8 => match self.table(|t| matches!(t, Ty::Obj)) {
                Some(o) => {
                    let r = self.str_ex(d);
                    self.bin("..", CONCAT, Ex::atom(o), r)
                }
                None => self.str_leaf(),
            },
            9 => Ex::atom(match self.rng.below(3) {
                0 => format!("tostring({})", self.num(d)),
                1 => format!("tostring({})", self.any_ex(d).s),
                _ => format!("type({})", self.any_ex(d).s),
            }),
            10 => Ex::atom(format!("string.char({}, {})", self.rng.below(95) + 32, self.rng.below(95) + 32)),
            11 if self.luau() => {
                let (a, b) = (self.num(d), self.string(d.min(1)));
                Ex::atom(match self.rng.below(3) {
                    0 => format!("`v={{{a}}};{{{b}}}`"),
                    1 => format!("`{{{b}}}\\{{}}{{`in {{{a}}}`}}`"),
                    _ => format!("`{{if {} then {a} else {b}}}!`", self.boolean(1)),
                })
            }
            _ => Ex::atom(format!("tostring((string.find({}, {}, 1, true)))", self.string(d), self.literal())),
        };
        self.hide(x)
    }

    pub(super) fn capped(&mut self, d: u32) -> String {
        format!("cap({})", self.string(d))
    }
}
