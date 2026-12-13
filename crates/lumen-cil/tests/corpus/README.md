# C# differential corpus

`../cs/<area>/<name>.cs` are small deterministic programs (top-level statements, `net11.0`, invariant globalization).
Each has `<name>.out` next to it: the stdout of the program on CoreCLR with `\n` line endings. A Lumen run of the
compiled assembly must print exactly the same text and exit with code 0. The `.out` files are committed so the
harness needs no dotnet at test time.

Areas: objects, structs, exceptions, generics, delegates, async, strings, collections, linq, math, spans, statics,
interfaces, boxing, enums, arrays, records, patterns, game.

## Rebuilding expected outputs

    pwsh crates/lumen-cil/tests/corpus/expected.ps1 [-Area <glob>] [-Name <glob>] [-Work <dir>] [-Parallel 4]

For each program it builds `<Work>\bin\<area>_<name>\<name>.dll` (plus runtimeconfig and deps) with
`Prog.csproj` (`-p:Src=<file>`), runs it, and overwrites `<name>.out`. `<Work>` defaults to a temp dir outside the
repo; the built assemblies there are what the harness can load when it needs dlls. Programs that fail to build or exit non-zero are listed as failures; nothing is deleted.

A program whose first line is `// features: runtime-async` is built with `-p:Features=runtime-async=on` and
`-p:EnablePreviewFeatures=true` (the .NET 11 SDK compiler emits `MethodImplOptions.Async` methods without state
machine classes; the runtime needs no switch). These are the `async/ra_*` programs.

## Rules for programs

- No time, randomness, hash order, culture or machine dependence. Thread timing is fixed with gates
  (`TaskCompletionSource`, `Thread.Join`), never sleeps.
- Do not print values that vary between runs: `string.GetHashCode`, stack traces, addresses.
- Uncaught exceptions are failures; catch and print instead.

## IL tests

See `../il/VENDORED.md`.
