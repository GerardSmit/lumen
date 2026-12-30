//! Table size prediction for empty table literals, as upstream's `TableShape.cpp`: a local
//! initialized with `{}` (or `setmetatable({}, ..)`) gets a hash slot per distinct field name
//! assigned later and an array size from `t[1] = .., t[2] = ..` or `for i = 1, k do t[i] = ..`.
//! The sizes decide the table's node layout and so its `next` order.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use crate::ast::*;

/// The predicted `(array, hash)` sizes of empty table literals, by expression address.
pub type Shapes = HashMap<usize, (u32, u32)>;

/// Upstream's conservative bound for `for i = 1, k` loops that size an array.
const MAX_LOOP_BOUND: f64 = 16.0;

/// A local, identified across functions: its function's address and its id.
type LocalKey = (usize, LocalId);

/// Chunk-wide facts the compiler needs before compiling: table shapes and the globals the chunk
/// assigns (upstream's `Global::Written`, which blocks imports).
pub struct Analysis {
    pub shapes: Shapes,
    pub written: HashSet<Rc<str>>,
}

/// `None`: the tree is too deep for the stack of the thread.
pub fn analyze(main: &FuncBody) -> Option<Analysis> {
    let mut v = Visitor::default();
    v.func(main, Vec::new());
    (!v.too_deep).then_some(Analysis { shapes: v.shapes, written: v.written })
}

#[derive(Default)]
struct Visitor {
    shapes: Shapes,
    tables: HashMap<LocalKey, usize>,
    fields: HashSet<(usize, Rc<[u8]>)>,
    loops: HashMap<LocalKey, u32>,
    written: HashSet<Rc<str>>,
    /// Per open function: its address and where each of its upvalues lives.
    stack: Vec<(usize, Vec<Option<LocalKey>>)>,
    too_deep: bool,
}

fn table_hint(e: &Expr) -> Option<&Expr> {
    match &e.kind {
        ExprKind::Table(f) if f.is_empty() => Some(e),
        ExprKind::Call(func, args) if args.len() == 2 => match (&func.kind, &args[0].kind) {
            (ExprKind::Global(n), ExprKind::Table(f)) if &**n == "setmetatable" && f.is_empty() => {
                Some(&args[0])
            }
            _ => None,
        },
        _ => None,
    }
}

impl Visitor {
    fn func(&mut self, f: &FuncBody, ups: Vec<Option<LocalKey>>) {
        self.stack.push((f as *const FuncBody as usize, ups));
        self.block(&f.body);
        self.stack.pop();
    }

    fn local_key(&self, e: &Expr) -> Option<LocalKey> {
        let (fp, ups) = self.stack.last()?;
        match e.kind {
            ExprKind::Local(id) => Some((*fp, id)),
            ExprKind::Upval(i) => ups.get(i as usize).copied().flatten(),
            _ => None,
        }
    }

    fn assign(&mut self, target: &Expr) {
        if let ExprKind::Global(n) = &target.kind {
            self.written.insert(n.clone());
        }
        let ExprKind::Index(obj, key) = &target.kind else { return };
        let Some(t) = self.local_key(obj).and_then(|k| self.tables.get(&k).copied()) else {
            return;
        };
        match &key.kind {
            ExprKind::Str(name) => {
                if self.fields.insert((t, name.clone())) {
                    self.shapes.entry(t).or_default().1 += 1;
                }
            }
            ExprKind::Num(n) => {
                let s = self.shapes.entry(t).or_default();
                if *n == (s.0 + 1) as f64 {
                    s.0 += 1;
                }
            }
            _ => {
                if let Some(&bound) = self.local_key(key).and_then(|k| self.loops.get(&k)) {
                    let s = self.shapes.entry(t).or_default();
                    if s.0 == 0 {
                        s.0 = bound;
                    }
                }
            }
        }
    }

    fn block(&mut self, b: &Block) {
        for s in &b.stats {
            self.stat(s);
        }
    }

    fn stat(&mut self, s: &Stat) {
        if self.out_of_stack() {
            return;
        }
        match s {
            Stat::Expr(e) => self.expr(e),
            Stat::Local { ids, exprs, .. } => {
                if let ([id], [e]) = (&ids[..], &exprs[..]) {
                    if let Some(t) = table_hint(e) {
                        let fp = self.stack.last().map_or(0, |s| s.0);
                        self.tables.insert((fp, *id), t as *const Expr as usize);
                    }
                }
                exprs.iter().for_each(|e| self.expr(e));
            }
            Stat::Assign { targets, exprs, .. } => {
                targets.iter().for_each(|t| self.assign(t));
                exprs.iter().for_each(|e| self.expr(e));
            }
            Stat::Compound { target, expr, .. } => {
                if let ExprKind::Global(n) = &target.kind {
                    self.written.insert(n.clone());
                }
                self.expr(target);
                self.expr(expr);
            }
            Stat::Do(b) => self.block(b),
            Stat::While { cond, body, .. } => {
                self.expr(cond);
                self.block(body);
            }
            Stat::Repeat { body, cond } => {
                self.block(body);
                self.expr(cond);
            }
            Stat::If { conds, else_ } => {
                for arm in conds {
                    self.expr(&arm.cond);
                    self.block(&arm.block);
                }
                if let Some(b) = else_ {
                    self.block(b);
                }
            }
            Stat::Class(c) => {
                if let ClassTarget::Assign(Expr { kind: ExprKind::Global(n), .. }) = &c.target {
                    self.written.insert(n.clone());
                }
                if let Some(e) = &c.extends {
                    self.expr(e);
                }
                for m in &c.methods {
                    self.nested(&m.func);
                }
            }
            Stat::NumFor { var, start, limit, step, body, .. } => {
                if let (ExprKind::Num(a), ExprKind::Num(b), None) = (&start.kind, &limit.kind, step) {
                    if *a == 1.0 && *b >= 1.0 && *b <= MAX_LOOP_BOUND {
                        let fp = self.stack.last().map_or(0, |s| s.0);
                        self.loops.insert((fp, *var), *b as u32);
                    }
                }
                self.expr(start);
                self.expr(limit);
                if let Some(s) = step {
                    self.expr(s);
                }
                self.block(body);
            }
            Stat::GenFor { exprs, body, .. } => {
                exprs.iter().for_each(|e| self.expr(e));
                self.block(body);
            }
            Stat::Function { target, func, .. } => {
                self.assign(target);
                self.nested(func);
            }
            Stat::LocalFunction { func, .. } => self.nested(func),
            Stat::Return { exprs, .. } => exprs.iter().for_each(|e| self.expr(e)),
            Stat::Break(_) | Stat::Continue(_) | Stat::Goto(..) | Stat::Label(..) => {}
        }
    }

    fn nested(&mut self, f: &Rc<FuncBody>) {
        let (fp, ups) = self.stack.last().cloned().unwrap_or_default();
        let inner = f
            .upvals
            .iter()
            .map(|(_, src)| match *src {
                UpvalSource::Local(id) => Some((fp, id)),
                UpvalSource::Upval(j) => ups.get(j as usize).copied().flatten(),
            })
            .collect();
        self.func(f, inner);
    }

    fn out_of_stack(&mut self) -> bool {
        self.too_deep |= lumen_common::stack::exhausted();
        self.too_deep
    }

    fn expr(&mut self, e: &Expr) {
        if self.out_of_stack() {
            return;
        }
        match &e.kind {
            ExprKind::Nil
            | ExprKind::True
            | ExprKind::False
            | ExprKind::Vararg
            | ExprKind::Num(_)
            | ExprKind::Str(_)
            | ExprKind::Local(_)
            | ExprKind::Upval(_)
            | ExprKind::Global(_)
            | ExprKind::Environment => {}
            ExprKind::Interp(_, es) => es.iter().for_each(|e| self.expr(e)),
            ExprKind::Function(f) => self.nested(f),
            ExprKind::Table(fields) => {
                for f in fields {
                    match f {
                        TableField::Item(v) => self.expr(v),
                        TableField::Pair(k, v) => {
                            self.expr(k);
                            self.expr(v);
                        }
                    }
                }
            }
            ExprKind::Bin(_, a, b) | ExprKind::Index(a, b) => {
                self.expr(a);
                self.expr(b);
            }
            ExprKind::Un(_, a) | ExprKind::Paren(a) => self.expr(a),
            ExprKind::Call(f, args) => {
                self.expr(f);
                args.iter().for_each(|e| self.expr(e));
            }
            ExprKind::Method(o, _, args) | ExprKind::PrivateMethod(o, _, args) => {
                self.expr(o);
                args.iter().for_each(|e| self.expr(e));
            }
            ExprKind::Private(o, _) => self.expr(o),
            ExprKind::IfElse(arms, else_) => {
                for (_, c, v) in arms {
                    self.expr(c);
                    self.expr(v);
                }
                self.expr(else_);
            }
        }
    }
}
