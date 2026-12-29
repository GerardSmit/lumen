# lumen-difftest

Differential fuzzer: the same generated program runs in several ways, and any difference is a
failure.

```
cargo run --release -p lumen-difftest -- [--lang js|luau|lua52] [options]
```

`--lang js` (default) compares the JavaScript tiers (`--seed`, `--count`, `--corpus`); see
`src/main.rs`. Everything below is about `--lang luau` and `--lang lua52`.

## The reference

`--reference PATH` (or `LUMEN_REF_LUAU` / `LUMEN_REF_LUA52`) names the real `luau` or `lua` 5.2.
`--reference-args "-O2 --codegen"` is passed to it. Without one, or with `--no-reference`, only
Lumen's own modes are compared: plain, native (all functions), sliced (pausing on a tick budget)
and opaque (constants hidden, whole programs only).

Build Lua 5.2 with `-ffp-contract=off`: a fused multiply-add changes the last digit of some results.

The reference does not see `--!native`, `--!optimize 0`, `--!optimize 2` and `@native`: inlining and native
code of real Luau change some results, and Lumen follows what `--!optimize 1` gives. Differences that are
meant to be there are in `src/luau/accepted.rs`, each with its reason; those worth knowing for users are in
`docs/languages/luau.md`. The templates in which a
metamethod yields are left out (`YIELDING_METAMETHODS`): Lua 5.2 allows it, Lumen does not yet.

Error messages must be the same as those of real Luau, and the same in all modes but opaque. Against Lua 5.2 only
whether there is an error counts, as Lumen has Luau's messages.

## What is generated

- `programs`: whole programs, from templates with random statements and expressions between them.
- `calls`: line programs with one library call, operator or pattern per line, with odd arguments.
- `syntax`: line programs that compile one source per line: every rule of the grammar, those with changed, removed
  and swapped tokens, noise, limits, constructs up to 100,000 levels deep (`deep`), and constructs repeated up to
  32,000 times, which also run (`wide`).

Every program runs in a process group of its own, which is ended with it.

## Fuzzing

```
lumen-difftest --lang luau --count 100000 --reference PATH
```

| option | meaning |
|---|---|
| `--seed N`, `--count N` | the seeds to run (default 1, 1000) |
| `--seconds N` | stop after that time; what was found is still saved and minimized |
| `--jobs N` | children at a time (default half the cores) |
| `--kind programs\|calls\|syntax\|all` | default all: of every ten seeds 6 programs, 3 calls, 1 syntax |
| `--corpus DIR` | default `difftest-corpus-luau` / `difftest-corpus-lua52` |
| `--max-failures N` | stop after this many distinct failures (default 40) |
| `--dump SEED` | print the program |
| `--one SEED` | run it in this process and show every mode's output |
| `--check FILE` | check one file (the output is the child protocol) |

The corpus is replayed first and the run stops at a case that fails again. The exit status is 1 if
anything failed.

A failure's kind is:

- `DIFF a/b` (whole programs), `CALL a/b`, `SYNTAX a/b` (one case of a line program): the two
  modes printed something else.
- `COMPILE`: Lumen rejects a program. `GENERATOR`: the reference rejects it, a mistake of the
  generator; saved under `DIR/generator/`, not replayed.
- `HANG`, `CRASH`.
- `REFERENCE`: a signal ended the reference.

Whole programs are minimized and saved as `seed-N.luau`. Cases of line programs are grouped by kind,
label and who raised an error; the shortest case of each group is printed with both outcomes and
saved with its prelude.

In the counts, "skipped (budget)" programs spent Lumen's tick budget, and "reference too slow" ones
did not end within 10 s there.

## Speed

```
lumen-difftest --lang luau --speed --count 2000 --reference PATH
```

Each whole program is wrapped in a function, called until 30 ms have passed, and timed with
`os.clock` by both engines (2 jobs by default). Ratios are Lumen time / reference time, so above 1
Lumen is slower. The report has percentiles, Lumen's compile time per KB, the 25 slowest programs
(measured again three times, saved as `slow-SEED.luau`), the constructs the worst use, and the
ratio of programs with and without each construct. Lumen is measured inside this binary, with its
allocator, so build with the release profile.

## Coverage

```
lumen-difftest --lang luau --coverage --count 5000 --reference PATH
```

Lists the reference's library functions, the VM's instructions and the counts of metamethods and
keywords that the generators produce. Nothing is run; the reference only lists its library.
