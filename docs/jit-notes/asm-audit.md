# Machine-code audit of the shared JIT (x64 and wasm)

> A record of one audit: the code samples, measurements and the "Left" list are those of that time.
> The dump commands below still work. The generated code has changed since.

What `lumen-codegen` emits for the shared bytecode JIT (`lumen-vm/src/bytecode/jit*`), read as
optimized IR and as final code, per workload; what was wrong; what was fixed; what is left.

## How to look at the code

```
LUMEN_VM_JIT_DUMP=1      lumen-cli script.gd      # optimized IR of each compile on stderr
LUMEN_VM_JIT_DUMP=<dir>  lumen-cli script.gd      # <n>.ir, <n>.bin (host code), <n>.wasm
cargo run -p lumen-codegen --example jitdis -- <dir>/0.bin <dir>/0.wasm
```

`<n>.bin` is the unlinked x86-64 code (helper calls show as `mov r11,0; call r11`), `<n>.wasm`
is the same optimized IR through the wasm backend. On a 64-bit host the IR uses I64 pointers,
so the wasm dump has an `i32.wrap_i64` per address that a wasm32 build does not have. Python
needs `LUMEN_VM_JIT=eager` for the loop functions.

## How code reaches wasm32

(State at the time of the audit; the shared JIT now runs on wasm32, see
[../browser-runtime.md](../browser-runtime.md#the-jit-on-wasm32), and the JS-specific JIT is
deleted.)

- `exec::native` has a wasm32 backend (IR to a one-function module over the engine's memory
  and table, instantiated through a `WasmHost`), but the shared JIT never uses it:
  `native::HAS_BACKEND` is false on wasm32 and `jit.rs` passes `None` for the host. **In the
  browser, GDScript, Luau, Python and JS-on-the-shared-loop run interpreted.** Only the legacy
  JS JIT (`lumen::set_wasm_jit_host`, installed by `lumen-wasm`) emits wasm at run time.
  There is no AOT path for shared-loop languages.
- Enabling it is plumbing (move `WASM_JIT_HOST` into `lumen-vm`, let `enabled()` accept
  wasm32 with a host, pass the host in `native::config`) plus a browser/node harness to test
  it; the translator already uses `PTR`/`PTR_MEM` throughout. Not done here: nothing in-tree
  can run that path yet.
- Nothing in-tree executed the wasm backend's output either. `tests.rs`
  `wasm_modules_for_differential_execution` + `scripts/wasm-exec-check.js` now run random
  structured programs (loops, diamonds, overlapping temporaries) in V8 against the IR
  interpreter.

## Workloads (before the fixes)

### GDScript `while i < N: s += i & 7; i += 1` (int loop)

Loop versioning already moves the attention check out of the inner loop. The inner loop was
30 instructions, two branches per iteration, no rotation:

```
267  cmp   r15,1C9C380h        ; i < N
26e  jge   exit
274  mov   rcx,r15 / and rcx,7
27b  mov   rdx,r14 / add rdx,rcx
281  mov   r8,r14  / xor r8,rdx  ; overflow test of s + (i & 7):
287  mov   r9,rcx  / xor r9,rdx  ;   ((s ^ z) & (b ^ z)) < 0
28d  and   r8,r9 / test r8,r8 / setl r8b / movzx r8d,r8b
29b  xor   r8d,1 / test r8d,r8d / je deopt
2a8  ... the same 12 instructions again for i + 1 ...
2d7  mov   r14,rdx / mov r15,rcx
2dd  jmp   267
```

Problems: (1) integer overflow guards were built from six IR ops (`checked_i64` in the
translator) because `CheckedBinary` was I32-only; x64 then materialized the flag with
`setl/movzx/xor/test`. (2) `brif (ov ^ 1)` was never inverted. (3) The loop header was an
empty block jumping to its test, so `rotate_loops` skipped it. (4) Jump chains
(`jmp 255` / `255: jmp 267`) through empty blocks. After:

```
22c  mov   rcx,r9 / and rcx,7
233  mov   rdx,r8 / add rdx,rcx
239  jo    deopt
23f  mov   rcx,r9 / add rcx,1
246  jo    deopt
24c  mov   r8,rdx / mov r9,rcx
252  cmp   r9,1C9C380h
259  jl    22c                  ; rotated: one branch per iteration
```

12 instructions. Values now live in caller-saved r8/r9: the loop's only calls are on cold
paths (see cold-call saves).

### GDScript float loop (`x = x * 0.999 + float(i) * 0.5`)

`x` lived in xmm6 (callee-saved on Win64) only because a cold slow-path call crossed its live
range; on System V there are no callee-saved xmm registers, so it would have been spilled for
the whole loop. Constants were loaded into a register before each use
(`movsd xmm0,[c]; mulsd xmm6,xmm0`). The `i += 1` guard had the 12-instruction pattern.
After: `x` in xmm0, constants as memory operands (`mulsd xmm0,[c]`), `add; jo` for `i`.

### GDScript `for i in range(n)` and Luau numeric `for`

As above, plus the loop test is `step > 0 ? i <= lim : i >= lim` on a step that reaches the
loop as a block parameter (the OSR entry loads it), so the select never folds: 2 compares,
2 `setcc`, `cmov`, `test`, `jcc` per iteration (~6 instructions). Not fixed (see "Left").

### GDScript recursive `fib`

Dominated by the call protocol, not by code quality: every call runs a prologue saving all 7
callee-saved registers, dispatches the entry through a `br_table`, and drops/refcounts slots.
Found and fixed: three dead loads of frame fields at every entry (`mov rax,[rbx+28h]` etc.,
kept because the loads could trap), `mov edx,1FFF0h; shrx; and; test; je` tag-mask tests
(now `bt`), `jae x; jmp y` pairs around empty critical-edge blocks (now one `jcc`), and
`sete/movzx/and/and/test/jne` for the frame-reuse test (now two `jcc` per `&`/`|` pair).

### Luau numeric loop (`s = s + i * 0.5 - (i % 7)`) and table fill/sum

- `i % 7` on floats was a helper call per iteration, with the loop variables stored to the
  frame before it and reloaded after. `JitSpec::float_mod` now compiles it inline (Luau: `a - floor(a/b)*b`;
  JS: integer remainder for integral operands within 2^53, the helper otherwise).
- The safepoint (`attention != 0 | --budget <= 0`) was
  `test/setne/movzx/sub/test/setle/movzx/or/test/jne`; now `cmp; jne; sub; jle`.
- Values crossing the cold `h_poll` call were forced into callee-saved registers or spills.

### Python `while i < n: s += i & 7` and `for i in range(n): x = x*0.999 + i*0.5`

The int loop benefits from everything above. The float loop calls two helpers per iteration
(the `range` iterator step and `int * float` through the generic op), each preceded by
writing every live unboxed register back to its slot: call-bound (translator; not fixed).

### JS v8-v7 (Crypto `am3`, NavierStokes `lin_solve`, Richards) on the shared loop

- `lin_solve`: free-variable reads go through a helper call per access inside the loop
  (`mov rdx,<binding>; mov r8d,0Bh; call`), each followed by a tag test; a spilled pointer was
  computed through memory (`mov [rbp-50h],rbx; mov r10,[rbp-50h]; add r10,68h;
  mov [rbp-50h],r10`), now a single `lea` into the slot. (The merged "binding reads inline"
  work removes much of the helper traffic.)
- `am3`: 4800 instructions; every write of an unboxed value into a slot that may still own a
  heap value runs the inline drop (tag-mask test, refcount decrement, slow-path call), and
  `ToInt32Modulo` of a double is a two-compare saturating conversion.
- Richards: property access and calls dominate.

### wasm output (all workloads)

- One local per SSA value: the GDScript int loop function had ~180 locals. Liftoff keeps a
  stack slot per local and reconciles all of them at every merge; TurboFan's compile time
  grows with them. Now values used only in their own block share locals.
- Overflow guards: the wasm legalization of I64 checks is the sign-xor test (wasm has no
  flags); against a constant (`i + 1`) it is now one `i64.lt_s`/`i64.gt_s`.
- `brif (flag ^ 1)` was `i32.const 1; i32.xor; br_if`; now `br_if` on the flag with the arms
  swapped (shared IR pass).
- Structure is fine for engines: reducible CFGs become nested `block`/`loop`/`if`, compares
  and single-use pure values are emitted inline, no dispatch loop unless irreducible.

## Fixes (all generic, in `lumen-codegen` unless noted)

| Fix | Where | Effect |
| --- | --- | --- |
| `CheckedBinary` on I64 add/sub; translator uses it for int add/sub guards | `ir`, `verify`, `interp`, `legalize` (`checked_i64`), `jit/translate.rs` | 6 IR ops -> 1; x64/aarch64 native flags |
| x64: checked op fused into the consuming `brif`/`trap_if` | `x64/lower.rs` | `add; jo` instead of `add; seto; test; jne` |
| `invert_negated_branches` | `opt.rs` | `brif (b ^ 1)` -> swapped `brif b` |
| Cold-call register saves | `regalloc.rs`, `x64/emit.rs`, `cfg::marked_cold` | values crossing only slow-path calls stay in caller-saved registers |
| Jump threading; empty forwarding blocks emit nothing | `x64/emit.rs` | no `jcc; jmp` / `jmp; jmp` chains |
| Rotation of split loop headers | `x64/lower.rs` | one branch per iteration in versioned loops |
| `bt` for `((k >> s) & 1) != 0` | `x64/lower.rs`, `inst.rs` | 5 -> 3 instructions per tag-set test |
| `brif (cmp \| cmp)` / `(cmp & cmp)` as two branches | `x64/lower.rs` (`JccTo`) | safepoints, compound guards |
| Three-operand `lea` for add / sub-imm | `x64/lower.rs` | no copy of a live operand, no RMW of a spill |
| Float op with constant operand reads the pool directly | `x64/lower.rs` (`XmmAluConst`) | one instruction less per constant use |
| DCE drops dead `notrap` loads; frame loads marked `notrap` | `opt.rs`, `jit/translate.rs` | 3 dead loads per entry gone |
| I64 overflow check vs constant = one compare | `legalize.rs` | wasm/arm32 `i + 1` guard 5 ops -> 1 |
| wasm: block-local values share locals | `wasm/func.rs` | far fewer locals |

Unit tests: `tests.rs` (checked I64 natively and legalized, constants, DCE of notrap loads,
branch inversion, wasm differential modules), `x64/cpu_tests.rs` (`jo` fusion, rotation and
threading, forwarding blocks, `bt`, combined compares with NaN, `lea`), `x64/tests.rs` (cold
calls with live values of both classes against the interpreter).

## Measurements (indicative: the machine was loaded by other builds; best of 3)

Release-like `fast` builds of `lumen-cli` with `lumen/shared-loop`; two interleaved rounds,
best of 3 each, ranges show both rounds. Wall time includes start-up (~15 ms). `base` is the
branch point (5bc31c4f); `new` is the final tree, which also contains the merged
`luau/engine` work (inline JS binding reads, array hoisting), so the Luau and JS columns are
not attributable to this audit alone; GDScript and the Python int loop are.

| Workload | base | new |
| --- | --- | --- |
| gd fib(27) ms | 129-151 | 93-97 |
| gd fib typed ms | 108-151 | 92-112 |
| gd int `while` loop ms | 62-79 | 28-38 |
| gd `for range` ms | 79-84 | 36-47 |
| gd float loop ms | 36-38 | 29-37 |
| Luau numeric + fill/sum ms | 383-394 | 220-228 |
| Python int + float loops ms (eager) | 570-574 | 456-464 |
| JS Crypto score | 2289-2539 | 2866-3127 |
| JS NavierStokes score | 3030-3376 | 8105-10758 |
| JS Richards score | 629-667 | 712-794 |

No wasm timings: the shared JIT does not run on wasm32 (above). The wasm-side changes are
measured as code size: the GDScript int-loop function goes from 178 locals (including params) to 123 (most of the rest are values that cross blocks),
and the `i + 1` guard from 5 instructions to 1.

## Left (largest first)

1. **Shared JIT on wasm32** (see above): the biggest win available for the browser.
2. **Hot-path helper calls in the translator**: JS % on fractional operands, Python `range` stepping and
   mixed int/float arithmetic, JS free-variable access. Each also writes all live unboxed
   registers back before the call.
3. **Range/numeric-for test** on a step that is a loop parameter: specialize the loop on the
   step's sign (or unswitch `select(invariant, a, b)` branches) to remove ~6 instructions per
   iteration.
4. **Deopt exits keep pre-increment values alive** (done for `i = i +/- y` on unboxed integers: the exit
   recomputes the old value from the result on the cold path, `deopt_unless_undo` in
   `jit/translate.rs`; other operations still keep the old operand alive).
5. **Prologues** save every callee-saved register the function uses anywhere (fib saves 7 per
   call): shrink-wrapping or saving around the few hot calls.
6. **Inline slot drops on unboxed writes** (`am3`): track which slots are known trivial so the
   tag-mask/refcount sequence disappears from loops.
7. wasm: coalescing across blocks (only block-local values share locals now) and the
   sign-xor overflow test for non-constant operands are the remaining costs.
