# Sync non-escaping callbacks

A *sync non-escaping callback* is a function argument that a native calls only while that
native is running, and never stores, returns, or hands to a job. Examples: the callbackfn of
`Array.prototype.map`, a `sort` comparator, a `replace` function, the `JSON.parse` reviver.

The closure passed in such a slot is unobservable once the native returns. An optimizing tier could:

- skip allocating the closure,
- run the callback's body in the caller's frame,
- keep its captured variables in the caller's registers.

Three things exist today: the metadata (§1), which no tier reads, the array method walks (§2), which
do not use it, and in programs compiled ahead of time the definitions of library functions (`ir/definitions.rs`,
described in `docs/lumen-ir.md`), whose bodies are visible to the compiler. The JavaScript bytecode compiler once inlined `array.map(arrow)` and similar calls as a
loop, and the JS-only JIT built on that. Both are deleted; `bytecode/inline_callback.rs` now only
records the realm's `%Array%`. Section 3 keeps the requirements a tier that specializes a callback call
has to meet.

## 1. Metadata: which native parameters are sync callbacks

Query: `Ctx::sync_callback_params(&callee) -> u32`. Bit `i` set means JS argument `i` is a sync non-escaping callback. For a bare fn pointer, use `sync_callbacks::sync_callback_params_of(NativeFn)`. A `lumen_bind::Callback` promises the same. An op that also says what it does with it (`#[op(inline)]`, see
[bind.md](bind.md#natives-that-compilers-can-see-into)) needs no mask: compilers get its body. The query is keyed by native-fn identity, and the mask comes from one of two sources.

**`lumen_bind` ops.** A parameter typed `SyncFn<'call>` sets bit `i` of the op's callback mask (`Native::CALLBACKS`); `Interp::op_info_of` finds it from the fn pointer. `SyncFn` has these properties:

- It borrows the argument for the op call's lifetime.
- It is `!Send`, `!Clone`, and not convertible to `Value`.
- Its only method is `call(ctx, this, args)`.

Taken together, these make the non-escape promise checked by the type system. The macro rejects `SyncFn` on `#[op(async)]`.

**Builtins.** `sync_callbacks::BUILTINS` lists the builtin paths. It is resolved to fn pointers once, at the end of `builtins::install`. The list covers:

- `Array.prototype`: `forEach`, `map`, `filter`, `some`, `every`, `find`, `findIndex`, `findLast`, `findLastIndex`, `reduce`, `reduceRight`, `flatMap`, `sort`, `toSorted`.
- The `mapFn` argument of `Array.from`.
- The same methods on `%TypedArray%.prototype`, and the `mapFn` argument of `%TypedArray%.from`.
- The function argument of `String.prototype.replace` and `String.prototype.replaceAll`.
- `Map.prototype.forEach` and `Set.prototype.forEach`.
- The `JSON.parse` reviver and the `JSON.stringify` replacer. Only a *function* passed as the replacer is a callback; an array replacer is data.

## 2. Array method walks (`bytecode/walk.rs`)

A builtin that calls a function for every element enters the bytecode loop anew each time. For the
methods in `builtins/array_fast.rs` the loop can instead be a small JavaScript function that Lumen IR
compiles once per callback. Its call of the callback then has one callee, so the shared JIT can run the
callback in place and go native in the middle of a long loop.

- Walks exist for `forEach`, `some`, `every`, `find`, `findIndex`, `map`, `filter`, `reduce` (not
  `reduceRight`) and `sort` (a stable merge sort over a list of indices).
- A walk is used only when the callback is a plain compiled function, no debugger is attached, there is
  one realm, the array is an ordinary array with nothing shadowed on its prototypes, and enough calls
  are left or were made (`CALLS`, 200). `sort` needs at least six items.
- The builtin stays in charge: it checks its arguments, makes the result and runs the first calls
  itself. A walk has no line in stack traces.
- At most 128 walks are kept (`KEPT`).

An `#[op(inline)]` native with a callback goes the same way (`walk::body`). Its function comes from the steps that the macro
wrote down, through `lumen_vm::ir::bound`, and does the whole call. It gets the native behind the arguments, and calls it for
everything that the steps do not cover. `Lang::body_call` tells the JIT about it.

## 3. Requirements for a tier that specializes a callback call

### 3.1 The guard is the contract

A specialization of a callback call needs a guard.

- **Identity of the method value** read by the one `Get`. Never key on the property name alone. A user
  can redefine `Array.prototype.map`, and the fallback must then call the user's function.
- **Shape of the receiver**: an ordinary array whose prototype is `%Array.prototype%`, whose prototype
  is `%Object.prototype%`, which rules out a proxy in the chain.
- **Per method**: `map` and `filter` also need pristine species (no own `constructor`,
  `%Array.prototype%.constructor === %Array%`, and the original `%Array%[@@species]` getter).

An inlined loop must also follow the spec step by step: `HasProperty` before `Get`, because a callback
can make holes or define getters; `length` read once; early exit in `some`, `every` and `find*`; and
the `TypeError` of an empty `reduce` with no initial value. `Error.stack` must still show the arrow's
frame and then `at Array.map (<anonymous>)`.

### 3.2 Frame reuse

For a native that is not turned into a loop (`sort`, `replace`, `JSON.parse`, `Map#forEach`):

- **Allocate once.** When a call site passes an arrow literal in a sync-callback slot, give the arrow's
  activation a fixed region of the parent's frame, not a new frame per invocation.
- **Reuse the region.** Because the callback cannot escape, no activation outlives the native call.
- **Recursion is safe.** A callback that calls the *same* native again, for example a `sort` inside a
  comparator, reaches it through a separate call site and so uses a separate region.
- **Stack traces.** Record the region's owner in the frame metadata so the stack walker can still print
  `at <arrow> … at Array.sort (<anonymous>)`.

### 3.3 Closure scalar replacement

An arrow in a sync-callback slot needs no heap closure object, unless the closure itself becomes
visible (`Function.prototype.toString` on it, or a native that passes the function to user code; none
of the marked builtins does that).

Captured variables then become loads and stores of the parent's slots. Captured `let`/`const` keep
their TDZ checks. `this` and `new.target` come from the parent, as for any arrow.

Two conditions:

- **The callee is marked.** The callee at the site must be *guarded* to a native with the parameter's
  bit set. When the guard fails, materialize the closure and take the generic call.
- **Nested closures are the escape check.** A nested closure inside the arrow that captures the
  *arrow's own* bindings needs a real environment.
