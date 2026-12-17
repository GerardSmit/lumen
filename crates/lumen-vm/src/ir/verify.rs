//! Rejects modules that lowering could misunderstand, with the place of the mistake.
use super::{successors, Capture, Const, Flow, Function, Module, Op, Spread};
use std::collections::BTreeMap;

pub(super) fn module(m: &Module) -> Result<(), String> {
    let count = m.functions.len();
    for &id in m.init.iter().chain(m.exports.iter().map(|(_, id)| id)) {
        if id >= count { return Err(format!("function {id} of {count} is used but missing")); }
    }
    for f in &m.functions { function(m, f).map_err(|why| format!("cannot compile {}: {why}", f.name))?; }
    Ok(())
}

fn function(m: &Module, f: &Function) -> Result<(), String> {
    if f.required > f.params || f.names.len() > f.params || f.params > f.regs {
        return Err(format!("{} required and {} named of {} parameters in {} registers", f.required, f.names.len(), f.params, f.regs));
    }
    if f.frame_handler.is_some_and(|h| h.at >= f.code.len() || h.value >= f.regs) { return Err("its handler is outside the function".into()); }
    for (at, i) in f.code.iter().enumerate() {
        let wrong = |why: String| Err(format!("line {}, at {at}: {why}", i.at.line));
        let mut bad = None;
        i.op.visit(&mut |r, _| if r >= f.regs { bad = Some(r); });
        if let Some(r) = bad { return wrong(format!("register {r} of {}", f.regs)); }
        if let Some(to) = i.op.clone().target_mut() { if *to >= f.code.len() { return wrong(format!("branch to {to} of {}", f.code.len())); } }
        match &i.op {
            Op::GetField { name, .. } | Op::SetField { name, .. } | Op::Method { name, .. } | Op::GetParent { name, .. }
            | Op::GetGlobal { name, .. } | Op::SetGlobal { name, .. } | Op::NewClass { name, .. } | Op::Line { chunk: name, .. }
                if !matches!(name, Const::Text(_)) => return wrong(format!("a name that is not text: {name:?}")),
            Op::GetCapture { index, .. } | Op::GetCapturedCell { index, .. } | Op::SetCapturedCell { index, .. } if *index >= f.captures =>
                return wrong(format!("capture {index} of {}", f.captures)),
            Op::Closure { function, captures, .. } => {
                let Some(target) = m.functions.get(*function) else { return wrong(format!("missing function {function}")) };
                if captures.len() > target.captures { return wrong(format!("{} captures for the {} of {}", captures.len(), target.captures, target.name)); }
                if captures.iter().any(|c| matches!(c, Capture::Outer(n) if *n >= f.captures)) { return wrong("captures a missing capture".into()); }
            }
            Op::Unpack { count, how: Spread::Rest(n), .. } if n >= count => return wrong("collects the rest outside its registers".into()),
            _ => {}
        }
    }
    Flow::of(f)?;
    open(f)
}

/// Open values must have been left on every path to an operation that takes them. Only
/// operations that run no other code may come between.
fn open(f: &Function) -> Result<(), String> {
    let mut left: BTreeMap<usize, bool> = BTreeMap::from([(0, false)]);
    let mut work = vec![0];
    while let Some(at) = work.pop() {
        let op = &f.code[at].op;
        let (takes, leaves) = op.open();
        if takes && !left[&at] { return Err(format!("line {}, at {at}: takes open values that nothing left", f.code[at].at.line)); }
        let keeps = matches!(op, Op::Nop | Op::Const { .. } | Op::Copy { .. } | Op::Line { .. } | Op::Leave | Op::Jump { .. });
        let out = leaves || left[&at] && keeps;
        let handler = match op { Op::Enter { handler, .. } => Some((*handler, false)), _ => None };
        for (to, out) in successors(at, op).map(|to| (to, out)).chain(handler) {
            match left.get_mut(&to) {
                None => { left.insert(to, out); work.push(to); }
                Some(old) if *old && !out => { *old = false; work.push(to); }
                Some(_) => {}
            }
        }
    }
    Ok(())
}
