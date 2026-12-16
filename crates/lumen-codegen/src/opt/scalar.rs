//! Scalar replacement of fixed-width fields in private scratch storage.
//! Only entry pointers explicitly identified by a producer are candidates.
//! Arbitrary heap allocations, helper calls and lifetimes are never elided.
use super::{memory, remove_in_order};
use crate::cfg::Cfg;
use crate::ir::*;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Field {
    base: Value,
    offset: i32,
    kind: MemKind,
}

pub(super) fn promote(f: &mut Function, cfg: &mut Option<Cfg>) {
    // Limit both scans and the number of new parameters per block.
    f.resolve_aliases();
    let mut fields = Vec::new();
    'blocks: for &b in &f.layout {
        for &i in &f.blocks[b.index()].insts {
            let InstData::Store {
                addr, offset, kind, ..
            } = *f.inst(i)
            else {
                continue;
            };
            if !f.mem_flags(i).scratch
                || kind.ty().bits() != 8 * kind.bytes()
                || !matches!(f.values[addr.index()].def, ValueDef::Param(p, _) if p == f.entry())
            {
                continue;
            }
            let field = Field {
                base: addr,
                offset,
                kind,
            };
            if !fields.contains(&field) {
                fields.push(field);
                if fields.len() == 8 {
                    break 'blocks;
                }
            }
        }
    }
    for field in fields {
        field.replace(f, cfg.get_or_insert_with(|| Cfg::new(f)));
    }
}

impl Field {
    fn replace(self, f: &mut Function, cfg: &Cfg) {
        // Work backwards from upward-exposed reads. A field without a
        // reaching store on every path must retain its initial memory read.
        let mut live = vec![false; f.blocks.len()];
        let mut stored = vec![false; f.blocks.len()];
        let mut work = Vec::new();
        let mut accesses = Vec::new();
        for &b in &cfg.rpo {
            for &i in &f.blocks[b.index()].insts {
                let (offset, kind, write) = match *f.inst(i) {
                    InstData::Load { addr, offset, kind } if addr == self.base => {
                        (offset, kind, false)
                    }
                    InstData::Store {
                        addr,
                        offset,
                        kind,
                        value,
                    } if addr == self.base && value != self.base => (offset, kind, true),
                    _ => {
                        // Reject publication, pointer arithmetic, phis, callbacks
                        // receiving this address, returning it, and all other uses.
                        let mut escapes = false;
                        f.inst(i).for_each_arg(|v| escapes |= v == self.base);
                        if escapes {
                            return;
                        }
                        continue;
                    }
                };
                if memory::disjoint(
                    f.value_type(self.base),
                    offset as i64,
                    kind.bytes(),
                    f.cell(f.mem_flags(i).class),
                    self.offset as i64,
                    self.kind.bytes(),
                ) {
                    continue;
                }
                if offset != self.offset || kind != self.kind || f.cell(f.mem_flags(i).class) != 1 {
                    return;
                }
                accesses.push((b, i));
                if write {
                    stored[b.index()] = true;
                } else if !stored[b.index()] && !live[b.index()] {
                    live[b.index()] = true;
                    work.push(b);
                }
            }
        }
        while let Some(b) = work.pop() {
            if b == f.entry() {
                return;
            }
            for &p in &cfg.preds[b.index()] {
                if !stored[p.index()] && !live[p.index()] {
                    live[p.index()] = true;
                    work.push(p);
                }
            }
        }
        // Parameters are created first, including on backedges. The ordinary
        // parameter simplifier immediately removes single-value merges.
        let mut current = vec![None; f.blocks.len()];
        for &b in &cfg.rpo {
            if live[b.index()] {
                current[b.index()] = Some(f.append_block_param(b, self.kind.ty()));
            }
        }
        let mut dead = Vec::new();
        let mut accesses = accesses.into_iter().peekable();
        for &b in &cfg.rpo {
            dead.clear();
            while let Some((_, i)) = accesses.next_if(|(at, _)| *at == b) {
                match *f.inst(i) {
                    InstData::Store { value, .. } => current[b.index()] = Some(f.resolve(value)),
                    InstData::Load { .. } => {
                        f.replace_uses(f.results(i)[0], current[b.index()].unwrap())
                    }
                    _ => unreachable!(),
                }
                dead.push(i);
            }
            remove_in_order(&mut f.blocks[b.index()].insts, &dead);
            let t = f.terminator(b).unwrap();
            f.insts[t.index()].for_each_successor_mut(|edge| {
                if live[edge.block.index()] {
                    edge.args.push(current[b.index()].unwrap());
                }
            });
        }
        f.resolve_aliases();
    }
}
