//! Puts operand lists where the runtime services expect them: in consecutive registers, and those
//! of a call right behind the callee. Frontends that already place them there lose nothing. Others
//! get copies to registers of their own, which all instructions of the function share.
use super::{Function, Inst, Intrinsic, Op, Part, Reg, Results};

fn consecutive(regs: &[Reg]) -> bool { regs.windows(2).all(|w| w[0] + 1 == w[1]) }
/// Whether the registers follow directly on `before`.
fn behind(before: Reg, regs: &[Reg]) -> bool { consecutive(regs) && regs.first().is_none_or(|&r| r == before + 1) }

struct Fit {
    /// For the native runtime, not for bytecode.
    native: bool,
    /// The first shared register, and how many of them are in use.
    window: Reg,
    size: usize,
    before: Vec<Op>,
    after: Vec<Op>,
}

impl Fit {
    /// Copy registers to the window from `offset`.
    fn gather(&mut self, offset: usize, regs: &mut [Reg]) {
        for (n, r) in regs.iter_mut().enumerate() {
            let to = self.window + offset + n;
            self.before.push(Op::Copy { dst: to, src: *r });
            *r = to;
        }
        self.size = self.size.max(offset + regs.len());
    }
    /// Copy the registers of parts to the window from `offset`, and `last` behind them.
    fn gather_parts(&mut self, offset: usize, parts: &mut [Part], last: Option<&mut Reg>) {
        let mut regs: Vec<Reg> = parts.iter().map(Part::reg).chain(last.as_deref().copied()).collect();
        self.gather(offset, &mut regs);
        for (r, to) in parts.iter_mut().map(Part::reg_mut).chain(last).zip(regs) { *r = to; }
    }
    fn line_up(&mut self, regs: &mut [Reg]) { if !consecutive(regs) { self.gather(0, regs); } }

    fn op(&mut self, op: &mut Op) {
        match op {
            // The native service takes the register of each.
            Op::Library { id: Intrinsic::HasAttribute, args, .. } if self.native && args.len() == 2 => {}
            Op::Concat { dst, parts } if parts.is_empty() => *op = Op::text(*dst, ""),
            Op::Concat { parts: regs, .. } | Op::New { items: regs, .. } | Op::NewClass { bases: regs, .. } | Op::Library { args: regs, .. } => self.line_up(regs),
            Op::Append { items: args, .. } | Op::SetRun { items: args, .. } | Op::Return { values: args } | Op::Yield { values: args, .. } =>
                self.line_up(&mut args.regs),
            Op::GetSlice { range, .. } | Op::SetSlice { range, .. } => self.line_up(range),
            // The service takes register zero for no specification.
            Op::Format { spec: Some(spec), .. } if *spec == 0 => self.gather(1, std::slice::from_mut(spec)),
            Op::TailCall { callee, receiver, args } if !behind(*callee, &args.regs) || receiver.is_some_and(|r| r + 1 != *callee) => {
                if let Some(r) = receiver { self.gather(0, std::slice::from_mut(r)); }
                self.gather(1, std::slice::from_mut(callee));
                self.gather(2, &mut args.regs);
            }
            Op::Construct { dst, class, args } if dst != class || !behind(*class, args) => {
                self.gather(0, std::slice::from_mut(class));
                self.gather(1, args);
                self.after.push(Op::Copy { dst: std::mem::replace(dst, *class), src: *class });
            }
            Op::CallList { dst, callee, receiver, parts, names } => {
                let regs: Vec<Reg> = parts.iter().map(Part::reg).chain(*names).collect();
                if dst == callee && behind(*callee, &regs) && receiver.is_none_or(|r| r + 1 == *callee) { return; }
                if let Some(r) = receiver { self.gather(0, std::slice::from_mut(r)); }
                self.gather(1, std::slice::from_mut(callee));
                self.gather_parts(2, parts, names.as_mut());
                self.after.push(Op::Copy { dst: std::mem::replace(dst, *callee), src: *callee });
            }
            Op::ConstructList { dst, class, parts } => {
                let regs: Vec<Reg> = parts.iter().map(Part::reg).collect();
                if dst == class && behind(*class, &regs) { return; }
                self.gather(0, std::slice::from_mut(class));
                self.gather_parts(1, parts, None);
                self.after.push(Op::Copy { dst: std::mem::replace(dst, *class), src: *class });
            }
            Op::NewList { dst, parts } => {
                let regs: Vec<Reg> = parts.iter().map(Part::reg).collect();
                if behind(*dst, &regs) { return; }
                // The place for the result, and before it the first operand of the call that makes the list.
                let at = self.window;
                self.gather_parts(1, parts, None);
                self.after.push(Op::Copy { dst: std::mem::replace(dst, at), src: at });
            }
            Op::InitializeList { ran, class, object, target, parts, .. } => {
                let regs: Vec<Reg> = [*class, *target].into_iter().chain(parts.iter().map(Part::reg)).collect();
                if behind(*object, &regs) && ran == class { return; }
                let at = self.window;
                let mut first = [*object, *class, *target];
                self.gather(0, &mut first);
                self.gather_parts(3, parts, None);
                self.after.push(Op::Copy { dst: std::mem::replace(object, at), src: at });
                self.after.push(Op::Copy { dst: std::mem::replace(ran, at + 1), src: at + 1 });
                [_, *class, *target] = first;
            }
            Op::Initialize { object, args, .. } if !behind(*object, args) => {
                let at = *object;
                self.gather(0, std::slice::from_mut(object));
                self.gather(1, args);
                self.after.push(Op::Copy { dst: at, src: *object });
            }
            Op::Call { callee, receiver, args, results } => {
                let placed = match results { Results::To { first, count } => first == callee || *count == 0, Results::Open => true };
                if placed && behind(*callee, &args.regs) && receiver.is_none_or(|r| r + 1 == *callee) { return; }
                if let Some(r) = receiver { self.gather(0, std::slice::from_mut(r)); }
                self.gather(1, std::slice::from_mut(callee));
                self.gather(2, &mut args.regs);
                if let Results::To { first, count } = results {
                    self.size = self.size.max(1 + *count);
                    self.after.extend((0..*count).map(|n| Op::Copy { dst: *first + n, src: *callee + n }));
                    *first = *callee;
                }
            }
            _ => {}
        }
    }
}

/// Whether the operands of the operation are where [`function`] would put them for the native runtime.
#[cfg(feature = "aot-dynamic-lowering")]
pub(super) fn placed(op: &Op) -> bool {
    let mut fit = Fit { native: true, window: 0, size: 0, before: vec![], after: vec![] };
    fit.op(&mut op.clone());
    fit.before.is_empty() && fit.after.is_empty()
}

pub(super) fn function(f: &mut Function, native: bool) {
    let mut fit = Fit { native, window: f.regs, size: 0, before: vec![], after: vec![] };
    let mut places = Vec::with_capacity(f.code.len() + 1);
    let mut code = Vec::with_capacity(f.code.len());
    for Inst { mut op, at, rules } in std::mem::take(&mut f.code) {
        places.push(code.len());
        fit.op(&mut op);
        code.extend(fit.before.drain(..).chain([op]).chain(fit.after.drain(..)).map(|op| Inst { op, at, rules }));
    }
    places.push(code.len());
    f.regs += fit.size;
    f.code = code;
    moved(f, &places);
}

/// Adjust every reference to a place in the code, given where each old instruction and the end are.
pub(crate) fn moved(f: &mut Function, places: &[usize]) {
    for i in &mut f.code { if let Some(to) = i.op.target_mut() { *to = places[*to]; } }
    if let Some(h) = &mut f.frame_handler { h.at = places[h.at]; }
    for l in &mut f.locals { (l.from, l.to) = (places[l.from], places[l.to]); }
    for e in &mut f.expects { e.at = places[e.at]; }
}

