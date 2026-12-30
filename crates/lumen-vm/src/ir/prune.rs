//! Drops instructions and functions that nothing reaches.
use super::{fit::moved, successors, Const, FuncId, Function, Module, Op};

/// Which instructions can run.
pub(super) fn reachable(f: &Function) -> Result<Vec<bool>, String> {
    let mut reached = vec![false; f.code.len()];
    let mut work: Vec<usize> = std::iter::once(0).chain(f.frame_handler.map(|h| h.at)).collect();
    while let Some(at) = work.pop() {
        let i = f.code.get(at).ok_or_else(|| format!("cannot compile {}: control leaves the function at {at}", f.name))?;
        if std::mem::replace(&mut reached[at], true) { continue; }
        work.extend(successors(at, &i.op));
        if let Op::Enter { handler, .. } = i.op { work.push(handler); }
    }
    Ok(reached)
}

pub(super) fn function(f: &mut Function, reached: &[bool]) {
    let keeps = |at: usize, op: &Op| reached[at] && !matches!(op, Op::Nop);
    let mut kept = 0;
    let mut places: Vec<usize> = f.code.iter().enumerate().map(|(at, i)| {
        let place = kept;
        kept += usize::from(keeps(at, &i.op));
        place
    }).collect();
    places.push(kept);
    if kept == f.code.len() { return; }
    f.code = std::mem::take(&mut f.code).into_iter().enumerate().filter(|(at, i)| keeps(*at, &i.op)).map(|(_, i)| i).collect();
    moved(f, &places);
}

/// The functions that something outside the code names.
pub(super) fn roots(m: &Module) -> impl Iterator<Item = FuncId> + '_ {
    m.init.iter().copied().chain(m.exports.iter().map(|e| e.1)).chain(m.library.definitions.iter().map(|d| d.1))
}

/// Drop the functions that nothing calls by name or makes a closure of.
pub(super) fn module(m: &mut Module) {
    let mut reached = vec![false; m.functions.len()];
    let mut work: Vec<FuncId> = roots(m).collect();
    while let Some(id) = work.pop() {
        // A missing function is reported by the verifier.
        let Some(f) = m.functions.get(id) else { return };
        if std::mem::replace(&mut reached[id], true) { continue; }
        work.extend(f.code.iter().filter_map(|i| match i.op { Op::Closure { function, .. } => Some(function), _ => None }));
    }
    if reached.iter().all(|&r| r) { return; }
    let mut count = 0;
    let ids: Vec<FuncId> = reached.iter().map(|&r| { let id = count; count += usize::from(r); id }).collect();
    let mut at = 0;
    m.functions.retain(|_| { at += 1; reached[at - 1] });
    for i in m.functions.iter_mut().flat_map(|f| &mut f.code) {
        match &mut i.op {
            Op::Closure { function, .. } => *function = ids[*function],
            // Without closures of a function no value is one.
            &mut (Op::IsClosure { dst, function, .. } | Op::HasAccessor { dst, function, .. }) if !reached[function] => i.op = Op::Const { dst, value: Const::Bool(false) },
            &mut Op::CaptureOf { dst, function, .. } if !reached[function] => i.op = Op::Const { dst, value: Const::Nil },
            Op::IsClosure { function, .. } | Op::HasAccessor { function, .. } | Op::CaptureOf { function, .. } => *function = ids[*function],
            _ => {}
        }
    }
    let definitions = m.library.definitions.iter_mut().map(|d| &mut d.1);
    for id in m.init.iter_mut().chain(m.exports.iter_mut().map(|e| &mut e.1)).chain(definitions) { *id = ids[*id]; }
}
