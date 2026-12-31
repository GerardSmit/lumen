//! Tells the backend which region a body reads or writes: its own registers, the records of the context
//! ([`abi::CallStack`] and what it leads to), the contents of the buffers of typed views, or everything else, which is
//! objects and their descriptions. No access through the pointer to one region reaches another one, so a store to an
//! object leaves registers and records as they were read, and a store in a buffer leaves its view and its length, too.
use crate::aot_abi::dynamic as abi;
use lumen_codegen::{AliasClass, BinaryOp as Bin, Function, FunctionBuilder, InstData, MemFlags, MemKind, Type, Value};
use std::mem::offset_of;

/// The class of the load that gives the address of the contents of a buffer. All such addresses come from one of these:
/// what is loaded from anywhere else is no address there.
pub(super) const BUFFER_ADDRESS: AliasClass = AliasClass(25);

/// Read a bounded field after establishing the layout of its owner. The
/// bound alone never permits moving the load ahead of that guard.
pub(super) fn load_length(b: &mut FunctionBuilder<'_>, kind: MemKind, base: Value, offset: i32) -> Value {
    b.load_with(kind, base, offset, MemFlags::DEFAULT.length())
}

// Flat buffers and concatenations are limited by CAP_MASK and a substring
// is no longer than its root. The capacity word itself also contains flags.
const _: () = assert!(crate::string::CAP_MASK <= i32::MAX as u32);

#[cfg(test)]
pub(super) fn length_loads(f: &Function) -> Vec<(MemKind, i32)> {
    f.layout.iter().flat_map(|b| &f.blocks[b.index()].insts).filter_map(|&i| {
        let flags = f.mem_flags(i);
        if flags.holds != lumen_codegen::Holds::Length { return None; }
        assert!(!flags.notrap && !flags.is_stable());
        let InstData::Load { kind, offset, .. } = *f.inst(i) else { panic!("length on a non-load") };
        Some((kind, offset))
    }).collect()
}

/// What a value can be the address of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Root {
    /// Not reached yet.
    Unseen,
    /// A number.
    Number,
    Registers,
    Context,
    Stack,
    Record,
    /// Loaded from anywhere but the context: the address of an object or its parts, or a number.
    Loaded,
    /// The contents of a buffer.
    Bytes,
    /// Either of the last two, as the elements of a container of any kind.
    Heap,
    Unknown,
}

impl Root {
    fn join(self, other: Root) -> Root {
        match (self, other) {
            (a, b) if a == b => a,
            (Root::Unseen, x) | (x, Root::Unseen) => x,
            (Root::Number, x @ (Root::Loaded | Root::Bytes | Root::Heap)) | (x @ (Root::Loaded | Root::Bytes | Root::Heap), Root::Number) => x,
            (Root::Loaded | Root::Bytes | Root::Heap, Root::Loaded | Root::Bytes | Root::Heap) => Root::Heap,
            _ => Root::Unknown,
        }
    }

    fn plus(self, other: Root) -> Root {
        match (self, other) {
            (Root::Unseen, _) | (_, Root::Unseen) => Root::Unseen,
            (x, Root::Number) | (Root::Number, x) => x,
            (Root::Loaded, Root::Loaded) => Root::Loaded,
            // One of them is an address, so what was loaded is the number.
            (x @ (Root::Bytes | Root::Heap), Root::Loaded) | (Root::Loaded, x @ (Root::Bytes | Root::Heap)) => x,
            _ => Root::Unknown,
        }
    }

    /// The result of arithmetic that makes no address of one. `bits` keep a part of the operands.
    fn mixed(self, other: Root, bits: bool) -> Root {
        match (self, other) {
            (Root::Unseen, _) | (_, Root::Unseen) => Root::Unseen,
            (Root::Number, Root::Number) => Root::Number,
            (Root::Number | Root::Loaded, Root::Number | Root::Loaded) => if bits { Root::Loaded } else { Root::Number },
            _ => Root::Unknown,
        }
    }

    fn at(self, kind: MemKind, offset: i32) -> Root {
        if kind.bytes() < 8 || kind.ty() != Type::I64 { return Root::Number; }
        match self {
            Root::Unseen => Root::Unseen,
            Root::Context if offset == 0 => Root::Stack,
            Root::Stack => {
                let field = |f: usize| offset == f as i32;
                if [offset_of!(abi::CallStack, cells), offset_of!(abi::CallStack, top), offset_of!(abi::CallStack, end)].into_iter().any(field) {
                    // Addresses of registers.
                    Root::Unknown
                } else if [
                    offset_of!(abi::CallStack, depth), offset_of!(abi::CallStack, room), offset_of!(abi::CallStack, limit),
                    offset_of!(abi::CallStack, site_count), offset_of!(abi::CallStack, method_count),
                    offset_of!(abi::CallStack, global_count), offset_of!(abi::CallStack, marked), offset_of!(abi::CallStack, rules),
                ].into_iter().any(field) {
                    Root::Number
                } else {
                    // Statics are no registers of the body either.
                    Root::Record
                }
            }
            Root::Registers | Root::Record | Root::Loaded | Root::Heap => Root::Loaded,
            // Nothing there is an address.
            Root::Bytes => Root::Number,
            Root::Context | Root::Number | Root::Unknown => Root::Unknown,
        }
    }

    fn class(self) -> Option<AliasClass> {
        match self {
            Root::Registers => Some(AliasClass::FRAME),
            Root::Context | Root::Stack | Root::Record => Some(AliasClass::OTHER),
            Root::Loaded => Some(AliasClass::OBJECTS),
            Root::Bytes => Some(AliasClass::BYTES),
            Root::Heap => Some(AliasClass::HEAP),
            Root::Unseen | Root::Number | Root::Unknown => None,
        }
    }
}

/// Classify the loads and stores of a body whose first parameters are the context and its registers.
pub(super) fn classify(f: &mut Function) {
    let mut roots = vec![Root::Unseen; f.values.len()];
    let Some(&entry) = f.layout.first() else { return };
    for (n, &v) in f.blocks[entry.index()].params.iter().enumerate() {
        roots[v.index()] = match n { 0 => Root::Context, 1 => Root::Registers, _ => Root::Number };
    }
    loop {
        let mut changed = false;
        let mut set = |roots: &mut Vec<Root>, v: Value, root: Root| {
            let old = roots[v.index()];
            let new = old.join(root);
            if new != old { roots[v.index()] = new; changed = true; }
        };
        for b in &f.layout {
            for &i in &f.blocks[b.index()].insts {
                let inst = f.inst(i);
                let of = |v: Value| roots[f.resolve(v).index()];
                let root = match inst {
                    InstData::Load { .. } if f.mem_flags(i).class == BUFFER_ADDRESS => Some(Root::Bytes),
                    InstData::Load { kind, addr, offset } => Some(of(*addr).at(*kind, *offset)),
                    InstData::Binary { op, args: [x, y] } => Some(match op {
                        Bin::Iadd | Bin::Isub => of(*x).plus(of(*y)),
                        Bin::Band | Bin::Bor | Bin::Bxor => of(*x).mixed(of(*y), true),
                        _ => of(*x).mixed(of(*y), false),
                    }),
                    InstData::Select { if_true, if_false, .. } => Some(of(*if_true).join(of(*if_false))),
                    InstData::Convert { arg, .. } => Some(of(*arg)),
                    InstData::Call { .. } | InstData::CallIndirect { .. } | InstData::SymbolAddr { .. } => Some(Root::Unknown),
                    _ => Some(Root::Number),
                };
                let calls = root == Some(Root::Unknown);
                let results: Vec<Value> = f.results(i).to_vec();
                for v in results {
                    let whole = f.value_type(v) == Type::I64;
                    set(&mut roots, v, if whole || !calls { root.unwrap_or(Root::Unknown) } else { Root::Number });
                }
                for call in inst.successors().iter() {
                    let args: Vec<Root> = call.args.iter().map(|&v| roots[f.resolve(v).index()]).collect();
                    for (&p, root) in f.blocks[call.block.index()].params.iter().zip(args) { set(&mut roots, p, root); }
                }
            }
        }
        if !changed { break; }
    }
    let accesses: Vec<_> = f.layout.iter().flat_map(|b| f.blocks[b.index()].insts.iter().copied()).filter_map(|i| {
        let (InstData::Load { addr, .. } | InstData::Store { addr, .. }) = f.inst(i) else { return None };
        let root = roots[f.resolve(*addr).index()];
        // The context has the same records as long as its program runs, and the statics and the word about the library
        // stay where they are.
        let fixed = match f.inst(i) {
            InstData::Load { offset, .. } => root == Root::Context && *offset == 0
                || root == Root::Stack && [offset_of!(abi::CallStack, statics), offset_of!(abi::CallStack, library)].contains(&(*offset as usize)),
            _ => false,
        };
        root.class().map(|class| (i, class, fixed))
    }).collect();
    for (i, class, fixed) in accesses {
        let mut flags = f.mem_flags(i);
        flags.readonly |= fixed;
        if fixed { f.set_mem_flags(i, flags); }
        if flags.class.is_known() && flags.class != BUFFER_ADDRESS { continue; }
        flags.class = class;
        f.set_mem_flags(i, flags);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_codegen::Signature;

    #[test]
    fn a_store_in_a_buffer_is_apart_from_its_view_and_from_objects() {
        let mut f = Function::new("body", Signature::new(vec![Type::I64; 2], vec![]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let base = b.block_params(entry)[1];
        let view = b.load(MemKind::I64, base, 8);
        let vector = b.load(MemKind::I64, view, 16);
        let data = b.load_with(MemKind::I64, vector, 0, MemFlags::new(BUFFER_ADDRESS));
        // The offset of a view was loaded, too.
        let offset = b.load(MemKind::I64, view, 24);
        let start = b.binary(Bin::Iadd, data, offset);
        let (words, done) = (b.create_block(), b.create_block());
        let any = b.append_block_param(done, Type::I64);
        let some = b.icmp(lumen_codegen::IntCC::Ne, offset, view);
        b.brif(some, words, &[], done, &[start]);
        b.switch_to_block(words);
        b.store(MemKind::I64, start, offset, 0);
        b.jump(done, &[vector]);
        b.switch_to_block(done);
        b.load(MemKind::I64, any, 8);
        b.ret(&[]);
        b.finish();
        classify(&mut f);
        let mut found: Vec<AliasClass> = Vec::new();
        for block in f.layout.iter() {
            for &i in &f.blocks[block.index()].insts {
                if matches!(f.inst(i), InstData::Load { .. } | InstData::Store { .. }) { found.push(f.mem_flags(i).class); }
            }
        }
        use AliasClass as A;
        assert_eq!(found, [A::FRAME, A::OBJECTS, A::OBJECTS, A::OBJECTS, A::BYTES, A::HEAP]);
        assert!(!A::BYTES.may_alias(A::OBJECTS) && A::HEAP.may_alias(A::BYTES) && A::HEAP.may_alias(A::OBJECTS));
    }
}
