# Native WebAssembly JS API

`WebAssembly` (`Module`, `Instance`, `Memory`, `Table`, `Global`, `Tag`, `Exception`, `JSTag`,
`CompileError`, `LinkError`, `RuntimeError`, `validate`, `compile`, `instantiate`) is one
`lumen_bind` module, `wasm_ops::api` in `lumen-web`, over the decoder, validator, interpreter and
native compiler in `lumen-web/src/wasm/`. No JavaScript glue is involved.

## Publication

`wasm_ops::install` publishes `WebAssembly` through `Ctx::install_lazy_global_group`: the global
is an accessor until first touched, then the namespace object is built with
`install_module::<api::Module>` and replaces it (writable, non-enumerable, configurable). A script
that replaced the global first keeps its value. The Bitnest kernel does not ship the web glue
(no WebAssembly there), so it needs no change.

## Design

- **Store addresses.** All entities live in one `Store` in `WasmStore` (OpState). `Memory`,
  `Table`, `Global` and `Tag` wrappers hold an address; `WasmStore::objects` maps `(kind, address)` to a
  weak wrapper, so a store entity has one JS identity while any wrapper is alive (a re-exported
  imported memory is the same `Memory`, `table.get(i)` is the same function an instance exports).
- **Imported functions.** While wasm runs, the store is outside of OpState. `CtxHost::call_host`
  puts it back for the duration of the JS call. So an import can use every entity, grow a memory and
  call back into the wasm that is running.
- **Functions.** Exported functions are native closures. The address lives in a hidden native
  slot (`FUNC_SLOT`), which `Table.prototype.set` reads to accept only wasm functions.
- **Instances.** `instance.exports` is a prototype getter returning a frozen null-prototype object
  held in a hidden native slot of the wrapper (a traced GC edge, not script-visible).
  `Ctx::freeze_native_object` is the engine-private `Object.freeze`.
- **Errors.** The three error classes are `hint(js(error))` native classes. Their constructors
  return `ErrorInit`, a `CtorRet` that defines an own, non-enumerable `message`; the prototypes get
  `name` and an empty `message` from the module `#[init]`. Native code throws them with
  `error_value`.
- **Promises.** `compile` / `instantiate` take `Value` arguments and return `Promise::ready`, so
  every argument error is a rejection.
- **Streaming.** `compileStreaming` and `instantiateStreaming` are not implemented.

## Exceptions

Both encodings work: the final one (`throw`, `throw_ref`, `try_table`, `exnref`) and the legacy one
(`try`, `catch`, `catch_all`, `delegate`, `rethrow`). `wasm/exn.rs` holds the shared parts,
`wasm_ops/exceptions.rs` the JS objects.

- **How a call fails.** `Abort` has three cases. `Trap` becomes a `RuntimeError`. `Host` is a JS value
  that passes through. `Throw` is an exception. Only `Throw` can be caught by wasm.
- **Tags.** A tag is an address in `Store::tags`. Two tags with the same types are different tags.
  `tag_object` gives each address one JS object, so an exported tag is the same object as the
  imported one.
- **Handlers.** `scan_labels` records the catch arms of each `try` and `try_table` before the function
  runs. Code that does not throw pays nothing for them. `exn::unwind` walks the control stack of one
  function; when nothing matches, the exception leaves the function as its failed result.
- **Identity.** An `Exn` keeps the JS object that JS saw first. A thrown `WebAssembly.Exception` that
  goes through wasm is the same object when it comes out. Its payload is traced by the garbage
  collector.
- **JS values.** Any other value that an import throws is an exception with the tag `JSTag` and the
  value as its `externref` payload. `catch_all` catches it, and it is rethrown unchanged.
- **What wasm cannot catch.** Traps and stack overflows, also after JS caught and rethrew them, and
  the end of a script that the host stops. A trap is marked with a hidden slot. The engine does not
  mark the `RangeError` of a stack overflow, so it is recognized by its message.
- **Native code.** A function with an exception instruction is interpreted. All other functions of the
  module stay native. A native caller sees an exception as a failed call and returns.

Not supported: tables of `exnref`, and the typed reference form `(ref exn)`. A module that mixes both
encodings is accepted. V8 rejects it.

## Behavior

- Wrong argument kinds throw `TypeError` (`validate("x")`, `new Module(5)`, `new Instance({})`,
  a missing or non-object descriptor, an unknown `Global` type, a non-wasm value in `Table.set`).
- `v128` and `exnref` values have no JS form. Reading or writing such a global, and calling a function
  with such a type in its signature, is a `TypeError`.
- `new WebAssembly.Exception` converts its payload strictly: a number for an `i64` is a `TypeError`.
  `stack` is `undefined` unless the option `traceStack` is set.
- Imports follow the JS API: a missing import object or module namespace is a `TypeError`; a wrong
  import kind, a non-callable function, or a mutable global that is not a `WebAssembly.Global` is a
  `LinkError`; a number or BigInt satisfies an immutable global of the declared type.
- `exports` is an accessor on `Instance.prototype` that returns a frozen null-prototype object.
  Exported mutable globals are mutable.
- Errors are real classes with the spec shape: own `message`, prototype `name`, instances of
  `Error`.
- `Table` accepts only `element: "anyfunc"` / `"funcref"` when given.
- Methods and accessors of the interfaces are enumerable (Web IDL), and calling a constructor
  without `new` throws.

## Tests

`crates/lumen-runtime/tests/browser_apis.rs` (`webassembly_*`) covers shape, exports, imports,
errors, entity identity, promises and GC; `crates/lumen-web/tests/wasm_shared_memory.rs` covers
shared memory. `crates/lumen-web/tests/wasm_exceptions.rs` covers exceptions between JS and wasm, and
`crates/lumen-web/src/wasm/exn_tests.rs` covers each exception instruction.
