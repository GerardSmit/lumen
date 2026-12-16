//! Compare optimization cost and x64 code size on fixed inputs. Run an optimized build:
//! cargo run --profile fast -p lumen-codegen --example optbench
//! Add `-- --stress` for switch fan-out and block parameter scaling instead.
use lumen_codegen::{
    opt, verify, x64, BinaryOp::*, Function, FunctionBuilder, IntCC, MemKind, Signature, Type::*,
};
use std::hint::black_box;
use std::time::{Duration, Instant};

fn arithmetic(n: usize) -> Function {
    let mut f = Function::new(
        format!("arithmetic-{n}"),
        Signature::new(vec![I32], vec![I32]),
    );
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    let mut x = b.block_params(entry)[0];
    let mask = b.iconst(I32, 255);
    let eight = b.iconst(I32, 8);
    for i in 0..n {
        let c = b.iconst(I32, i as i64);
        let y = b.binary(Iadd, x, c);
        let z = b.binary(Iadd, c, x);
        let a = b.binary(Band, y, mask);
        let a = b.binary(Band, a, mask);
        let d = b.binary(Udiv, z, eight);
        x = b.binary(Bxor, a, d);
    }
    b.ret(&[x]);
    b.finish();
    f
}

fn guards(n: usize) -> Function {
    let mut f = Function::new(format!("guards-{n}"), Signature::new(vec![I64], vec![I32]));
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    let p = b.block_params(entry)[0];
    let fail = b.create_block();
    let mut sum = b.iconst(I32, 0);
    for i in 0..n {
        let x = b.load(MemKind::I32, p, 4 * i as i32);
        for bound in [100, 256] {
            let limit = b.iconst(I32, bound);
            let ok = b.icmp(IntCC::Ult, x, limit);
            let next = b.create_block();
            b.brif(ok, next, &[], fail, &[]);
            b.switch_to_block(next);
        }
        sum = b.binary(Iadd, sum, x);
    }
    b.ret(&[sum]);
    b.switch_to_block(fail);
    b.mark_cold();
    let err = b.iconst(I32, -1);
    b.ret(&[err]);
    b.finish();
    f
}

fn counted(constant: bool) -> Function {
    let mut f = Function::new(
        if constant { "unroll" } else { "counted" },
        Signature::new(vec![I32], vec![I32]),
    );
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    let x = b.block_params(entry)[0];
    let end = if constant { b.iconst(I32, 6) } else { x };
    let zero = b.iconst(I32, 0);
    let one = b.iconst(I32, 1);
    let scale = b.iconst(I32, 13);
    let header = b.create_block();
    let body = b.create_block();
    let work = b.create_block();
    let exit = b.create_block();
    let i = b.append_block_param(header, I32);
    let sum = b.append_block_param(header, I32);
    b.jump(header, &[zero, x]);
    b.switch_to_block(header);
    let more = b.icmp(IntCC::Slt, i, end);
    b.brif(more, body, &[], exit, &[]);
    b.switch_to_block(body);
    if constant {
        b.jump(work, &[]);
    } else {
        let valid = b.icmp(IntCC::Ult, i, end);
        b.brif(valid, work, &[], exit, &[]);
    }
    b.switch_to_block(work);
    let term = b.binary(Imul, i, scale);
    let total = b.binary(Iadd, sum, term);
    let next = b.binary(Iadd, i, one);
    b.jump(header, &[next, total]);
    b.switch_to_block(exit);
    b.ret(&[sum]);
    b.finish();
    f
}

fn snapshot() -> Function {
    let mut f = Function::new("copy-128", Signature::new(vec![I64, I64], vec![]));
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    let dst = b.block_params(entry)[0];
    let src = b.block_params(entry)[1];
    b.copy_words(dst, 0, Some((src, 0)), 128);
    b.ret(&[]);
    b.finish();
    f
}

fn dispatch(n: usize) -> Function {
    let mut f = Function::new("dispatch", Signature::new(vec![I32], vec![I32]));
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    let index = b.block_params(entry)[0];
    let arms: Vec<_> = (0..n).map(|_| (b.create_block(), vec![])).collect();
    b.br_table(index, &arms, (arms[0].0, &[]));
    for (i, (block, _)) in arms.into_iter().enumerate() {
        b.switch_to_block(block);
        let value = b.iconst(I32, i as i64);
        b.ret(&[value]);
    }
    b.finish();
    f
}

fn chain(n: usize) -> Function {
    let mut f = Function::new("chain", Signature::new(vec![I32], vec![I32]));
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    let x = b.block_params(entry)[0];
    let mut v = x;
    for _ in 0..n {
        let block = b.create_block();
        let param = b.append_block_param(block, I32);
        b.jump(block, &[v]);
        b.switch_to_block(block);
        // Keep a use of every link, including the ones far from the original definition.
        b.icmp(IntCC::Ult, param, x);
        v = param;
    }
    b.ret(&[v]);
    b.finish();
    f
}

fn median(times: &mut [Duration], batch: usize) -> f64 {
    times.sort_unstable();
    times[times.len() / 2].as_secs_f64() * 1e6 / batch as f64
}

fn stress(level: opt::OptLevel) {
    println!(" blocks    CFG (us)   verified opt (us)   params (us)   reversed (us)");
    for n in [2, 8, 64, 256, 1024, 4096] {
        let table = dispatch(n);
        verify::verify(&table).unwrap();
        let batch = (4000 / n).max(1);
        let mut cfg_times = [Duration::ZERO; 11];
        let mut total_times = [Duration::ZERO; 11];
        for (cfg, total) in cfg_times.iter_mut().zip(&mut total_times) {
            let t = Instant::now();
            for _ in 0..batch {
                black_box(lumen_codegen::cfg::Cfg::new(black_box(&table)));
            }
            *cfg = t.elapsed();
            let t = Instant::now();
            for _ in 0..batch {
                let mut f = table.clone();
                opt::optimize_verified(black_box(&mut f), level, false).unwrap();
                black_box(f);
            }
            *total = t.elapsed();
        }

        let params = |f: &Function| {
            verify::verify(f).unwrap();
            let batch = (3000 / n).max(1);
            let mut times = [Duration::ZERO; 9];
            for time in &mut times {
                let mut inputs = vec![f.clone(); batch];
                let t = Instant::now();
                for input in &mut inputs {
                    black_box(opt::simplify_params(black_box(input)));
                }
                *time = t.elapsed();
                verify::verify(&inputs[0]).unwrap();
            }
            median(&mut times, batch)
        };
        let mut f = chain(n);
        let forward = params(&f);
        f.layout[1..].reverse();
        println!(
            "{n:7} {:11.2} {:19.2} {forward:13.2} {:15.2}",
            median(&mut cfg_times, batch),
            median(&mut total_times, batch),
            params(&f)
        );
    }
}

fn main() {
    let level = opt::OptLevel::configured_or(opt::OptLevel::Balanced);
    println!("level={level:?}");
    if std::env::args().nth(1).as_deref() == Some("--stress") {
        return stress(level);
    }
    let cfg = x64::Config::host(None);
    println!("case              opt (us)  opt+x64 (us)   IR in   IR out   bytes");
    for f in [
        arithmetic(2),
        arithmetic(300),
        guards(8),
        guards(128),
        counted(false),
        counted(true),
        snapshot(),
    ] {
        verify::verify(&f).unwrap();
        let count = |f: &Function| {
            f.layout
                .iter()
                .map(|b| f.blocks[b.index()].insts.len())
                .sum::<usize>()
        };
        let mut sample = f.clone();
        opt::optimize_with_level(&mut sample, level);
        verify::verify(&sample).unwrap();
        let bytes = x64::compile(&sample, &cfg).unwrap().code.len();
        let batch = (15_000 / count(&f)).clamp(10, 500);
        let mut opt_times = Vec::new();
        let mut total_times = Vec::new();
        for _ in 0..11 {
            let mut opt_time = Duration::ZERO;
            let mut total = Duration::ZERO;
            for _ in 0..batch {
                let mut input = f.clone();
                let t = Instant::now();
                opt::optimize_with_level(black_box(&mut input), level);
                opt_time += t.elapsed();
                black_box(x64::compile_owned(input, &cfg).unwrap());
                total += t.elapsed();
            }
            opt_times.push(opt_time);
            total_times.push(total);
        }
        println!(
            "{:<16} {:9.2} {:13.2} {:7} {:8} {:7}",
            f.name,
            median(&mut opt_times, batch),
            median(&mut total_times, batch),
            count(&f),
            count(&sample),
            bytes
        );
    }
}
