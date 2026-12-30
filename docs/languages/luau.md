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
  loads (`jit::compile_now`, plus `Proto::request_native`: no speculation on
  operands of unknown kinds, so it stays native; code that replaces it compiles in the background). A `--!native` header hot
  comment does this for every function of the module. A function of more than 16,384 instructions is
  left out, and gets native code like any other once it runs often: compiling it would hold up the
  load. A runtime with a tick budget ignores both:
  a script could spend much time that way that it does not pay for. Typed parameters become native-entry
  guards (`Proto::set_param_guards`): a call whose arguments do not match runs in the
  interpreter, as upstream's native code exits to the VM at its entry check. A field read of a
  parameter typed as one of `Options::userdata_types` compiles to `GET_UDATA_FIELD`, which in
  native code asks `Runtime::userdata_access` first (upstream's codegen `userdataAccess` hook).
- `ir/` writes the resolved AST as Lumen IR, and `lumen_vm::ir::encode` turns it into
  `lumen_vm::bytecode` for the runtime. `compile.rs` holds `Options`, the `CompileTarget: Lang`
  trait and the parameter types and class shapes it passes on. `return f(...)` is a `TailCall`
  only with `Options::tail_calls` (off by default, as upstream; `Runtime::open_lua` turns it on).
  A method is looked up before its arguments are computed, as in Lua; upstream does that after them.
  `shape.rs` predicts table sizes for empty table literals as upstream's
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
- `steps.rs`: natives that call functions of scripts (`table.sort`, `string.gsub`, `tostring`, ...) as state
  machines (`Steps`), so that the function can pause or yield while the native waits for its result. New natives
  that call functions use it rather than `Runtime::call`, and say so with `#[op(hint(luau(steps)))]`: without
  that the script is not paused in them, as in natives of a host. What one keeps meanwhile it shows to the garbage
  collector and the memory limit (`Keep`).
- Safe environment handling: `getfenv` / `setfenv` replace a closure's environment through a
  borrow, and the JIT keeps global access sound with a `safeenv` flag as upstream does. In a safe
  environment (`Runtime::sandbox()`) a path from the globals (`math.floor`, `engine.step`) is looked
  up once, when its chunk is loaded (`GET_IMPORT`), and native code has the value
  (`ExtJit::Known`); elsewhere `Runtime::load` compiles it to a global and field reads with caches
  (`compile::Options::live_globals`).
- Library functions that call no script, do not yield and cannot see who called them are declared
  `#[op(leaf)]`. They run in place, without a frame (`Runtime::run_leaf`). One that finds out that it
  has to call a script after all sets `postponed`, having changed nothing, and runs again as an ordinary call.
- A coroutine that has ended leaves its stack to the next one (`Runtime::spare`: up to 8 stacks of up to 8 KiB).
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
  `COVERAGE`, `GET_ENV` (the table of globals as `_ENV`), `NEW_FIELDS` (a table with the fields that a
  constructor names, copied from a pattern), with private-member flags on the namecall forms.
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

## Saved states

`Runtime::save_state` and `restore_state` ([embedding.md](../embedding.md#saving-the-state-of-a-runtime); `src/saved.rs`) take
everything that scripts have to another process, with coroutines and `Script`s wherever they yielded or paused, also
inside `pcall`, `table.sort`, `string.gsub`, metamethods and iterators.

- Pass `script.thread()` in `held` for each script that runs, and make it a script again with `Script::of_thread`.
- `tostring` of a table or function that a script has shown before gives the same text afterwards. Others get
  a new one, as in a new runtime.
- Not saved: a coroutine that waits in a native which yielded with `yield_with` (use `yield_to`), and objects and
  closures of the host without a name. Two different host functions with the same name need `new_entry` or
  `set_permanent`.
- A `lightuserdata` is only a number, which is saved as it is.
- Natives that are nested when a script pauses do not count for the limit of 200 any more once it goes on, so endless
  recursion through metamethods can end with "stack overflow" where it otherwise says "C stack overflow".

## Differences from Luau

Found by comparing with Luau 0.750 (`crates/lumen-difftest`), and left as they are:

- `x ^ 0.5` and `x ^ 3` with a constant exponent are powers like all others. Luau takes the square root and
  multiplies, which gives another result for `-inf` and `-0`, and sometimes another last digit.
- In `a, b = 1, f()` the variable `a` keeps its value until `f` returns, and `f(x, g())` with a library
  function `f` reads `x` before `g` runs. Luau assigns and reads it earlier or later, depending on the
  instructions it picks.
- A key of a weak table that only its own value refers to stays.
- `ipairs` honors `__index`, `math.atan` takes a second number, `%s` in `string.format` keeps zero bytes, and
  labels, `goto` and `_ENV` are read in every chunk.

Source may nest 1000 levels deep, counted as Luau counts them: blocks, expressions, types and the parts of a
chain such as `a + b + c` or `a.b.c`. After `open_lua()` it is 200 levels, as in Lua 5.2, and only the stack
limits how long a chain is. A thread with a small stack may get the same error earlier; source never overflows it.

Locals are limited as in Luau: 200 in use at once, and 255 registers for those declared together
(`local a, b = f()`) in the scopes that are open. A function captures at most 200 variables, where Luau does not
count those that hold a constant. In a function where more than 200 variables would be visible at once, debuggers
see each only until its last use, and a value that only such a variable holds can be collected from then on.

As in Luau, a function expression can give a function that it gave before: when it captures nothing, or only
variables of the chunk (outside of loops), constants and functions like that, none of which is ever assigned
again. `mk() == mk()` is true after `local up = 5 local function mk() return function() return up end end`, and
false if `up` is a parameter or is assigned somewhere. A chunk that names `setfenv` makes a new function each time,
since the functions can then have different environments.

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

- `load`, with a function or a text and an environment, also as `loadstring`; `__pairs` and `__ipairs`; `__index` in `ipairs`;
  metamethods in the `table` functions; yields across `table.sort`, `string.gsub` and `__tostring`.
- Numbers become text as `%.14g` writes them (`0.1 + 0.2` is `0.3`, `2^53` is `9.007199254741e+15`).
  `"nan"`, `"inf"` and texts like them are not numbers, also not for the library functions, and
  `tonumber` with a base reads digits only.
- `bit32` rounds a number with a fraction to the nearest one, ties to even, and takes it modulo 2^32.
  `os.date` takes all conversions of C99 and the modifiers `%E` and `%O`. `os.time` takes local time, of any year.
- `debug.getinfo` names a function by the instruction that called it (`global`, `local`, `upvalue`,
  `field`, `method`, `for iterator`); a call from a library function or through a metamethod has no name.
- `<` and `<=` take the metamethod of either operand, also between different types; `__len` may answer
  any value.
- `table.insert` and `table.remove` check positions, and `remove` always returns one value. A negative
  maximum of `string.gsub` is no limit. `%q` writes control characters as decimal escapes.
- `_VERSION` is `"Lua 5.2"`. `setmetatable` needs its second argument, `xpcall` takes any handler,
  `collectgarbage` knows the options of Lua 5.2 and the `ipairs` step returns `nil` at the end.
- `string.gfind`, a separator in `string.rep`, `%a` and `%A` in `string.format` (ties round to even),
  `math.mod`, `math.atan` of two numbers, and the second results of `utf8.offset` and `coroutine.running`.
- `debug.getinfo`, `getlocal`, `getupvalue`, `setupvalue`, `upvalueid`, `getmetatable`, `setmetatable`
  and `getregistry`. Once a chunk that names `getlocal` is loaded, the runtime makes no native code.
- `return f(...)` is a proper tail call: a chain of them runs in a bounded stack
  (`Lang::TAIL_NEST`). Up to 128 of the frames may still be there, so tracebacks and `error` levels
  show some that Lua has forgotten.
- `==` does not call `__eq` for a value and itself, and an assignment to several targets stores into
  the last one first.
- `table.sort` with a function compares the same pairs in the same order.
- A function expression gives the function it made last if both capture the same variables, also when those are
  assigned.
- Functions have at most 200 locals and 255 upvalues. Binary numbers, `_` in numbers and unknown
  escapes are errors.
- Empty statements (`;`) and calls whose arguments begin on a new line, which are errors in Luau.

`bit32` has all functions of Lua 5.2 and three more (`countlz`, `countrz`, `byteswap`). The operators
`&`, `|`, `~`, `<<` and `>>` of Lua 5.3 are not there, and neither are they in ComputerCraft; `//` is.

Different from Lua 5.2 on purpose: `math.atan(y, x)` takes two numbers; `string.format` has `%a`, takes
numbers with a fraction for `%d`, negative ones for `%x`, `%X`, `%o` and `%u`, and booleans and `nil` for `%q`; coroutines may yield
in all functions that an operator or the library calls, except handlers of `xpcall`; the `table` functions honor metamethods; a function that captures a variable
of another function, and that variable is never assigned, is a new one each time; `debug.traceback` is laid out as Luau lays it out; chunks may use escapes that only Luau has.

Missing: `package`, `module`, `string.dump`, `debug.sethook`, `debug.gethook`, `debug.setlocal`,
`debug.upvaluejoin`, `debug.getuservalue` and `debug.setuservalue`. `debug.setupvalue` changes only variables that some code assigns, since native code
keeps the others as constants. For the same reason `debug.upvalueid` gives two functions that capture
such a variable different ids. `io`, `dofile`, `loadfile` and most of `os` are the host's to define.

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
