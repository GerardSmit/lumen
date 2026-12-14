# crosstest: cross-language differential stress/fuzz harness

Runs the same program on every Lumen tier and on the language's reference runtime, and reports
any difference in stdout (or one side failing while the other succeeds). It targets the bug class
of state handed to a caller mechanism (trampoline, pending yield/error, parked call) that does not
exist on some entry path: directly entered frames, JIT-compiled frames, frames re-entered from
native callbacks. Python 3 stdlib only.

## Running

```sh
export CROSSTEST_LUMEN=path/to/lumen-cli        # else target/{fast,release,debug}/lumen-cli
export CROSSTEST_LUAU=path/to/luau              # default: luau on PATH
export CROSSTEST_GODOT=path/to/godot-console    # default: godot on PATH (Godot 4.x)
export CROSSTEST_WORK=/tmp/crosstest            # scratch dir, default <tmp>/lumen-crosstest
# also CROSSTEST_NODE, CROSSTEST_PYTHON, CROSSTEST_DOTNET (default node, python3/python, dotnet)

python3 -B scripts/crosstest/crosstest.py fuzz --lang all --seed 1 --count 2000 --jobs 12
python3 -B scripts/crosstest/crosstest.py stress --lang all
python3 -B scripts/crosstest/crosstest.py replay
python3 -B scripts/crosstest/crosstest.py repro tests/crosstest/corpus/gd/<id>.gd   # one case, every config, diffs
python3 -B scripts/crosstest/crosstest.py minimize some/program.luau  # minimize and archive a divergent file
python3 -B scripts/crosstest/crosstest.py gen --lang py --seed 7      # print a generated program
```

`--lang` takes `js`, `py`, `luau`, `gd`, `cs`, `all` or a comma list. Other options: `--jobs`
(default: half the CPUs), `--timeout` (seconds per run, default 30), `--configs default,eager`,
`--no-minimize`, `--no-archive` (keep minimized findings in the work dir), `--per-bucket` and
`--max-tests` (minimizer effort), `--no-report`.

- `fuzz` generates programs, runs them, groups divergences by signature, minimizes the smallest
  program of each signature and archives it. Program `i` of a run uses seed `seed * 100000 + i`;
  unminimized divergent programs and programs the reference rejected are kept in
  `$CROSSTEST_WORK/findings/`.
- `stress` runs the hand-written templates in `templates/` at every depth they list.
- `replay` reruns the corpus and exits non-zero while any case still diverges.
- `repro <file>` reruns one case on the reference and every config and prints a diff per divergence.

`fuzz` and `stress` overwrite `tests/crosstest/report.md`: totals per language and config, every
signature with its count, the minimized example, expected vs actual output and the repro command.

## Findings and the corpus

A finding's signature is (language, set of diverging configs, kind), the kind being
`wrong-output`, `lumen-error`, `timeout` or `crash: <first line of the panic/error message>`. The
corpus keeps one example per signature, `tests/crosstest/corpus/<lang>/<id>.<ext>` with the id
derived from the signature, and replaces it in place when a smaller example turns up. Next to it,
`<id>.json` records the signature, how often it was seen, its origin (generator seed or template
and depth), each diverging config with its exact environment, the reference runtime and command,
and the Lumen binary, version and git commit; the source file carries the same in its header.

When a bug is fixed its case stays in the corpus as a regression test (like dotnet/runtime's
`Runtime_<issue>.cs` tests): `replay` then reports it as passing, and fails again if it regresses.

## References

C# programs are compiled with the .NET SDK in batches (one assembly per batch, the case picked by
`CROSSTEST_CASE`), using `crates/lumen-cil/tests/corpus/Prog.csproj`. Godot runs a program through
`godot_main.gd`, which loads it and calls `main()`, the entry point lumen-cli calls.

## Configurations

Every language: `default`; `jit0` (`LUMEN_VM_JIT=0`, interpreter only); `eager`
(`LUMEN_VM_JIT=eager`, compile everything up front); `splice` (`eager` plus
`LUMEN_VM_JIT_SPLICE=1`, kept-frame inlining). JavaScript also: `interp` (`LUMEN_TIER=interp`,
tree-walking reference) and `bc0`, `bc0-jit0`, `bc0-eager`, `bc0-splice`
(`LUMEN_TIER_THRESHOLD=0`, bytecode immediately, with each JIT mode).

A run that hits the timeout only counts when the reference finished in under 1/50 of it and the run
also times out when repeated with a six times longer limit; the slow tiers legitimately run far
behind the references.

## The generator

`gen.py` builds one typed AST that `render.py` prints as JavaScript, Python, Luau, GDScript or C#.
It stays in the subset where the languages agree: integers whose bound is tracked through every
expression and reduced with a positive modulo before it could leave 2^48 (so doubles, int64 and
bigints agree), floor and truncating division/modulo through helpers, ASCII strings, 0-based lists
(Luau indexing is shifted), booleans printed as 0/1, comparators and filter predicates that are pure
(languages call them in different orders), and throws only where a handler is guaranteed.
Recursion depths per language stay under each reference's stack limit (`DEPTHS`, `CB_DEPTHS`).
Half of the programs run in checksum mode (as Fuzzlyn does): instead of printing every value, they\nfold outputs and assignments into a running checksum printed after each section, so a divergence is\ncaught near where it happens. Generators/coroutines are emitted for JS, Python and Luau; exceptions for all but GDScript;
closures that see a variable mutated after capture for all but GDScript (its lambdas capture by
value).

If the reference rejects generated programs, fix the generator rather than the comparison.

## Adding a stress template

Add `templates/<name>.<ext>` (`.js .py .luau .gd .cs`). The first line is a comment of the form
`crosstest-stress: depths=1,8,96,120,500 iters=20`; `__N__` and `__ITERS__` in the body are replaced
by each depth and the iteration count. GDScript templates are a `RefCounted` script with
`func main()`; C# templates keep `namespace Prog;` and a `static class P` with `Main()`. Keep the
output deterministic across implementations (no hash order, float formatting, GC timing).
