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
  index policy. A fixed CIL array cannot stand in for a dynamic JS array.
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
| `aot-array` | Counted heap and inline tail | Sixty-four doubles per vector. Dynamic indices use checked access in CIL. |

These are explicit limits of the first ABI. Native literal accesses to
dense lists require proof that the index is in range. Python rejects
floating indices. A Lua table hint alone cannot prove a list. A CIL
constructor that runs user code needs managed call lowering. A record
allocated by this initial CIL adapter stays local to the function.

The CLI flag `llvm-managed` forwards the compiler capability only to
selected frontends. It requires no target heap in the generated image
unless the program imports a managed service. A forward-only managed
function reserves one pointer slot per allocation site, up to 16, and
a shared eight-byte result scratch slot. Each owner is initialized to null
and cleared before release. A failed operation skips the public result
write. Source-level backedges require a separate lifetime proof.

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

The host compiler adds `llvm-control` to the selected frontends through
weak feature forwarding. The target independently selects `aot-call` for
callbacks and receiver tables or `aot-exception` for thrown values. Calls
need `aot-record` for their counted environment. Throwing numbers uses the
context alone. A thrown object adds one count until a catch transfers that
count or the host discards the exception.

A local body takes context, environment, two double lanes and a result
address. A checked signature identifies how many lanes are live. The
root keeps its declared user arguments. A direct factory returns one
owned handle in place of the number. The common emitter visits callees
first, refuses cycles and caps the graph at 64 bodies and 32 generated
frames. Callbacks also check dynamic depth on the context. A signature
mismatch or exhausted budget leaves the caller's slot untouched.

The initial adapters accept captured parameters and a single enclosing
scope. JS and TS use shared mutable cells. The Lua and GDScript adapters
require a proven parameter snapshot. Python uses the existing code
object and cell layout. Numeric JS throws and calls enter the original
bytecode handler targets. Helper failures that have no matching language
payload return to the host. A native table test uses an existing receiver
to check slot identity, shape and signature independently of construction.
These limits exclude arbitrary dynamic lookup and general exception
objects at compiled catch sites.

## Phase 7. Suspension

Reuse the VM coroutine state transitions. A suspended frame owns its saved
values, resume point and optional caller. A host holds the outer owner.
No raw borrowed address crosses a pause. A context limits live frames and
queued continuations. Reject a second resume while a frame is running.

For an async return, publish an owned task or iterator and return normally
to the caller. For a nested yield, suspend the caller chain and resume the
innermost frame first. The host chooses poll points and the work allowance.
JS jobs resume at a microtask checkpoint. Python coroutine creation is lazy.
The Lua adapter propagates a nested yield. CIL can use its compiled state
machine. Synchronous entries acquire no frame.

Compare event order with each hosted reference. Exercise a caller continuing
before completion, cancellation, a rejected continuation, unobserved errors,
cleanup on close, collection at every pause, exhaustion and recovery.

### Frame ABI and host contract

Enable `llvm-suspension` on the driver and `aot-resume` on the target.
Add `aot-jobs` on the target for promises and a bounded FIFO. The
`llvm-delegation` driver feature adds nested suspension to `llvm-suspension`.
Link `aot-delegate` for programs that import `lumen_v1_delegate`. The two
target extensions are independent. None enables a JIT, frontend or OS. The host supplies
the context, a frame limit within its live-object limit, and
any queue capacity before invoking a factory. A limit of zero deliberately
refuses the corresponding resource. A normal small record and a frame use different
slab classes. The compiler asks `lumen_v1_frame_bank` to reserve a record
in the frame class. This trades padding in small records for one shared
chunk even with multiple live calls. Ordinary records keep their compact
slots. The context tracks completed frames until their last owner goes away.

The export description adds `managed: true` and a `resume` value. The
factory takes a context, double arguments and an empty handle output. It
creates one record and a counted frame. The private step receives that
record, the frame, a local program counter, an operation, a double input
and a borrowed output. It never keeps the output pointer. Generated code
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

The initial adapters accept straight-line scalar segments. They reject
unproved branch targets, general handlers across pauses, unsupported live types,
and escapes of a host token. The CIL adapter checks both paths of a closed
`Task<double>` builder with one pending await and a scalar continuation.
It verifies framework type and method identities, exact field use, the
handler and all branch targets. Additional side effects require another
lowering.

For delegation, JS and TS accept `yield* child(x)`, Python accepts
`yield from child(x)` and Lua and Luau accept a direct call to a local
function that can yield. This needs an immutable binding, one double
argument, a known fresh child and an acyclic graph. The exported depth
includes the deepest delegated call. Suspended callers keep their own live
registers. Only the outer frame can be resumed by its owner.

A separate generator case handles `try` around a single yield of an
argument, followed by an unconditional scalar return in `finally` (or
a scalar throw in JS). Once suspended, send, close and throw all continue
through that final statement. Closing before first entry skips it. The
compiler rejects a second pause, a conditional cleanup and delegated
cleanup. Unknown iterator hooks and indirect Lua calls remain unsupported.

## Phase 8. Coverage

Pin each source suite and record a complete inventory. Keep intended status,
diagnostic expectation, review evidence and target selection in the manifest.
Keep actual results keyed by test identity, platform and build separately.
Fail on missing or renamed cases, duplicate IDs, missing guest results for
required tests, and unreviewed exclusions. List unfinished cases explicitly.

Start with closed CIL instantiations and bounded metadata. Account for each
body and keep the open-generic diagnostic. Expand one adapter capability at
a time. Record a positive result, a negative control, an edge case and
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

### Closed instantiations and length

The CIL adapter reuses the type system's exact signature, constraint and
body resolution. Graph identity includes the instantiated owner and
method arguments through their resolved method ID. Two calls with the
same displayed method name can therefore use different instantiations.
The current subset requires concrete numeric layouts even for generic
arguments absent from the returned value. Open definitions and reference
arguments requiring a runtime dictionary stay unsupported.

A length operation requires known text and an exact language binding.
The CIL adapter checks both paths for the framework getter, since a
definition and an internal call have distinct callable caches. It
preserves the signed int32 result through the common numeric conversion.
Metadata literals retain embedded zeros. Unpaired CIL surrogates need
a wider input representation and fail compilation. Python checks the
closed declaration set before accepting the built-in, and GDScript
checks its static scope. The text service applies the unit convention
chosen by the adapter. The hosted oracle and guest use the same inputs.

### Closed classes, bound calls and handled failures

A JS or TS class with one numeric field uses the same fixed record
as CIL. The adapter verifies its constructor before it allocates the
record. The numeric field update follows the ordinary add and store.
String append needs a different proof. A method that never observes
its receiver can use a stateless binding. In Python the class must
have a plain undecorated method. In Lua the table must be a fresh
local with a single method and the same key at definition and call.
Its lexical upvalue still uses the shared closure environment.

For CIL the adapter checks the receiver, constructor, bridge and
interface signature. The type system resolves the virtual slot,
including an explicit interface implementation. A closed delegate
can instead use one double in a compiler-created display class.
The compiler translates the selected method body normally. The
binding and call use the VM's existing closure ABI. Within a method
call window the compiler tracks the binding site across block
arguments, so two SSA names for the same handle remain a pair.
No binding-site table is needed in the guest.

A second form covers handlers which test a number, construct an
error and discard the caught value. Each frontend proves the exact
handler and its language's binding rules before using this form.
Python and CIL carry an opaque object. Lua and Pascal carry a literal
message. The throw still transfers an owner to the context. The
catch claims and releases it. A failed allocation bypasses the
language catch and preserves the caller's output. The shared register
analysis follows the exceptional successor before a successful call
would define its result. Values used only by the catch stay live.

These proofs do not cover arbitrary instance layout, mutable method
tables, exception inspection or general stack unwinding. The compiler
rejects unproved operations. The negative programs and accepted
programs share a source fixture wherever a single edit distinguishes
them.

### Closed scripts

The optional `llvm-script` compiler feature enables `aot-script` in
the bundle reader and JS frontend. It accepts a whole declaration-free
script of direct calls to typed native imports. Parameters are closed
numeric expressions. The parser sees the complete source in the
requested mode and the usual TS erasure runs for a `.ts` file.
An immutable namespace member can be resolved to a dotted import.
The language compiler emits ordinary bytecode for the argument
expressions and calls. A unary plus requires a proven double. A normal
script entry returns zero. The host can observe each import invocation.

This is deliberately small. A spread, indirect call, binding mutation,
unknown namespace or unsupported trailing statement rejects the entire
script. Test262-specific logic belongs to the test harness. The tests
link the numeric SameValue comparator already used by the projection
driver and execute both modes. The hosted oracle uses the upstream
assertion implementation. Only a complete, matching original-script
artifact can count towards a reference assignment.

### Typed output and method identity

The `llvm-output` compiler feature enables exact signed integer sinks
only in the selected frontends. Each `output` binding is an explicit
non-reentrant, non-throwing call by value. The closed graph represents
the target as a typed reference until the call checks the input register.
Other imports in the same manifest do not select this mode. GDScript
checks the class from the original parse and the implicit nil return.
CIL resolves the actual framework method or internal call by identity.
A dead receiver or command-line argument vector has no C parameter or
initial register. An attempt to read it fails compilation.

The independent `llvm-fnptr` option keeps a private method identity
through CIL `ldftn` and register moves. Resolving `calli` requires a
static managed signature over `int32`, the same arity and the exact
method body. No integer address escapes. The optimizer may inline the
resolved target. Dynamic selection, unmanaged calls and changed
signatures are outside this subset.

Only the test archive enables `integer-output` to format a signed
integer into at most 20 bytes and one line ending with the existing
`lumen-common` buffer. The runtime does not acquire a console service.

### Closed math and literal arguments

The optional `llvm-builtins` feature forwards `aot-builtins` only to
selected compilers. The compiler reads names and arities from the
macro that declares the target math functions. Simple unary operations
and binary32 rounding use LLVM operations. Library calls use the
`lumen_math_` ABI. The target selects `aot-math` and, for JavaScript
Number rules, `aot-ecma-math`. The latter reuses the hosted conversions,
signed zero, tie rounding, integer multiplication and exponent rules in
`lumen-common`. Both profiles can link without an allocator. IEEE
minimum and maximum reduce already evaluated operands in order using
`lumen_vm::numeric::Extremum`. No-argument reductions use the same
identity as hosted JavaScript.

Each frontend checks binding identity, arity and semantics. For
example, closed Python calls accept selected functions imported from
the built-in math module. A reassignment, a relative import, or a call
that needs Python domain exceptions falls outside that path. Script
calls can also resolve immutable JS math and number constants. An
unproven coercion or a mutation of the built-in environment rejects
the script.

An explicit trailing `bytes?` in a numeric script import permits one
literal argument. The compiler deduplicates its encoded bytes and
passes a read-only pointer and a 32-bit byte count. The callee must
consume the borrow synchronously. An omitted literal is empty, an
embedded zero is data and a computed message is rejected. Test262's
comparison and any reporting remain in the test fixture.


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

`llvm-number-map` enables `llvm-managed` and the optional `aot-map-lowering`
proof in the VM compiler and selected JavaScript or CIL frontend.
The target selects `aot-number-map` independently. The same ordered table
backs interned keys and binary64 keys with separate handle kinds. The
hosted JS collections and the freestanding helpers share numeric key
normalization. Reservation and replacement use the table's existing
bounded, linear lookup. A replacement succeeds even at capacity.
A failed lookup leaves the output intact and reports `MISSING`.

For a new local `Map` or `Set`, a closed JavaScript or TypeScript function
can call `set`, `add`, `has`, and `get` on the matching receiver and read
`size`. A numeric `get` requires a prior write to the same object and
key in straight-line code. An unknown key would require an `undefined`
result. An unproved call, an iterable constructor or a shadowed binding
is rejected. The compiler counts insertion sites as an upper bound and
rejects loops and more than eight sites. Multiple aliases share one owner.

CIL uses the closed framework `Dictionary<double, double>`, its parameterless
constructor and default comparer. The indexer, `ContainsKey` and `Count`
require framework method identity and exact signatures. A missing indexer
read leaves via the managed error status. There is no `Add` specialization
because it must reject duplicates. A custom comparer, an open type or
another key representation needs separate proof.

## Closed lists and numeric reductions

`llvm-list` forwards `aot-list-lowering` to the selected CIL frontend.
A single fresh `List<double>` with its default constructor can use `Add`,
`Count` and the indexer. The compiler verifies the framework type, method
signature and exact argument window, then counts insertions in straight-line
code. It allocates a fixed vector through `aot-array`, with up to 64 slots.
Aliases use the same increasing prefix length. Both reads and replacements
reuse the dense index proof, so even a constant index within capacity
must already have been initialized. A branch, a nonliteral index, a
removal, or a call that could expose the list needs a wider proof.

`llvm-linq` adds `aot-linq` in CIL and `aot-sum-lowering` in the compiler.
Only the direct `Enumerable.Sum` and `Enumerable.Average` overloads on
`IEnumerable<double>` from the selected framework directory are eligible.
On target, `aot-array-sum` extends `aot-array` with a checked read of
the initialized prefix in enumeration order. The accumulator starts at
positive zero. The compiler divides by the proven nonzero length for
`Average`. Empty averages require an exception and are rejected here.
The implementation calls no enumerator or delegate and allocates no
intermediate buffers.
