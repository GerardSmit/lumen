//! Follows what is in every register and slot through allocated code, and tells of the first operand
//! that is not where the allocation says.

use super::*;
use std::collections::HashMap;

/// The values each place holds.
type State = HashMap<(u8, u32), Vec<u32>>;

fn key(l: Loc) -> Option<(u8, u32)> {
    match l {
        Loc::Reg(r) => Some((0, r.bit())),
        Loc::Stack(s) => Some((1, s)),
        Loc::None => None,
    }
}

fn moved<'a>(state: &mut State, moves: impl Iterator<Item = &'a Move>) {
    let new: Vec<_> = moves.filter_map(|m| Some((key(m.dst)?, key(m.src).and_then(|s| state.get(&s)).cloned().unwrap_or_default()))).collect();
    state.extend(new);
}

fn defined(state: &mut State, at: Loc, v: VReg) {
    state.values_mut().for_each(|held| held.retain(|&x| x != v.0));
    if let Some(k) = key(at) {
        state.insert(k, vec![v.0]);
    }
}

pub(super) fn check<I: MachInst>(code: &VCode<I>, a: &Allocation) -> Result<(), String> {
    let mut entry: Vec<Option<State>> = vec![None; code.blocks.len()];
    entry[0] = Some(State::new());
    let mut work = vec![0usize];
    let mut ops = Vec::new();
    while let Some(b) = work.pop() {
        let block = &code.blocks[b];
        let mut state = entry[b].clone().expect("only blocks with a state are looked at");
        moved(&mut state, a.edits.start(b).iter().map(|m| &m.1));
        for i in block.start..block.end {
            let inst = &code.insts[i];
            moved(&mut state, a.edits.before(i).iter().map(|m| &m.1));
            ops.clear();
            inst.operands(&mut ops);
            for o in ops.iter().filter(|o| o.kind != OperandKind::Def) {
                let at = a.loc_at(o.vreg, i);
                if !key(at).and_then(|k| state.get(&k)).is_some_and(|held| held.contains(&o.vreg.0)) {
                    return Err(format!("block {b}, instruction {i} {inst:?}: {:?} is not in {at:?} (home {:?}, pieces {:?})", o.vreg, a.loc(o.vreg), a.pieces_of(o.vreg)));
                }
            }
            let saved: &[PReg] = a.call_saves.iter().find(|s| s.0 == i as u32).map_or(&[], |s| &s.1);
            for r in inst.clobbers().iter().filter(|r| !saved.contains(r)) {
                state.remove(&(0, r.bit()));
            }
            for o in &ops {
                match (o.constraint, o.kind) {
                    (Constraint::Fixed(r), _) if !saved.contains(&r) => drop(state.remove(&(0, r.bit()))),
                    _ => {}
                }
            }
            for o in ops.iter().filter(|o| o.kind != OperandKind::Use) {
                defined(&mut state, a.loc_at(o.vreg, i), o.vreg);
            }
            if let Some((t, args)) = inst.jump_args() {
                let mut new = Vec::new();
                for (&v, &p) in args.iter().zip(&code.blocks[t].params) {
                    let mut held = key(a.loc_at(v, i)).and_then(|k| state.get(&k)).cloned().unwrap_or_default();
                    held.retain(|&x| !code.blocks[t].params.iter().any(|q| q.0 == x));
                    held.push(p.0);
                    new.push((a.entry_loc(p), held));
                }
                let extra: Vec<Move> = a.edits.jump(i).iter().map(|m| m.1).collect();
                let old = state.clone();
                state.values_mut().for_each(|held| held.retain(|x| !code.blocks[t].params.iter().any(|q| q.0 == *x)));
                for m in extra {
                    if let Some(k) = key(m.dst) {
                        let mut held = key(m.src).and_then(|s| old.get(&s)).cloned().unwrap_or_default();
                        held.retain(|&x| !code.blocks[t].params.iter().any(|q| q.0 == x));
                        state.insert(k, held);
                    }
                }
                state.extend(new.into_iter().filter_map(|(l, held)| Some((key(l)?, held))));
            }
            moved(&mut state, a.edits.after(i).iter().map(|m| &m.1));
        }
        for &s in &block.succs {
            let mut to = state.clone();
            moved(&mut to, a.edits.edge(b, s).iter().map(|m| &m.1));
            let new = match &entry[s] {
                None => to,
                Some(was) => {
                    let mut both = was.clone();
                    both.retain(|k, held| {
                        let other = to.get(k);
                        held.retain(|v| other.is_some_and(|o| o.contains(v)));
                        !held.is_empty()
                    });
                    both
                }
            };
            if entry[s].as_ref() != Some(&new) {
                entry[s] = Some(new);
                if !work.contains(&s) {
                    work.push(s);
                }
            }
        }
    }
    Ok(())
}
