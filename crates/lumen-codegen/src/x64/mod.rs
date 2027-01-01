//! The x86-64 backend: legalize → lower ([`lower`]) → allocate ([`crate::regalloc`]) → emit
//! ([`emit`]), plus the entry trampoline that runs generated code and catches traps.
//!
//! Traps unwind without tables: the trampoline saves its stack pointer at
//! `[ctx + TrapConfig::entry_sp_offset]` (where `ctx` is parameter 0 of the generated functions),
//! and a trap stub reloads it and returns into the trampoline with the trap code. Callee-saved
//! registers clobbered by the abandoned frames are restored by the trampoline's own epilogue.

pub mod asm;
pub mod emit;
pub mod inst;
pub mod lower;
pub mod regs;

use crate::cfg::Cfg;
use crate::ir::{Function, Signature, Type};
use crate::legalize::{legalize, split_critical_edges, Legal};
use crate::jitmem::{ExecMemory, Place};
use asm::{Asm, RM};
use lower::ArgLoc;
pub use regs::Abi;

/// Optional instruction-set extensions (everything else is x86-64 baseline plus SSE2).
#[derive(Clone, Copy, Debug, Default)]
pub struct Features {
    pub lzcnt: bool,
    pub bmi1: bool,
    pub bmi2: bool,
    pub popcnt: bool,
    pub sse41: bool,
}

impl Features {
    pub fn from_bits(bits: u64) -> Features {
        use lumen_common::target::x64::*;
        Features {
            lzcnt: bits & LZCNT != 0,
            bmi1: bits & BMI1 != 0,
            bmi2: bits & BMI2 != 0,
            popcnt: bits & POPCNT != 0,
            sse41: bits & SSE41 != 0,
        }
    }

    pub fn host() -> Features {
        #[cfg(target_arch = "x86_64")]
        {
            Features {
                lzcnt: std::arch::is_x86_feature_detected!("lzcnt"),
                bmi1: std::arch::is_x86_feature_detected!("bmi1"),
                bmi2: std::arch::is_x86_feature_detected!("bmi2"),
                popcnt: std::arch::is_x86_feature_detected!("popcnt"),
                sse41: std::arch::is_x86_feature_detected!("sse4.1"),
            }
        }
        #[cfg(not(target_arch = "x86_64"))]
        Features::default()
    }
}

#[derive(Clone, Copy, Debug)]
pub struct TrapConfig {
    /// Where the trampoline keeps its stack pointer, relative to the context pointer.
    pub entry_sp_offset: i32,
    /// `(offset of the stack limit in the context, trap code)`: functions trap when `rsp`
    /// falls below `[ctx + offset]`.
    pub stack_limit: Option<(i32, u32)>,
}

#[derive(Clone, Copy)]
pub struct Config {
    pub abi: Abi,
    pub features: Features,
    pub traps: Option<TrapConfig>,
    /// Call external functions by [`Compiled::calls`]. Only [`load_at`] links such code.
    pub short_calls: bool,
}

impl Config {
    pub fn host(traps: Option<TrapConfig>) -> Config {
        Config {
            abi: regs::host_abi(),
            features: Features::host(),
            traps,
            short_calls: false,
        }
    }
}

/// A 64-bit absolute address of external function `func_id`, to patch at `offset`.
#[derive(Clone, Copy, Debug)]
pub struct Reloc {
    pub offset: usize,
    pub func_id: u32,
}

#[derive(Default)]
pub struct Compiled {
    pub unwind: Vec<u8>,
    pub windows_unwind: Vec<u8>,
    pub code: Vec<u8>,
    /// Where the part of the code that rarely runs starts. The parts may be placed apart: the
    /// displacements between them are `across`, with whether they are to the second.
    pub rare: usize,
    pub across: Vec<(usize, bool)>,
    pub relocs: Vec<Reloc>,
    /// Where calls have the 32-bit displacement of an external function.
    pub calls: Vec<Reloc>,
    /// AArch64 direct-call instructions, paired with their function ids.
    /// Empty for x86-64. Used when converting host output to GOT-based AOT code.
    pub direct_calls: Vec<Reloc>,
    /// Native AOT symbolic-address loads; `offset` identifies the patch field.
    pub symbol_loads: Vec<Reloc>,
    /// The bytes of the stack that a call of it takes.
    pub stack: u32,
}

impl Compiled {
    /// Patch every relocation with the address `resolve` gives its function.
    pub fn link(&mut self, resolve: impl Fn(u32) -> Option<u64>) -> Result<(), String> {
        if !self.symbol_loads.is_empty() || !self.calls.is_empty() {
            return Err("symbol addresses and short calls require native linking".into());
        }
        for r in &self.relocs {
            let addr =
                resolve(r.func_id).ok_or_else(|| format!("x64: unresolved fn {}", r.func_id))?;
            self.code[r.offset..r.offset + 8].copy_from_slice(&addr.to_le_bytes());
        }
        Ok(())
    }
}

/// Place `compiled` functions (16-byte aligned) in one block of executable memory and patch
/// their relocations: `resolve(id, addrs)` gives the target of external id `id`, where
/// `addrs[i]` is the address `compiled[i]` was placed at. Returns the memory and `addrs`.
pub fn load(
    compiled: &[Compiled],
    resolve: impl Fn(u32, &[u64]) -> Option<u64>,
) -> Result<(crate::jitmem::ExecMemory, Vec<u64>), String> {
    load_at(compiled, 16, Place::Own, resolve)
}

/// [`load`] with entries at multiples of `alignment`, at `place`.
pub fn load_at(
    compiled: &[Compiled],
    alignment: usize,
    place: Place,
    resolve: impl Fn(u32, &[u64]) -> Option<u64>,
) -> Result<(ExecMemory, Vec<u64>), String> {
    if !matches!(alignment, 16 | 64) {
        return Err("x64: entry alignment must be 16 or 64".into());
    }
    if compiled
        .iter()
        .any(|function| !function.symbol_loads.is_empty())
    {
        return Err("symbol addresses require native AOT linking".into());
    }
    if place == Place::Thread {
        if let Some(within) = crate::jitmem::thread_addresses() {
            match put(compiled, alignment, Some(within), &resolve) {
                Err(e) if e == crate::jitmem::EXEC_EXHAUSTED => {}
                done => return done,
            }
        }
    }
    put(compiled, alignment, None, &resolve)
}

/// A jump to a function no displacement reaches: `jmp [rip]` and the address.
const FAR_LEN: usize = 16;

/// Place code `within` the addresses of this thread, its two parts apart, or else on pages of its own.
fn put(
    compiled: &[Compiled],
    alignment: usize,
    within: Option<std::ops::Range<u64>>,
    resolve: &dyn Fn(u32, &[u64]) -> Option<u64>,
) -> Result<(ExecMemory, Vec<u64>), String> {
    let unresolved = |id: u32| format!("x64: unresolved fn {id}");
    let mut lens = [0usize; 2];
    // By function, where its parts are in those of the memory.
    let mut offs = Vec::with_capacity(compiled.len());
    for c in compiled {
        let at = lens.map(|len| len.next_multiple_of(alignment));
        lens = [at[0] + c.rare, at[1] + c.code.len() - c.rare];
        offs.push(at);
    }
    let nowhere = vec![0; compiled.len()];
    let mut far: Vec<u32> = Vec::new();
    for r in compiled.iter().flat_map(|c| &c.calls) {
        let to = resolve(r.func_id, &nowhere).ok_or_else(|| unresolved(r.func_id))?;
        let near = |from: u64| i32::try_from(to.wrapping_sub(from) as i64).is_ok();
        if !within.as_ref().is_some_and(|w| near(w.start) && near(w.end)) && !far.contains(&r.func_id) {
            far.push(r.func_id);
        }
    }
    let jumps = lens[1].next_multiple_of(FAR_LEN);
    if !far.is_empty() {
        lens[1] = jumps + far.len() * FAR_LEN;
    }
    let mut result: Result<Vec<u64>, String> = Ok(Vec::new());
    let mut fill = |mut bufs: [&mut [u8]; 2], bases: [u64; 2]| {
        for buf in &mut bufs {
            buf.fill(0xcc);
        }
        let addrs: Vec<u64> = offs.iter().map(|o| bases[0] + o[0] as u64).collect();
        let mut link = || -> Result<(), String> {
            for (k, &id) in far.iter().enumerate() {
                let to = resolve(id, &addrs).ok_or_else(|| unresolved(id))?;
                let jump = &mut bufs[1][jumps + k * FAR_LEN..][..14];
                jump[..6].copy_from_slice(&[0xff, 0x25, 0, 0, 0, 0]);
                jump[6..].copy_from_slice(&to.to_le_bytes());
            }
            for (c, o) in compiled.iter().zip(&offs) {
                let (often, rarely) = c.code.split_at(c.rare);
                bufs[0][o[0]..][..often.len()].copy_from_slice(often);
                bufs[1][o[1]..][..rarely.len()].copy_from_slice(rarely);
                let at = |offset: usize| {
                    let part = (offset >= c.rare) as usize;
                    (part, o[part] + offset - part * c.rare)
                };
                let apart = (bases[1] + o[1] as u64).wrapping_sub(bases[0] + (o[0] + c.rare) as u64) as i64;
                for &(offset, forth) in &c.across {
                    let (part, k) = at(offset);
                    let field = &mut bufs[part][k..][..4];
                    let was = i32::from_le_bytes(field.try_into().expect("four bytes")) as i64;
                    let now = i32::try_from(if forth { was + apart } else { was - apart });
                    field.copy_from_slice(&now.map_err(|_| "x64: displacement out of range")?.to_le_bytes());
                }
                for r in &c.relocs {
                    let to = resolve(r.func_id, &addrs).ok_or_else(|| unresolved(r.func_id))?;
                    let (part, k) = at(r.offset);
                    bufs[part][k..][..8].copy_from_slice(&to.to_le_bytes());
                }
                for r in &c.calls {
                    let to = match far.iter().position(|&id| id == r.func_id) {
                        Some(k) => bases[1] + (jumps + k * FAR_LEN) as u64,
                        None => resolve(r.func_id, &addrs).ok_or_else(|| unresolved(r.func_id))?,
                    };
                    let (part, k) = at(r.offset);
                    let from = bases[part] + k as u64 + 4;
                    let d = i32::try_from(to.wrapping_sub(from) as i64).map_err(|_| "x64: call out of range")?;
                    bufs[part][k..][..4].copy_from_slice(&d.to_le_bytes());
                }
            }
            Ok(())
        };
        result = link().map(|()| addrs);
    };
    let mem = match within {
        Some(_) => ExecMemory::in_thread(lens, fill),
        None => {
            let second = lens[0].next_multiple_of(alignment);
            ExecMemory::with_len(second + lens[1], |buf, base| {
                let (first, rest) = buf.split_at_mut(second);
                fill([first, rest], [base, base + second as u64])
            })
        }
    }?;
    Ok((mem, result?))
}

/// Compile `func` (which must verify) to position-independent code.
pub fn compile(func: &Function, cfg: &Config) -> Result<Compiled, String> {
    compile_owned(func.clone(), cfg)
}

/// [`compile`], consuming `f` (no copy; the IR is freed once lowered).
pub fn compile_owned(f: Function, cfg: &Config) -> Result<Compiled, String> {
    compile_owned_aligned(f, cfg, 1)
}

pub fn compile_owned_aligned(
    mut f: Function,
    cfg: &Config,
    alignment: usize,
) -> Result<Compiled, String> {
    if !matches!(alignment, 1 | 16 | 64) {
        return Err("x64: loop alignment must be 1, 16 or 64".into());
    }
    legalize(
        &mut f,
        Legal {
            wide_products: true,
            checked_i32: true,
            checked_i64: true,
            least_out_of_range: true,
            js_to_i32: false,
            from_u64: false,
            to_uint: false,
            to_int_sat: false,
            srem_min_neg1: false,
            fcopysign: false,
        },
    );
    crate::opt::remove_unreachable(&mut f);
    split_critical_edges(&mut f);
    let graph = Cfg::with_loops(&f);
    let lowered = lower::lower(&f, &graph, &cfg.abi, &cfg.features)?;
    // The IR is no longer needed: free it before the allocator's tables are built.
    let ctx_first = f.sig.params.first() == Some(&Type::I64);
    let vectors = f.values.iter().any(|v| v.ty == Type::V128);
    let quick = f.quick;
    let mut registers = if f.sig.own { cfg.abi.own() } else { cfg.abi }.reg_info();
    registers.split = !quick;
    drop(graph);
    f.give_back();
    let alloc = crate::regalloc::allocate_for(&lowered.vcode, &registers, quick);
    let needs_ctx = lowered.has_traps || cfg.traps.is_some_and(|t| t.stack_limit.is_some());
    if needs_ctx {
        if cfg.traps.is_none() {
            return Err("x64: function traps but no TrapConfig was given".into());
        }
        if !ctx_first {
            return Err("x64: trapping functions take the context pointer first".into());
        }
    }
    let frame = emit::Frame::with_vectors(&alloc, lowered.outgoing, needs_ctx, vectors);
    let traps = cfg.traps.as_ref();
    let emitter = |fits| {
        emit::Emitter::new(&lowered.vcode, &alloc, &cfg.abi, &frame, traps, fits)
            .with_alignment(alignment)
            .with_short_calls(cfg.short_calls)
    };
    let (long, fits) = emitter(Vec::new()).emit()?;
    // The first pass already resolves every fixup. Only emit again to
    // shorten branches. Aligned loops keep long branches because their
    // padding may grow as instructions shrink.
    if quick || alignment > 1 || !fits.contains(&true) {
        return Ok(long);
    }
    drop(long);
    Ok(emitter(fits).emit()?.0)
}

/// The callee-saved registers of either ABI, which the trampoline saves unconditionally.
const TRAMP_GPRS: [u8; 7] = [3, 6, 7, 12, 13, 14, 15];

/// An entry trampoline for functions of signature `sig`:
/// `extern "C" fn(ctx: *mut u8, func: *const u8, slots: *mut u64) -> u32`.
///
/// It calls `func` with arguments `slots[0..]` (raw bits, as [`crate::eval`] represents them;
/// argument 0 is normally `ctx` itself), stores the result in `slots[0]` and returns 0, or
/// returns `code + 1` when the function traps.
pub fn trampoline(sig: &Signature, cfg: &Config) -> Result<Vec<u8>, String> {
    if sig
        .params
        .iter()
        .chain(&sig.results)
        .any(|t| *t == Type::V128)
    {
        return Err("x64: vectors are internal values, not C ABI parameters/results".into());
    }
    if sig.results.len() > 1 {
        return Err("x64: multiple results are not supported".into());
    }
    let tc = cfg.traps.ok_or("x64: the trampoline needs a TrapConfig")?;
    let abi = &cfg.abi;
    let off = tc.entry_sp_offset;
    let (ctx_s, prev_s, slots_s, resume_s) = (-64, -72, -80, -88);
    let xmm_base = -256;
    let mut a = Asm::new(Vec::new());
    let common = a.new_label();
    let resume = a.new_label();

    a.push(asm::RBP);
    a.mov_rr(asm::RBP, asm::RSP);
    for &g in &TRAMP_GPRS {
        a.push(g);
    }
    let (locs, out) = lower::arg_locs(abi, &sig.params);
    let locals: u32 = if abi.win64 { 256 - 56 } else { 88 - 56 };
    let mut size = locals + out;
    while !(56 + size).is_multiple_of(16) {
        size += 8;
    }
    a.alu_imm(true, 5, RM::Reg(asm::RSP), size as i32);
    if abi.win64 {
        for k in 0..10u8 {
            let m = RM::mem(asm::RBP, xmm_base + 16 * k as i32);
            a.op(0xf3, false, &[0x0f, 0x7f], 6 + k, m, false, 0);
        }
    }
    let [a0, a1, a2] = [abi.int_args[0].hw, abi.int_args[1].hw, abi.int_args[2].hw];
    a.mov_store(true, a0, RM::mem(asm::RBP, ctx_s));
    a.mov_store(true, a2, RM::mem(asm::RBP, slots_s));
    a.mov_load(true, asm::RAX, RM::mem(a0, off));
    a.mov_store(true, asm::RAX, RM::mem(asm::RBP, prev_s));
    a.op(0, true, &[0x8d], asm::RAX, RM::Rip(resume), false, 0);
    a.mov_store(true, asm::RAX, RM::mem(asm::RBP, resume_s));
    a.op(
        0,
        true,
        &[0x8d],
        asm::RAX,
        RM::mem(asm::RBP, resume_s),
        false,
        0,
    );
    a.mov_store(true, asm::RAX, RM::mem(a0, off));
    a.mov_rr(asm::R11, a1);
    a.mov_rr(asm::R10, a2);
    for (i, loc) in locs.iter().enumerate() {
        let src = RM::mem(asm::R10, 8 * i as i32);
        match *loc {
            ArgLoc::Stack(o) => {
                a.mov_load(true, asm::RAX, src);
                a.mov_store(true, asm::RAX, RM::mem(asm::RSP, o));
            }
            ArgLoc::Reg(r) if sig.params[i].is_float() => {
                a.op(0xf2, false, &[0x0f, 0x10], r.hw, src, false, 0)
            }
            ArgLoc::Reg(r) => a.mov_load(true, r.hw, src),
        }
    }
    a.bytes(&[0x41, 0xff, 0xd3]); // call r11
    a.mov_load(true, asm::R10, RM::mem(asm::RBP, slots_s));
    match sig.results.first() {
        Some(t) if t.is_float() => {
            // movd/movq rax, xmm0: the result's bits, zero-extended.
            a.op(
                0x66,
                *t == Type::F64,
                &[0x0f, 0x7e],
                0,
                RM::Reg(asm::RAX),
                false,
                0,
            );
            a.mov_store(true, asm::RAX, RM::mem(asm::R10, 0));
        }
        Some(_) => a.mov_store(true, asm::RAX, RM::mem(asm::R10, 0)),
        None => {}
    }
    a.op(0, false, &[0x31], asm::RAX, RM::Reg(asm::RAX), false, 0);

    a.bind(common);
    a.mov_load(true, asm::RCX, RM::mem(asm::RBP, ctx_s));
    a.mov_load(true, asm::RDX, RM::mem(asm::RBP, prev_s));
    a.mov_store(true, asm::RDX, RM::mem(asm::RCX, off));
    if abi.win64 {
        for k in 0..10u8 {
            let m = RM::mem(asm::RBP, xmm_base + 16 * k as i32);
            a.op(0xf3, false, &[0x0f, 0x6f], 6 + k, m, false, 0);
        }
    }
    a.op(0, true, &[0x8d], asm::RSP, RM::mem(asm::RBP, -56), false, 0);
    for &g in TRAMP_GPRS.iter().rev() {
        a.pop(g);
    }
    a.pop(asm::RBP);
    a.ret();

    // A trap stub returned here with rsp just above the resume slot and eax = code + 1.
    a.bind(resume);
    a.op(
        0,
        true,
        &[0x8d],
        asm::RBP,
        RM::mem(asm::RSP, -resume_s - 8),
        false,
        0,
    );
    a.jmp(common);
    a.finish()?;
    Ok(a.buf)
}

#[cfg(all(test, target_arch = "x86_64"))]
mod cpu_tests;
