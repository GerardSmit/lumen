//! Code of one method as a list of step groups with symbolic branch targets.
use crate::runtime::Runtime;
use crate::translate::CilProto;
use crate::types::MethodId;
use lumen_vm::bytecode::jit::llvm::dynamic::Step;
use lumen_vm::bytecode::{Builder, Op, Proto};

pub(super) type Label = usize;

pub(super) enum Item {
    Steps(Vec<Step>),
    Push(usize, Label),
    Pop,
}

#[derive(Default)]
pub(super) struct Code {
    items: Vec<Item>,
    labels: Vec<Option<usize>>,
}

impl Code {
    pub fn label(&mut self) -> Label {
        self.labels.push(None);
        self.labels.len() - 1
    }

    pub fn bind(&mut self, l: Label) {
        self.labels[l] = Some(self.items.len());
    }

    pub fn emit(&mut self, steps: Vec<Step>) {
        if !steps.is_empty() {
            self.items.push(Item::Steps(steps));
        }
    }

    pub fn push_handler(&mut self, reg: usize, target: Label) {
        self.items.push(Item::Push(reg, target));
    }

    pub fn pop_handler(&mut self) {
        self.items.push(Item::Pop);
    }

    /// The prototype and its step lists, indexed by the auxiliary word.
    pub fn finish(
        mut self, name: &str, nparams: usize, registers: usize, method: MethodId,
    ) -> Result<(Proto<Runtime>, Vec<Vec<Step>>), String> {
        let nparams = u8::try_from(nparams).map_err(|_| format!("{name}: more than 255 parameters"))?;
        let mut pcs = Vec::with_capacity(self.items.len() + 1);
        let mut pc = 0;
        for item in &self.items {
            pcs.push(pc);
            pc += if matches!(item, Item::Steps(_)) { 2 } else { 1 };
        }
        pcs.push(pc);
        let target = |l: Label, labels: &[Option<usize>]| -> Result<usize, String> {
            labels[l].map(|i| pcs[i]).ok_or_else(|| format!("{name}: unbound label"))
        };
        let mut b = Builder::<Runtime>::new(name, nparams, false);
        let mut lists = Vec::new();
        let labels = std::mem::take(&mut self.labels);
        for (i, item) in self.items.into_iter().enumerate() {
            match item {
                Item::Steps(mut steps) => {
                    for s in &mut steps {
                        match s {
                            Step::Branch { target: t, .. } | Step::BranchNil { target: t, .. } | Step::Jump { target: t } => {
                                *t = target(*t, &labels)?;
                            }
                            _ => {}
                        }
                    }
                    b.ext(crate::extops::DYNAMIC, 0, 0, 0);
                    b.aux(lists.len() as u32);
                    lists.push(steps);
                }
                Item::Push(reg, l) => {
                    let at = pcs[i];
                    let delta = target(l, &labels)? as i64 - (at as i64 + 1);
                    let delta = i16::try_from(delta).map_err(|_| format!("{name}: handler too far"))?;
                    let reg = u8::try_from(reg).map_err(|_| format!("{name}: frame too large for handlers"))?;
                    b.ad(Op::PushHandler, reg, delta);
                }
                Item::Pop => {
                    b.abc(Op::PopHandler, 0, 0, 0);
                }
            }
        }
        b.abc(Op::Return, 0, 1, 0);
        b.reserve_wide(registers + 1);
        let p = b
            .finish(CilProto { method, lookups: Vec::new(), eh: Default::default() })
            .map_err(|e| format!("{name}: {e}"))?;
        Ok((p, lists))
    }
}
