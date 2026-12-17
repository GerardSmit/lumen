# Parallel execution and browser interop in Lumen

**Status — design proposal.** The API names and protocols below are illustrative.
The [current implementation](#current-implementation) section describes what exists.
No change to the default execution model is required to adopt the first milestones.

## Decision

Use a pool of independent runtimes for CPU work. Keep each runtime on its owner
thread and send it a module, an export name and data. A language can schedule
many local coroutines on each worker. Two workers can execute simultaneously
even while every individual JavaScript agent remains single-threaded.

Keep the browser page free to answer worker requests. Use asynchronous messages
in both directions. Use WebAssembly JavaScript Promise Integration (JSPI) when a
Wasm caller needs a synchronous-looking result from an asynchronous host operation.
A normal JavaScript caller can already use `await`.

Treat shared objects and migration of suspended coroutines as separate, later
capabilities. Neither is required to deliver parallel execution. Both need
language-specific safety guarantees.

| Requirement | Mechanism | What the caller observes |
| --- | --- | --- |
| Overlap I/O | Existing event loop or language coroutine | Usual async ordering |
| Run CPU work on several cores | Native threads or Web Workers | Independent jobs and explicit results |
| Call the page from a worker | Named host operations over a message port | A Promise or a suspended guest call |
| Preserve a synchronous Wasm stack | JSPI at an eligible Wasm boundary | Host stays responsive during the wait |
| Share large data | Transfer ownership or explicitly share a buffer | Detachment or synchronized access |
| Share ordinary managed objects | Future language-specific shared heap | Requires a specified memory model |

**Non-goals for the first release.** No automatic parallelization of promises,
arbitrary closure serialization, blocking page joins, transparent movement of live
VM stacks, or changes to the meaning of C# locks. This design does not require
every language to target the browser.

## Current implementation

| Area | Evidence and consequence |
| --- | --- |
| Platform | [Scheduler and reactor](scheduler.md) provide native threads, blocking jobs, timers and parking. The default wasm32 scheduler cannot spawn threads. Worker creation belongs in the browser host. |
| VM | A [VM thread](../crates/lumen-vm/src/bytecode/thread.rs) owns execution frames. Its name says nothing about OS scheduling. The [embedding contract](embedding.md#the-engines-at-a-glance) describes thread-affine engines. |
| LLVM | The [hosted loader](llvm.md#embedding) registers code on the execution thread. See [LLVM execution on workers](#llvm-execution-on-workers) and the [implementation milestones](#llvm-implementation-milestones). |
| JavaScript | [Native workers](native-workers.md) already have ports, realms and backend-specific execution. The [native runtime](../crates/lumen-runtime/src/worker.rs) spawns OS threads. [Structured clone](native-clone.md) supports transfer and shared buffer backing. |
| C# / IL | [Runtime async](../crates/lumen-cil/src/async_rt.rs) suspends coroutine frames. [Managed threads and waits](../crates/lumen-cil/src/corelib/natives/threading.rs) use a cooperative queue. A passing `Parallel.For` result test alone does not demonstrate overlap. |
| Browser | The [example](../crates/lumen-wasm/example/runtime-worker.js) hosts Wasm in a worker. For synchronous host calls the [bridge](../crates/lumen-wasm/js/bridge.js) blocks that worker on a shared buffer while a helper performs the operation. JSPI is contemplated in the [browser design](browser-runtime.md), but the bridge does not install it. |

The browser helper solves a specific problem with synchronous operations such as
remote file reads. It is not a general dispatcher for page callbacks. The current
[runtime session](../crates/lumen-wasm/src/runtime.rs) exposes mutable entry points
including `eval`, `tick` and `pushEvent`. The [host driver](../crates/lumen-wasm/js/host.js)
expects their results immediately. Changing only the helper to return a Promise
would break that contract.

## Execution and ownership

A **job** is a request with an entry point and input. A **worker** is an execution
resource. A **session** owns language state, including its heap and event loop.
A **coroutine** is a resumable computation within that state. An **agent** here
means a JavaScript execution context with its own sequential execution order.
Keep these identities separate in scheduling, logs and debugger views.

```text
                              host
                  admission, routing, cancellation
                     /                       \
          native thread or Worker    native thread or Worker
              session A                  session B
              local heap                 local heap
              ready A1, A2               ready B1
              parked A3                  parked B2, B3
                     \                       /
                 messages, transfers, shared bytes
```

Many coroutines can share a smaller set of workers (M:N scheduling). Initially
each coroutine stays on the worker where it began. The pool balances unopened
jobs. A worker waiting for I/O may run another eligible local task only when
the language permits it. A CPU loop with no yield point occupies its worker.
No fairness or preemption guarantee follows from creating a coroutine.

### Responsibilities

| Owner | Proposed responsibility |
| --- | --- |
| `lumen-os` | Native execution resources, wakeups and timers. Keep bounded blocking I/O capacity separate from long-lived CPU workers. |
| `lumen-host` and `lumen-runtime` | Admission limits, worker lifecycle, message endpoints, cancellation and authorization. Reuse existing worker and clone machinery where applicable. |
| `lumen-vm` | Local suspension, roots, safe points and owner checks for languages using its execution loop. Supply interfaces that other interpreters can adapt. |
| Language runtime | Decide what may run concurrently, when to drain microtasks, how to propagate exceptions and which state can be shared. |
| `lumen-wasm` and browser JS | Create Workers, route page operations, select suspension backend and serialize entry to each session. |

A shared scheduling policy need not force all interpreters onto one frame layout.
Only owned data and supported handles cross a worker boundary. Never send a raw
VM value, Rust reference, native stack pointer or browser DOM handle. Create and
destroy thread-affine engines on their owner. Keep three decisions independent:

1. **Placement.** Can a queued job run anywhere, or must it return to a specific owner?
2. **Sharing.** Does it own a private heap, share specified bytes, or use a managed shared heap?
3. **Suspension.** Can it return a Promise, park a VM continuation, or suspend a Wasm activation?

### Language contracts

| Language | Preserve by default | First parallel path | Further work |
| --- | --- | --- | --- |
| JavaScript | Run-to-completion in each agent, existing promise and microtask ordering | Standard Workers and explicit module jobs | Opt-in shared data types |
| C# / IL | Existing cooperative waits and task continuations | Explicit isolated assembly entry points with copied data | Shared managed heap for ordinary delegates, threads and `Parallel.For` |
| Python | Interpreter ownership and the existing [GIL](languages/python.md) | Independent interpreter jobs after checking extension and process-global state | Verify lock scope and CPU overlap before advertising multicore Python |
| Luau | Local coroutine and runtime ownership | Independent actors with mailboxes | Explicit sharing rules for host objects |
| GDScript | Owner-bound signals, object identity and await | Pure data jobs, return scene changes to the owning thread | Host-specific object affinity checks |
| Pascal | Existing sequential execution | Independent compiled entry points after an adapter exists | Define unit initialization and global state lifetime |

An adapter must declare its capabilities. A language without an adapter keeps
its current behavior. In particular, copying a C# delegate's captured state into
another heap would change observable writes, type identity and exceptions.
Do not implement ordinary `Task.Run` that way. Likewise, a JavaScript
`Promise.all` aggregates results and never implicitly schedules CPU jobs.

## Proposed JavaScript API

Keep `Worker` and `node:worker_threads` compatible with their hosts. Offer
`lumen:threads` as an explicit convenience module. The first version uses module
exports so callers can see what crosses the boundary. All joins are asynchronous.

```js
// main.mjs
import { Thread } from "lumen:threads";

const analysis = new URL("./analysis.mjs", import.meta.url);
const pool = Thread.pool({ size: 4, maxQueued: 64 });
try {
  const sums = await pool.map(analysis, "sumSquares", [[1, 2], [3, 4]]);
  console.log(sums); // [5, 25], in input order

  const job = pool.start(analysis, "sumSquares", [5, 6]);
  console.log(await job.join()); // 61
} finally {
  await pool.close();
}
```

```js
// analysis.mjs
export function sumSquares(values) {
  return values.reduce((sum, value) => sum + value * value, 0);
}
```

| Proposed operation | Contract |
| --- | --- |
| `Thread.run(url, name, input, options?)` | Submit to the host's default pool and return a result Promise. |
| `Thread.pool({ size, maxQueued })` | Limit workers and waiting jobs. The host can impose a smaller budget. |
| `pool.start(url, name, input, options?)` | Return a handle with `join()` and `cancel()`. Repeated joins observe the same outcome. |
| `pool.map(url, name, inputs, options?)` | Submit lazily within capacity, preserve input order, stop submission on first observed error and request cancellation of siblings. |
| `Thread.onMain(operation, input, options?)` | Request an explicitly registered host operation. The result is a Promise. |
| `pool.close()` | Reject new submissions, drain accepted jobs and release resources. Repeated calls share completion. |

Use ordinary `Promise.all` over calls to `Thread.run` for heterogeneous jobs.
A separate `Thread.all` adds little initially. An input may be cloned, an
`ArrayBuffer` may be transferred via `options.transfer`, or a supported
`SharedArrayBuffer` may be shared. A transfer detaches the sender's buffer on
successful handoff. Reject unsupported functions and host objects before
dispatch. Validate capacity before accepting ownership. A later worker failure
cannot restore a detached buffer.

Workers can retain module globals between jobs. Reuse sessions only within the
same application and permission context. Require a fresh session for isolation
between tenants. A pool is not a security sandbox. Limit outstanding bytes as
well as job count, and reject oversize messages before allocating a second copy.
Expose capability information such as worker availability, effective pool size,
shared-buffer support and suspension backend. An explicit parallel request on
a host without workers should fail with `UnsupportedError`. A caller may opt
into a documented sequential fallback for pure jobs.

## Browser interop without blocking the page

The dangerous cycle is **page waits for worker → worker waits for page**.
Blocking the page stops message delivery. Suspending the page's Wasm activation
lets the browser dispatch messages. A second cycle remains possible if the
handler needs the very session that is suspended. The dispatcher must be able
to complete the operation independently.

### Example — a worker needs a DOM measurement

The page installs a narrow capability before starting the runtime. In this example
`page` is a proposed host dispatcher written in browser JavaScript, outside the
guest VM. The host grants the worker access only to `layout.width`.

```js
// Browser page, outside the suspended Wasm instance
page.register("layout.width", ({ panel }) => {
  if (panel !== "preview") throw new Error("Unknown panel");
  return document.getElementById("preview").clientWidth;
});
```

```js
// layout.mjs, executed in a worker
import { Thread } from "lumen:threads";

export async function columns({ minWidth }) {
  const width = await Thread.onMain("layout.width", { panel: "preview" });
  return Math.max(1, Math.floor(width / minWidth));
}
```

A caller submits `Thread.run(layoutURL, "columns", { minWidth: 240 })`.
The worker sends a name and data. A closure referencing `document` cannot be
cloned into the page. A callback registered *inside* the waiting guest would
also require re-entry, so it cannot serve this synchronous chain.

```text
Page JS dispatcher       Page Wasm (optional)       Compute worker
        |                       |                         |
        |--- enter ------------>|--- submit job J ------->|
        |<-- Promise -----------|                         |
        |                 [suspended]                     |
        |<---------------------- request R, parent J -----|
        | measure DOM           |                         |
        |----------------------- response R ------------->|
        |<---------------------- result J ----------------|
        |--- resolve J -------->|                         |
        |                 [resumes]                       |
        |<-- final result ------|                         |
```

If page JS starts the job directly, omit the Wasm column and await the job
Promise. If Lumen lives entirely inside a worker, the page needs only the
dispatcher. Prefer this topology for heavy guest code. JSPI yields at marked
waits and cannot make a long uninterrupted CPU loop responsive.

### Message and lifecycle contract

Use a dedicated port per authorized connection. A suggested envelope is
`{ version, session, generation, id, parent, kind, operation, payload }`.
The receiving host derives authority from the port and its registration.
An ID supplied by a guest cannot grant access. Check operation, schema, size
and permissions before calling host code. Never evaluate received source text.

1. Allocate an ID scoped to the connection generation. Install the pending
   resolver, deadline and cancellation listener **before** sending. Remove them
   if serialization or posting fails.
2. Keep host requests and job results independently routable. A pending job
   must never occupy the only slot that can deliver its nested host request.
   Reserve control capacity for replies, cancellation and shutdown.
3. Return a result or a sanitized error with a stable code, message and optional
   diagnostic metadata. Catch host throws and Promise rejections. Never expose
   raw exception objects or privileged stacks to another trust domain.
4. Settle once. Ignore duplicate, stale and late replies. Closing a port or
   losing a worker rejects its pending operations and invalidates its generation.
   Never retry side effects implicitly.
5. Reject known dependency cycles with `WouldDeadlockError`. Track parent IDs,
   session ownership and pool dependencies. For example, a single busy worker
   cannot synchronously join a child queued exclusively behind itself. A page
   handler cannot await entry into the suspended parent session. Bound nesting
   and use deadlines for indirect dependencies the host cannot observe.

A caller can supply `signal` and `timeoutMs`. Cancel queued work before it
begins. For running work, request interruption at safe points and signal pending
host operations. A CPU-bound worker cannot process a cancellation message until
it yields. Report cancellation separately from worker exit and keep capacity
charged until execution stops. Only terminate a disposable isolated worker
when policy allows. Cancellation cannot undo host writes. Reject joins with
`AbortError`, `TimeoutError` or `WorkerLostError` as appropriate.

### JSPI integration

[JSPI](https://v8.dev/blog/jspi) pairs a suspending Wasm import with a
Promise-returning wrapper around a Wasm export. Suspension preserves that
activation on its original agent. It does not move a coroutine between threads
or create another core. The following is a minimal ABI sketch for an export
`run(i32) -> i32` calling an import `request(i32) -> i32`. The integers refer
to host-owned request and result records.

```js
const hasJSPI = typeof WebAssembly.Suspending === "function" &&
                typeof WebAssembly.promising === "function";

async function createSuspendingRunner(compiledModule, imports, dispatcher) {
  if (!hasJSPI) throw new Error("JSPI unavailable");
  const request = new WebAssembly.Suspending(async id => {
    try {
      return dispatcher.storeResult(await dispatcher.request(id));
    } catch (error) {
      return dispatcher.storeError(error);
    }
  });
  const instance = await WebAssembly.instantiate(compiledModule, {
    ...imports,
    lumen: { ...imports.lumen, request },
  });
  return WebAssembly.promising(instance.exports.run);
}
```

This sketch assumes a compiled `WebAssembly.Module`. The actual integration
needs these changes:

1. **Define an import at instantiation.** The current
   [browser binding](../crates/lumen-host/src/browser.rs) dynamically invokes a
   JS method via `Function.apply` and expects a `Uint8Array`. Add a dedicated
   Wasm import and a supported loader hook or generated adapter. Wrapping the
   ordinary `host.syncCall` method alone cannot mark the Wasm import.
2. **Wrap eligible raw exports.** Ensure only Wasm frames lie between the
   promising export and suspending import. A Wasm → JS → Wasm trampoline in
   that interval prevents suspension. Audit callbacks, generated bindings and
   any JIT transitions. Mark unsupported paths explicitly. Verify a real
   suspend/resume round trip at initialization before selecting the backend.
3. **Own the data.** Snapshot input before suspension. Keep response records
   alive through resume, translate a tagged result into the guest's return
   value or exception, then release the handle. Refresh memory views after
   possible memory growth. Never retain a borrowed JS view into mutable guest
   data across an await.
4. **Adapt the driver.** Offer an async session facade for all entry points
   that can reach the import, including module loading and event delivery.
   Resolve the outer Promise before consuming the returned status. Keep the
   existing synchronous facade for configurations guaranteed never to suspend.
   Do not silently change a call's return type based on browser support.
5. **Protect the session.** Initially allow one active guest invocation per
   Wasm instance and isolate instances with thread-local host state. Queue
   timer ticks, fetch events, socket events and new evaluations while busy.
   Keep the page dispatcher and pending host resolvers outside that queue.
   Release the busy flag on success or failure. Recompute timers and deliver
   queued work in language order. Include suspended calls in idle accounting.

```text
idle -> running -> suspended -> running -> idle
           |           |            |
           +-----------+------------+----> closing -> closed
```

During a synchronous guest operation the session remains logically busy across
suspension. Other agents and browser tasks may proceed. Ordinary guest `await`
still follows its language's scheduling rules. Do not hold a lock needed by
the responder, an interior mutable borrow needed by callbacks, or an unrooted
heap reference across suspension. Retain the session until outstanding Wasm
activations unwind. On shutdown, settle pending imports with a cancellation
result before freeing memory. A trap that leaves state uncertain retires the
instance.

### Backend selection

| Host conditions | Parallel jobs | Wait strategy |
| --- | --- | --- |
| Native host with threads | Dedicated CPU pool | Park eligible continuations, dispatch owner-bound callbacks |
| Browser with Workers and JSPI | Worker pool | Promise messages, JSPI where synchronous Wasm needs to wait |
| Workers without JSPI, shared buffers available | Worker pool | Async messages by default. Existing blocking helper only on a worker with an independent responder |
| Workers without JSPI or shared buffers | Worker pool using cloned or transferred data | Explicit async APIs or resumable VM continuations. Reject unsupported synchronous waits |
| No worker backend | No parallel guarantee | Local async work where supported. Fail explicit parallel requests unless fallback was requested |

Feature-test worker initialization, JSPI and shared memory separately. Browser
[shared memory](https://developer.mozilla.org/en-US/docs/Web/JavaScript/Reference/Global_Objects/SharedArrayBuffer)
typically requires a secure, cross-origin-isolated context. JSPI alone needs no
shared buffer. Sharing Wasm memory additionally requires a compatible build,
atomic instructions and coordinated initialization.

Never use `Atomics.wait`, a spin loop or a nested event loop on the browser
main thread. A blocked worker cannot consume its own message queue either.
The legacy helper must write and notify independently. After a bridge timeout,
retire its channel or use generation-checked replies before reusing storage.
Never switch backends by replaying a partially executed guest call.

## Shared heaps and migration

The [WebKit concurrency experiment](https://webkit.org/blog/7846/concurrent-javascript-it-can-work/)
explores threads that share closures and ordinary objects. The
[TC39 structs proposal](https://github.com/tc39/proposal-structs) explores more
restricted shared data. These are design references. Existing
[Web Workers](https://developer.mozilla.org/en-US/docs/Web/API/Web_Workers_API/Using_web_workers),
[Node workers](https://nodejs.org/api/worker_threads.html) and
[Bun workers](https://bun.sh/docs/runtime/workers) provide a practical baseline
for parallel JavaScript today.

Start with shared bytes and `Atomics` where supported. Prefer partitioned writes,
one writer per region and explicit publication of completed results. Never infer
ownership from an ordinary read of a ready flag. Investigate fixed-layout shared
records before allowing arbitrary closures to capture mutable objects.

### Exploratory JavaScript extension

The following example deliberately needs a **future shared-heap mode**. It is
invalid for the isolated pool above. Use a distinct opt-in module or realm so
code review can identify the changed memory semantics.

```js
import { Thread, Mutex } from "lumen:shared-threads";

const state = { count: 0 };
const lock = new Mutex();
const increment = () => lock.run(() => { state.count++; });

const a = new Thread(increment);
const b = new Thread(increment);
await Promise.all([a.join(), b.join()]);
console.log(state.count); // 2 after both joins
```

Specify visibility at spawn, lock release/acquire and successful join. Here
`lock.run` would acquire asynchronously, run a synchronous critical section
and release even on throw. The thread must await its returned Promise before
completing. Forbid suspension and calls to the page inside the critical section.
A lock around user code alone cannot protect engine internals. Keep DOM and
host handles owner-bound even in this mode. Decide how prototypes, accessors,
proxies, weak references, module globals and promise reaction ownership behave
before exposing shared closures. If these rules cannot preserve existing agent
guarantees, confine the feature to explicitly created experimental runtimes.

### Runtime prerequisites

- **Managed memory.** Define publication and synchronization for each language.
  Register mutators, coordinate safe points and enumerate roots from running,
  parked and suspended stacks. Start with a coordinated stop-the-world collector
  if suitable. Audit allocation, write barriers, pinning and finalization.
- **Interpreter and generated code.** Audit object layouts, property caches,
  shape transitions, reference counts, code publication, invalidation and
  deoptimization. Disable unverified optimizations in shared mode. Include
  interpreter, JIT and AOT execution in the same correctness suite.
- **C# semantics.** Implement real monitor ownership and recursion, wait/pulse,
  interlocked and volatile operations, thread statics, execution context,
  synchronization context, type initialization and exception propagation.
  Dedicated managed threads may need stable identities even when tasks migrate.
  Revisit native callbacks and thread-affine interop before enabling shared work.
- **Migration.** Allow stealing unopened jobs first. A suspended continuation
  becomes eligible only at a verified safe point with transferable roots, no
  native or JSPI stack dependency, no affinity-bound resources and an explicit
  language guarantee. Transfer exclusive resume ownership and guard against
  concurrent wakeups. A pinned continuation can still benefit from other workers.

Sharing Wasm linear memory does not by itself share JavaScript objects, browser
handles or a safely initialized runtime. Shared memory, closure sharing and
migration each need their own capability flag and tests.

## LLVM execution on workers

The scheduler chooses **where** a job runs. The worker's VM chooses **how**
each function runs. A job may enter LLVM code, call an interpreter helper and
resume in bytecode without changing its owner, cancellation token or completion
channel. Use the same pool and admission limits for LLVM and other execution
tiers. Compiling a function alone never authorizes parallel execution.

### What can be reused

The [LLVM backend](llvm.md) has two different contracts. Hosted functions use
the VM frame ABI and runtime bindings. Standalone exports use a C ABI with no
VM frame or import table. Keep that distinction in the job descriptor.

| Execution path | What workers can reuse | What each worker must do |
| --- | --- | --- |
| Hosted, on demand | Trusted program inputs and compile settings | Call `enable()` on the execution thread and compile eligible bodies locally |
| Hosted, cached bitcode | Immutable bitcode bytes | Call `load_bitcode` locally. This path still creates a JIT engine |
| Hosted, native AOT | Compatible library or statically linked code | Call `load_library` or register `lumen_llvm_exports_v1` with `load_native` on each execution thread |
| Standalone kernel | A target-compatible export with a verified signature | Validate inputs, partition data and call the export directly within a worker job |

The [loader](../crates/lumen-vm/src/bytecode/jit/llvm.rs) stores its mode in
thread-local state. Configure it before constructing prototypes. Creating a pool
on an LLVM-enabled parent thread does not configure its children. Pass a trusted
artifact identifier and configuration to worker startup. Never accept native
addresses, library paths or arbitrary bitcode from a guest job.

### Hosted worker lifecycle

1. **Start.** Resolve the host-approved artifact for the runtime build, target,
   CPU features and frame ABI. Load it on the owner thread. Keep the original
   program for initializers, closures, constants and bytecode fallback. A cache
   digest checks compatibility and cannot establish trust.
2. **Bind.** Match prototype shape and the digest of typed SSA, imports and
   layout. Reconstruct helper addresses, inline caches and data pointers for
   this VM instance. Share immutable artifacts only. Keep engine handles,
   mutable caches and bound entries local. Partition pools by loader configuration
   until worker reset and rebinding are verified.
3. **Run.** Preserve guard checks, debugger exits, GC polls and the VM's
   exception and yield conventions. A cache miss or unsupported body follows
   ordinary VM tiering. Report artifact load failures separately from per-body
   misses. Never repeat a job to recover from an exit after observable writes.
4. **Suspend and resume.** On a yield, retain the rooted VM state and arrange
   a single wakeup on the owner. Resume at the VM-recorded continuation using
   the existing [dispatch loop](../crates/lumen-vm/src/bytecode/run.rs).
   A request to continue in bytecode is distinct from a wait for an external
   event. No LLVM coroutine transformation is required for this first path.
5. **Retire.** Stop admission, settle or cancel pending work, unwind active
   frames and drop bound prototypes before releasing their code. A worker
   restart must recreate its own bindings. Never transfer an active native
   stack, a JIT engine or a suspended JSPI activation to a replacement worker.

### Standalone kernels and browser builds

For a numeric reduction, assign disjoint input ranges to workers. Each worker
returns a partial result and the caller combines them in a specified order.
Document rounding differences for floating-point reductions. For pointer-based
exports, validate layout, bounds, alignment, aliasing and buffer lifetime at the
host boundary. Keep writable regions disjoint unless the kernel has an explicit
synchronization contract. Split long kernels into bounded chunks when timely
cancellation is required. A standalone call has no VM polling guarantee.

Hosted VM objects depend on the Rust build's layout. A native VM object cannot
be loaded into a browser Worker. For the browser experiment, start with a
[standalone export](llvm.md#standalone-functions-and-cross-compilation) built
and linked by a Wasm-capable toolchain. Instantiate it in each Worker and
compare results against the native reference. A pure kernel needs no JSPI.
If a future hosted Wasm path calls the page synchronously, verify the entire
[JSPI boundary](#jspi-integration), including generated trampolines, before
enabling suspension. Keep message-based execution available independently.

### Shared memory and optimization

Before enabling shared managed objects, specify the ordering required by each
language operation and verify the emitted LLVM IR and runtime helpers. Cover
atomic read-modify-write, compare/exchange success and failure orderings,
alignment, publication and fences. Audit alias and memory-effect annotations
so optimization cannot treat concurrently mutable data as private. Check
that optimized loops retain necessary safe points and that the collector
can find live references at every supported exit. Route unverified operations
to a verified runtime helper or disable that execution path in shared mode.

For migration, first materialize an owner-independent VM continuation at a
verified exit. Rebind code and helper state on the destination before resuming.
Keep the continuation pinned if it retains native resources or cannot be
reconstructed. Evaluate LLVM coroutine lowering separately only if measured
costs justify a second continuation representation.

## Delivery plan and acceptance criteria

| Milestone | Work | Exit criterion |
| --- | --- | --- |
| 1. Browser round trip | Build the page dispatcher, ports, request lifecycle and async worker path | Page → worker → page → worker → page completes with JSPI and shared memory disabled |
| 2. JSPI prototype | Add one raw Wasm import/export pair, then integrate a real synchronous host operation and the session gate | A guest reads the expected value while the page services a callback. No re-entry or event loss on success, error or cancellation |
| 3. Isolated pool | Add bounded native and browser CPU workers and the module-based JS API | Independent jobs demonstrably overlap on a multicore host. Existing worker and promise behavior stays intact |
| 4. Language adapters | Add capability reporting and an isolated job adapter per supported language | Each adapter passes isolation, lifecycle and differential tests. Unsupported modes fail explicitly |
| 5. Shared execution | Prototype managed shared memory in one language behind a flag | Memory-model, GC stress and generated-code tests pass before enabling other languages |
| 6. Optional migration | Move eligible suspended frames only if profiling shows a benefit | Stress tests prove single resume and correct affinity. Benchmarks justify the added cost |

Milestones 2 and 3 can proceed independently after the messaging contract is
stable. The first useful browser release needs milestones 1 and 3. Include
milestone 2 when synchronous guest interop is required on a JSPI-capable host.
Shared execution remains a separate release decision.

### LLVM implementation milestones

These steps extend the numbered plan above. L1 and L2 cover native hosted
execution. L3 and L4 can proceed independently once the pool contract is stable.
L5 and L6 apply only to shared execution and migration respectively.

| Step | Integration point and work | Exit criterion |
| --- | --- | --- |
| L1. Worker setup | Milestone 3. Add a host-owned loader configuration, initialize each worker and collect per-worker LLVM counters | Two workers execute the same eligible function with distinct instance data. Both record LLVM entries and return their own values after worker restart |
| L2. Hosted execution | Milestones 3–4. Exercise on-demand, cached bitcode, dynamic libraries and prelinked AOT through the same job API | Compare with bytecode for guard misses, exceptions, yields and cancellation. A changed body falls back safely. A prelinked run succeeds with `LUMEN_VM_JIT=aot-only` |
| L3. Standalone CPU jobs | Milestone 3. Register trusted kernel signatures, partition buffers and bound cancellation latency | Show multicore overlap with the CPU trace test below. Check uneven partitions, empty inputs and rejected overlapping writes |
| L4. Browser target | Milestones 1–3. Build a standalone Wasm kernel and run it in Web Workers. Test JSPI separately with a host-calling Wasm fixture | Kernel results match the reference with JSPI disabled. The fixture completes a nested page request without re-entry when JSPI is enabled |
| L5. Shared managed data | Milestone 5. Audit atomic lowering, GC roots, helper effects and optimization assumptions | Publication, contention and collection stress tests agree with the language contract under `--llvm-opt none`, `speed` and `size` |
| L6. Optional migration | Milestone 6. Reconstruct eligible VM continuations and rebind on a new owner | Force a worker change and verify exactly one resume, correct thread-local state and no stale code references. Ineligible frames stay pinned |

Use [LLVM execution statistics](llvm.md#measuring-hosted-execution) on **each
execution thread**. Record the CLI's `vm_entries` counter
([`Stats::entries`](../crates/lumen-vm/src/bytecode/jit/llvm/stats.rs) in Rust)
and outcomes alongside `installed`.
An installation alone cannot prove a worker entered compiled code. Compare
`resumed` (bytecode fallback) with `suspended` (yield), and track guard failures
and exceptions separately. For standalone exports, instrument the host call
directly. Measure loading, compilation, first invocation and steady-state
throughput separately for one worker and several workers.

### Verification

1. **Progress under nested calls.** In a real browser, deliberately defer the
   page response until an unrelated page timer fires. Verify the timer ran
   before the job completed, the measurement reached the worker, the outer
   result arrived once and the waiting guest observed no intervening guest job.
   Test both page-hosted Wasm and the worker-hosted runtime.
2. **Re-entry and failure.** Deliver a timer, a socket event and a second
   evaluation during suspension. Assert that the page handler runs immediately
   and guest events wait. Attempt a callback into the blocked session and a
   nested join on a saturated pool. Expect bounded errors, never a hung test.
   Use an external watchdog so blocking the page cannot disable the timeout.
3. **Transport.** Exercise cloning, transfer detachment, shared bytes, malformed
   payloads, stale generations, duplicate replies, queue overflow, permission
   denial, worker crash, cancellation races and shutdown during a host call.
   Assert zero leaked handles and pending resolvers.
4. **Real parallelism.** On a machine with two available cores, run two CPU
   kernels on distinct workers. Record thread IDs and overlapping execution
   intervals. Compare aggregate thread CPU time against elapsed time or collect
   a multicore scheduler trace. A barrier alone proves concurrent progress,
   not simultaneous CPU execution. Compare against a one-worker baseline.
5. **Compatibility.** Reuse the [browser smoke harness](../crates/lumen-wasm/example/smoke-runner.js)
   and [C# async cases](../crates/lumen-cil/tests/cs/async). Run JS microtask,
   worker, structured clone and Atomics tests plus each adapter's language suite.
   Compare shared C# behavior against .NET, including observable captured writes.
6. **Shared-mode stress.** Force collection at suspension and resume, race
   completion against cancellation, invalidate optimized code under load and
   check thread-local state after every permitted migration. Run race detection
   where available and repeat with randomized scheduling.

Record queue delay, active workers, bytes copied or transferred, callback and
resume latency, page responsiveness, peak memory and cancellation latency.
Benchmark cold startup separately from a warm pool. Compare sequential,
isolated and shared paths on the same input. Track default single-thread
performance separately so an opt-in feature cannot hide a regression.

### Decisions left open

- Which loader integration can expose the raw JSPI bindings without maintaining
  a fork of generated wasm-bindgen code? Prove this with a small compiled module
  and a real `RuntimeSession` call before committing to a public ABI.
- Should explicit shared JavaScript stop at fixed-layout records? Decide after
  measuring representative workloads and reviewing observable race semantics.
- Which language adapters can safely reuse a session across jobs? Document
  process-global state and reset guarantees per adapter.
- Does stealing suspended work improve throughput enough to justify migration?
  Start with queued-job balancing and measure worker idle time first.
