# Lumen IR: one program format for every language

Status: design. Nothing in this document is implemented yet.

```
source -> language AST -> Lumen IR -> machine lowering -> LLVM IR   (ahead of time)
                              |                       \-> JIT backends
                              \-> VM bytecode                       (interpreter)
```

A language crate ends at Lumen IR. Everything after it is written once and cannot tell which
language a program came from.

## 1. What is wrong today

There is a shared bytecode, but it is too small, so every language extends it privately and then
needs a private translation for ahead-of-time (AOT) compilation.

| Fact | Count |
|---|---|
| Shared opcodes | 92 |
| Opcodes private to one language | about 270 (Python 103, C# about 65, Pascal 36, GDScript 34, JS 25, Luau 11) |
| JS operations hidden behind one opcode (`ext::OP`) that calls the old JS stack engine | 100 |
| Rules that apply to a whole program at once (`Rules`, 128 bits) | 63 |
| Places where the JS compiler refuses code because the interpreter has a fallback | 86 |

The consequences:

1. **The same concept exists up to six times.** Reading a default parameter, closing an iterator and
   running a `finally` block each have a private form per language.
2. **A fix helps one language.** The lowering of a private opcode lives in that language's adapter.
3. **Meaning is attached at the wrong level.** JS strictness belongs to a function and Python's
   missing-key behaviour belongs to a read, but both are settings of the program.
4. **The compiler may give up.** A fallback that only the hosted engine has turns into a missing
   feature everywhere else.
5. **AOT reads an encoding, not a program.** The bytecode has 8-bit registers and no control-flow
   structure. LLVM needs neither limit, and the information has to be reconstructed.

C# already avoids most of this: its translator writes the neutral `Step` list itself and stores it
behind one opcode that means "run list N". `Step` and `Service` are the beginnings of the real
shared IR, kept in a side table. This design promotes them to the main format.

## 2. Principles

1. A frontend compiles the whole language or reports an error with file, line and column. There is
   no third outcome, and no "AOT mode" in a frontend.
2. An instruction carries its complete meaning. Nothing after the frontend looks up language rules.
3. Syntax stays in the frontend (`with`, decorators, LINQ, comprehensions). Behaviour that two
   languages share is an instruction. Behaviour that one language has is a library function.
4. Cleanup, suspension and argument binding are described, not expanded, by the frontend. One
   shared pass expands them.
5. IR is data. It can be printed, parsed, verified and tested without any language.

There is no shared AST. A shared AST would be the union of every language's syntax, and each new
language would change it.

## 3. The format

New crate `lumen-ir`: no OS calls, no dependency on a language, on `lumen-vm` or on LLVM.

```rust
pub struct Module {
    pub functions: Vec<Function>,
    pub classes: Vec<ClassInfo>,      // field layout when it is known
    pub constants: Vec<Const>,        // deduplicated
    pub policies: Vec<Policy>,        // deduplicated, see section 5
    pub externs: Vec<Extern>,         // functions and objects the host provides
    pub init: Vec<FuncId>,            // module bodies in order
    pub exports: Vec<(String, FuncId)>,
    pub files: Vec<File>,
}

pub struct Function {
    pub name: ConstId,
    pub params: Signature,            // section 7
    pub kind: Kind,                   // Plain, Generator, Async, AsyncGenerator
    pub policy: FunctionPolicy,
    pub regs: Vec<Type>,              // virtual registers, no limit of 256
    pub captures: Vec<Capture>,
    pub regions: Vec<Region>,         // section 6
    pub blocks: Vec<Block>,
}

pub struct Block { pub region: RegionId, pub insts: Vec<Inst>, pub end: Terminator }
pub struct Inst { pub op: Op, pub at: Position }
```

Registers are mutable and typed. The IR is not SSA, which keeps frontends simple. `lumen-codegen`
builds SSA during lowering, as it does now. `lumen-codegen` is therefore an implementation step of
the single lowering and serves both LLVM and the JIT backends.

## 4. Instructions

| Family | Instructions | Replaces, for example |
|---|---|---|
| Values | `const`, `copy`, `clear`, `is_set` | `LoadNil`, `LDSTR`, `CHECK_BOUND`, `Tdz` |
| Variables | `cell.new`, `cell.get`, `cell.set`, `closure` | JS `Blk*` and `*Cap`, Python `*_DEREF` |
| Names | `name.get`, `name.set`, `name.delete`, `name.has`, each on a chain of scopes | Python `LOAD_NAME`, JS `LoadName` and `TypeofName`, Luau `GET_IMPORT` |
| Arithmetic | `binary`, `unary`, `compare`, `truth`, `convert` | `BIN`, `GenBin`, `ARITH`, `BITS`, `CONV`, `COERCE` |
| Access | `get`, `set`, `delete`, `has`, each with a key: field, element, range, private or parent class | `SuperGet*`, `GET_PRIVATE`, `SLICE_GET`, `SETF`, `FIELD`, `LDFLD` |
| Containers | `new`, `append`, `merge`, `fill` | `BUILD_*`, `NEWDICT`, `SET_LIST`, `ArrayAppendSpread`, `MKARR` |
| Classes | `class.new`, `class.member`, `object.new`, `is_instance`, `cast` | `MakeClass`, `LOAD_BUILD_CLASS`, `NEW_CLASS`, `NEWOBJ`, `ISCLS` |
| Calls | `call` with an argument list: single, spread, named or named spread. Forms: plain, method, construct, parent constructor, tail | `CALL_KW`, `CALL_EX`, `NewSpread`, `SuperCall`, `LIBCALL`, `ASYNC_CALL` |
| Iteration | `iter.open`, `iter.next`, `iter.close`, `unpack` | `FOR_ITER`, `IterAbortL`, `UNPACK_EX`, `DestructureArr`, `ITER_*` |
| References | `ref.local`, `ref.field`, `ref.element`, `ref.global`, `load`, `store`, `copy_value` | `REFEL`, `REFSET`, `LDELEMA`, `LDIND`, `STIND` |
| Raw memory | `alloca`, `memory.load`, `memory.store`, `atomic`, `pin` | C# `LOCALLOC`, `ATOMIC_*`, `PIN` |
| Suspension | `suspend` with a reason: yield, await or delegate | `AWAIT`, `YIELD_FROM`, `AsyncDelegate*` |
| Errors | `throw`, `rethrow` | `RAISE`, `RERAISE`, `THROW` |
| Library | `intrinsic` | JS `MakeRegExp`, Python `EXC_STAR_SPLIT`, `IMPORT_STAR` |
| Control | terminators `jump`, `branch`, `switch`, `return`, `leave`, `unreachable` | all jump forms, `SwitchLK` |

These are about 50 instructions for what now takes about 460.

Fused and cached forms such as "append to a property" or "jump if less than a constant" are speed
tricks of the interpreter. They are produced when IR is encoded as bytecode and never appear in IR.

## 5. Policies: meaning as attributes

A policy is a small structure attached to the instruction that needs it.

```
%2 = binary add %0, %1  {numbers: double, text: join and format, other: convert}   ; JS
%2 = binary add %0, %1  {numbers: integer grows, text: join}                       ; Python
%2 = binary add %0, %1  {numbers: int32 wraps}                                     ; C#
set %0.x = %1           {failure: ignore}                                          ; JS sloppy function
set %0.x = %1           {failure: throw}                                           ; JS strict function
```

Every existing rule has exactly one owner:

| Owner | Rules |
|---|---|
| Arithmetic (18) | `ADD_TEXT` `ADD_FORMATS` `ADD_LISTS` `MUL_REPEATS` `TRUE_DIVISION` `ZERO_DIVISION_THROWS` `FLOOR_MOD` `CHECKED_INTEGERS` `TEXT_TO_NUMBER` `ECMA_COERCION` `BOOL_IS_INT` `UNSIGNED_BITS` `INTEGER_POWER` `PROMOTE_INTEGERS` `DISTINCT_BIGINTS` `PERCENT_FORMATS` `STRICT_CONCAT` `COMPONENTWISE_VALUES` |
| Truth (4) | `FALSY_ZERO` `FALSY_NAN` `FALSY_EMPTY_TEXT` `FALSY_EMPTY_TABLE` |
| Comparison (2) | `LOOSE_EQUALITY` `STRUCTURAL_EQUALITY` |
| Access (7) | `MISSING_THROWS` `TRUNCATED_POSITIONS` `RANGES_FROM_END` `BINDS_METHODS` `FIELD_ROLES` `IGNORED_WRITES` `UNBOUND_NAMES_THROW` |
| Iteration (5) | `ITERATES_KEYS` `ITERATES_PAIRS` `ITERATES_INTEGERS` `ITERATOR_RECORDS` `NIL_IS_EMPTY` |
| Container, set when it is created (9) | `SPARSE_LISTS` `FIELDS_ARE_KEYS` `NUMERIC_KEYS_UNIFY` `TEXT_KEYS` `NIL_REMOVES` `STRUCTURAL_KEYS` `FROZEN_KEYS` `MUTATION_CHECK` `FLOAT32_VALUES` |
| Class (4) | `PROTOTYPE_FIELD` `CONSTRUCTOR_RESULT` `CLASS_NEEDS_NEW` `SHARED_CLASS_FIELDS` |
| Function (6) | `CHECKED_ARITY` `HOLE_PARAMETERS` `LAZY_ASYNC` `SOURCE_POSITIONS` `TRACE_FRAMES` `NAMES_CALLEES` |
| Library call (8) | `INTEGRAL_ROUNDING` `MATH_DOMAIN_ERRORS` `DOUBLE_NUMBERS` `TITLE_BOOLEANS` `SPLIT_WHITESPACE` `NIL_MUTATORS` `SEARCH_MISS_IS_ABSENT` `COMPENSATED_SUM` |

Cost: lowering turns a policy into direct machine code for the types it can see. A runtime service
only receives a policy when it differs from the default of the function, so the common case passes
nothing extra.

Error messages, type names and hook names (`__add`, `valueOf`, `__iter__`) stay tables of data that
a language supplies with the module.

## 6. Regions: cleanup and errors

```rust
pub struct Region { pub parent: Option<RegionId>, pub kind: RegionKind }
pub enum RegionKind {
    Catch { filter: Option<BlockId>, handler: BlockId, value: Reg },
    Cleanup { block: BlockId },
}
```

Leaving a region in any way (falling through, `break`, `continue`, `return`, a throw, or closing a
suspended generator) runs its cleanup. The frontend states where the region is and writes
`leave target`. One pass in `lumen-ir` computes every exit.

This one mechanism covers `finally` in all languages, JS iterator closing and `using`, C# `using`
and `lock`, Python `with`, and exception filters. It also removes the combinations that the JS
compiler refuses today, such as leaving a `for...of` from inside `finally`.

## 7. Functions and calls

A signature describes each parameter: positional or named, required or defaulted, rest, or named
rest. A default is a block of the function, so it can use earlier parameters in every language. The
shared pass generates argument binding. This replaces Python's ten binding opcodes, GDScript's
`ARGC`, and the JS refusals around defaults and patterns.

`externs` name functions the host provides, with their types. Console system calls, Ember's native
functions and C# P/Invoke all use them.

## 8. Types

A register type is `any` or something narrower: `bool`, `i32`, `i64`, `f32`, `f64`, `text`,
`ref class` and so on. A type is either:

- **proven**: the language guarantees it (C#, Pascal, typed GDScript). Lowering emits no check.
- **expected**: the source says so but can be wrong (TypeScript, Python annotations). Lowering emits
  one cheap check and a correct slow path.

Field layouts in `classes` turn known field reads into a load at a fixed offset. This is the largest
remaining speed gain on slow devices, and it becomes available to all languages at once.

## 9. Checks

- **Verifier.** Registers are assigned before use, regions nest, argument lists match, and policies
  fit their instruction. It runs after every frontend and every pass.
- **Text form.** `lumen-cli ir program.js` prints IR. Tests can be written directly in IR.
- **Shared behaviour tests.** Each instruction and policy is tested from IR, through the interpreter
  and through AOT, and the results must match. A bug found in one language gets a test here, so it
  is fixed for all of them.
- **Boundary test.** The build fails when a shared crate mentions a language, or when a language
  crate depends on `lumen-codegen`, LLVM or the AOT services.

## 10. What a language crate contains

Allowed: parser, AST, checker, the AST to IR compiler, tables of names and messages, and library
code written in the language itself or as `lumen_bind` functions.

Deleted: `Adapter::extension`, `Adapter::core`, `Rules`, the AOT switches in the JS parser and
compiler (`relaxed`, `with_runtime_refusals`), the per-language pattern recognizers (C#
`list`/`number_map`/`task`/`exact`/`collection`/`control`, JS `managed`/`number_map`/`class`, and the
Luau and Python `control` files), and in the end the JS stack bytecode.

## 11. What still cannot be compiled ahead of time

Only source text that first exists while the program runs: `eval(input)`, `new Function(input)`,
Python `exec(input)`, Luau `loadstring(input)`, and loading an assembly or module that was not part
of the build. The compiler reports these as errors with their position. The same constructs with
constant text are compiled normally.

## 12. Order of work

Every step keeps all languages working. A step is finished when every language's test results are at
least as good as before it, and no benchmark is slower.

| Step | Work | Removes |
|---|---|---|
| 1 | `lumen-ir`: format, builder, verifier, text form, region pass | |
| 2 | The LLVM lowering reads only Lumen IR. A temporary importer turns the existing adapters' steps into IR, for **all** languages at once | AOT reading bytecode |
| 3 | Policies replace `Rules`, for all languages at once | 63 program-wide rules |
| 4 | Frontends write IR themselves: C# first (it nearly does), then JS/TS, Python, GDScript, Pascal, Luau/Lua | One importer, one adapter and its private opcodes per language |
| 5 | Bytecode is encoded from IR, so the interpreter and AOT run the same compiler output | JS stack bytecode, the JS fallback for compiled code, AOT switches |
| 6 | Types and class layouts in lowering | Tag checks on typed code |

Steps 1 to 3 change every language together. That is deliberate: they prove the format is general
before any frontend is rewritten for it.

## 13. Risks

- Step 5 touches the interpreter speed of every language. It is gated per language on benchmarks.
  Until a language passes, its old path stays and is listed as remaining work.
- JS keeps its tree-walking interpreter for `eval` of run-time text in the hosted engine.
- A general instruction can hide a difference between two languages. The rule is to add a policy
  field with a shared test, never a check for the language.
