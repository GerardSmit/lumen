//! Generate the target-neutral half of the freestanding ABI test. The C
//! counterpart is examples/console-gc/contract.c. Run once per compiler.
use lumen_codegen::{
    llvm::{Import, Module, Unwind},
    BinaryOp, Function, FunctionBuilder, MemKind, Signature, Type::*, UnaryOp,
};
use std::path::PathBuf;

fn main() -> Result<(), String> {
    let dir = PathBuf::from(std::env::args_os().nth(1).ok_or("expected output directory")?);
    let mut m = Module::new("console-contract")?;
    m.freestanding_elf();
    m.import_data(0, "test_context", 4)?;
    let forward = Signature::new(vec![I64], vec![I64]);
    let read = Signature::new(vec![I64, I64, I32, I64], vec![I32]);
    m.import(1, "test_forward", forward.clone(), Import {
        pointers: &[(0, 1)],
        pointer_result: Some(1),
        unwind: Unwind::Never,
    })?;
    m.import(2, "test_array_get_f64", read.clone(), Import {
        pointers: &[(0, 4), (1, 1), (3, 4)],
        pointer_result: None,
        unwind: Unwind::Never,
    })?;
    let mut f = Function::new("test_read", Signature::new(vec![I64, I32, I64], vec![I32]));
    let identity = f.import_function(forward, 1);
    let get = f.import_function(read, 2);
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    let args = b.block_params(entry).to_vec();
    let handle = b.call_fn(identity, &[args[0]])[0];
    let ctx = b.symbol_addr(0);
    let status = b.call_fn(get, &[ctx, handle, args[1], args[2]]);
    b.ret(&status);
    b.finish();
    m.define_aligned("test_read", &f, &[(0, 1), (2, 4)], 0)?;

    let mut f = Function::new("test_fields", Signature::new(vec![I64], vec![]));
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    let p = b.block_params(entry)[0];
    let x = b.load(MemKind::F64, p, 4);
    let y = b.load(MemKind::F64, p, 12);
    let z = b.binary(BinaryOp::Fadd, x, y);
    b.store(MemKind::F64, p, z, 4);
    b.ret(&[]);
    b.finish();
    m.define_aligned("test_fields", &f, &[(0, 8)], 0)?;

    for (name, op) in [
        ("test_sqrt", UnaryOp::Sqrt),
        ("test_floor", UnaryOp::Floor),
        ("test_even", UnaryOp::Nearest),
    ] {
        let mut f = Function::new(name, Signature::new(vec![F64], vec![F64]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let x = b.unary(op, b.block_params(entry)[0]);
        b.ret(&[x]);
        b.finish();
        m.define(name, &f)?;
    }
    for (id, name, arity) in [(3, "fmod", 2), (4, "pow", 2), (5, "sin", 1), (6, "cos", 1)] {
        let sig = Signature::new(vec![F64; arity], vec![F64]);
        m.import(id, name, sig.clone(), Import { unwind: Unwind::Never, ..Default::default() })?;
        let mut f = Function::new(name, sig.clone());
        let target = f.import_function(sig, id);
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let args = b.block_params(entry).to_vec();
        let r = b.call_fn(target, &args);
        b.ret(&r);
        b.finish();
        m.define(&format!("test_{name}"), &f)?;
    }
    let mut f = Function::new("test_trap", Signature::new(vec![], vec![]));
    let mut b = FunctionBuilder::new(&mut f);
    b.create_entry_block();
    b.trap(0x4c00010f);
    b.finish();
    m.define("test_trap", &f)?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    std::fs::write(dir.join("cases.bc"), m.bitcode()?).map_err(|e| e.to_string())?;
    std::fs::write(dir.join("cases.ll"), m.ir()?).map_err(|e| e.to_string())
}
