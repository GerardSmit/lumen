# Lumen IR: one program format for every language

```
syntax tree of any language --> Lumen IR --+--> bytecode -> interpreter and JIT
                                           \--> LLVM IR  -> object file
```

That is the design. A language is translated once, to Lumen IR, and everything that runs programs
starts there. Section 7 says which parts still work differently.

Ahead-of-time (AOT) compilation has one input format and one lowering. A language crate ends at
Lumen IR. Everything after it is written once and cannot tell which language a program came from.

| Part | Place |
|---|---|
| Format, builder, checks, printing | `crates/lumen-vm/src/ir/` |
| Passes for every output (types, unset variables, constants, dead code) | `crates/lumen-vm/src/ir/infer.rs`, `assigned.rs`, `opt.rs` |
| Bodies of functions and generators in place of their calls | `crates/lumen-vm/src/ir/inline.rs`, `generators.rs`, `splice.rs` |
| Parts of tables, closures and cells in registers | `crates/lumen-vm/src/ir/scalars.rs` |
| Copies of registers, constants and captured variables | `crates/lumen-vm/src/ir/copies.rs` |
| Tests whose outcome is known, and jumps | `crates/lumen-vm/src/ir/branches.rs` |
| What registers are expected to hold, without a promise | `crates/lumen-vm/src/ir/expect.rs` |
| Uses of the library that are known before the program runs | `crates/lumen-vm/src/ir/spaces.rs`, `resolve.rs` |
| IR to bytecode, for the interpreter and the JIT | `crates/lumen-vm/src/ir/encode.rs`, `encode/` |
| Frontends | `crates/lumen-{js,py,luau,gdscript,pascal}/src/ir/` |
| IR to LLVM IR | `crates/lumen-vm/src/bytecode/jit/llvm/dynamic/` |
| Runtime that compiled programs call | `crates/lumen-vm/src/managed/dynamic/`, contract in `src/aot_abi/dynamic.rs` |

## 1. Rules

1. **A frontend ends at Lumen IR.** It never calls a runtime service, `lumen-codegen` or LLVM for a
   compiled program. `crates/lumen-vm/tests/boundary.rs` fails the build when one does.
2. **No language names after the frontend.** The IR, the lowering and the runtime do not mention a
   language, not even in a comment. The same test checks that.
3. **Meaning is data.** When two languages differ, the difference is an operand of the operation or a
   rule of the module, of a function or of one operation. It is never a check for the language.
4. **A missing operation is added to the IR**, with its lowering, a line in `ir/verify.rs` when it can
   be wrong, and a case in `ir/tests.rs`. It is not expanded privately in one frontend when another
   language has the same concept.
5. **No pattern matching on programs.** A frontend or pass may not recognize a certain loop, class or
   library call by its instruction sequence to produce special code. Speed comes from passes over the
   IR that work for every program.

## 2. The format

A `Module` is a closed program:

| Field | Meaning |
|---|---|
| `functions` | Every function that can run |
| `init` | Module bodies in order, called without arguments |
| `exports` | Functions published as globals. `Module::export_numeric` adds one that a C host calls with numbers: it brings each number to the type the parameter declares, and refuses a parameter that holds text or an object |
| `rules` | What operators and accesses do where languages differ (`Rules`). The default of every function and operation |
| `usual` | Which number type untyped operands usually have. Only a hint for speed |
| `suspends` | Whether an ordinary call can suspend the program |
| `library` | Names the language gives to intrinsics, hooks, types, errors and messages |

A `Function` has parameters (first registers), captures, traits (variadic, generator, asynchronous,
method, ...), an optional handler that covers the whole body, names of local variables, and `code`: a
flat list of instructions, each with a source position.

### Rules of a function and of an operation

`Function.rules` and `Inst.rules` (`Builder::rules(Some(r))` for the next operations) replace the
rules of the module for the operations they cover, such as strict mode of one function or one read that
yields NIL for a missing key. They are whole sets, not differences. The rules an operation follows are
the first present of: its own, its function's, the module's. `Module::rules_at(function, pc)` gives
them, and every pass and lowering step asks it instead of reading `Module.rules`.

A rule that describes data cannot differ inside a program, because values cross functions: the index
base, the text unit mode, the number format and display style, how keys hash and compare, and how
numbers, null and bigints are represented (`Rules::DATA`). `ir/verify.rs` rejects a function or
operation whose set differs from the module's in one of them, with an error naming the function and the
rule. Every other rule may differ per function or per operation.

In the compiled program, the image lists the rule sets (`Module::rule_sets()`, the module's first). A
program with one set carries nothing more and pays nothing. With several, each service call is
preceded by one store of the set index into `abi::CallStack::rules`, and the runtime's
`Context::rules()` reads that one word. Compiled code stores it again before every service call, so a
callee that returned to compiled code leaves nothing stale behind; the runtime saves the word before it
enters a compiled body and puts it back when the body returns or parks, for the service that is still
running. Arity and default binding of a call follow the rules of the call operation; the frame trace
of a returning function follows its own.

Registers are mutable, untyped and unlimited in number. The IR is not SSA, which keeps frontends
simple. Lowering finds number types and builds SSA.

Branch targets are positions in `code`. While a function is written, they are labels.

## 3. Operations

| Family | Operations |
|---|---|
| Values | `Const` `Copy` `Clear` |
| Shared variables | `NewCell` `GetCell` `SetCell` `GetCapture` `GetCapturedCell` `SetCapturedCell` `GetStatic` `SetStatic` `Closure` |
| Globals | `GetGlobal` `SetGlobal` |
| Arithmetic | `Binary` `Negate` `Invert` `Truth` `Compare` `IsKind` `RunsNative` `StepsPlainly` `Convert` `Increment` `Length` `Concat` `Format` |
| Access | `GetIndex` `SetIndex` `GetField` `SetField` `GetPath` `GetHostField` `GetPrivate` `SetPrivate` `Method` `Delete` `Contains` `GetSlice` `SetSlice` `GetParent` `Define` `Accessor` |
| Containers and objects | `New` `NewList` `NewObject` `NewInstance` `NewClass` `NewSized` `NewFilled` `NewRepeated` `UseLayout` `Append` `Extend` `SetRun` `CopyValue` `GetPrototype` `SetPrototype` `InstanceOf` |
| Calls | `Call` `Attempt` `TailCall` `Expand` `CallList` `Construct` `ConstructList` `Initialize` `InitializeList` `Instance` `GuardInstance` `GetInherited` `FindAccessor` `HasAccessor` `FindInitializer` `Return` `Varargs` `RestList` `ArgCount` `RestCount` `NewTarget` `Running` |
| Loops | `ForPrep` `ForLoop` `ForInPrep` `ForInNext` `ForInLoop` `Iterate` `Next` `Unpack` `CloseIterator` `IterateAsync` `NextAsync` `CloseAsync` |
| Errors | `Throw` `Fail` `CheckSet` `Enter` `Leave` |
| Lifetime | `Release` |
| Suspension | `Yield` `Await` `Delegate` |
| Control | `Jump` `Branch` `BranchNil` `BranchGiven` `BranchCompare` |
| Other | `Library` (call an intrinsic) `Typed` `Line` `Reached` `Nop` |

What an operation does where languages differ is decided by the rules it follows (section 2), not by
the operation. Only operations that read a rule are affected: arithmetic, truth, access, calls (arity,
defaults), iteration, printing and the intrinsics.

Operands are complete: a call lists its argument registers, which may be any registers, and says
where its results go. A pass (`ir/fit.rs`) makes operand runs consecutive where the runtime needs that,
and adds no copy when they already are.

`Increment` adds a small integer to a number of any kind and keeps the kind (doubles, 64 and 32 bit
integers inline, the rest and every overflow in the runtime). `NewTarget` reads the class whose
construction entered the function; only functions that contain it keep it in their frame, and nested
ordinary calls see NIL. `Running` reads the function that runs: one that calls itself through a name that
nothing assigns needs no capture for that, and so no cell and no cycle. `Initialize` runs the initializer
that a class itself holds on an object there is already, with the arguments in registers. It may decline: `ran` is
false then, nothing happened, and the frontend's general code follows. Bytecode always declines. `InitializeList` is the
same with arguments that are partly in lists. `Instance` makes what a
construction makes first and gives its initializer beside it, and `FindAccessor` gives the function that a read or a
store of a field calls, and `FindInitializer` the one that `Initialize` runs. All are for an ordinary call, and nil
wherever nothing is known. `HasAccessor` only asks whether that accessor is a closure of one function.
`GuardInstance`, `GetInherited` and `NewInstance` are for instances that are not there: the first asks whether a
construction would only set these fields, and gives the prototype, the second reads a method from that, and the third
makes the object where something needs it after all. Only a pass writes them (`ir/scalars/regions.rs`). `Define` stores an own property without setters or prototypes; with
`enumerable: false`, iteration and key listing skip it. `IterateAsync`, `NextAsync` and `CloseAsync`
need an asynchronous function and suspend through the same `Await` as every other wait: an
asynchronous generator is its own iterator, `Hook::IterateAsync` names the iterator of other objects
(without it the ordinary iterator is used and each value is awaited), and `NextAsync` and
`CloseAsync` await what the iterator answers.

An `Await` takes promises and running functions in every language. Another object is awaited through the
iterator that `Hook::Await` names: the waiting function suspends with every value it yields and continues
with its result. Where a language names that hook, awaiting an object without it raises `TYPE` with
`MSG_NOT_AWAITABLE`. In the other languages such an object is its own result. With the rule
`COMPLETION_RESUMES` the functions that wait for an asynchronous function continue at once when it finishes,
inside its last step. Without it they continue from the job queue.

`GetPath` reads a global and then a field of each other name, which a language may look up ahead as a
whole. `GetHostField` reads a field of a value that the source declares to be of a host's type. Both are
for the interpreter: `Module::spell` writes them as ordinary reads for native output. `GetPrivate` and `SetPrivate`
reach a member that only code of its class can name. `NewSized` makes an empty list or map with room for
the items that are expected. `Reached` marks code whose execution a host counts (coverage).

`Delegate` hands every value, error and close that the function is sent to the iterator behind it: to
a generator as it is, and to other objects through `Hook::Next`, `Hook::Throw` and `Hook::Return`. A
language that names `Hook::Throw` closes an iterator without it and fails; in the others the error is
raised where the function stands. In an asynchronous generator it iterates as `IterateAsync` does.
`Yield` and `Return` await nothing: a language whose asynchronous generators do writes an `Await`.

`Method { dst, on, name }` leaves the function in `dst` and the receiver in `dst + 1`, and the call
passes that receiver first. Under `FIELD_ROLES`, where a field can hold any function, the receiver is
a hole for a function that takes none, and the call drops it: a library method gets its receiver, a
function stored in a field does not. Under `FIELD_ROLES` a field that nothing has can still be answered:
`Hook::Absent` names the global function `(object, name)` that does.

`CheckSet { src, name }` fails with `UNSET_NAME` (and `MSG_UNSET` with the name) when the variable in
`src` holds a hole: a variable read before anything set it, or after a deletion. A frontend writes it
before every read of a variable that can be unset; `ir/assigned.rs` removes the checks of variables
that are set on every path, so they cost nothing in ordinary code.

`Release { src }` lets go of a value that nothing reads again, at once, and runs what letting go of it
runs: a language with finalizers that run when the last reference goes (Python's `__del__` after an
expression statement) writes it where that moment is part of the meaning. The register holds NIL after
it, and no copy of the value shares its register.

`Const::Value` is an instance of a value type that the frontend computed, such as `Vector2(3, 4) * 2`: the
global that holds its prototype, and its fields. Only `Op::Const` loads it. A `Target` keeps it as a constant
of the interpreter, so the language must copy it before a change (`CopyValue`). Where values are tables,
`Module::spell` writes the operations that make it.

`Const::Regex` is a pattern and its flags that the frontend compiled without an error. `Op::Literal`
gives what `Intrinsic::RegexCompile` makes of them, a new object each time it runs. A `Target` compiles
the pattern once for all of these objects; ahead-of-time code calls the intrinsic.

Error handling is a stack: `Enter { handler, value }` until the matching `Leave`. `ir/flow.rs` computes
which handlers are active at every place, and reports code that can be reached with different ones.

## 4. Writing IR

A frontend walks its syntax tree and writes each function with an `ir::Builder`. `Module::link` puts the
functions in a `Module` and connects the ones that name each other. From there both outputs take it:

```rust
let mut b = Builder::new("add", 2);                  // parameters are registers 0 and 1
let sum = b.reg();
b.emit(Op::Binary { dst: sum, op: Arith::Add, lhs: 0, rhs: Operand::Reg(1), in_place: false });
b.exit_return([sum]);
functions.insert(id, b.finish()?);

let mut module = Module { rules: rules(), library: library(), init: vec![main], ..Module::default() };
module.link(functions)?;

module.prepare()?;                                   // bytecode, for the interpreter and the JIT
let protos = encode::module(&mut module, &target)?;

compiler.add_program(module)?;                       // or LLVM IR
```

The Luau frontend (`crates/lumen-luau/src/ir/`) is the smallest complete one.

### Loops, `try`, `finally` and `return`

A frontend never writes `Enter` and `Leave` pairs or the exits of a block by hand. It opens what it
writes, and `Builder::exit` and `Builder::exit_return` write what a way out must do: leave handlers,
close iterators, and run the code of every `finally` block that is passed. What is open is a stack
(`ir/exits.rs`); the ways out are checked by `ir/flow.rs`.

| Source | Calls |
|---|---|
| Loop, `switch`, named statement | `open_targets(&[labels])` before the body, `close_targets()` after it. `break` is `exit(end)` |
| `continue` | `open_targets(&[next])` around the body only, inside the loop's own `open_targets(&[end])`: `exit(next)` leaves the body and keeps the loop |
| `try ... catch` | `open_try(handler, error)`, the guarded part, `close_try()`, `jump(done)`, `bind(handler)`, the catch part, `bind(done)` |
| Loop over an iterator | `open_cleanup(Cleanup::Iterator(it))` around one round, `close_cleanup()` after it |
| `try ... finally` | `open_finally()`, the guarded part, `let e = begin_last()`, the code that always runs, `end_last()` |
| `return` | `exit_return(values)` |
| `return f(x)` in tail position | `TailCall`, where `returns_plainly()` holds and the language makes tail calls |

```rust
// for (x of xs) { if (a) break; if (b) continue; if (c) return x; }
let (head, end, next) = (b.label(), b.label(), b.label());
b.emit(Op::Iterate { dst: it, src: xs, over: Over::Default });
b.open_targets(&[end]);
b.bind(head);
b.emit(Op::Next { dst: x, iterator: it, has });
b.branch(has, false, end);
b.open_cleanup(Cleanup::Iterator(it));
b.open_targets(&[next]);
/* the body: b.exit(end) for break, b.exit(next) for continue, b.exit_return([x]) for return */
b.close_targets();
b.close_cleanup();
b.jump(head);
b.close_targets();
b.bind(end);
```

- `exit(label)` walks what is open, innermost first, up to the targets that hold `label`. A handler is
  left, an iterator is closed. A `finally` block stops the walk: the way out is stored in the `kind` of
  its `Ending` (`value` holds what is returned), control jumps to the code that runs last, and
  `end_last` goes on with the stored way, which can meet the next `finally` block. `end_last` also
  continues normally (`Ending::NORMAL`) or throws the stored error again (`Ending::FAILED`).
- `begin_last` gives the registers `kind` and `value`. `value` holds the exception while `kind` is
  `Ending::FAILED`. A frontend may read them, for example to give a `catch` the error. It must keep
  both registers alive until `end_last`.
- A way out inside the code that runs last (`break`, `continue`, `return`, `throw`) replaces the pending
  way out, because that code is no longer inside the guarded part.
- Code after an `exit` or `exit_return` is unreachable. Write it anyway when the source has it, labels
  included: `Module::prepare` removes it.
- `open_cleanup` also guards errors: on an error the iterator is closed and the error is thrown again,
  unless closing fails too, then the first error stays. On the normal end, nothing is closed. Use
  `Cleanup::AsyncIterator` with `IterateAsync` and `NextAsync` for loops over values that arrive later.
- Several returned values pass a `finally` block as a list. Open values (`Args::open`) cannot pass a
  `finally` block or an iterator that is closed, because code runs between producing and returning
  them. `finish` reports it: put them in a list with `Append` first.
- A `close_*` without its `open_*`, an `exit` to a label that is not open, or a block never closed is
  an error from `Builder::finish`, with the name of the function.
- A generator may `Yield` inside any guarded part: handlers and `finally` code run when the suspended
  function is closed too.
- `returns_plainly()` tells whether a return here passes nothing: no handler, iterator to close or
  guarded part is open (the code of a `finally` block and loop targets are fine). Only then may a
  frontend write `TailCall`, which ends the function as its callee's frame takes its place. A
  `receiver` sits right below the callee, as for `Call`. It is encoded as a `Call` and a marked
  `Return` (see `Lang::TAIL_NEST` in [lumen-vm.md](lumen-vm.md)): it runs, and native code compiles
  it, as any other call, and frames go only once many of them wait.
- `Builder::kept()` gives a register that nothing else in the function uses, also after releases, for
  a value a runtime looks up by register (Python's previous exception while a handler runs).

### Parameters, defaults and names

A call binds its arguments once, in the runtime, from what the `Function` says. A frontend does not write
the binding out. Parameters arrive in the first registers (the receiver of a `method` is register 0 and
counts as parameter 0).

| Field | Meaning |
|---|---|
| `params`, `required` | How many parameters, and how many of the first ones a caller must give. Where the module checks arity (`Rules::CHECKED_ARITY`), too few or too many arguments is an error |
| `names` | The name of each parameter, for calls with named arguments (`CallList { names }`). Needed for every parameter when `only_named` is set |
| `only_positional` | The first parameters cannot be named. A name that equals one is no match: it is an unknown name, or is collected |
| `only_named` | The last parameters take no positional argument and are filled by name. One without a default (and in a function that does not mark missing parameters) is required |
| `defaults` | The constant default of a parameter, by position. The call itself fills it in when the caller gave nothing, or gave HOLE |
| `traits.marks_missing` | A parameter nothing filled in arrives as HOLE instead of NIL. `Op::BranchGiven { param, to }` (`b.branch_given`) continues at `to` when it is not HOLE, which is how a default that is code is written |
| `traits.collects_named` | Names no parameter takes arrive as a map in the register after the parameters (NIL when there are none). Without it they are an error. A variadic function without it gets that map as one more of its extra arguments |

Rules for the defaults:

- A default is a constant, made once and stored in the program image next to the function; equal constants
  share one entry with the rest of the constant table. A container that can change (`List`, `Set`, `Map`, or a
  tuple that holds one) is no constant: `verify.rs` rejects it. A default that must be fresh, or computed from
  other arguments, is code behind `BranchGiven`.
- A parameter that is required (`index < required`) has no default.
- A parameter with no default, in a function that marks missing parameters, arrives as HOLE: the missing
  ones after the given arguments, and the ones a call skipped by naming a later one.

What a bad call raises, from the module's `Library.messages` (`MSG_ARGS_MISSING_*`, `MSG_NAMED_MISSING_*`,
`MSG_ARGS_TOO_MANY*`, `MSG_NAME_UNKNOWN`, `MSG_NAME_REPEATED`). They carry the callee name and counts, never
words: the language writes its own text, and plural forms are different variants. A language without a
template gets the generic text of the error code.

A call with exactly the positional arguments of its callee takes the fast path and binds nothing. A call that
misses an argument of a function with defaults or marked missing parameters, a call with named arguments, and
a call to a function with `only_named` parameters takes the binding path (`Context::bind`). Suspended
functions, constructors and ordinary calls end in the same function: a generator or asynchronous function
checks its arguments when it is called, and binds them when it first runs.

The length of a function as a value is `Intrinsic::FunctionArity` (all parameters after the bound ones) or
`Intrinsic::FunctionRequired` (only the required ones). The receiver of a method never counts.

### Known types and class layouts

A language that knows more than "any value" says so, and every later step uses it. Fewer tests and fewer
lookups are the point: a handheld with a slow processor and a few megabytes pays for each one.

**Types.** `Type` is `Any`, `Bool`, `Int32`, `Int`, `Float32`, `Num`, `Text` or `Object(layout)`.

| Where | Meaning |
|---|---|
| `Function.param_types` | What every caller passes. The parameters have these types at entry, with nothing checked. Missing entries are `Any`, and the list may not be longer than `params`. A call through a value counts too: where a function can be stored and then called with anything, convert at the start of the body instead |
| `Function.result` | What the function returns first |
| `b.typed(reg, ty, proven)` | From here on `reg` has type `ty`. With `proven` the language guarantees it and the operation costs nothing. Without it the operation checks and raises `TYPE`: the tag for a number or bool, the payload for `Text`, and the class for `Object` |
| `b.expect(reg, ty)`, `Function.expects` | The source says that `reg` holds a `ty` here, and nothing promises it: an annotation the language never checks. Only a hint. A value of another type is no error and changes nothing the program does |

`ir::infer::module` carries these types through the function (see its header). Lowering reads them from
there and does not analyze again. An operation whose operands have a known type leaves out the tests it
otherwise makes: arithmetic and comparisons on two `Num`, `Int` or `Int32` registers, `Truth`, `Convert`
between known types, branches, the choice of an index. Integers still go to the service when they
overflow, which applies the rules of the module. Where a result is stored over a register that may hold a
reference, that reference is released first.

**Expected types.** Never write an annotation that a caller can break as `param_types` or as a `proven` type:
those are taken without a test, and an unproven `Typed` raises. `Function.expects` holds what the source only
claims, for parameters and for any other register, each at the instruction before which it holds. Native
output tests it once and knows it from there on (see `ir/specialize.rs` below); bytecode output does not read
it. Only types that a tag tells can be tested, so not `Object`. A frontend writes down every expectation it
has and does not weigh them. It leaves out what the source itself allows to be something else, such as an
optional parameter without a default.

**Layouts.** `Module.layouts` lists the classes whose fields are known. A `Layout` has a name, an optional base
and fields with their types. `verify.rs` requires that a base comes before what extends it (so there is no
cycle), that no name repeats along a chain, that every layout and type it names exists, and that a layout has
at most 65535 fields. The slot of a field is its place in the list of the base's fields followed by its own:
`Module::field_slot(layout, name)`.

`Op::UseLayout { class, layout }` makes the instances of `class` hold their fields in slots, in that order.
An instance is born with every field of the layout, holding nil.
The slots are part of the object (`managed/dynamic/table.rs`, a fixed part next to the hashed one), so an
instance of such a class is smaller than one with a hash entry per field, and a slot costs no lookup. A slot
holds HOLE until the field is set. An instance of a class that extends one with a layout has the slots of the
base at the same places, so a register of type `Object(base)` may hold it.

- `GetField` and `SetField` on a register of type `Object(layout)` whose name is in the layout are a load or
  a store at a constant offset. A bool or number is copied inline. Other values, and a slot that is not set,
  go through `Service::GetSlot` and `SetSlot`, which still look up nothing by name. A table that is closed or
  frozen refuses inline stores.
- Everything else sees the fields as ordinary own fields, in layout order before the others: reading by name
  or by key, `Delete`, `Contains`, enumeration, copying, printing and the collector. A name that is not in the
  layout is stored in the hashed part. An accessor for a name in the layout moves that name out of its slot.
- A class with a layout must have no field hooks (setters of its field names, a missing-field handler, field
  roles that intercept reads and writes): the inline access does not call them.
- An unproven `Typed` to `Object(layout)` checks that the value is NIL or has slots that start with the names
  of that layout, which is how a language checks a cast.

- `Object(layout)` is an instance of that class, one that extends it, or NIL. Reading a field of NIL is an
  error of the ordinary kind.
- A field of a layout keeps the type it declares, whichever way it is stored. A store that is not known to
  have that type converts to a number or bool as `Convert` with `Narrow::Wrap` does, and raises `TYPE` for a
  text or class that does not fit. So a read may rely on the type.

## 5. Checks

- `Module::prepare` removes code that cannot run, verifies the module and then fits the operands. It runs
  on every program, not only in tests. An error names the function, the line and the instruction.
  `Module::prepare_untyped` does the same without inferring types, for bytecode of a language in which
  every number is of the same kind.
- `Module` prints as text. `LUMEN_VM_JIT_LOG=1` shows the module that lowering receives.
- `ir/tests.rs` builds modules without any language. One test lowers every operation.
- `tests/boundary.rs` enforces rules 1 and 2.

### What is shared after Lumen IR

Two translators write `lumen-codegen` IR: the JIT (`bytecode/jit/translate*`, from bytecode) and native
lowering (`bytecode/jit/llvm/dynamic`, from Lumen IR). They cannot be one program: the JIT guesses types and
leaves for the interpreter when it is wrong, native code has no interpreter. What lies between a tested value
and the machine operation is written once, in `bytecode/jit/emit.rs`, on values that are already unboxed:

- Comparison codes, the float and wrapping operator of an `ArithOp`, `checked` add, subtract and multiply (a
  64-bit product is exact only when both operands fit in 32 bits).
- Integer division: `division_defined` (zero, `MIN / -1`), `divisor_is_special`, `int_divide` with `Round`;
  float remainders (`float_floor_mod`, `float_rem_whole`); doubles as integers (`integer_within`,
  `exact_range`, `float_to_int`).
- Truth of a number (`int_truth`, `float_truth`), shift count test, counting loops (`counts_up`,
  `before_limit`, `within_limit`), and `element_address` for lists and field entries.

A function in `emit.rs` returns a flag (I32 0 or 1) or takes the block to continue at; what happens when an
operation cannot finish stays with the caller (deopt to the interpreter, bail to the general body, a service
call). A new operation that both translators write goes into `emit.rs` with a test in `emit/tests.rs`, which
runs the function with `lumen_codegen::interp`.

### Fields and methods in native code

The runtime of native code (`managed/dynamic`) keeps the same table for every language, so its fast paths
serve all of them:

- **Shapes.** A map or object without a hashed part grows its fields along shared shapes
  (`table::Shape`): every table that added the same names in the same order has the same shape and keeps
  each field in the same slot. Grown shapes stay until the program ends, so their address names them. A
  removal, an accessor, a hidden or weak entry, a key callable or more than 32 names turns the table back
  into a hashed one.
- **Field sites.** Each `GetField` and `SetField` site has two words of module storage: the shape it last
  found the field in and the slot. A table of that shape has the field there, so a bool or number is read or
  replaced inline. Otherwise the service runs and tells the site, in scratch register `abi::SITE`, where it
  found the field. A table a cached lookup went through (`table::WATCHED`) refuses inline stores.
- **Method sites.** Each `Method` site has a number. The service keeps what the site found through
  prototypes, for receivers of one shape and prototype, in an `abi::Method` record that
  `abi::CallStack::methods` points to. Any change to a watched table counts in `table::changes()` and
  drops every cached method. Native code reads the record itself: a table whose view (`abi::Direct`) has
  the record's shape and prototype (`Direct::proto`, set only when the shape names all its own fields)
  while the count of changes is the record's gets the function without the service. A value without
  fields of its own (a text, a list, a map) finds the methods of its kind first. Where fields are keys
  that holds for a table without keyed entries, unless the language has prototypes. There a map or set is
  known by a token in its view (`Direct::own_native`), which all of them without a prototype and without an
  entry named like a library method share. A store of such a name takes the token away; other stores keep it.
- **Global reads.** The service keeps what a global held, by the constant that names it, in an
  `abi::Global` record that `abi::CallStack::globals` points to. Every change to the globals table counts in
  `table::writes()`; native code takes the value from the record while the count is the one it was kept
  at. Compiled code never stores in the fields of the globals table itself, so no change escapes the count.
- **Elements.** A table's view (`abi::Direct`) tells native code where its elements are and how many can be
  read and replaced. A map that grows its array part by one at the end with no hook in the way (one-based
  indexing, no prototype, no hashed entries) also has `room`, the capacity of its elements, and the address
  of their length (`table::Items` keeps it at a known place). A store one past the end below `room` appends
  in place: native code stores the value, counts its owner and raises the length itself. A change to the
  elements alone (a list method) refreshes only that part of the view.
- **Built-in calls.** A call site whose callee is a built-in (`abi::NATIVE`) goes to
  `Service::CallNative`, which runs the intrinsic without looking at what the site learned.
- **Constructions.** Constructing an instance of a class keeps, per class, the prototype its instances
  inherit from, the function that initializes them and what entering that function takes. It watches
  the class, its ancestors and those of the instance. While none of them changed, native code constructs
  with at most eight fixed arguments through a helper, as a direct call does:
  - `Service::ConstructEnter` makes the instance and pushes the initializer's activation;
  - the helper runs the body itself;
  - it pops the activation inline when the body returned a value that is no reference.

  Anything else finishes in `Service::ConstructLeave`, and a construction the runtime does not enter so
  goes to `Service::Construct`. Inside a fiber the runtime constructs itself, so an initializer never
  suspends where compiled code would not see it.
- **Added fields.** Adding a field that a name hint already found to be a plain add for objects of that
  prototype grows the object's shape directly. The hint also keeps the shape that add started from and
  the shape it led to. An object of that prototype with the same shape takes the next one in a single
  step, without looking anything up. The store's site learns the step too: its `abi::Method` record has
  a zero slot, the shape before, the prototype, the count of changes, and the shape after with the slot
  in its function word. Native code (`dynamic/body/added.rs`) then adds the field itself where the view
  offers room (`Direct::field_room`), and changes what the table keeps through `Direct::grown`. The view
  offers none for a watched, closed, frozen, sealed or weak table, so no change escapes a count. What a
  table notes about names it lacks holds for the shape it was noted at only.
  A table that starts growing its fields gets room for four. Its entries outside a shape are allocated
  with the first of them.
- **Spare tables.** The table of a dying object that held nothing but a prototype and fields is emptied
  and kept, with the storage of its fields, in the context (`table::Spares`). Constructions and literals
  take one before they ask for memory. A table counts no owner of a shape that grows (`table::Held`),
  since the program keeps those until it ends. The construction kept for a class remembers how much room
  its instances came to need.
- **Own fields under roles.** Where fields go through roles, an object's own field still answers first when
  its holder takes over no reads or writes and has no members. A member flagged `OWN_MEMBER` stands for the
  receiver's own entry, so it does not count as one. No site caches this answer, since the holder can
  change.
- **Call sites.** A `Call` with fixed arguments that wants one result or none has a number
  (`Service::CallSite`). For calls that reach the runtime the site keeps the closure it called last when that closure takes plain parameters
  (no defaults, varargs or generator). While the site calls it again, the runtime pushes the activation and
  calls its body directly, without the checks of a general call. A site that changed callee four times
  stays with the general call.
- **Direct calls in native code.** The activations live in C-layout records (`abi::CallStack`,
  `abi::Frame`) that the context's first word points to, and every function has an `abi::Callee`
  record: its body, its registers and how many arguments it takes as they are. A call site calls one
  helper per argument count (`dynamic/direct.rs`), defined once per module. A plain closure, with nothing
  bound to it and no defaults of its own, names its function in its view (`abi::closure_marker`), so a
  site that sees many functions enters each of them as fast as a site that sees one. When the function
  accepts the arguments, the helper checks the stack room and that fewer than `CallStack::limit` activations are live,
  pushes the frame, moves the arguments, and calls the body itself. It does not look at the closure when `infer` proves
  which function it is of. Where no call suspends (`Module::suspends`), the register of the caller keeps the closure alive,
  and the frame only names it. A receiver that nothing reads after the call
  moves too. A body that returned one value is popped there
  too: the value is moved, the body cleared the other registers. Any other callee goes to
  `Service::CallSite`; the last reference to an object, a frame marked for a trace and every other status
  go to `Service::Leave`, for which the frame owns its closure. The runtime sets the limit whenever it measures the
  native stack, never above the frames there is room for.
- **Twins at the entry.** A call site that knows its function calls the numeric twin itself. Everyone
  else (a site with many callees, a built-in that calls back, the runtime) enters the general body. A body
  that loops or allocates an object therefore tries its own twin first (`twin::ENTRY`) when its parameters
  and captures fit, and returns the result as a body does. The entry counts its failures apart from the
  call sites.
- **Calls begun at the lookup.** When the function of a call to a twin is looked up on the receiver right
  before the argument copies, the call begins at that `GetField` (`Pack::method`): the receiver, the
  method record and the function are checked once, and a hit neither counts an owner of the function nor
  writes the registers the skipped instructions set. A miss runs the lookup and tries again at the copies.
- **Last reads.** `ir::live::Ends` tells, per instruction, which registers no path reads again (never
  a parameter or a named local). A `Copy` from such a register moves the value and leaves the source
  NIL, and a direct call whose argument registers end there moves the arguments into the callee, so
  neither counts an owner it drops again right after.
- **Plain registers.** `ir::infer` notes which writes may leave a reference. A register that no write
  ever leaves one in holds no reference anywhere (`Types::plain`). `ir::live::Clean` adds, per loop, the
  registers the loop only stores nil, bools and numbers in whose value no path reads where control enters
  it (no parameter, no named local visible there). Both bodies release those on every edge into the loop;
  inside it, writing them needs no release, a store of a number is a plain store, and the typed body keeps
  them in machine registers without giving up on a release it could not undo. A loop a handler starts in
  has none.
- **One result.** A `Return` of one register moves the value to register 0 and returns `RETURNED`
  instead of filling the result pack. The caller takes it from there; the runtime turns it into a pack for
  everything else. Every such return leaves through one exit of the body, which releases the other
  registers and leaves them NIL: a frame of up to 64 registers tests all their tags at once and, when none
  holds a reference, clears them with plain stores. In a larger frame, returns before which few registers can
  have been written (`ir::live::Touched`) have an exit of their own, which only looks at those: every other
  register is NIL since the function started.
- **Texts.** A text is a word of its own tag (`abi::TEXT`) whose bits point at the shared string
  buffer, one allocation per text. Its `aux` holds the unit mode, the symbol flag and, for a constant of
  the module, its index (`abi::TEXT_NAME_SHIFT`). The buffer keeps its count of owners where a heap
  object does (`abi::STRONG_OFFSET`, `abi::STRONG_STICKY`), so compiled code counts every tag from
  `abi::REF` up (`abi::counted`) the same way, and it moves whole words (tag and `aux` together). A text
  constant loads inline from the module's constants, which `abi::CallStack::constants` points to.
  A text of at most `abi::SHORT_BYTES` bytes that is no symbol is held in its word instead (`abi::SHORT`):
  its bytes, length and unit mode are in `bits`, so it owns no count and two such texts are equal exactly
  when their words' tags and bits are. Every text that short is held so. Making, joining, hashing and
  measuring them needs no buffer; any other text operation gets a temporary one.
- **Compares.** `Compare` of two integers or two doubles is inline whatever the analysis proves; the
  service decides every other pair, since a hook may give any value.
- **Small blocks.** Hosts without the engine's allocator keep freed blocks of up to 1 KiB on size-class
  lists (`lumen_common::classlists`, also the core of `fastalloc`), within a fixed budget.
- **Code that runs once.** In a function of more than `LARGE` instructions (`dynamic/body.rs`), what runs
  outside its loops lowers to the services alone, without inline cases or site caches. Such code is the
  body of a module or similar setup, and the inline cases only made the object larger and LLVM slower.
- **Literals of named fields.** `New` of a `MAP` or `OBJECT` with key and value pairs whose keys are
  names of the program, each once, makes the table on the lasting shape those names reach
  (`t_new_shaped`), with every slot filled at once. Each name remembers the last step it took from one
  shape to the next (`NameHint::step`), so a literal of a known layout repeats no lookup. A frontend whose
  literals have only such fields emits that `New` instead of an empty table and a store per field.
- **Native modules.** A module declared with `lumen_bind` (`#[module]`, `#[op]`, `#[record]`) is
  available to compiled programs of every language when the runtime registers it
  (`managed::dynamic::bind::register`, feature `aot-bind`) and the compiler is told its name
  (`Compiler::add_native`, `--llvm-native NAME`). A frontend loads it with `Builder::bound_module` or
  `bound_module_of`, which call `Intrinsic::BoundModule` with a `Binding`: the `lumen_bind` host name
  whose `only`, `skip` and `rename` apply, the table kind records are made as, whether names are camel
  case, and whether integer results must be exact doubles. The result is an object of the module's functions and constants, or NIL when the runtime
  has no such module. The runtime converts arguments by the program's rules (`CHECKED_ARITY`,
  `DOUBLE_NUMBERS`, `COERCES_TO_NUMBER`, ...). A record argument of numeric fields is read through the
  slots of its lasting shape by a shared `RecordCache` plan, and a record result is made on the shape
  the program's own names reach, so the program's field sites keep hitting. With records of the `VALUE`
  kind the fields are the table's elements, in declaration order, as positional records keep them.
  A callback can be any function of the program. Classes and writable buffers of native modules are not available to
  compiled programs yet.

  Signatures also have the body of an `#[op(inline)]` fn (`lumen_common::native::body`). `ir/bound.rs` makes an IR function of
  it that does the same for the types it declares, and calls the native for anything else. `ir/bound/placed.rs` puts it in place
  of the calls that can reach the native, behind `RunsBound`: whether a value is the function that `BoundFunction` gave a number when
  the program started. The passes after it know nothing of natives.

  A language that resolves names or checks calls before the program runs needs the module's
  signatures too. `lumen_bind::signature` (feature `signature`) writes them as JSON from the
  descriptors (`signature::of::<Host, Module>()`, run in a build that links the module) and reads them
  back (`signature::Module::parse_named`); `--llvm-native NAME=FILE` hands the file to the compiler
  (`Compiler::add_native_signatures`, `native_signatures`). The frontend declares what they list in
  its own environment, as an interpreter that installs the module would, so the lowering it writes is
  the same on every route: GDScript names the module as a global and calls its functions without a
  receiver; Pascal declares its records, enumerations and functions (with their parameter and result
  types) and reads the members it calls into globals before the main block. Only the loading differs:
  the compiled program asks the runtime for the module, the interpreter is given it by its embedder.

### Types and passes for every output

`ir/infer.rs` and `ir/opt.rs` work on the IR, so bytecode and LLVM get the same speed-ups.

`infer::module(&Module) -> Vec<Types>` is a forward data-flow analysis over the paths of `ir/flow.rs`. Where
paths meet it keeps what all of them agree on. A handler starts from what held anywhere inside the region it
guards. It knows constants, what operations produce under the rules (`binary_type`, with the shared number
rules `arith_type`, `comparable`, `converts`, `counter_type`), `Op::Typed`, `param_types`, `Function.result`,
the fields of `Object(layout)` and the layout of a class after `UseLayout`. A branch on a test narrows the
tested register on one edge: `InstanceOf` against a class with a layout, and the tag of a value (`TagOf`)
compared with a constant tag.

- `Types::get(instruction, register)` is the type before the instruction. Types are kept for the registers an
  instruction names, read or written, so memory stays small for functions with thousands of registers and
  instructions. Other registers and unreachable instructions are `Any`. `Types::result` is what the function
  returns first.
- Across functions it follows calls of known functions: a global that is stored once with a function, and a
  closure called through the register it was made in. Such a function gets the join of its arguments as the
  types of its parameters, unless a declared type says more. Any other use of its value (stored, passed,
  returned, joined with another one, or a name that reflection can reach) makes its parameters unknown. A call
  of a function that has not returned yet continues nowhere, so a recursive function finds the type of its own
  result.
- It follows captured variables whose every store is known (`ir/settled.rs`). A cell or a capture by value holds
  the join of all that is stored in it: a type, a namespace or a library function. A variable that only ever
  holds closures of one function has that function, and one that holds one constant is replaced by it
  (`settled::constants`) where nobody can see it unset. A function whose returns all give closures of one
  function gives its callers that function.
- It follows the declared library (`ir/spaces.rs`): namespaces, library functions and constants, through
  registers, captured variables and globals that are stored once. A name counts as unchanged while nothing is
  stored under it. A namespace is known while it is only read and stored to by constant names, called,
  constructed, tested or compared by identity, or the receiver of a call that does nothing with it. Any other
  use (passed, stored, returned, a computed name, joined with another value that is still read) makes all its
  names unknown. The table of the globals is such a namespace: whoever gets it out of sight can change every
  global. `Types::library` lists the operations that read or run something known, and `library_type` gives
  the results of library functions.
- Integer arithmetic is `Any` under the rules that promote on overflow. Whether other integers overflow is
  not a question of types: operations that can raise an error are never taken as pure.
- A module that cannot be analyzed within its limits gets no types. A function with more than 100000
  instructions gets none either.

`assigned::module` runs first: a forward analysis of which registers can hold the hole of an unset
variable (written by `Const` of a hole, `GetCell` with `unset`, `GetCapture`, the receiver of `Method`,
and copies of those; a parameter of a function that marks missing ones until `BranchGiven` says it was
given). `CheckSet` of a register that cannot be unset goes. A handler sees the registers as they were
before and after each instruction it guards.

`opt::module` runs in `Module::prepare` after verification and before the operands are fitted. Every pass keeps
the operations that can raise an error or run code of the program where they are, with their positions,
rules and handlers. What it knows about constants and copies ends at a place where control can arrive from
elsewhere (a branch target or a handler), and writes of registers that a debugger shows by name stay.

| Pass | Does |
|---|---|
| Constant folding | `Binary`, `Negate`, `Invert`, `Truth`, `Compare` and `Convert` of known numbers, bools and texts become `Const`, never where the result would overflow, divide by zero or need the rules of text. `Branch`, `BranchNil` and `BranchCompare` on known values become `Jump` or nothing |
| Constant form | A `Binary` whose right operand is a number held in a register reads it as `Operand::Const` |
| Copy propagation | A scalar operand reads the original of a copy, when the copy has no type of its own that the original lacks |
| Typed forms | `Binary` of `Add` or `Sub` with a small whole constant on an `Int`, `Int32` or `Num` of the same kind is `Op::Increment`. `Truth` of a `Bool` and `Convert` to its own type are `Copy` |
| Dead operations | An operation without effects whose results are never read goes. Only constants, copies, closures and cells, and arithmetic, comparison and conversion on operands whose types make them unable to fail |

`ir/definitions.rs` comes first when `Module::declare` runs. A library function calls what it is given from native code,
where no pass sees that call. So a language can bring functions of its own that do exactly the same as functions of its
library: `Library::definitions` has their numbers by `Intrinsic`. A call of a declared name with a definition gets the
body of that function in its place when one of its arguments is a known function. `RunsNative` tests before it that the
receiver is an ordinary container and the function that of the library; otherwise the call happens as it was written. The
passes after it know nothing of all this: what is left is a loop with an ordinary call. The compiler has no list of such
functions, and a definition is written in the language itself (`crates/lumen-js/src/ir/definitions.js`). Any function can
have `Traits::in_place`, which puts it in place of all calls that are known to be one of it. `ir/receivers.rs` calls a function straight that is called through its own method
`CallWithReceiver` or `ApplyWithReceiver`, after the same test, so that the passes after it know the call as well as any
other. The list of `ApplyWithReceiver` becomes the part of a `CallList`. `ir/splice.rs` has what this and the next passes share to put code in the place of an operation.

`ir/cursors.rs` steps through lists by position where an iterator would be made for one loop. `StepsPlainly` tests before a
loop over a value that an `Iterate` of it goes over a list in place. An output may always answer false, and the
iterator stays for that. A small loop is there twice then, once for each way, so that what is known about the elements
of a list does not get lost where an iterator could have given them.

A call that takes some of its arguments out of lists says so: `CallList` and `ConstructList` have parts, each one
register or all of a list, and `Expand` makes such a list of whatever can be iterated, where the values are asked for.
`InitializeList` and `NewList`, a new list of such parts, are alike.
`ir/expand/in_place.rs` comes before `ir/classes.rs` and leaves out the copy of a list for which `StepsPlainly` says yes
and that nothing can change before the call: the call reads it where it is. When the expected function has a fixed number
of parameters and cannot see how many arguments there are, `Unpack` takes them out of the list for an ordinary `Call`,
`Construct` or `Initialize`. Which function a class constructs with cannot be tested there, so for `Construct` the list has
exactly as many elements as that function expects. For bytecode `ir/expand.rs` puts all the arguments into the list of
the first `Expand` instead, when `encode::fold` runs. A `NewList` that reads no list in place becomes such a list too.

A list that the function itself makes and then takes apart need not exist, unless the program changed the steps that
`Unpack` asks it for. So after `ir/cursors.rs` such an `Unpack` gets a `StepsPlainly` before it, and the way for yes takes it
apart by position (`Spread::Items`). A few values taken out of any other list are read one by one behind the same test and one
of its length. Where nothing else ever sees the list, `ir/scalars.rs` keeps its elements in registers and
answers the test with `Intact { steps: true }`: whether the library goes over its own values as it declares. An operation
that has such a list as a part gets the elements as parts instead, and is the ordinary `Call`, `Construct`, `Initialize` or
`New` when no list is left.

`ir/classes.rs` follows. A construction whose initializer is expected becomes `Instance` and an ordinary call, and a
read or store of a name that only accessors of the program have becomes `FindAccessor` and one. `Initialize` becomes
`FindInitializer` and one. `GetParent` becomes `GetPrototype` and a `GetInherited` or `FindAccessor` of what that gives.
An initializer that asks for the class with `NewTarget` gets a copy for each construction in
a loop, which captured the class; `FindInitializer { asks }` and `Instance { asks }` say whether the initializer may be such a
one. In that copy, what `Initialize` and `InitializeList` run gets a copy of its own, and so on for each class that this one is
based on, up to eight. The arguments that an `InitializeList` hands on are then as many as the construction has. What was
written stays as the other way, so nothing has to be proven about a class: the output answers from the lookup before, while
nothing that it went through changed.

`ir/inline.rs` runs functions in place after that. A call whose function is only expected tests for it and stays for any
other. Where a call is expected to reach one of a few functions (`ir/expect.rs` says which), each small one gets a test and
its body. Where the function comes out of an object, a field site has room for one shape: another one is found in the
program-wide records by shape and name (`abi::Lookup`), which the runtime fills once a site has seen two.

`ir/classes.rs` then shortens what is left of an accessor whose body stands in place of its call: when nothing there uses
the closure, `HasAccessor` leads to the body with one test, and the lookup stays for any other accessor.

`ir/natives.rs` does what `ir/resolve.rs` cannot prove. A call that is written like one of a library function tests what it
found with `RunsNative` and does the operation in place. The call stays for anything else.

`ir/attempts.rs` runs last, for native output. In front of a call of a method whose declared name suggests one of
`attempted`, an `Attempt` does the same in place when the receiver is an ordinary container or text. When it is
not, it has done nothing and control goes to the call as it was written. Before that, `ir/joins.rs` makes one `Concat` of
additions in a row that are known to join texts and numbers.

`ir/cursors.rs` does the same for a call that makes an iterator over a list, map or set (`ListKeys`, `ListValues`,
`ListEntries`, `MapKeys`, `MapValues`, `MapEntries`) when only a loop, a list being built or an assignment to several registers
uses it. A list is stepped through by a position in a register, and a pair that is taken apart at once is not made. A map or
set is iterated itself. This is for operations that follow `ITERATOR_RECORDS`, and runs after functions went in place.

`ir/arguments.rs` settles missing and extra arguments next. A call known to run one
function passes the constant defaults of the arguments it lacks. A function that only reads the length and
elements at known positions of its `RestList` reads them with `RestCount` and `Varargs` instead.

`ir/inline.rs` runs the bodies of functions in place of their calls, for native output, a few rounds with
`ir/resolve.rs` between them. It takes calls whose callee `infer` proves, or for which `ir/expect.rs` expects one
function. `Op::IsClosure` asks whether that one is there, and the ordinary call is kept for any other. Where
nothing else can be there, neither is needed. The body gets registers of its own, returns become jumps, and what
its frame would have let go of is cleared at the end. A captured variable is that of the caller, when both have the
same one. A variable that exists once in the whole program is captured by the caller too. Others are read out of
the closure with `Op::CaptureOf`. A small function that calls no known one also runs in place outside loops, in functions that
a loop calls. Functions that look at their call, suspend, call themselves, or whose frames an
exception shows stay calls. So do two others that gain nothing. A function with a loop of its own hides what its call
costs and is compiled better by itself, unless the caller passes a function it makes, which that loop can then run in
place. A function that only computes with numbers has a version in machine registers (`twin.rs`), which a caller of
the same sort calls. In a loop of any other caller it still runs in place when it is proven to be the one there,
because the number that goes from one call to the next would change its type twice each time. `ir/splice.rs` writes copied bodies, for `ir/generators.rs` too.

`ir/statics.rs` runs behind that, for native output. A variable whose cell is made once in a whole run gets a *static* in
its place (also when several registers have the cell, as after `ir/scalars.rs`): one of the `Module::statics` words that the program has beside its registers, which `GetStatic` and `SetStatic`
name by number. No function captures such a variable, so closures get smaller or capture nothing. The code that runs
once is that of `init`, and of a function whose only closure such code makes and calls at once. A static holds HOLE
until something is stored in it. A read reports that, unless it is `unset`, which the pass also writes where nobody can
find the variable without a value. `once` on a read says that every later read finds the same, so that one can stand
for all. Each open program has its own statics, which keep what they hold until it ends. Bytecode has none. The
analyses number them with captured cells (`STATIC`), so what holds for one holds for the other.

`ir/scalars.rs` runs after each of these rounds and once more before `Module::fit`. A table with fixed names, a list of a
fixed length, a closure or a cell that a function makes and that only operations on known parts of it use is
not made: each register that holds one gets a register for each part. Stores need to know exactly which registers
hold the same one, and a read needs a part that is there on every path, so that nothing inherited can answer. A table
whose last use on some path is anything else is made there. Tests for nil, a kind or a known closure on what the function
made are settled, also when it stays.

`ir/resolve.rs` runs for native output, on the whole program after captured variables are copied into closures. A
read of an unchanged constant becomes `Const`, and a call of a known library function with fixed arguments and at
most one result becomes `Op::Library` with the same arguments (`Truth`, `Copy` or `New` where that is all it does),
without the receiver, which such a function does not get. Constructions go the same way. Functions that enter code
they are given stay calls. The lookups that then nobody reads go. A new library function that needs nothing from
its call site is added to `stands_alone` there, and its result to `library_type`.

`Op::Library` on numbers is computed in place, by one implementation (`native::computed` says for which kinds,
`Numbers::primitive_value` how) in the general body, the typed body and the numeric twins. The general body tests
the tags it does not know and asks the service otherwise.

`ir/copies.rs` runs before and after `Module::fit` for native output. A read of a copy, or of a constant or captured
variable that another register holds too, reads the first one, over blocks. A value that is made only to be copied is made
in its place, on every way to the copy, and read there until then. `fit` gives all calls of a function the same registers, so its copies can only go after it. Three things
stay copies, because the lowering looks for them in front of a call: numbers that are arguments, what follows directly
on a lookup, a new table or a closure for the call, and the last two of a call.

`ir/settled.rs` also knows when a variable has its value. A cell that is made empty and gets its one value later in the same
function is never found empty by a function that cannot have run by then: nothing but closures and variables that
are followed had a closure of it, or of a function that can call it. Reads of a constant become that constant there
(`Settled::ready`), and a call of the one function in it needs no `IsClosure`. `Module::prepare` repeats this, as
the value of one variable is often computed from others. For native output `Module::separate` comes before that. It gives
values that only share a register one of their own when closures capture it, since what is known about a cell is known
about every value of the register it is made in.

A name that nobody else can write down (`Library OwnName`, see `abi::OWN_NAME`) belongs to fields that only the object
itself has: `GetOwn`, `SetOwn` and `AddOwn` look at no prototype, work on frozen objects, and raise an error where the
object has no such field or, for `AddOwn`, has it. No listing of an object shows them. `ir/names.rs` gives a place that makes such
a name at most once in a run a constant, and turns the operations into `GetField`, `SetField` and `Define` with it.
The name still says which of the two an operation is (`Const::is_own_name`), and its slow way asks the services `GetOwn`,
`SetOwn` and `AddOwn`. A name made in a loop or by a function that runs again stays a value.

`ir/natives.rs` can ask `Op::Intact` once, in front of the lookups of a call of a library function, and share the answer up to the next
operation that can run code. A number, integer or bool that `ir::Library` declares in a namespace is read the same way. It is
true when all that the program asks it for is as declared: the pass lists those members with their values in
`Module::relied`, and leaves out the globals and members that the program or the set-up of its language assigns by name, for which each call tests what it found.
The native runtime keeps the answer in one word (`CallStack::library`, `managed/dynamic/table/declared.rs`). It looks at the members
when the program is opened, and then again when a table that holds one, or the table of the globals, changes other than by a
store of compiled code, which it refuses there. The word becomes 0 when a member or its global is another one, and stays 0. A numeric twin only
has the way for yes, and whoever calls it reads the word first. An output says whether it keeps that answer; without it
each call tests what it found.

`ir/branches.rs` runs before and after those two, for native output. A branch tells what a register holds on both ways: nil, null,
a hole, something that counts as true. Later tests of that go one way. The tests for missing arguments in bodies
that were put in place of calls go where the value cannot be a hole. A test that only the next branch reads becomes part of it,
and jumps go where they lead in the end, past a test ahead whose answer is known on that way. What counts as true is only kept where no hook and no table without
elements can change it.

`ir/generators.rs` follows. Where a loop, a list being built or an assignment to several registers is all that
steps through the result of a call known to run one generator, the body of the generator runs in the function
itself: its registers get places there, one more register says where it goes on, and a yield is a jump to what
follows the step. The body must read nothing about its call or its closure, show in no trace, and have no
handler where it yields, so that closing it runs none of its code.

`ir/expect.rs` runs for native output, on the final code. It adds to `Types` what `infer` cannot prove:
`Types::expected(instruction, register)` before an instruction that reads the register, and
`Types::expected_after(instruction, register)` for one that writes it. These are guesses that can be wrong, so
the lowering tests the value and does the usual thing otherwise. A field is known by its name alone, elements by
the place that makes the container, and calls by the functions that reach the callee through fields, variables
and library functions. What none of that tells is a number when it is next used as one.

`ir/specialize.rs` uses what functions expect. `Module::declare` runs it for native output. The code of a
function becomes two copies on the same registers: the first one compares `TagOf` of the register with the tag
of the expected type, which is all `infer` needs to know the type from there on, and the second one is the code
as it was. A failed test continues at the same instruction of the second copy, so nothing runs twice, no value
changes and nothing is raised. There are two bodies at most, however many types are expected, and a function
that gains nothing keeps its code:

- A test is made only when it saves at least two tests of the operations behind it. Operations in a loop count
  four times, except those on numbers, which a loop keeps in machine registers anyway. A comparison of two
  unknown values for equality is worth a call of the runtime once one of them is a text.
- Expectations in a loop, inside a guarded region and where open values wait for the next operation are not
  tested.
- Functions of more than 400 instructions, module bodies, generators and asynchronous functions, and functions
  that create closures, cells or classes keep one body.
- A function that may only handle numbers is left to its numeric twin, which tests its arguments itself.

`twin.rs` and the typed body use the number rules of `infer` (`const_type`, `arith_type`, `comparable`,
`converts`, `counter_type`) and its `mentions`. They still run their own guarded analysis for what must be
checked at run time.

### IR to bytecode

`ir::encode::module(&Module, &dyn Target<L>)` writes a prepared module as the register bytecode that the
interpreter and the JIT run (`ir/encode.rs` and `ir/encode/*.rs`). One encoder serves every language. A
`Target` gives it the language's constants (`constant`, and `small` for those `LoadInt` makes), the data a
language keeps with a prototype (`data`, which also receives where every instruction and handler ended up in
`Placed`) and the operations that have no core instruction (`operation`). `operation` receives the operation
with the registers of the bytecode, writes words through `Out` (a `bytecode::Builder`) and returns false when
the language has none. The encoder then fails with the function, the line and the operation. `takes` lets a
language write an operation itself that has a core instruction, such as the names of a Python module body,
which live in the namespace the body runs in. `compares` says which comparisons the interpreter's own
instruction does; the others reach `operation` as values. `binds` says that the language binds the
arguments of every call of a function itself. `calls` turns a service the interpreter has as a value
into a call. `one_number` says that every number is of the same kind to the language, so that no instruction
depends on the kind of an operand; the encoder then does not infer types, which takes long. `Out::temp` gives up to four temporary registers for one instruction and `Out::operand`
puts a constant operand into one.

| Step | What it does |
|---|---|
| Jumps | A jump to a jump goes to the end, unreachable code goes. A forward branch that does not reach is written again with far jumps |
| Registers | Liveness over `ir/flow.rs` (a handler's reads are alive in its whole guarded part). Registers alive together get different places, both sides of a `Copy` the same one when they can. Parameters keep their places. Runs of operands (calls, `Concat`, `Return`, loops over `at..at+3`) are placed as one block |
| Calls | A callee frame starts at its callee and covers everything above, so what is alive after a call lives below the callee, and below its receiver when it has one: the callee may take the receiver out of its place. A call whose callee or arguments are needed afterwards, or that cannot be placed so, gets a window of its own with copies |
| Open values | The register where open values start is the same for every operation that leaves them and takes them. If they would have to start in different registers, encoding fails |
| Too many registers | At most 255 of them are narrow. What does not fit moves to a wide register (`MoveFrom`, `MoveTo`) and takes a narrow one for the instruction that uses it. Only registers that are not part of a run and not alive across a call can move |
| Folding | A constant operand of `Binary` is the constant form. A `Compare` that only the next `Branch` reads is one compare-and-jump. A `Copy` between equal places is dropped. `Binary` of two registers of the same known type (`infer`) is the typed form when the language sets `TYPED_ARITH` |
| Handlers | `Enter` and `Leave` are `PushHandler` and `PopHandler`. `Placed::handlers` tells the language which handlers also run when a suspended function is closed |
| Debug data | Lines, and the names of local variables with their registers (wide ones too). The bytecode keeps no columns |

`Out::rules` gives the rules an operation follows and `Out::own_rules` those that differ from its
function's, so a language that mixes rules in one program (JS: strict and sloppy code) writes another
instruction for such an operation. `releases` says that a value goes as soon as nothing holds it, and
`steps` that an iterator takes two registers.

Operations with no core instruction, which every language has to write through `Target::operation`:
`Invert`, `Convert`, `Increment`, `Format`, `Delete`, `Contains`, `GetSlice`, `SetSlice`, `GetParent`, `Define`,
`Accessor`, `GetPath`, `GetHostField`, `GetPrivate`, `SetPrivate`, `New`, `NewSized`, `NewObject`, `NewClass`, `UseLayout`, `NewFilled`, `NewRepeated`, `Append`, `Extend`, `SetRun`,
`CopyValue`, `GetPrototype`, `SetPrototype`, `InstanceOf`, `Expand`, `CallList`, `Construct`, `ConstructList`, `RestList`, `ArgCount`, `RestCount`,
`NewTarget`, `Iterate`, `Next`, `Unpack`, `CloseIterator`, `IterateAsync`, `NextAsync`, `CloseAsync`, `Throw`,
`Fail`, `CheckSet`, `Await`, `Delegate`, `Library`, `BranchNil`, `BranchGiven`, `RunsNative`, `Attempt`, an unproven `Typed`, and these forms of
core operations: `Call` and `TailCall` with a receiver, `GetCell` with `unset`, `GetGlobal` with `optional`, `Binary` of a
bitwise operator, `Compare` and `BranchCompare` of `Same` and `Strict`. `Binary { in_place }` is written as the
ordinary instruction; a language that needs the difference finds it through `Placed::main`.

Functions that create closures of each other cannot be written: a bytecode closure holds the prototype of its
function. Branches inside a function reach 32767 words, handlers too; the end of a longer loop goes back
through a `JumpX`, and a function with such a loop is not compiled to native code.

## 6. What still cannot be compiled ahead of time

Only source text that first exists while the program runs: `eval(input)`, `new Function(input)`, Python
`exec(input)`, Luau `loadstring(input)`, and loading an assembly or module that was not part of the build.

## 7. Remaining work

| Work | Why |
|---|---|
| Types in the numeric twin and the typed body | They share the number rules of `infer` but still find what registers hold by their own guarded analysis (`Act`, `Kind`, speculation on unknown arguments). `infer::Types` does not carry what must be checked at run time |
| More frontends say what they expect | Only the annotations of TypeScript arrive as `expects`. Annotations of Python and types of Luau that nothing checks can use the same field |
| Expected types in the numeric twin | `twin.rs` takes a test of a tag for an operation it cannot do, so `ir/specialize.rs` leaves functions that may only handle numbers alone. Where the kind of a register is known, the twin could follow the branch |
| Layouts for non-tables and enumeration flags | `UseLayout` takes a table class. A property made non-enumerable stays visible when its name is in a layout |
| Frontends use the signature | Some frontends still write defaults and named parameters out themselves; they should fill `defaults`, `names`, `only_*` and `marks_missing` instead |
| The rest of JS | Every other language writes its bytecode only from Lumen IR. A JS script whose function runs `eval` of text made at run time, and arrows and methods made by such a script, still run on the tree-walker |
