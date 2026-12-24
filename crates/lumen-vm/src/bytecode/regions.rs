//! The handlers active at each instruction. A throw looks up the one that catches it by where it was
//! raised, so that entering a guarded region and leaving it takes no time.
use super::proto::{ext_target, falls_through};
use super::{Lang, Op, Proto};

const NONE: u32 = u32::MAX;

/// A handler, as active at some instruction.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Region {
    /// Where a throw continues.
    pub catch: u32,
    /// The register that takes the exception.
    pub reg: u8,
    /// The handler around it, of `Regions::all`.
    outer: u32,
}

/// The handlers of one prototype.
pub struct Regions {
    /// The innermost handler (of `all`) from a pc on, by pc.
    starts: Box<[(u32, u32)]>,
    all: Box<[Region]>,
}

impl Regions {
    /// `None` when ways with different handlers lead to one instruction.
    pub(super) fn of<L: Lang>(p: &Proto<L>) -> Option<Regions> {
        const UNSEEN: u32 = NONE - 1;
        if !p.insns().any(|(_, i)| i.op() == Some(Op::PushHandler)) {
            return Some(Regions { starts: Box::default(), all: Box::default() });
        }
        let mut all: Vec<Region> = Vec::new();
        let mut before = vec![UNSEEN; p.code.len()];
        let mut work = vec![(0, NONE)];
        while let Some((pc, top)) = work.pop() {
            match *before.get(pc)? {
                UNSEEN => before[pc] = top,
                same if same == top => continue,
                _ => return None,
            }
            let i = p.insn(pc)?;
            let mut target = if i.is_ext() { ext_target::<L>(&i) } else { i.target(pc) };
            let after = match i.op() {
                Some(Op::PushHandler) => {
                    let catch = target.take()?;
                    work.push((catch, top));
                    let r = Region { catch: catch as u32, reg: i.a() as u8, outer: top };
                    all.iter().rposition(|x| *x == r).unwrap_or_else(|| {
                        all.push(r);
                        all.len() - 1
                    }) as u32
                }
                Some(Op::PopHandler) if top != NONE => all[top as usize].outer,
                _ => top,
            };
            if falls_through(&i) {
                work.push((pc + i.len as usize, after));
            }
            work.extend(target.map(|t| (t, after)));
        }
        let mut starts: Vec<(u32, u32)> = Vec::new();
        for (pc, &top) in before.iter().enumerate().filter(|(_, &top)| top != UNSEEN) {
            if starts.last().map_or(NONE, |&(_, last)| last) != top {
                starts.push((pc as u32, top));
            }
        }
        Some(Regions { starts: starts.into(), all: all.into() })
    }

    /// The handlers active at the instruction at `pc` (or that `pc` is in), innermost first.
    pub fn at(&self, pc: usize) -> impl Iterator<Item = &Region> {
        let k = self.starts.partition_point(|&(from, _)| from as usize <= pc);
        let top = k.checked_sub(1).and_then(|k| self.all.get(self.starts[k].1 as usize));
        std::iter::successors(top, |r| self.all.get(r.outer as usize))
    }
}
