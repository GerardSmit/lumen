# JS shared loop against the legacy loop

> A record: measurements against the JS-only interpreter and JIT, which are deleted, and the changes
> made then. The shared call path has changed since.

Where the shared loop spent more time than the JS-specific interpreter and JIT (both deleted
since), and what was done about it.

## Measuring

- Scores (`score.ps1`) include warm-up; steady state is what differs. A fixed run of many
  iterations (`base.js <bench>.js steady.js`, e.g. RayTrace 80 runs, Splay 1500, Boyer 20)
  timed by wall clock, and `minrun.js` (best ms per run) agree with each other.
- Shorter fixed runs flatter the shared loop: its interpreter and tier-up are faster, so a run
  dominated by warm-up can come out ahead even where steady-state native code is behind.
- Sampling: suspend the thread, read `rip`, and group exe offsets by `.pdata` function ranges
  named by the PDB's publics (many Rust functions have no public; they show as
  `<previous public>+anon@<rva>` and need a look at the disassembly). The first word on the
  stack that is a return address (the byte before it ends a `call`) names a likely caller.
- Native code: `LUMEN_VM_JIT_LOG=1` prints each compile's code address and size
  (`name: N bytes at 0x..., ...`), which maps samples outside every module to functions.

## Steady state (main build bc341c3c, before the changes below)

Wall ms of the steady runs, legacy / shared: RayTrace 4079 / 4683 (1.15), Splay 4048 / 4796
(1.18), Earley-Boyer 5666 / 5633 (Earley faster on shared, Boyer 1.16 slower). Best ms per run:
RayTrace 42 / 49, Splay 2.31 / 2.69, Earley 18 / 17, Boyer 135 / 157.

### RayTrace, shared (samples outside native code)

| share | where | note |
|---|---|---|
| 7.0% | `drop_glue<Value>` called from `h_drop_mask` | the masked release at returns and entries dropped every register through the drop glue's jump table (an indirect jump each); `h_drop_mask` itself another 1.6% |
| 4.3% / 2.7% / 1.5% | `enter_fast` / `leave_fast` / `enter_direct` | call entry and exit; legacy's `jit::enter` is 4.0% plus `sync_frames_slow` 1.35% |
| 1.7% | `drop_glue<Value>` from `enter_fast` | parameter / slot clearing through the drop glue |
| 3–4% | `apply_leaf` / `apply_forward` and neighbours (no public symbols) | `this.initialize.apply(this, arguments)` in every `Class.create` constructor |
| 2.0% | `ctor_plan::plan_lookup` | every unplanned `new` cloned the cold `Function` `Rc` to build the cache key (the miss on its count was the hot instruction) |
| 1.5% / 0.9% / 0.9% | `Shape::push_key`, `ShapeTable::transition`, `class_ctor` | instance setup of `new` through `direct_instance_plain`; legacy shows none of these |

Legacy's own overheads in the same run: `jit::helpers::name_value` 5.3%, `effects` 4.6%,
`str_native_method` 2.4%, `name_ic_hit` 2.1%, `call_spread` 1.7%.

`leave_fast` loses about 0.4% to a store-forwarding stall: the popped `Frame` is copied to the
stack in two unaligned 16-byte moves and its flag byte read back from across them.

## Changes

1. `LUMEN_VM_JIT_LOG` prints each compile's code address (profiling aid).
2. `h_drop_mask` releases trivial values and live counted handles inline (the inline release
   `Tr::drop_slot` already emits); only last references and sticky counts run the drop.
3. `plan_lookup` keys on `Rc::as_ptr` of the function without cloning it.
4. Shared-loop frame entry writes registers without drop glue for trivial old values.
