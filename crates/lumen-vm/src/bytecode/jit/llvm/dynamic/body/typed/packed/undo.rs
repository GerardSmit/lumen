//! Before changing a byte of a packed view in a speculative leaf,
//! save the exact payload in the private LLVM frame. The only possible
//! observers until return are this leaf's own reads. On a miss, unwind
//! in reverse order, including repeated addresses and overlapping views.
use super::{BinaryOp, Block, FunctionBuilder, IntCC, MemFlags, MemKind, Type, Value};
use lumen_codegen::Variable;

const STRIDE: i64 = 24;
const WIDTHS: [MemKind; 4] = [MemKind::I64U8, MemKind::I64U16, MemKind::I64U32, MemKind::I64];

#[derive(Clone, Copy)]
pub(in super::super::super::super) struct Undo {
    frame: Value,
    used: Variable,
}

impl Undo {
    // Limit native stack use and bail before the next unrecorded store.
    pub(in super::super::super::super) const BYTES: u32 = 128 * STRIDE as u32;

    pub(in super::super::super::super) fn new(b: &mut FunctionBuilder<'_>, frame: Value) -> Self {
        let used = b.declare_var(Type::I64);
        let zero = b.iconst(Type::I64, 0);
        b.def_var(used, zero);
        Self { frame, used }
    }

    pub(super) fn record(self, b: &mut FunctionBuilder<'_>, at: Value, mem: MemKind, bail: Block) {
        let i = b.use_var(self.used);
        let cap = b.iconst(Type::I64, i64::from(Self::BYTES));
        b.guard_in_bounds(i, cap, bail);
        let entry = b.binary(BinaryOp::Iadd, self.frame, i);
        // Keep the original bits, including signaling NaNs and signed zero.
        let raw = WIDTHS[mem.bytes().trailing_zeros() as usize];
        let old = b.load_with(raw, at, 0, MemFlags::DEFAULT.loose());
        let bytes = b.iconst(Type::I64, i64::from(mem.bytes()));
        b.store(MemKind::I64, entry, at, 0);
        b.store(MemKind::I64, entry, old, 8);
        b.store(MemKind::I64, entry, bytes, 16);
        let stride = b.iconst(Type::I64, STRIDE);
        let next = b.binary(BinaryOp::Iadd, i, stride);
        b.def_var(self.used, next);
    }

    pub(in super::super::super::super) fn restore(self, b: &mut FunctionBuilder<'_>) {
        let head = b.create_block();
        let done = b.create_block();
        let end = b.append_block_param(head, Type::I64);
        let used = b.use_var(self.used);
        b.jump(head, &[used]);
        b.switch_to_block(head);
        let zero = b.iconst(Type::I64, 0);
        let more = b.icmp(IntCC::Ne, end, zero);
        b.guard(more, done);
        let stride = b.iconst(Type::I64, STRIDE);
        let i = b.binary(BinaryOp::Isub, end, stride);
        let entry = b.binary(BinaryOp::Iadd, self.frame, i);
        let at = b.load(MemKind::I64, entry, 0);
        let bits = b.load(MemKind::I64, entry, 8);
        let bytes = b.load(MemKind::I64, entry, 16);
        for mem in WIDTHS {
            if mem != MemKind::I64 {
                let other = b.create_block();
                let width = b.iconst(Type::I64, i64::from(mem.bytes()));
                let same = b.icmp(IntCC::Eq, bytes, width);
                b.guard(same, other);
                b.store_with(mem, at, bits, 0, MemFlags::DEFAULT.loose());
                b.jump(head, &[i]);
                b.switch_to_block(other);
            } else {
                b.store_with(mem, at, bits, 0, MemFlags::DEFAULT.loose());
                b.jump(head, &[i]);
            }
        }
        b.switch_to_block(done);
    }
}
