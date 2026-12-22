# JIT code size

> A record of one change to the size of the JIT's code. "Now" in the table means after that change.
> The sizes were not measured again.

The shared lumen-vm JIT (`crates/lumen-vm/src/bytecode/jit/translate*.rs`) emitted about 400 bytes
of machine code per bytecode word (RegExp `runBlock3`: 780 words, 334 KB; a 468-word RayTrace
function: 256 KB). Compile time and instruction-cache footprint both follow the byte count.

Measure with `LUMEN_VM_JIT_LOG=1` (one line per compile: `bytes, loop entries, words`),
`LUMEN_VM_JIT_DUMP=<dir>` (`.ir`, `.wasm`, `.bin` per compile) and the `jitdis` example.

## Where the bytes went

Most cold paths were already marked cold and laid out at the end of the function, so the size is
not hot-path code. The sources of repeated code were:

| Source | Cost before | Now |
| --- | --- | --- |
| Helper-status exit (`status`): three constants, two compares, two selects, per helper call site | ~70 B per site | ~20 B per site; the selects exist once per live-register signature |
| `store_word` (any boxed read of a packed word: `GetIndex`, `GetField` through an IC, slot reads): a full `drop_reg` (inline release plus cold helper call) per matching tag | ~100 B per trivial or handle tag, 6 or more tags | one `drop_reg` for all tags that store a tag and a payload; the boolean and `unpack` paths keep their own |
| `release_word` (field/element stores): the decrement of a counted handle once per handle tag | ~35 B per handle tag | one shared decrement |
| `get_field_inline`: a separate nil path with its own `drop_reg` | ~100 B per site | the nil path (after the miss checks) joins the copy path |
| Loop entries (OSR): one inline `drop_reg` per register unboxed later and dead at the header, per entry, up to 19 entries | ~90 B per register per entry | one `h_drop_mask` call per 64 registers plus one tag store per register |
| Loop entries of loops that get no entry (they exit on every iteration or kept leaving at an unwidenable pc) | a full entry block with guards each | one shared block failing the entry |
| Runs of 3 or more releases (fast return clearing the dirty registers, `LoadNil` ranges, entry 0, the registers an extension read writes): one inline `drop_reg` each, about 12 instructions and 4 blocks per register | ~90 B per register | `Tr::drop_regs`: load each tag, OR `1 << tag` into one word, test it against the non-trivial tags; if any hit, one cold `h_drop_mask` call per 64 registers, then the nil tag stores where the old code stored them |

Runs of one or two releases stay inline (with the inline shared-handle decrement). Entry 0 (a normal
call) uses `drop_regs`: the common case (nothing counted) costs the tag loads and one branch. The
callee-slot releases of a fast return interleave with moves out of the registers and stay inline.

## Shared stubs

- `Tr::status_tail`: one block per exit signature (the unboxed registers written back) that takes
  `(status, exit pc << 8)`, picks `EXIT_THROW`, `EXIT_SUSPEND` or `EXIT_RESUME` from the status and
  jumps to the signature's ordinary exit tail. The deopt state is unchanged: the same registers
  are written back, with the same exit word.
- `Tr::drop_slots_at_entry` and `helpers::h_drop_mask`: the release of a set of slots at an OSR
  entry, as a mask per 64 registers (`Tr::call_drop_mask`, shared with `Tr::drop_regs`).

## Estimates

Before and after estimates for a 468-word RayTrace function and `runBlock3` are not measured in this
change (no build was run for it). Per site the savings above add up to roughly a quarter to a third
of the function for property- and element-heavy code (each unknown-type read saves 400 to 500 B in
`store_word`, each helper call about 50 B). Read the real numbers from `LUMEN_VM_JIT_LOG` before
and after.

## Not done

- Capping OSR entries by loop heat: the compile has no per-loop heat. Entries are now cheap
  instead (see above), and loops that cannot be entered usefully already get none.
- Sharing the cold `h_op` call blocks between ops: each continues at a different join, and the
  IR has no call/return, so sharing needs a continuation selector. Left alone.
- `direct_call` and inlining (`translate/inline.rs`) belong to the call-overhead work.

## Tests

`crates/lumen-vm/tests/jit.rs`: `loop_entries_release_the_slots_of_registers_unboxed_later` (the
OSR entry releases a string left in a register a later loop unboxes: strong count returns to one)
`many_counted_registers_are_released_together` (a return, and a `LoadNil` range, over six registers
holding one string: strong count returns to one, eager JIT against the interpreter),
and `status_exits_restore_unboxed_registers` (a throw from a helper inside a loop with unboxed
live registers hands the interpreter's handler the exact accumulator and index).
