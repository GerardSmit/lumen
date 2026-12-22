//! Generate the target-neutral modules that the console tests link with C from
//! examples/console-gc: the ABI contract (contract.c), the movement kernel of the scenes
//! (console_gc.h), the caller of the bytecode packet (packet/driver.c), the SDK boundary
//! (interop/driver.c) and a trap with a source line (source_trap.py). Run once per compiler.
use lumen_codegen::{BinaryOp, FloatCC, Function, FunctionBuilder, MemKind, Signature, Type::*, UnaryOp};
use lumen_llvm::{Import, Module, Unwind};
use std::path::{Path, PathBuf};

fn main() -> Result<(), String> {
    let dir = PathBuf::from(std::env::args_os().nth(1).ok_or("expected output directory")?);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    save(&dir, "contract", contract()?)?;
    save(&dir, "move", movement()?)?;
    save(&dir, "update", update()?)?;
    save(&dir, "interop", interop()?)?;
    save(&dir, "trap", trap()?)
}

fn save(dir: &Path, stem: &str, m: Module) -> Result<(), String> {
    std::fs::write(dir.join(stem).with_extension("bc"), m.bitcode()?).map_err(|e| e.to_string())?;
    std::fs::write(dir.join(stem).with_extension("ll"), m.ir()?).map_err(|e| e.to_string())
}

fn module(name: &str) -> Result<Module, String> {
    let mut m = Module::new(name)?;
    m.freestanding_elf();
    Ok(m)
}

const PLAIN: Import = Import { pointers: &[], pointer_result: None, unwind: Unwind::Never };

/// `lumen_move(position, speed)`: advance and wrap around at 256.
fn movement() -> Result<Module, String> {
    let mut m = module("console-move")?;
    let mut f = Function::new("lumen_move", Signature::new(vec![F64, F64], vec![F64]));
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    let args = b.block_params(entry).to_vec();
    let next = b.binary(BinaryOp::Fadd, args[0], args[1]);
    let edge = b.f64const(256.0);
    let wrapped = b.binary(BinaryOp::Fsub, next, edge);
    let outside = b.fcmp(FloatCC::Ge, next, edge);
    let position = b.select(outside, wrapped, next);
    b.ret(&[position]);
    b.finish();
    m.define("lumen_move", &f)?;
    Ok(m)
}

/// `native_update(x)`: twice what the host's slot returns for `x + 1`.
fn update() -> Result<Module, String> {
    let mut m = module("console-update")?;
    let sig = Signature::new(vec![F64], vec![F64]);
    m.import(1, "host_update_slot", sig.clone(), PLAIN)?;
    let mut f = Function::new("native_update", sig.clone());
    let slot = f.import_function(sig, 1);
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    let one = b.f64const(1.0);
    let next = b.binary(BinaryOp::Fadd, b.block_params(entry)[0], one);
    let value = b.call_fn(slot, &[next])[0];
    let doubled = b.binary(BinaryOp::Fadd, value, value);
    b.ret(&[doubled]);
    b.finish();
    m.define("native_update", &f)?;
    Ok(m)
}

/// Forward a pair of numbers and a borrowed byte range to the host.
fn interop() -> Result<Module, String> {
    let mut m = module("console-interop")?;
    let sum = Signature::new(vec![F64, F64], vec![F64]);
    let bytes = Signature::new(vec![I64, I32], vec![I32]);
    m.import(1, "host_sum", sum.clone(), PLAIN)?;
    m.import(2, "host_bytes", bytes.clone(), Import { pointers: &[(0, 1)], ..PLAIN })?;
    for (name, host, sig) in [("call_sum", 1, sum), ("call_bytes", 2, bytes)] {
        let mut f = Function::new(name, sig.clone());
        let pointers: &[(usize, u32)] = if host == 2 { &[(0, 1)] } else { &[] };
        let target = f.import_function(sig, host);
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let args = b.block_params(entry).to_vec();
        let result = b.call_fn(target, &args);
        b.ret(&result);
        b.finish();
        m.define_aligned(name, &f, pointers, 0)?;
    }
    Ok(m)
}

/// `checked_sum(x, y)`: the sum, or a trap on line 7 of `trap.script` when it exceeds 32.
fn trap() -> Result<Module, String> {
    let mut m = module("console-trap")?;
    m.line_tables("trap.script")?;
    let mut f = Function::new("checked_sum", Signature::new(vec![F64, F64], vec![F64]));
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    let args = b.block_params(entry).to_vec();
    b.set_source(5, 1);
    let sum = b.binary(BinaryOp::Fadd, args[0], args[1]);
    let bound = b.f64const(32.0);
    let within = b.fcmp(FloatCC::Le, sum, bound);
    let (done, outside) = (b.create_block(), b.create_block());
    b.brif(within, done, &[], outside, &[]);
    b.seal_block(done);
    b.seal_block(outside);
    b.switch_to_block(outside);
    b.set_source(7, 5);
    b.trap(0x4c000201);
    b.switch_to_block(done);
    b.set_source(9, 1);
    b.ret(&[sum]);
    b.finish();
    m.define("checked_sum", &f)?;
    Ok(m)
}

fn contract() -> Result<Module, String> {
    let mut m = module("console-contract")?;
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
    Ok(m)
}
