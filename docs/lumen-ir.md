# Lumen IR: one program format for every language

```
syntax tree of any language --\
                               >-- Lumen IR --+--> bytecode -> interpreter and JIT
C# assembly ------------------/               \--> LLVM IR  -> object file
```

That is the design. A language is translated once, to Lumen IR, and everything that runs programs
starts there. Section 7 says which parts still work differently.

Ahead-of-time (AOT) compilation has one input format and one lowering. A language crate ends at
Lumen IR. Everything after it is written once and cannot tell which language a program came from.

| Part | Place |
|---|---|
| Format, builder, checks, printing | `crates/lumen-vm/src/ir/` |
| Bytecode to IR, shared by all bytecode languages | `crates/lumen-vm/src/ir/import.rs` |
| IR to LLVM IR | `crates/lumen-vm/src/bytecode/jit/llvm/dynamic/` |
| Runtime that compiled programs call | `crates/lumen-vm/src/managed/dynamic/`, contract in `src/aot_abi/dynamic.rs` |

## 1. Rules

1. **A frontend ends at Lumen IR.** It never calls a runtime service, `lumen-codegen` or LLVM for a
   compiled program. `crates/lumen-vm/tests/boundary.rs` fails the build when one does.
2. **No language names after the frontend.** The IR, the lowering and the runtime do not mention a
   language, not even in a comment. The same test checks that.
3. **Meaning is data.** When two languages differ, the difference is an operand of the operation or a
   rule of the module. It is never a check for the language.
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
| `exports` | Functions published as globals |
| `rules` | What operators and accesses do where languages differ (`Rules`) |
| `usual` | Which number type untyped operands usually have. Only a hint for speed |
| `suspends` | Whether an ordinary call can suspend the program |
| `library` | Names the language gives to intrinsics, hooks, types, errors and messages |

A `Function` has parameters (first registers), captures, traits (variadic, generator, asynchronous,
method, ...), an optional handler that covers the whole body, names of local variables, and `code`: a
flat list of instructions, each with a source position.

Registers are mutable, untyped and unlimited in number. The IR is not SSA, which keeps frontends
simple. Lowering finds number types and builds SSA.

Branch targets are positions in `code`. While a function is written, they are labels.

## 3. Operations

| Family | Operations |
|---|---|
| Values | `Const` `Copy` `Clear` |
| Shared variables | `NewCell` `GetCell` `SetCell` `GetCapture` `GetCapturedCell` `SetCapturedCell` `Closure` |
| Globals | `GetGlobal` `SetGlobal` |
| Arithmetic | `Binary` `Negate` `Invert` `Truth` `Compare` `Convert` `Length` `Concat` `Format` |
| Access | `GetIndex` `SetIndex` `GetField` `SetField` `Method` `Delete` `Contains` `GetSlice` `SetSlice` `GetParent` `Accessor` |
| Containers and objects | `New` `NewObject` `NewClass` `NewFilled` `NewRepeated` `Append` `Extend` `SetRun` `CopyValue` `GetPrototype` `SetPrototype` `InstanceOf` |
| Calls | `Call` `TailCall` `CallList` `Construct` `Return` `Varargs` `RestList` `ArgCount` |
| Loops | `ForPrep` `ForLoop` `ForInPrep` `ForInNext` `ForInLoop` `Iterate` `Next` `Unpack` `CloseIterator` |
| Errors | `Throw` `Fail` `Enter` `Leave` |
| Suspension | `Yield` `Await` `Delegate` |
| Control | `Jump` `Branch` `BranchNil` `BranchCompare` |
| Other | `Library` (call an intrinsic) `Line` `Nop` |

Operands are complete: a call lists its argument registers, which may be any registers, and says
where its results go. A pass (`ir/fit.rs`) makes operand runs consecutive where the runtime needs that,
and adds no copy when they already are.

Error handling is a stack: `Enter { handler, value }` until the matching `Leave`. `ir/flow.rs` computes
which handlers are active at every place, and reports code that can be reached with different ones.

## 4. Writing IR

Every bytecode language implements `ir::import::Source`. The shared importer translates the core
instructions. The language only writes the operations of its own instructions:

```rust
impl Source<Runtime> for MyLanguage {
    fn rules(&self) -> Rules { RULES }
    fn constant(&self, value: &Value) -> Option<Const> { .. }
    fn library(&self) -> Library { .. }

    fn instruction(&self, p: &Proto<Runtime>, pc: usize, i: &Insn, out: &mut Unit<'_, Runtime>) -> Result<bool, String> {
        if !i.is_ext() { return Ok(false); }            // the shared translation is right
        let (a, b) = (i.a(), i.b());
        match i.opcode() {
            ext::COALESCE => {                          // R(a) = R(a) if it has a value, else R(b)
                let done = out.label();
                out.branch_nil(a, false, done);
                out.copy(a, b);
                out.bind(done);
            }
            other => return Err(format!("no operation for {other}")),
        }
        Ok(true)
    }
}

compiler.add_program(import::module(&MyLanguage, &roots, &entries)?)
```

A frontend without bytecode, such as C#, writes `Function`s with `ir::Builder`, puts them in a `Module`
with `Module::link` and calls the same `add_program`.

## 5. Checks

- `Module::prepare` removes code that cannot run, verifies the module and then fits the operands. It runs
  on every program, not only in tests. An error names the function, the line and the instruction.
- `Module` prints as text. `LUMEN_VM_JIT_LOG=1` shows the module that lowering receives.
- `ir/tests.rs` builds modules without any language. One test lowers every operation.
- `tests/boundary.rs` enforces rules 1 and 2.

## 6. What still cannot be compiled ahead of time

Only source text that first exists while the program runs: `eval(input)`, `new Function(input)`, Python
`exec(input)`, Luau `loadstring(input)`, and loading an assembly or module that was not part of the build.

## 7. Remaining work

| Work | Why |
|---|---|
| Rules per operation instead of per module | JS strictness belongs to a function, Python's missing key to a read. Both are module-wide now |
| Proven and expected register types, class layouts | C#, Pascal and typed GDScript know more than lowering uses |
| `finally` as a region | Each frontend still writes every exit of a cleanup block itself |
| Argument binding from a signature | Defaults and named parameters are still written out by frontends |
| Encode the interpreter's bytecode from IR | JS still compiles through its own stack bytecode first |
