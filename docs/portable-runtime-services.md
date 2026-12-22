# Portable language services

These designs follow the [array experiment](portable-runtime-progress.md#phase-4-measurements).
Keep each service independently removable. The measured DS link added 12,644
bytes of text and read-only data for the size-optimized array probe. Of its
8,580 requested heap bytes, 8,192 went to one slab. GameCube had the same
388 bytes of control allocations but used a 32,768 byte slab. A new slot
class can therefore cost a full slab even for one object. Keep the classes
shared across payload kinds and report simultaneous use.

These are implementation decisions. [The log](portable-runtime-progress.md)
records what has run. The [plan](portable-runtime.md#implementation-plan)
defines the phase criteria. Hardware runs are still required.

The runtime services here are still in `lumen-vm`. The compiler adapters that
first used them, with their `llvm-*` features and accepted source shapes, have
been removed. Compiled programs now go through [Lumen IR](lumen-ir.md) and the
dynamic runtime. See the [LLVM backend](llvm.md).

## Phase 5. Storage

* Factor the length, indexing, string allocation and ordered table machinery
  out of its hosted dependencies. Select the shared implementation with
  Cargo features on the existing crates. Keep thread-local view registries,
  process entropy, memory reporting and host-specific acceleration optional.
* Keep one counted heap per execution. Use the VM's existing aligned inline
  slots for fixed fields. Each sealed descriptor identifies its type, slot
  count and reference positions. Check the descriptor and field kind before
  a write. Only initialized counted fields are traced. Retain the incoming
  owner before dropping the old one, including on self-assignment.
* Initialize a complete empty object before exposing a root. Make allocating
  constructors fallible. Bound variable allocations separately from slab
  space and check overflow before computing sizes. Keep scalar-only profiles
  independent of this machinery.
* Frontends select semantics. An immutable string can be indexed by UTF-16
  code unit, Unicode code point or byte. Dense storage can be zero-based,
  one-based or accept offsets from the end. Reject an unproved shape or
  index policy. A fixed array cannot stand in for a dynamic JS array.
* Compare the same vectors with the hosted language. Include an empty value,
  embedded zero, non-BMP text, an invalid index, unequal keys, replacement,
  a detached cycle, collection between writes and allocation refusal. Show
  positive and negative verdicts per target before promoting a feature.

### Selected implementations and limits

| Cargo feature | Shared code | Limit in the managed fixture |
|---|---|---|
| `portable-string` | `StrCore`, unit scans, `lumen-common/portable-text` and `portable-hash` | Flat immutable strings. No driver thread or registry. |
| `portable-table` | `OrderedMap` | The bounded constructor reserves up to eight slots in one fallible allocation. |
| `aot-string` | Portable strings and the counted heap | 512 encoded bytes per buffer. The input is UTF-8 for text or an arbitrary byte range. |
| `aot-table` | Portable table and the counted heap | Eight distinct integer keys. Frontends assign IDs to equal literal spellings. |
| `aot-number-map` | `aot-table` | Eight distinct binary64 keys with both zero signs equal and all NaN payloads equal. Values preserve their bits. |
| `aot-record` | Counted heap and inline tail | Sixteen fields. One descriptor word carries a local type ID, field count and reference bitmap. |
| `aot-array` | Counted heap and inline tail | Sixty-four doubles per vector. Dynamic indices use checked access. |

These are explicit limits of the first ABI. 
A host chooses both a live-object limit and a slab budget. Auxiliary
buffers use the host allocator, so the slab budget alone cannot bound the
whole process. Each active text or table object owns at most one buffer.
Escaping reserved Unicode scalars can require a second, temporary bounded
buffer. The console tests also impose a physical limit of 4 KiB on all
non-slab allocations in the test arena.

## Phase 6. Calls, captures and errors

A callable identifies a signature, a code entry and an optional counted
environment. The caller owns its environment and any receiver through the
call. Direct, proven scalar calls keep their existing ABI. For a virtual
call, check the receiver type and signature before resolving the slot.
Begin with a preallocated receiver so construction and dispatch can fail
independently. A closure shares mutable captured cells with its siblings.

Use the existing explicit status and out-parameter contract. Model each exit
as a continuation carrying a result or pending failure. Cleanup unwinds
owned slots once, in reverse order. A handler claims its exception before
invoking code that can raise another. Preserve a pending outcome through
a finally block. Let the language adapter choose which outcome wins. Keep
the first resource failure representable without allocation.

Trace success, a throw across two calls, nested handlers, a rethrow,
a replacement during cleanup and an escaping closure. Check output slots
and root counts after each path, including malformed signatures. Compare
direct scalar symbols before and after the managed build.

### Calling convention and proof limits

The target selects `aot-call` for callbacks and receiver tables or
`aot-exception` for thrown values. Calls need `aot-record` for their counted
environment. Throwing numbers uses the context alone. A thrown object adds one
count until a catch transfers that count or the host discards the exception.

## Phase 7. Suspension

Reuse the VM coroutine state transitions. A suspended frame owns its saved
values, resume point and optional caller. A host holds the outer owner.
No raw borrowed address crosses a pause. A context limits live frames and
queued continuations. Reject a second resume while a frame is running.

For an async return, publish an owned task or iterator and return normally
to the caller. For a nested yield, suspend the caller chain and resume the
innermost frame first. The host chooses poll points and the work allowance.
JS jobs resume at a microtask checkpoint. Python coroutine creation is lazy.
The Lua adapter propagates a nested yield. Synchronous entries acquire no frame.

Compare event order with each hosted reference. Exercise a caller continuing
before completion, cancellation, a rejected continuation, unobserved errors,
cleanup on close, collection at every pause, exhaustion and recovery.

### Frame ABI and host contract

Enable `aot-resume` on the target.
Add `aot-jobs` for promises and a bounded FIFO.
Link `aot-delegate` for programs that import `lumen_v1_delegate`. The two
target extensions are independent. None enables a JIT, frontend or OS. The host supplies
the context, a frame limit within its live-object limit, and
any queue capacity before invoking a factory. A limit of zero deliberately
refuses the corresponding resource. A normal small record and a frame use different
slab classes. A caller asks `lumen_v1_frame_bank` to reserve a record
in the frame class. This trades padding in small records for one shared
chunk even with multiple live calls. Ordinary records keep their compact
slots. The context tracks completed frames until their last owner goes away.

The factory takes a context, double arguments and an empty handle output. It
creates one record and a counted frame. The private step receives that
record, the frame, a local program counter, an operation, a double input
and a borrowed output. It never keeps the output pointer. A step
saves only live scalar registers at each pause, with up to 16 slots and
32 pauses. The collector walks the record, a delegated child and any
rejection object. A lower quota cannot strand existing frames.

| Mode | First execution | How the host advances it |
|---|---|---|
| `generator` | First request | Send `NEXT`, `THROW` or `CLOSE` through `lumen_v1_resume`. |
| `coroutine` | First request | Resume the outer owner. A delegated child advances before its caller. |
| `task` | Factory call | Resume after the host event and observe through `lumen_v1_task_result`. |
| `promise` | Factory call | Enqueue a host completion once. Drain jobs at the checkpoint before the next JS event. |

A plain value at a JS await queues a job even if already available. A
parameter declared `awaitable` is an unresolved host event token in a
double lane. It cannot participate in guest arithmetic. The host keeps the
frame owner and associates it with its event. `lumen_v1_paused` returns
the current reason and token without invoking guest code. Enqueueing never runs the
continuation. `lumen_v1_poll_jobs` returns the number invoked and reports
`SUSPENDED` while more work remains. A last owner can run close cleanup.
Install `lumen_v1_set_unhandled` for unobserved rejection diagnostics.
No callbacks run from a collector destructor. Close the context only after
the queue is empty and all external counts have been returned.

## Phase 8. Coverage

Pin each source suite and record a complete inventory. Keep intended status,
diagnostic expectation, review evidence and target selection in the manifest.
Keep actual results keyed by test identity, platform and build separately.
Fail on missing or renamed cases, duplicate IDs, missing guest results for
required tests, and unreviewed exclusions. List unfinished cases explicitly.

Expand one adapter capability at a time. Record a positive result, a negative control, an edge case and
the linked cost of each promotion. Use DS and GameCube for opposite byte
orders, then the remaining assigned targets. Keep the full upstream
inventory distinct from the smaller feature fixture.

### Classifications, evidence and costs

The [language plans](../examples/console-gc/conformance/README.md)
combine a pinned, sorted inventory with explicit required and excluded
IDs. A digest covers the exact set still pending. Changing a source list
therefore requires a review even when the new cases cannot compile. The
normal CI gate checks every assignment. A release check additionally
requires an empty pending set. Local script hashes cover the expected
outputs and shared fixtures. Shared inventories retain separate results
for each language.

An example is credited only to the frontend and ABI that ran it. A
projected numeric assertion from Test262 is useful differential evidence
for that expression. The original script stays pending until the native
runner executes it with its harness. The summary distinguishes these
two columns. ELF symbol sizes count an entry's own body. Use the paired
linked images to account for callbacks, storage and shared helpers.

### Closed math

The math functions use the `lumen_math_` ABI. The target selects `aot-math`
and, for JavaScript Number rules, `aot-number-math`. The latter reuses the
hosted conversions, signed zero, tie rounding, integer multiplication and
exponent rules in `lumen-common`. Both profiles can link without an allocator.
IEEE minimum and maximum reduce already evaluated operands in order using
`lumen_vm::numeric::Extremum`.

## Phase 10. Packed numeric modules

The optional `lumen-vm/portable-package` feature adds an owning loader
above `bytecode::portable::Program`. It needs an allocator for the decoded
module. Plain `portable-interpreter` continues to work on caller-provided
word slices and frames without an allocator. `portable-package-builder`
adds the producer. No option here selects the JIT, parser, OS, heap or GC.
Use `default-features = false` for a freestanding consumer.

The section table, fixed-width reader, variable-length integer rules and
writer live in `lumen-common::image`. Existing hosted readers keep their
`lumen_common::aot` imports. The fixed table uses two stack arrays and
checks the count before reading a descriptor. Hosted and fixed readers
apply the same rules for bounds, header overlap, empty sections and
payload overlap. The VM computes the op fingerprint from the same
opcode table as hosted images. A constant numeric layout lets the target
omit the opcode names.

The binary is a format-6 container with a distinct codec and four
contiguous little-endian sections in this order.

1. The manifest declares a module ID, adapter ID and version, layout ID,
   state field count, generation, ABI, service mask, single-frame depth
   policy, maximum register count, total staging requirement and expected
   dependency interfaces. A checksum covers the manifest and all three
   payloads. Treat the producer as trusted.
2. Sorted entries carry stable nonzero function IDs, body versions,
   argument, capture and frame counts, entry kind and a word range.
   The current numeric ABI uses binary64 arguments, captures, state
   and one binary64 result.
3. Contiguous instruction words belong to exactly one entry each.
4. The constant pool owns binary64 bit patterns, including signed zero.

`Module::cost` checks the envelope, configuration and simultaneous byte
requirement. `Module::load` also allocates the decoded arrays fallibly
and validates each body, even if never called. This includes auxiliary
word boundaries, register definitions and bounds, constant indices and a
single terminal return. A jump, call, handler or language extension
outside the profile rejects the whole module. No compressed or AST
section is accepted. There is no decompression workspace.

The staging allowance covers the input, 16 bytes per dependency,
32 bytes per entry, four bytes per word and eight bytes per constant.
A host separately reserves fixed stack space, the module descriptor,
allocator metadata and a register buffer. Dispatch borrows the caller's
frame, copying arguments, captures and the state snapshot in that order.
No nested bytecode frame or implicit service lookup occurs. The caller
owns the state and decides whether to apply a result.

## Phase 11. Replacing a numeric module

`portable-reload` adds `bytecode::portable::package::reload::Slot` above
the optional package reader. `portable-generator` adds suspension and the
existing `exec::Coroutine` state machine. Either works independently. Use
both when a parked generator should survive publication. Neither brings
the package writer, hosted VM, JIT, OS, heap or collector onto the target.

The host installs a whole module in a single-owner slot. Its native
callers resolve a stable `Key` on each transition into bytecode. There
are no cached code addresses or inlined calls across that boundary.

1. `Slot::install` verifies the initial package against `Policy`, reserves
   all retirement descriptors and enforces `Budget` before execution.
2. `Slot::stage` borrows the new bytes only for the duration of the
   call. The returned `Pending` owns its decoded arrays. It requires the
   same identity, adapter, ABI, services, dependencies, layout, function
   IDs and signatures, including capture and frame sizes. The generation
   and every body version must strictly increase. One pending version may
   exist at a time. Dropping it discards all changes.
3. The host chooses a point between calls. It holds a
   `Slot::native_borrow` guard for the lifetime of each external raw
   borrow. `Pending::publish_at_safe_point` fails if a guard remains or
   retirement space has run out. Publication swaps the complete module
   without allocating. This API has one owner thread.
4. New calls see the published generation. `Slot::bind` pins the code and
   copies its binary64 captures. `Slot::generator` pins the code and owns
   the complete register bank, including the state snapshot. Its first
   `Next` starts execution. Subsequent `Next` values become the result of
   a single-value `Yield`. A forced return or throw finishes it. The
   ordinary instruction verifier checks every suffix before publication.
5. The last pin releases a retired module. A dropped or finished generator
   releases both its registers and its pin. If any pin outlives the allowed
   overlap, another update can fail. The old entry remains callable.

The dynamic byte budget includes the descriptor table, live and retired
decoded arrays, capture and frame banks and the staged arrays. Decoding
also charges the incoming bytes. `Usage::peak` includes that transient
reservation. `Usage::resident()` reports requested live payload bytes.
Reserve stack space for handles, the slot and the host call frame
separately. Account separately for the allocator's own metadata, padding
and unreclaimed space in an arena. The `owners` and `retired` limits
bound handle counts and the number of pinned old generations.

This developer interface accepts trusted numeric bytecode. The host owns
its state, chooses whether to apply returned values and decides when to
publish. Changing a live layout requires an explicit host decision outside
this interface. Failed publication cannot undo external side effects.

## Numeric collection keys

The target selects `aot-number-map`. The same ordered table
backs interned keys and binary64 keys with separate handle kinds. The
hosted JS collections and the freestanding helpers share numeric key
normalization. Reservation and replacement use the table's existing
bounded, linear lookup. A replacement succeeds even at capacity.
A failed lookup leaves the output intact and reports `MISSING`.
