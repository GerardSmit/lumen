//! Straight-line vectorization of adjacent, explicitly packable stores.
//! Keep each wide load at the first scalar load, including for overlapping
//! snapshots. No new bytes, no reassociation, no motion through a guard.
use super::{const_of, memory::disjoint};
use crate::ir::*;
use lumen_common::fasthash::FastMap;

fn vector_op(kind: MemKind, op: BinaryOp) -> Option<VectorOp> {
    use BinaryOp::*;
    use VectorOp::*;
    Some(match (kind, op) {
        (MemKind::I32, Iadd) => I32x4Add,
        (MemKind::I32, Isub) => I32x4Sub,
        (MemKind::I32, Imul) => I32x4Mul,
        (MemKind::I32, Band) => And,
        (MemKind::I32, Bor) => Or,
        (MemKind::I32, Bxor) => Xor,
        (MemKind::F32, Fadd) => F32x4Add,
        (MemKind::F32, Fsub) => F32x4Sub,
        (MemKind::F32, Fmul) => F32x4Mul,
        (MemKind::F32, Fdiv) => F32x4Div,
        (MemKind::F64, Fadd) => F64x2Add,
        (MemKind::F64, Fsub) => F64x2Sub,
        (MemKind::F64, Fmul) => F64x2Mul,
        (MemKind::F64, Fdiv) => F64x2Div,
        _ => return None,
    })
}

enum Input {
    Loads(Vec<Inst>),
    Broadcast(InstData),
}

struct Group {
    stores: Vec<Inst>,
    arithmetic: Vec<Inst>,
    left: Input,
    right: Option<(VectorOp, Input)>,
}

struct BlockInfo<'a> {
    f: &'a Function,
    insts: &'a [Inst],
    pos: &'a [usize],
    uses: &'a [u8],
}

impl BlockInfo<'_> {
    fn producer(&self, v: Value) -> Option<Inst> {
        let ValueDef::Result(i, 0) = self.f.values[v.index()].def else {
            return None;
        };
        (self.uses[v.index()] == 1 && self.insts.get(self.pos[i.index()]) == Some(&i)).then_some(i)
    }

    fn input(&self, kind: MemKind, values: &[Value]) -> Option<Input> {
        let f = self.f;
        let arg = values[0];
        if values.iter().all(|&x| x == arg) {
            let lane = match kind {
                MemKind::I64 => {
                    let bits = const_of(f, arg)?;
                    return Some(Input::Broadcast(InstData::Vconst { lo: bits, hi: bits }));
                }
                MemKind::I32 => Lane::I32,
                MemKind::F32 => Lane::F32,
                MemKind::F64 => Lane::F64,
                _ => return None,
            };
            return Some(Input::Broadcast(InstData::Vsplat { lane, arg }));
        }
        let first = self.producer(arg)?;
        let InstData::Load {
            addr: base,
            offset: start,
            ..
        } = *f.inst(first)
        else {
            return None;
        };
        let flags = f.mem_flags(first);
        if !flags.packable {
            return None;
        }
        let mut loads = Vec::new();
        let mut prev = self.pos[first.index()];
        for (k, &v) in values.iter().enumerate() {
            let load = self.producer(v)?;
            let InstData::Load {
                kind: ty,
                addr,
                offset,
            } = *f.inst(load)
            else {
                return None;
            };
            let at = self.pos[load.index()];
            if ty != kind
                || addr != base
                || offset != start.checked_add(k as i32 * kind.bytes() as i32)?
                || f.mem_flags(load) != flags
                || at < prev
                || at - self.pos[first.index()] > 64
            {
                return None;
            }
            // Moving this lane to the first read must not change its value.
            for &i in &self.insts[self.pos[first.index()]..at] {
                match *f.inst(i) {
                    InstData::Load { .. } if f.mem_flags(i).packable => {}
                    InstData::Store {
                        addr: dst,
                        kind: dst_kind,
                        offset: off,
                        ..
                    } if f.mem_flags(i).packable => {
                        let class = f.mem_flags(i).class;
                        if flags.class.may_alias(class)
                            && (dst != addr
                                || !disjoint(
                                    f.value_type(addr),
                                    off as i64,
                                    dst_kind.bytes(),
                                    f.cell(class),
                                    offset as i64,
                                    kind.bytes(),
                                ))
                        {
                            return None;
                        }
                    }
                    ref d if d.is_pure() => {}
                    _ => return None,
                }
            }
            loads.push(load);
            prev = at;
        }
        Some(Input::Loads(loads))
    }

    fn group(&self, start: usize) -> Option<Group> {
        let f = self.f;
        let first = self.insts[start];
        let InstData::Store {
            kind,
            addr: dst,
            offset: off,
            ..
        } = *f.inst(first)
        else {
            return None;
        };
        let flags = f.mem_flags(first);
        if !flags.packable
            || !matches!(
                kind,
                MemKind::I32 | MemKind::I64 | MemKind::F32 | MemKind::F64
            )
        {
            return None;
        }
        let lanes = (16 / kind.bytes()) as usize;
        let mut stores = Vec::with_capacity(lanes);
        let mut values = Vec::with_capacity(lanes);
        let mut reads = Vec::new();
        for &i in self.insts[start..].iter().take(24) {
            match *f.inst(i) {
                InstData::Store {
                    kind: k,
                    addr,
                    offset,
                    value,
                } => {
                    if addr != dst
                        || k != kind
                        || f.mem_flags(i) != flags
                        || off.checked_add(stores.len() as i32 * kind.bytes() as i32)? != offset
                    {
                        return None;
                    }
                    stores.push(i);
                    values.push(value);
                    if stores.len() == lanes {
                        break;
                    }
                }
                InstData::Load { .. } if f.mem_flags(i).packable => reads.push(i),
                ref d if d.is_pure() => {}
                _ => return None,
            }
        }
        if stores.len() != lanes {
            return None;
        }
        let mut arithmetic = Vec::new();
        let (left, right) = if let Some(input) = self.input(kind, &values) {
            (input, None)
        } else {
            let mut lhs = Vec::new();
            let mut rhs = Vec::new();
            let mut operation = None;
            for v in values {
                let i = self.producer(v)?;
                let InstData::Binary { op, args: [a, b] } = *f.inst(i) else {
                    return None;
                };
                let vector = vector_op(kind, op)?;
                if operation.replace(vector).is_some_and(|prev| prev != vector) {
                    return None;
                }
                arithmetic.push(i);
                lhs.push(a);
                rhs.push(b);
            }
            (
                self.input(kind, &lhs)?,
                Some((operation?, self.input(kind, &rhs)?)),
            )
        };
        // An intervening read must be one we have proved safe to move
        // before the first store, never an observer of a partial result.
        let earlier = |input: &Input, i| {
            matches!(input, Input::Loads(loads)
            if self.pos[loads[0].index()] < start && loads.contains(&i))
        };
        if reads
            .iter()
            .any(|&i| !earlier(&left, i) && !right.as_ref().is_some_and(|(_, r)| earlier(r, i)))
        {
            return None;
        }
        Some(Group {
            stores,
            arithmetic,
            left,
            right,
        })
    }
}

type Edits = FastMap<Inst, Vec<Inst>>;

fn emit(f: &mut Function, input: Input, edits: &mut Edits, tail: &mut Vec<Inst>) -> Value {
    let inst = match input {
        Input::Loads(loads) => {
            let first = loads[0];
            let InstData::Load { addr, offset, .. } = *f.inst(first) else {
                unreachable!()
            };
            let wide = f.make_inst(InstData::Load {
                kind: MemKind::V128,
                addr,
                offset,
            });
            f.copy_inst_meta(first, wide);
            for i in loads {
                edits.insert(i, Vec::new());
            }
            edits.insert(first, vec![wide]);
            wide
        }
        Input::Broadcast(data) => {
            let i = f.make_inst(data);
            tail.push(i);
            i
        }
    };
    f.results(inst)[0]
}

pub(super) fn vectorize(f: &mut Function) -> bool {
    if !f.layout.iter().any(|b| {
        f.blocks[b.index()]
            .insts
            .iter()
            .any(|&i| matches!(f.inst(i), InstData::Store { .. }) && f.mem_flags(i).packable)
    }) {
        return false;
    }
    let mut uses = vec![0u8; f.values.len()];
    let mut pos = vec![0; f.insts.len()];
    for &b in &f.layout {
        for (at, &i) in f.blocks[b.index()].insts.iter().enumerate() {
            pos[i.index()] = at;
            f.inst(i)
                .for_each_arg(|v| uses[v.index()] = uses[v.index()].saturating_add(1));
        }
    }
    let mut edits = Edits::default();
    let mut changed = false;
    for bi in 0..f.layout.len() {
        let b = f.layout[bi].index();
        let mut start = 0;
        while start < f.blocks[b].insts.len() {
            let info = BlockInfo {
                f,
                insts: &f.blocks[b].insts,
                pos: &pos,
                uses: &uses,
            };
            let Some(group) = info.group(start) else {
                start += 1;
                continue;
            };
            let last = *group.stores.last().unwrap();
            let InstData::Store { addr, offset, .. } = *f.inst(group.stores[0]) else {
                unreachable!()
            };
            let mut tail = Vec::new();
            let mut value = emit(f, group.left, &mut edits, &mut tail);
            if let Some((op, rhs)) = group.right {
                let right = emit(f, rhs, &mut edits, &mut tail);
                let wide = f.make_inst(InstData::VectorBinary {
                    op,
                    args: [value, right],
                });
                tail.push(wide);
                value = f.results(wide)[0];
            }
            let store = f.make_inst(InstData::Store {
                kind: MemKind::V128,
                addr,
                offset,
                value,
            });
            f.copy_inst_meta(last, store);
            tail.push(store);
            for i in group.stores.into_iter().chain(group.arithmetic) {
                edits.insert(i, Vec::new());
            }
            edits.insert(last, tail);
            start = pos[last.index()] + 1;
            changed = true;
        }
        if !edits.is_empty() {
            let old = std::mem::take(&mut f.blocks[b].insts);
            let block = &mut f.blocks[b].insts;
            block.reserve(old.len());
            for i in old {
                if let Some(new) = edits.remove(&i) {
                    block.extend(new);
                } else {
                    block.push(i);
                }
            }
        }
    }
    changed
}
