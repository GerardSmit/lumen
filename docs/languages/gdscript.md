# GDScript (`crates/lumen-gdscript`)

Standalone GDScript (Godot 4.x syntax and semantics) on Lumen's shared core: scripts compile to
the shared register bytecode (`lumen_vm::bytecode`), run on the shared loop and JIT through
`impl Lang for Runtime`, and keep their objects on the shared heap. There is no Godot engine:
the scene tree, resources and engine singletons are absent, and the engine value types are
provided by a host module (see [Host value types](#host-value-types)).

Run a script with `lumen-cli script.gd` (or `--lang gd|gdscript`), or `lumen-gdscript
script.gd`; it runs `main()` (or `test()`). `lumen-gdscript --godot-test root script.gd` runs a
script as Godot's GDScript test runner does and prints the runner's output format.

## Front end

- `lexer.rs`, `parser.rs`, `ast.rs`: the whole syntax: indentation blocks, `extends` /
  `class_name`, inner classes, `static func`/`static var`, typed variables and `:=`, enums (named
  and anonymous; members may refer to earlier members), signals, annotations (`@export*`,
  `@onready`, `@tool`, `@abstract`, `@static_unload`, `@warning_ignore*`, `@rpc`, ...), `match`
  with literal, expression, binding, array and dictionary patterns and guards, lambdas,
  `await`, `super`, property `set`/`get` (inline and named accessors), `is`/`as`/`in`, `$Node`
  and `%Unique` paths, typed `Array[T]` / `Dictionary[K, V]`, Lua-style dictionary keys
  (`StringName`), `preload`. Parser errors use Godot's messages (the first one only, as Godot).
- `compile/`: name resolution, the analyzer and code generation in one pass per function.
  Static types (`types.rs`, `TypeSpec`) drive Godot's analyzer errors and warnings, skip
  run-time checks on typed operands, and pick specialised instructions; `COERCE` converts or
  checks values at typed boundaries (assignments, parameters, returns, typed collections).
  Constant expressions are folded (`const_eval`), including class, enum and preload constants.
  `LUMEN_IR_LOG=1` prints the Lumen IR of each program and the bytecode written from it.

## Runtime

- `value.rs`, `obj.rs`: `Value` is a `repr(u8)` enum (nil, bool, int64, float, strings, arrays,
  dictionaries, packed arrays, objects, callables, signals, classes, host values). Strings are
  `lumen_common` `Utf8Str` (`String`, `StringName` and `NodePath` share it); dictionaries keep
  insertion order (`OrderedMap`). Arrays and dictionaries can be typed and read-only.
- `ops.rs`: Variant operators, conversions, equality, hashing and stringification as Godot
  prints them; `format.rs` is `String % args` on `lumen_common::printf`.
- `builtins/`: the built-in methods of String/StringName/NodePath, Array, Dictionary, the
  packed arrays, Callable, Signal and Object, the `@GlobalScope`/`@GDScript` utility functions
  and global constants and enums. Every native is a `lumen_bind` declaration; `bind.rs` is the
  GDScript host of `lumen-bind` (method tables, argument conversion, error messages).
- `class.rs`: script classes (fields, static variables, methods with their signatures,
  constants, signals, inner classes). `Object`, `RefCounted`, `Resource` and `Node` are small
  native classes (signals, metadata, `free`, `queue_free`, notifications); nothing else of the
  engine class library exists.
- `image.rs`: images of compiled scripts (`lumen-cli compile script.gd`). An image also stores the class
  objects that the code names, so constants and static variables work in it. See [aot.md](../aot.md).
- Errors abort the innermost function (it returns null) and print Godot's
  `SCRIPT ERROR at path:line on func(): message` lines; `push_error`/`push_warning` print as
  the engine does. A program compiled with `--backend llvm` ends at the first runtime error
  instead ([llvm.md](../llvm.md)).
- `runtime.rs`: `Runtime::access` is what natives may reach ([security.md](../security.md)); scripts
  load through `Runtime::loader`, which the command line limits with `--permission`.
- `lang.rs`: the shared loop's hooks (int/float arithmetic and comparisons, element and field
  access with inline caches, method and global lookups), the `JitSpec`, and the extension
  instructions (`EXT`) for GDScript-only operations. Debugger local tables are emitted per
  prototype.

## Saved states

`Runtime::save_state` and `restore_state` ([embedding.md](../embedding.md#saving-the-state-of-a-runtime); `src/saved.rs`) take the
globals, the loaded scripts with their static variables, all objects with their signals, functions that wait in an
`await`, deferred calls and the random generator to another process. Pass the instances that the host calls in `held`.
Host value types, such as vectors, are saved by their bytes; objects of the engine need `Stored` or `set_permanent`.

## Host value types

`host/` provides the engine value types as language-neutral `lumen_bind` classes: `Vector2`,
`Vector2i`, `Vector3`, `Vector3i`, `Vector4`, `Vector4i`, `Rect2`, `Rect2i`, `Color`, `Plane`,
`Quaternion`, `AABB`, `Basis`, `Transform2D`, `Transform3D` and `Projection`, with their
operators, constants and the commonly used methods. They are host values with copy-on-write
semantics (assigning to `v.x` updates the variable, also through nested members such as
`t.basis.x.y`). A generic inline value-class mechanism in the shared core (unboxed structs the
JIT can keep in registers) is a planned follow-up; until then these types are heap-allocated
host objects.

## Conformance

`tests/conformance/` vendors Godot's GDScript test scripts (`VENDORED.md`);
`cargo test -p lumen-gdscript --test conformance` runs each through `--godot-test` and compares
its output with the `.out` file. `tests/conformance_status.txt` records each script's status
(`pass`, `fail` with the first difference, or `skip` with a reason); the test fails when a
`pass` script regresses. `GDSCRIPT_CONFORMANCE_UPDATE=1` rewrites the file,
`GDSCRIPT_CONFORMANCE_FILTER=x` runs the matching scripts and prints their diffs. Scripts that
need the engine class library (nodes and the scene tree, `FileAccess`, `JSON`, `WeakRef`,
`RID`, ...) are skipped with the reason "needs Godot engine classes".

## Not supported

- The engine: scene tree, `Node` subclasses beyond the stub, resources, singletons (`OS`,
  `Engine`, `Time`, ...), `GDScript` script objects and reflection over them.
- Several analyzer warnings (confusable identifiers and local usage, unassigned variables,
  `MISSING_AWAIT`, `INT_AS_ENUM_WITHOUT_MATCH`, ...) and some analyzer errors (abstract
  method checks, signature compatibility with native parents, `@export` type checks).
- A debugger adapter in `lumen-cli dap`.
- `Callable.create`, `Vector2.from_angle`, `print_debug`, `type_convert`, `Expression`, `RegEx`.

## Performance

GDScript runs at roughly half to a third of Luau's speed on the same loop: typed parameters are checked
by a `COERCE` instruction per call, every function installs an error handler, and calls to methods on
`self` go through a cached method lookup. The JIT compiles its functions and loops, with a small gain so
far. Time of the whole process (start-up is about 0.1 s) with the `fast` profile on Windows x86-64,
best of three:

| Program | GDScript, interpreter | GDScript, JIT | Luau, interpreter | Luau, JIT |
|---|---|---|---|---|
| 20M turns of `s += i % 7` | 1.03 s | 0.89 s | 0.36 s | 0.22 s |
| `fib(30)`, typed parameter | 0.51 s | 0.42 s | 0.27 s | 0.23 s |
