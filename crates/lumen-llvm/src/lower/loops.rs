//! Pack loop-carried fields in register vectors. Start at the backedge:
//! three adjacent updates to a value should stay a single triple, even
//! when a later reduction consumes the first two lanes together. Memory
//! widths, public signatures, reduction order and FP flags are untouched.
use super::*;
use lumen_codegen::cfg::Cfg;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
pub(super) struct Plan {
    headers: BTreeMap<Block, Vec<Phi>>,
    grouped: BTreeSet<Value>,
    arithmetic: BTreeMap<Inst, Bundle>,
}

struct Phi {
    start: usize,
    lanes: Vec<Value>,
    node: Val,
    incoming: Vec<(Block, Val)>,
}

struct Bundle {
    op: BinaryOp,
    left: Vec<Value>,
    right: Vec<Value>,
    out: Vec<Value>,
}

fn expression(f: &Function, v: Value) -> Option<(Inst, BinaryOp, [Value; 2])> {
    let ValueDef::Result(i, 0) = f.values[v.index()].def else { return None };
    let InstData::Binary { op, args } = *f.inst(i) else { return None };
    matches!(op, BinaryOp::Fadd | BinaryOp::Fsub | BinaryOp::Fmul)
        .then_some((i, op, args))
        .filter(|_| f.value_type(v) == Type::F32)
}

impl Plan {
    pub(super) fn find(f: &Function, cfg: &Cfg) -> Self {
        let mut plan = Plan::default();
        let loops = cfg.natural_loops();
        if loops.is_empty() {
            return plan;
        }
        // Only combine arithmetic within one uninterrupted run. A call,
        // load, store, trap or terminator always ends the run.
        let mut sites = vec![(0, 0); f.insts.len()];
        let mut run = 0;
        for &block in &cfg.rpo {
            for (position, &i) in f.blocks[block.index()].insts.iter().enumerate() {
                match f.inst(i) {
                    InstData::F32const { .. } => {}
                    InstData::Binary { .. } => sites[i.index()] = (run, position),
                    _ => run += 1,
                }
            }
        }
        for lp in loops {
            let [latch] = lp.latches.as_slice() else { continue };
            let header = lp.header;
            let fields = &f.blocks[header.index()].params;
            let term = f.inst(f.terminator(*latch).unwrap());
            let Some(edge) = term.successors().into_iter().find(|e| e.block == header) else { continue };
            let shape = |index: usize| {
                let (inst, op, args) = expression(f, edge.args[index])?;
                let side = args.iter().position(|&v| v == fields[index])?;
                Some((sites[inst.index()].0, op, side))
            };
            let mut first = 0;
            while first < fields.len() {
                let Some(key) = shape(first) else {
                    first += 1;
                    continue;
                };
                let mut end = first + 1;
                while end < fields.len() && shape(end) == Some(key) {
                    end += 1;
                }
                let count = end - first;
                let width = if count % 4 == 0 { 4 } else { 3 };
                // Do not guess a partition across a scalar and a record.
                if count % width == 0 {
                    for start in (first..end).step_by(width) {
                        let group = start..start + width;
                        let ops = plan.bundle(f, &sites, &edge.args[group.clone()]);
                        if ops.len() < 2 {
                            continue;
                        }
                        let lanes = fields[group].to_vec();
                        plan.grouped.extend(lanes.iter().copied());
                        for (inst, op) in ops {
                            plan.grouped.extend(op.out.iter().copied());
                            plan.arithmetic.insert(inst, op);
                        }
                        plan.headers.entry(header).or_default().push(Phi {
                            start,
                            lanes,
                            node: Val::NULL,
                            incoming: Vec::new(),
                        });
                    }
                }
                first = end;
            }
        }
        plan
    }

    /// Walk parallel expression trees toward their inputs. Repeated inputs
    /// (splats) and previously selected groups (including permutations)
    /// remain inputs. They must never claim a second definition of a lane.
    fn bundle(&self, f: &Function, sites: &[(usize, usize)], roots: &[Value]) -> Vec<(Inst, Bundle)> {
        let mut work = vec![roots.to_vec()];
        let mut used = BTreeSet::new();
        let mut ops = Vec::new();
        while let Some(out) = work.pop() {
            let Some((mut first, op, _)) = expression(f, out[0]) else { continue };
            let run = sites[first.index()].0;
            let mut left = Vec::new();
            let mut right = Vec::new();
            for (i, &v) in out.iter().enumerate() {
                if self.grouped.contains(&v) || used.contains(&v) || out[..i].contains(&v) {
                    break;
                }
                let Some((inst, code, [x, y])) = expression(f, v) else { break };
                let (region, position) = sites[inst.index()];
                if region != run || code != op || out.contains(&x) || out.contains(&y) {
                    break;
                }
                if position < sites[first.index()].1 {
                    first = inst;
                }
                left.push(x);
                right.push(y);
            }
            if left.len() != out.len() {
                continue;
            }
            used.extend(out.iter().copied());
            work.push(left.clone());
            work.push(right.clone());
            ops.push((first, Bundle { op, left, right, out }));
        }
        ops
    }

    pub(super) fn grouped(&self, v: Value) -> bool {
        self.grouped.contains(&v)
    }

    /// All PHIs, including ordinary scalar ones, precede any extract.
    pub(super) unsafe fn begin(&mut self, cx: &mut Lower<'_>, block: Block) {
        let Some(groups) = self.headers.get_mut(&block) else { return };
        for group in groups.iter_mut() {
            let ty = (cx.api.LLVMVectorType)(cx.ty(Type::F32), group.lanes.len() as u32);
            group.node = (cx.api.LLVMBuildPhi)(cx.b, ty, ANON);
        }
        for group in groups {
            cx.unpack(group.node, &group.lanes);
        }
    }

    /// Emit independent arithmetic at its first lane. Fall back to the
    /// scalar definitions if even one operand is not yet available.
    pub(super) unsafe fn emit(&mut self, cx: &mut Lower<'_>, block: Block, i: Inst) -> bool {
        if self.headers.is_empty() {
            return false;
        }
        let f = cx.f;
        for edge in f.inst(i).successors() {
            let Some(groups) = self.headers.get_mut(&edge.block) else { continue };
            for group in groups {
                let args = &edge.args[group.start..group.start + group.lanes.len()];
                let vals: Vec<_> = args.iter().map(|&v| cx.v(v)).collect();
                group.incoming.push((block, cx.pack(&vals)));
            }
        }
        let [v] = f.results(i) else { return false };
        if cx.values[v.index()] != Val::NULL {
            return true;
        }
        let Some(bundle) = self.arithmetic.get(&i) else { return false };
        let available = |&v: &Value| {
            let val = cx.values[v.index()];
            if val != Val::NULL {
                return Some(val);
            }
            let ValueDef::Result(inst, 0) = f.values[v.index()].def else { return None };
            let InstData::F32const { bits } = *f.inst(inst) else { return None };
            Some(cx.f32_const(bits))
        };
        let Some(a) = bundle.left.iter().map(available).collect::<Option<Vec<_>>>() else { return false };
        let Some(b) = bundle.right.iter().map(available).collect::<Option<Vec<_>>>() else { return false };
        let result = cx.binary(bundle.op, Type::F32, cx.pack(&a), cx.pack(&b));
        cx.unpack(result, &bundle.out);
        true
    }

    pub(super) unsafe fn finish(&self, cx: &Lower<'_>, ends: &[Bb]) {
        for group in self.headers.values().flatten() {
            for &(block, value) in &group.incoming {
                cx.add_incoming(group.node, value, ends[block.index()]);
            }
        }
    }
}

impl Lower<'_> {
    unsafe fn unpack(&mut self, packed: Val, out: &[Value]) {
        for (i, &v) in out.iter().enumerate() {
            self.values[v.index()] = self.extract(packed, i as u64);
        }
    }
}
