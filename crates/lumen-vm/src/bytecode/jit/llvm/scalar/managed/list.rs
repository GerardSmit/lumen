//! Prefix growth for closed lists. Reserve the full capacity once with
//! Dense, then restrict the shared index proof to initialized slots. Each
//! allocation has a distinct tag, so aliases observe the same length.
use super::*;

#[derive(Clone, Copy, Debug)]
pub enum ListOp {
    Begin { base: usize },
    Check { base: usize },
    /// A statically consumed method literal. Its hosted implementation
    /// and address are both unavailable to subsequent code.
    Target { dst: usize, receiver: Option<usize> },
    Push { base: usize, src: usize },
    Count { dst: usize, base: usize },
    #[cfg(feature = "aot-sum-lowering")]
    Sum { dst: usize, base: usize, average: bool },
}

impl From<ListOp> for ManagedOp {
    fn from(op: ListOp) -> Self { Self::List(op) }
}

impl ListOp {
    pub(super) fn effects(self, mut read: impl FnMut(usize), mut write: impl FnMut(usize)) {
        match self {
            Self::Begin { base } | Self::Check { base } => read(base),
            Self::Target { dst, receiver } => {
                if let Some(reg) = receiver { read(reg); }
                write(dst);
            }
            Self::Push { base, src } => { read(base); read(src); }
            Self::Count { dst, base } => { read(base); write(dst); }
            #[cfg(feature = "aot-sum-lowering")]
            Self::Sum { dst, base, .. } => { read(base); write(dst); }
        }
    }
}

impl Region<'_> {
    pub(super) fn list<L: Lang>(
        &mut self, b: &mut FunctionBuilder<'_>, regs: &mut Regs, op: ListOp,
    ) -> Result<(), String> {
        let list = |base| {
            let item = register(regs, base)?;
            let &limit = self.list_limits.get(&item.tag).ok_or("expected a fresh numeric list")?;
            Ok::<_, String>((item, self.layout(item)?.0, limit))
        };
        match op {
            ListOp::Begin { base } => {
                let item = register(regs, base)?;
                let (limit, policy, integer) = self.layout(item)?;
                if policy != aot_abi::ZERO_BASED || !integer || self.list_limits.insert(item.tag, limit).is_some() {
                    return Err("invalid closed list reservation".into());
                }
                self.dense[(item.tag - DENSE) as usize].0 = 0;
            }
            ListOp::Check { base } => { list(base)?; }
            ListOp::Target { dst, receiver } => {
                if let Some(base) = receiver { list(base)?; }
                regs[dst] = None;
            }
            ListOp::Push { base, src } => {
                let (item, len, limit) = list(base)?;
                if len >= limit { return Err("list insertion exceeds the reservation".into()); }
                let index = b.iconst(Type::I32, len as i64);
                let value = kernel::number::<L>(b, regs, src, Type::F64)?;
                self.write(b, item.v, index, value)?;
                self.dense[(item.tag - DENSE) as usize].0 += 1;
            }
            ListOp::Count { dst, base } => {
                let (_, len, _) = list(base)?;
                regs[dst] = Some(Arg { v: b.iconst(Type::I32, len as i64), tag: kernel::repr::<L>(Type::I32)?.0 });
            }
            #[cfg(feature = "aot-sum-lowering")]
            ListOp::Sum { dst, base, average } => {
                let (item, len, _) = list(base)?;
                if average && len == 0 { return Err("average of an empty list needs an exception".into()); }
                let count = b.iconst(Type::I32, len as i64);
                self.checked(b, Helper::ArraySum, &[self.ctx, item.v, count, self.scratch])?;
                let mut v = b.load(MemKind::F64, self.scratch, 0);
                if average {
                    let divisor = b.f64const(len as f64);
                    v = b.binary(lumen_codegen::BinaryOp::Fdiv, v, divisor);
                }
                regs[dst] = Some(Arg { v, tag: kernel::repr::<L>(Type::F64)?.0 });
            }
        }
        Ok(())
    }
}
