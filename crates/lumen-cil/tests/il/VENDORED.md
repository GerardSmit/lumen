For the upstream dotnet/runtime projects, original xUnit assertions and CoreCLR comparison, see [RUNTIME.md](RUNTIME.md).

Vendored from the .NET runtimelab checkout, `src/tests/JIT/CodeGenBringUpTests`
(<https://github.com/dotnet/runtimelab>), MIT licensed, copyright .NET Foundation and Contributors.
See `LICENSE` in this directory.

- `bringup/*.cs`: 159 files copied unmodified. `Call1.cs` (returns void) and `LocallocLarge.cs` (needs
  `TestLibrary`) were not copied.
- `shim/Xunit.cs`: replacement for the xunit `[Fact]` attribute (not from runtimelab).
- `manifest.txt`: every test the corpus uses.
  - `cs|<file>|<class>`: a vendored C# test; `<class>.TestEntryPoint()` returns 100 on success.
  - `il|<path>`: an `.il` test under `src/tests/JIT/IL_Conformance/` in a runtimelab checkout. These are
    referenced by path, not vendored (398 files). Each has `main` as entry point and returns 100.
    The `.il` files that were left out: `beq_r4/r8`, `bge_r4/r8`, `bge_un_r4/r8` (unhandled exception),
    `conv_ovf_i8_i` (returns 0) and `ConvDLL` (library).

## Building

`build.ps1` builds every manifest entry into `<Work>\<id>\t.dll` (C#) or `t.exe` (IL), writes the runtimeconfig,
runs it on CoreCLR and checks the exit code is 100:

    pwsh crates/lumen-cil/tests/il/build.ps1 [-Work <dir>] [-Runtimelab D:\Sources\runtimelab] [-Filter bringup-name]

- C# tests are compiled with `corpus/Prog.csproj` (net11.0, `Optimize=false`) together with `shim/Xunit.cs` and a
  generated `Entry.cs` (`LumenEntry.Main() => <class>.TestEntryPoint()`).
- IL tests are assembled with `ilasm /exe` from the `runtime.win-x64.microsoft.netcore.ilasm` NuGet package
  (found in `~/.nuget/packages`; `dotnet add package Microsoft.NETCore.ILAsm` or restore any project that
  references it to get it). The `[mscorlib]` and `xunit.core` extern references need no resolution at run time.
- Current state: 557 of 557 pass on CoreCLR (.NET 11.0.101).
