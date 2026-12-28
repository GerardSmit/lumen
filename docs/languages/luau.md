# Luau (`crates/lumen-luau`)

A from-scratch Luau implementation built on the shared core from the start: it compiles to the
shared register bytecode, runs on the shared loop and JIT, and keeps its objects on the shared
heap. Its semantics target is upstream Luau release 750 (the vendored conformance scripts are
from that release, commit `d87dca35`).

## Front end

- `lexer.rs`, `parser.rs`, `ast.rs`: the whole syntax, including `const` declarations, if-local
  and while-local bindings (statement and expression forms), string interpolation, `0b` and
  `_` number forms, explicit type instantiation `f<<T>>()`, `export` values, generic
  packs in signatures, `class` declarations and attributes. Type annotations are parsed and
  skipped (there is no type checker), except parameter annotations, which become the bytecode
  type information upstream records (`ast::TypeAnn`, `compile::ParamType`: aliases and
  generics resolved, `T?` optional, host names userdata or one of
  `Options::userdata_types`), recorded with `Options::type_info_level = 1` or in a `--!native`
  module.
- **Attributes.** `@native`, `@checked`, `@deprecated` and `@debugnoinline` are accepted
  (`parser.rs`, `attributes()`); any other name is a parse error (`Invalid attribute '@name'`).
  Only `@native` has an effect: the function is compiled by the shared JIT when its chunk
  loads (`jit::compile_now`, plus `Proto::request_native`: synchronous recompiles, no
  speculation on operands of unknown kinds, so it stays native). A `--!native` header hot
  comment does this for every function of the module. Typed parameters become native-entry
  guards (`Proto::set_param_guards`): a call whose arguments do not match runs in the
  interpreter, as upstream's native code exits to the VM at its entry check. A field read of a
  parameter typed as one of `Options::userdata_types` compiles to `GET_UDATA_FIELD`, which in
  native code asks `Runtime::userdata_access` first (upstream's codegen `userdataAccess` hook).
- `ir/` writes the resolved AST as Lumen IR, and `lumen_vm::ir::encode` turns it into
  `lumen_vm::bytecode` for the runtime. `compile.rs` holds `Options`, the `CompileTarget: Lang`
  trait and the parameter types and class shapes it passes on. `return f(...)` is a `TailCall`
  only with `Options::tail_calls` (off by default, as upstream). `shape.rs` predicts table sizes for empty table literals as upstream's
  `TableShape.cpp` does, which decides `next` order.
- `lumen-luau --disasm script.luau` prints the compiled bytecode.

## Runtime

- `runtime.rs` (`Runtime`, `LuauCtx`): globals, registry, per-type metatables, the native-call
  protocol, the "C stack overflow" accounting (`LUAI_MAXCCALLS`, shared between native calls and
  coroutine resumes) and the call-depth limit (`LUAI_MAXCALLS`).
- `lang.rs`: `impl Lang for Runtime`, the Luau side of the shared loop (below). `pcall` / `xpcall`
  are built-in bytecode so coroutines can yield across them. Error positions and tracebacks
  follow upstream.
- `value.rs`, `obj.rs`, `table.rs`, `number.rs`, `ops.rs`: the value enum (16 bytes, with the
  inline 3-component `vector`), heap payloads, tables with array and hash parts, number parsing and
  formatting, metamethod and arithmetic slow paths. `Runtime::sandbox()` is `luaL_sandbox`
  (read-only libraries, per-script writable globals); the CLI does it for conformance runs.
- `script.rs`: `Script`, a function that a host runs in turns. With a
  [tick budget](../embedding.md#sharing-time-between-scripts-tick-budgets) it pauses at the poll where the
  budget is spent (`Lang::YIELD_AT_POLL`), also inside coroutines, and goes on there.
- Safe environment handling: `getfenv` / `setfenv` replace a closure's environment through a
  borrow, and the JIT keeps global access sound with a `safeenv` flag as upstream does. In a safe
  environment (`Runtime::sandbox()`) a path from the globals (`math.floor`, `engine.step`) is looked
  up once, when its chunk is loaded (`GET_IMPORT`), and native code has the value
  (`ExtJit::Known`); elsewhere `Runtime::load` compiles it to a global and field reads with caches
  (`compile::Options::live_globals`).
- Field and global caches compare key strings by identity. A runtime has one string per name
  (`lumen_vm::table::Names`) for the constants of all its chunks, its libraries and bound modules and
  classes. A host that fills a table itself passes it to `Runtime::share_names`.

### Classes

Luau's class declaration (`lclass.cpp`) is implemented in `class.rs` and compiled to extension
ops (`NEW_CLASS`, `CLASS_METHOD`, `GET_PRIVATE`, `SET_PRIVATE`):

```luau
class Point
    public x
    public y

    function magnitude(self) return math.sqrt(self.x * self.x + self.y * self.y) end
    function __add(self, other) return Point { x = self.x + other.x, y = self.y + other.y } end
end
```

A class has instance members (public properties first, then private ones, which have no name)
and static members; an instance holds one slot per instance member and static members live on the
class. Inheritance flattens the parent's members into a new class ahead of the child's own
(`luaR_inheritclass`). Metamethods are declared as `__name` functions, `__init` is the constructor
hook, and `Class { field = value }` constructs. `class.isinstance(obj, cls)` and
`class.classof(obj)` are in the `class` library. Behaviour is checked by the upstream `classes`
conformance script.

## Use of lumen-vm and extensions

From `lumen-vm`: `Gc<Obj>` boxes and `GcPayload`, the compact collector (including weak
edges for `__mode` tables), `StrCore` strings (raw bytes),
`PackSpec` NaN-boxed array words, frames, handlers and coroutines (`exec::Coroutine`; a coroutine
parks its frame stack), tier counters and inline-cache pages, the register bytecode and dispatch
loop, and the JIT front end.

Luau adds:

- **Extension ops** (`extops.rs`, `EXT_BASE`..255): `NEW_TABLE`, `SET_LIST`, `TO_STRING` (string
  interpolation), `NEW_CLASS`, `CLASS_METHOD`, `GET_PRIVATE`, `SET_PRIVATE`, `GET_IMPORT`,
  `COVERAGE`, `GET_ENV` (the table of globals as `_ENV`), with private-member flags on the namecall
  forms.
- **`JitSpec`** (`Lang::JIT`): number tag 2, nil tag 0, trivial tags (nil, booleans, numbers,
  vectors, light userdata), per-tag truthiness, IEEE `+ - * /`, inline refcounting for strings
  and objects (saturating `u32` at the start of the allocation), upvalue-cell reads and direct
  calls to closures. `jit_ext` lowers the table, string, import and class ops as helper calls.
- **`TableSpec`** (`Lang::JIT_TABLE`): the table tag, borrow state, the array part (1-based,
  `PackFns::of::<LuauPack>()`), `#` through a leaf function, and constant-key field caches over
  the table's node vector. A metatable or read-only flag makes a guard fail and the op run its
  helper, which has the interpreter's semantics. Luau interns the string constants of each chunk
  it loads so the caches hit across functions.
- **Hooks** for per-closure environments (`getfenv` / `setfenv`), numeric `for` coercion, and a
  GC step after allocating stores.

## Standard library and natives

All natives are declared once with `lumen_bind` attributes (`#[op]`, `#[module]`, `#[class]`) and
exposed by the Luau `Host` in `bind.rs`:
(the general model is in [../bind.md](../bind.md); embedding in [../embedding.md](../embedding.md#luau))

- Libraries (`src/stdlib/`): base functions, `string` (with patterns, `pack` / `unpack`, string
  interpolation support), `table`, `math`, `bit32`, `utf8`, `buffer`, `vector`, `coroutine`,
  `debug` (`traceback`, `info`), `os` (including `os.date`), `class`, and the
  environment functions `getfenv`, `setfenv`, `loadstring`, `require`, `collectgarbage`.
- **Mapping rules** (`bind.rs`): every named parameter is positional (`#[kw]` / `#[kwonly]`
  included), extra arguments are ignored as in Lua, and an explicit `nil` for an optional
  parameter takes its default. A tuple result is multiple returns. The receiver `This<T>` is the
  first argument of a `:` call, so a method's own arguments count from `#2` in errors.
  `#[proto(..)]` members become metamethods (`__tostring`, `__len`, `__eq`, `__lt`, `__le`,
  `__call`, `__newindex`, `__add`, ..., `__index` consulted after the methods). Errors use
  `luaL_argerror`'s wording.
- **1-based positions.** Positions in a declaration use `lumen_bind::Index`, a neutral value (a
  non-negative number is a 0-based offset, a negative one counts from the end). The Luau host
  converts an argument `k > 0` to `k - 1` and a returned offset `k` to `k + 1`; Luau's `0` (before
  the first element) becomes `Index::BEFORE_START`. JS and Python hosts pass the value through,
  so one declaration serves all three bases.
- Host functions for upstream's conformance runner (userdata, `cyield`, `coroutinehost`, C
  functions) are in `src/host/` and are used only by `lumen-luau --conformance`.

## Lua compatibility

`goto`, labels and `_ENV` are part of the syntax in every chunk; Luau has none of them.

- `goto` is a word of its own only where a name follows it, so scripts that use it as a name still
  parse. A label is `::name::`. The rules are those of Lua 5.2: no jump into the scope of a local or out
  of a function, the innermost label of a name wins, and a local is new each time a jump goes back past it.
- `_ENV` is the table that holds the globals of the running function, the one `getfenv` gives. Assigning
  it changes the globals of the whole chunk, `setfenv` those of one function, and a local or a parameter
  named `_ENV` those of the code in its scope. Chunks that do not name it compile as before.
- Hexadecimal floats (`0x1p4`) are numbers.

`Runtime::open_lua()` (`src/stdlib/lua.rs`, and `lua.luau` for what has to be able to yield) makes the
library follow Lua 5.2, as programs for ComputerCraft expect it. Nothing of it is there without the call:

- `load`, with a function or a text and an environment; `__pairs`; `__index` in `ipairs`; metamethods in
  the `table` functions; yields across `table.sort`, `string.gsub` and `__tostring`.
- `string.gfind`, a separator in `string.rep`, `%a` in `string.format`, `math.mod`, `math.atan` of two
  numbers, and the second results of `utf8.offset` and `coroutine.running`.
- `debug.getinfo`, `getlocal`, `getupvalue`, `setupvalue`, `upvalueid`, `getmetatable`, `setmetatable`
  and `getregistry`. Once a chunk that names `getlocal` is loaded, the runtime makes no native code.
- Empty statements (`;`) and calls whose arguments begin on a new line, which are errors in Luau.

`bit32` has all functions of Lua 5.2 and three more (`countlz`, `countrz`, `byteswap`). The operators
`&`, `|`, `~`, `<<` and `>>` of Lua 5.3 are not there, and neither are they in ComputerCraft; `//` is.

Missing: `debug.sethook`, `debug.gethook`, `debug.setlocal`, `debug.upvaluejoin`, `string.dump`, and
yields across other metamethods and handlers of `xpcall`. `debug.setupvalue` changes only variables that
some code assigns, since native code keeps the others as constants. `io`, `package`, `dofile`, `loadfile`
and most of `os` are the host's to define.

## Conformance

The scripts are upstream's `tests/conformance/*.luau`, vendored unmodified in
`tests/conformance/` (`VENDORED.md`: release 750). `tests/conformance.rs` runs each one in its own
process with `lumen-luau --conformance` (180 s timeout) and compares with
`tests/conformance_status.txt`, which holds `name pass|fail|skip reason` per script. A script
passes when it returns `"OK"`. The test fails if a listed-passing script fails or a script is
missing from the list, and reports newly passing scripts; `LUAU_CONFORMANCE_UPDATE=1` rewrites
the list.

```sh
cargo test -p lumen-luau --test conformance      # all scripts
cargo test -p lumen-luau                         # also the JIT and unit tests
lumen-luau --conformance crates/lumen-luau/tests/conformance/math.luau
```

Status: **57 of 58 scripts pass** (the status file has 57 `pass` and 1 `fail` entries). The
result is the same in debug and `fast` builds and with the JIT normal, eager and background.
With `LUMEN_VM_JIT=off` the runner skips `native`, `native_atomic_calls` and `native_types`
(it prints `SKIP`), as upstream's runner does without codegen
(`if (!codegen || !luau_codegen_supported()) return;`), and 54 of 55 pass. Those three run with
code generation on: every function of the script compiled at load (as `CodeGen::compile` of the
module), `is_native()` from `Thread::native_caller`, and for `native_atomic_calls` the
`vec2` members `NoGcNum` ... `GcGated` answered by the host's `userdata_access` hook in native
code only (`GcGatedDenied` declines and the interpreter's read raises). The other scripts run
without code generation (upstream's default), so their `is_native_if_supported()` is true.
`debugger` runs upstream's debug API (`lua_breakpoint`, single step, `lua_getlocal`,
`lua_getargument`, `lua_break`) from `debugger.rs` on the shared loop's debugger. Not passing:

- `types` (fail): the RTTI global is built from the type checker's builtin definitions; Lumen has
  no type checker.

`tests/jit.rs` runs scripts with `LUMEN_VM_JIT=eager` (every function compiled at its first
entry or backedge) to exercise the inline table paths and natives called from native code inside
a coroutine.

## Performance

Reference: upstream `luau` (CLI, Release build, interpreter, i.e. without native codegen),
against `lumen-luau` built with `--profile fast`. Numbers from the commit messages and
`lumen-vm.md`, Windows x86-64; the later ones are paired runs on a loaded machine, so treat all
as indicative.

| Program | lumen-luau | upstream luau |
|---|---|---|
| `fib(30)` | 38 ms | 39 ms |
| 10M-turn numeric loop | 16 ms | 44 ms |
| 1M closure calls | 14 ms | 15 ms |
| 1M-element array fill and sum | 18 ms (JIT; 34 ms interpreter; 38.7 ms before inline tables) | 17.5 ms |
| 200k string-key loop | 89-98 ms | 111-123 ms |
| string building | 72 ms | 92-97 ms |

The comparison is with upstream's interpreter, not its native codegen, which Lumen does not
implement (the shared JIT is Lumen's native tier).

## Known gaps

- No type checker (`types` conformance script, type-directed features, `--!strict` diagnostics).
- Upstream's native codegen is not implemented; `@native` and `--!native` compile through the
  shared JIT instead. A frame that left native code (a callee's deopt, a call that cannot nest
  on a coroutine) continues in the interpreter until its next loop header or call; upstream
  re-enters native code at the return point.
- 64-bit hosts only (`vector` is stored inline in `Value`).

## CLI

[security.md](../security.md) says how to restrict what a script reaches, with `--permission` or when
embedding.

```sh
cargo build --release -p lumen-cli
lumen-cli script.luau [args...]               # .luau/.lua or a lua shebang picks Luau
lumen-cli --lang luau (-e code | -) [args...]
lumen-cli --lang luau                         # REPL (stdin a terminal; else runs stdin)
lumen-cli --disasm script.luau

cargo build --release -p lumen-luau           # the standalone binary
lumen-luau [--disasm] (script.luau | -e code | - | --repl) [args...]
lumen-luau --conformance script.luau          # host functions of upstream's runner; prints OK
```

Both go through `lumen_luau::cli::run`; `--conformance` stays in `lumen-luau`, whose `src/host/`
holds the runner's host functions. The script's `...` are the arguments (strings), also in the
global `arg` (`arg[0]` is the script). `os.exit([code])` is a CLI extension (Luau's `os` has no
`exit`). An error prints the message and the stack trace to stderr and exits with status 1. The
REPL runs `return <input>` when that compiles and prints the results, else the input as a chunk,
and keeps reading on `>>` while the input ends mid-statement. The CLI runs on a thread with
`lumen_common::stack::MAIN_THREAD_STACK_SIZE` (`lumen_os::thread::run_on_main_stack`), because
deep recursion nests native frames. `LUMEN_VM_JIT=0|off|eager|sync` controls the shared JIT.
