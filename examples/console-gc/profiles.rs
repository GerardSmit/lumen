//! Allocator-free consumer. Linked once without libc, then with a tiny
//! process entry for the behavioral check in profiles.py.
#![no_std]
#![crate_type = "staticlib"]

extern crate lumen_vm;

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    loop { core::hint::spin_loop() }
}

#[cfg(profile_init)]
unsafe extern "C" fn body(ptr: *mut core::ffi::c_void) -> u32 {
    *ptr.cast::<u32>() += 1;
    0
}

#[no_mangle]
pub extern "C" fn numeric_fixture(input: u32) -> u32 {
    let n = core::hint::black_box(input);
    #[cfg(profile_init)]
    unsafe {
        use lumen_vm::init::{Guard, lumen_v1_initialize};
        let guard = Guard::new();
        let mut calls = 0u32;
        for _ in 0..2 {
            if lumen_v1_initialize(&guard, 0, Some(body), (&mut calls as *mut u32).cast()) != 0 {
                return 1;
            }
        }
        if calls != 1 { return 2; }
    }
    #[cfg(profile_traps)]
    if n == 0 {
        unsafe { lumen_vm::traps::lumen_trap(5) }
    }
    #[cfg(profile_math)]
    if lumen_vm::math::sqrt(n as f64) != 4.0 {
        return 3;
    }
    #[cfg(profile_number_math)]
    {
        use lumen_vm::math::*;
        if imul(n as f64, -2.0) != -32.0 || clz32(n as f64) != 27.0
            || round_half_up(-(n as f64) / 32.0).to_bits() != (-0.0f64).to_bits()
            || sign(-0.0).to_bits() != (-0.0f64).to_bits()
            || minimum(0.0, -0.0).to_bits() != (-0.0f64).to_bits()
            || maximum(-0.0, 0.0).to_bits() != 0
            || !minimum(n as f64, f64::NAN).is_nan()
            || !maximum(f64::NAN, n as f64).is_nan()
            || !pow_indefinite(1.0, f64::NAN).is_nan() {
            return 9;
        }
    }
    #[cfg(profile_bytecode)]
    {
        use lumen_vm::bytecode::{decode_core, insn, Op};
        let code = [insn::ad(Op::LoadInt as u8, 0, n as i16)];
        if decode_core(&code, 0).is_none_or(|i| i.d() != 16) { return 5; }
    }
    #[cfg(profile_interpreter)]
    {
        use lumen_vm::bytecode::{insn::abc, portable::{Limits, Program}, Op};
        let code = [abc(Op::MulK as u8, 1, 0, 0), abc(Op::Return as u8, 1, 2, 0)];
        let limit = Limits { words: 2, registers: 2, constants: 1 };
        let Ok(program) = Program::verify(&code, &[2.0], 1, 2, limit) else { return 6 };
        if program.run(&mut [n as f64, 0.0]) != Ok(32.0) { return 7; }
    }
    #[cfg(profile_coro)]
    {
        let mut c = lumen_vm::exec::Coroutine::new(n);
        let Some((frame, true)) = c.begin() else { return 8 };
        c.park(frame + 1);
        if c.finish() != Some(17) || !c.done() { return 9; }
    }
    if n * 2 + 1 == 33 { 0 } else { 4 }
}
