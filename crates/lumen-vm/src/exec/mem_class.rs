//! Alias classes for a translated unit's memory accesses by address origin, so the optimizer
//! keeps loads across stores and calls that cannot touch them (and hoists loop-invariant
//! guards, see `lumen_codegen::version`).
//!
//! A unit's entry parameter is its native frame. Pointers loaded from given frame fields (its
//! registers, constants, the runtime context, ...) are origins of their own; an access gets the
//! class of its address's origin, everything else is object memory (`HEAP`). Accesses whose
//! class the emitter already set are left alone.

use lumen_codegen::ir::{AliasClass, Function, InstData};

/// A frame field holding a pointer whose target memory has its own class.
#[derive(Clone, Copy)]
pub struct Field {
    /// Offset of the pointer in the frame.
    pub offset: i32,
    /// The class of the memory it points to.
    pub class: AliasClass,
    /// Accesses through it never trap.
    pub notrap: bool,
    /// Accesses through it do not trap where the conditions leading to them hold (see
    /// `MemFlags::stable`).
    pub stable: bool,
    /// Nothing writes through it while the unit runs (see `MemFlags::readonly`).
    pub readonly: bool,
}

/// How [`classify`] maps origins to classes.
pub struct Origins<'a> {
    /// The class of the frame header itself.
    pub header: AliasClass,
    /// At most 13 fields.
    pub fields: &'a [Field],
    /// `(field, offset, to)`: a load at `offset` from a pointer of origin `fields[field]` yields
    /// a pointer of origin `fields[to]`.
    pub derived: &'a [(usize, i32, usize)],
    /// `(class, field)`: a load the emitter marked `class` yields a pointer of origin
    /// `fields[field]`.
    pub marked: &'a [(AliasClass, usize)],
    /// Fields (bit `i`: `fields[i]`) whose memory holds pointers into itself: loads from it
    /// yield its origin as well as object memory.
    pub inward: u16,
    /// `(address, field)`: an address known while compiling that is of origin `fields[field]`.
    pub known: &'a [(i64, usize)],
}

const O_HEADER: u16 = 1;
const O_OTHER: u16 = 1 << 15;

fn field_bit(i: usize) -> u16 {
    2 << i
}

/// Give each unclassified load and store of `func` the class its address's origin determines.
pub fn classify(func: &mut Function, o: &Origins<'_>) {
    classify_with_writebacks(func, o, &[]);
}

/// Like [`classify`], allowing the caller to identify private frame storage
/// where valid stores of unchanged bits are unobservable. Explicitly
/// classified memory (including reference counts) keeps its own policy.
pub fn classify_with_writebacks(func: &mut Function, o: &Origins<'_>, private: &[AliasClass]) {
    assert!(o.fields.len() <= 13);
    let entry = func.entry();
    let Some(&frame) = func.blocks[entry.index()].params.first() else {
        return;
    };
    let mut origin = vec![0u16; func.values.len()];
    origin[frame.index()] = O_HEADER;
    let inward = o.inward << 1;
    // Block parameters merge their arguments' origins; iterate to a fixpoint.
    loop {
        let mut changed = false;
        for &b in &func.layout {
            for &i in &func.blocks[b.index()].insts {
                let data = func.inst(i);
                let res: u16 = match data {
                    InstData::Load { addr, offset, .. } => {
                        let a = func.resolve(*addr);
                        let base = origin[a.index()];
                        let class = func.mem_flags(i).class;
                        if let Some(&(_, f)) = o.marked.iter().find(|(c, _)| *c == class) {
                            field_bit(f)
                        } else if a == frame {
                            o.fields.iter().position(|f| f.offset == *offset).map_or(O_OTHER, field_bit)
                        } else if let Some(&(_, _, to)) =
                            o.derived.iter().find(|&&(f, off, _)| base == field_bit(f) && off == *offset)
                        {
                            field_bit(to)
                        } else {
                            (base & inward) | O_OTHER
                        }
                    }
                    InstData::IntCmp { .. } | InstData::FloatCmp { .. } => 0,
                    InstData::Iconst { imm, .. } if o.known.iter().any(|k| k.0 == *imm) => {
                        o.known.iter().filter(|k| k.0 == *imm).fold(0, |m, k| m | field_bit(k.1))
                    }
                    InstData::Call { .. } | InstData::CallIndirect { .. } => O_OTHER,
                    d if d.is_terminator() => {
                        for c in d.successors().iter() {
                            let params = &func.blocks[c.block.index()].params;
                            for (&p, &a) in params.iter().zip(&c.args) {
                                let m = origin[p.index()] | origin[func.resolve(a).index()];
                                if m != origin[p.index()] {
                                    origin[p.index()] = m;
                                    changed = true;
                                }
                            }
                        }
                        continue;
                    }
                    d => {
                        let mut m = 0;
                        d.for_each_arg(|a| m |= origin[func.resolve(a).index()]);
                        m
                    }
                };
                for &r in func.results(i) {
                    if origin[r.index()] | res != origin[r.index()] {
                        origin[r.index()] |= res;
                        changed = true;
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }
    for n in 0..func.layout.len() {
        let b = func.layout[n];
        for at in 0..func.blocks[b.index()].insts.len() {
            let i = func.blocks[b.index()].insts[at];
            let (addr, store) = match func.inst(i) {
                InstData::Load { addr, .. } => (*addr, false),
                InstData::Store { addr, .. } => (*addr, true),
                _ => continue,
            };
            let mut flags = func.mem_flags(i);
            if flags.class.is_known() {
                continue;
            }
            let m = origin[func.resolve(addr).index()];
            let (class, valid, stable, readonly) = match m {
                // An emitter tests what it reads through an address right before, off that address.
                0 | O_OTHER => (AliasClass::HEAP, false, !store, false),
                O_HEADER => (o.header, true, false, false),
                m if m.is_power_of_two() => {
                    let f = o.fields[m.trailing_zeros() as usize - 1];
                    (f.class, f.notrap, f.stable, f.readonly)
                }
                _ => continue,
            };
            // Keep the emitter's other promises, e.g. a packable snapshot.
            flags.class = class;
            flags.notrap |= valid;
            if stable {
                flags = flags.stable();
            }
            flags.readonly |= readonly && !store;
            if store && valid && class.is_known() && private.contains(&class) {
                flags = flags.writeback();
            }
            func.set_mem_flags(i, flags);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_codegen::{opt, FunctionBuilder, MemFlags, MemKind, Signature, Type::I64};

    #[test]
    fn only_private_writes_are_elided_and_existing_flags_survive() {
        let mut f = Function::new("origins", Signature::new(vec![I64], vec![]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let frame = b.block_params(entry)[0];
        let slots = b.load(MemKind::I64, frame, 0);
        let heap = b.load(MemKind::I64, frame, 8);
        let next = b.create_block();
        let ptr = b.append_block_param(next, I64);
        b.jump(next, &[slots]);
        b.switch_to_block(next);
        let value = b.load(MemKind::I64, ptr, 0);
        b.store_with(MemKind::I64, ptr, value, 0, MemFlags::DEFAULT.packable());
        let old = b.load(MemKind::I64, heap, 0);
        b.store(MemKind::I64, heap, old, 0);
        b.store_with(MemKind::I64, ptr, value, 0, MemFlags::new(AliasClass(6)));
        b.ret(&[]);
        b.finish();
        let fields = [Field { offset: 0, class: AliasClass::STACK, notrap: true, stable: false, readonly: false }];
        let origins = Origins {
            header: AliasClass::FRAME,
            fields: &fields,
            derived: &[],
            marked: &[],
            inward: 0,
            known: &[],
        };
        let mut baseline = f.clone();
        classify(&mut baseline, &origins);
        classify_with_writebacks(&mut f, &origins, &[AliasClass::STACK]);
        let stores = |f: &Function| {
            f.layout.iter().flat_map(|b| &f.blocks[b.index()].insts)
                .filter(|&&i| matches!(f.inst(i), InstData::Store { .. }))
                .map(|&i| f.mem_flags(i)).collect::<Vec<_>>()
        };
        let expected = vec![
            MemFlags::new(AliasClass::STACK).notrap().packable().writeback(),
            MemFlags::new(AliasClass::HEAP),
            MemFlags::new(AliasClass(6)),
        ];
        assert_eq!(stores(&f), expected);
        assert!(stores(&baseline).iter().all(|flags| !flags.is_writeback()));
        opt::optimize_verified(&mut f, opt::OptLevel::Balanced, false).unwrap();
        assert_eq!(stores(&f), &expected[1..]);
    }
}
