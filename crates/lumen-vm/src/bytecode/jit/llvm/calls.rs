//! Specialize statically resolved numeric calls inside a normal VM body.
//! The caller keeps its VM frame, loop polls and rollback paths. Only closed,
//! bounded, callback-free callees may bypass managed dispatch.
use super::{scalar, Kernel, KernelType};
use crate::bytecode::{Lang, Op, Proto};
use lumen_codegen::{Function, Signature};
use std::collections::BTreeMap;

pub(in crate::bytecode::jit) const FIRST: u32 = 0x8000_0000;

pub(super) struct Local {
    pub body: Function,
    pub frame: u32,
    pub pointers: Vec<usize>,
    pub values: Vec<(usize, usize)>,
    pub no_inline: bool,
}

#[derive(Clone)]
pub(in crate::bytecode::jit) struct Site {
    pub constant: u32,
    pub id: u32,
    pub sig: Signature,
    pub params: Vec<KernelType>,
    pub result: Option<KernelType>,
    pub tag: u8,
    pub extent: u32,
    pub budget: u32,
}

/// Optional private functions for one VM prototype. Only the LLVM backend
/// requests these, so ordinary bytecode, images and JIT metadata stay small.
#[derive(Default)]
pub struct KernelCalls {
    pub(in crate::bytecode::jit) sites: BTreeMap<usize, Site>,
    pub(super) locals: Vec<Local>,
}

impl KernelCalls {
    /// Add a proven callee to the VM's fast path, or reuse its prior lowering.
    /// Always match the actual live callee against the named constant at entry.
    ///
    /// # Safety
    /// The caller guarantees that the constant identifies the supplied method,
    /// that this call can be replaced without observable frame effects, and
    /// that non-null values tagged `tag` address the declared numeric storage.
    /// The language must implement the identity and return-buffer hooks.
    pub unsafe fn add<L: Lang>(
        &mut self,
        lang: &L,
        caller: &Proto<L>,
        pc: usize,
        constant: usize,
        tag: u8,
        graph: &[Kernel<L>],
    ) -> Result<(), String> {
        let root = graph.last().ok_or("missing numeric target")?;
        let i = caller.insn(pc).ok_or("invalid call site")?;
        if i.op() != Some(Op::Call) || i.b() != root.params.len() + 1
            || i.c() != usize::from(root.result.is_some()) + 1
            || constant >= caller.consts.len() || tag >= 64
            || L::FRAME_HOOKS || L::CALL_RECEIVER || L::JIT_FRAME_VISIBLE
            || self.sites.len() >= 64
        {
            return Err("unsupported numeric call window".into());
        }
        let constant = u32::try_from(constant).map_err(|_| "invalid callee constant")?;
        if let Some(site) = self.sites.values().find(|s| s.constant == constant).cloned() {
            self.sites.insert(pc, site);
            return Ok(());
        }
        if graph.len() > 16 || self.locals.len() + graph.len() > 128 {
            return Err("too many direct callees for one hosted function".into());
        }

        // Without any backward edges, a call site runs at most once. Charge
        // the worst-case nested cost before executing any managed stores.
        let mut budget = 0u32;
        let mut visits = vec![0u32; graph.len()];
        visits[graph.len() - 1] = 1;
        for (index, item) in graph.iter().enumerate().rev() {
            let p = &item.proto;
            if p.bind || p.vararg || p.nupvals != 0 || p.debug.locked() || p.code.len() > 512
                || p.insns().any(|(pc, i)| i.target(pc).is_some_and(|dest| dest <= pc))
            {
                return Err("callee requires a managed frame or loop poll".into());
            }
            budget = budget.saturating_add(visits[index]);
            if budget > 32 {
                return Err("too many nested calls before the next poll".into());
            }
            let mut calls = 0u32;
            for (_, i) in p.insns() {
                if i.op() == Some(Op::Call) {
                    calls += 1;
                }
            }
            if calls > 0 {
                for op in item.ops.values() {
                    if let super::KernelOp::Target(target) = *op {
                        if target >= index {
                            return Err("unresolved nested callee".into());
                        }
                        // A single loaded function can be used more than once.
                        visits[target] = visits[target].saturating_add(visits[index].saturating_mul(calls));
                    }
                }
            }
        }

        let mut members = Vec::new();
        let base = FIRST + self.locals.len() as u32;
        let mut total = 0;
        for (index, item) in graph.iter().enumerate() {
            let abi = item.abi(false)?;
            let (mut f, frame) = scalar::kernel::lower(lang, item, &graph[..index], &abi.sig, false)?;
            total += frame;
            if total > 8192 {
                return Err("numeric callees need more than 8 KiB of stack".into());
            }
            for ext in &mut f.funcs {
                if ext.id as usize >= index {
                    return Err("invalid closed call graph".into());
                }
                ext.id += base;
            }
            members.push(Local {
                body: f,
                frame,
                pointers: abi.pointers.into_keys().collect(),
                values: abi.values,
                no_inline: item.no_inline,
            });
        }
        let site = Site {
            constant,
            id: base + graph.len() as u32 - 1,
            sig: root.abi(false)?.sig,
            params: root.params.clone(),
            result: root.result.clone(),
            tag,
            extent: u32::from(root.proto.max_stack),
            budget,
        };
        self.locals.extend(members);
        self.sites.insert(pc, site);
        Ok(())
    }

    /// The count describes generated call sites, not dynamic executions.
    pub fn len(&self) -> usize {
        self.sites.len()
    }

    pub fn is_empty(&self) -> bool {
        self.sites.is_empty()
    }
}
