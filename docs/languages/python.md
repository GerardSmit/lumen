# Python (`crates/lumen-py`)

A from-scratch Python implementation in Rust. The target is CPython 3.14 semantics; what is missing
from 3.14 is listed under [Known gaps](#known-gaps). The interpreter and every module that is C in
CPython are written in Rust; the pure-Python standard library is CPython's own, vendored
unmodified.

## Front end

`lexer.rs` (tokens including INDENT/DEDENT), `parser.rs` and `parser/` (to `ast::Module`, which
mirrors CPython's `ast` node for node), `symtable.rs` (scopes) and `ir/` (to
[Lumen IR](../lumen-ir.md), from which the shared bytecode of each code object is written the first time
it runs). `LUMEN_IR_LOG=1` prints both.
3.14 language features in place: t-strings (PEP 750; `string.templatelib`'s `Template` and
`Interpolation` are native, `builtins/templatelib.rs`), lazy annotations (PEP 649/749:
`__annotate__` functions, `__annotate_func__` / `__annotations_cache__` on classes,
`__conditional_annotations__`, so `annotationlib`'s `FORWARDREF` / `STRING` formats work),
`__class__` assignment for heap types with the same layout, and CPython's
`STACK_USE_GUIDELINE` (displays and calls longer than 30 items are built one item at a time).
`obj.m(args)` compiles to `LOAD_METHOD` / `CALL_METHOD`, which call the function found on the
type with the receiver instead of building a bound method.

## Runtime

Code runs on the shared register loop and JIT (`shared/`: the `Lang` implementation, extension
operations, attribute caches and generators). A generator or coroutine keeps its parked thread of
frames. Objects are reference counted, which gives CPython-like deterministic finalization (`__del__`,
weakref callbacks). Threads are OS threads under a global
interpreter lock (`threads.rs`). Supporting areas: `import.rs` and `frozen.rs` (import system and
the embedded stdlib), `trace.rs` and `watch.rs` (PEP 669 monitoring, tracing), `limits.rs`
(`--max-memory`, interrupts, int/str digit limit), `platform.rs` (the `Platform` trait; `StdPlatform`
for the OS with the [`Access`](../security.md) it is given, `MemPlatform` / `MemFs` for in-memory use).

The interpreter is also a library: `lumen_py::vm::Interp`, `run_main`. `tests/dual_lang.rs` binds
one `lumen_bind` module into both this interpreter and the JS engine. Embedding is covered in
[../embedding.md](../embedding.md#python), natives in [../bind.md](../bind.md).

## Use of lumen-vm and extensions

On the shared core today:

- **Heap.** `object.rs` / `heap.rs`: `Object` is the `GcPayload` (a `SharedPayload`: every
  mutable field is a `Cell` / `RefCell`, so boxes hand out `&T` without borrow-flag traffic).
- **Collector.** `collect.rs`: `PyCollect` is the `CollectHost` (PEP 442 finalizers, weakref
  callbacks, `gc.garbage` under `DEBUG_SAVEALL`). The `gc` module is a thin layer over the generic
  `lumen_vm::collect::generations` (CPython's three generations plus the permanent one).
  Python's own `Rc` heap, collector and traversal were removed in this move.
- **Containers.** `dict.rs` uses `lumen_vm::table::OrderedMap`; equality may re-enter the
  interpreter for `__eq__` through the slow-path candidate protocol, and stored hashes are
  compared through `OrderedMap::same_hash` (hashes are kept masked to 62 bits).
- Strings and the execution helpers (`exec`) are used where the engine needs them.

Python runs on the shared register bytecode, loop and JIT; the stack VM it started with is gone.
The translation, attribute caches, tracing and the JIT status are described in
[../lumen-vm.md](../lumen-vm.md#python-on-the-shared-loop).
The JIT is on by default; `LUMEN_VM_JIT=0` (or `off`) runs everything interpreted, `eager` compiles every function at its first entry.

Python-specific semantics stay in `lumen-py`: the object model (`types.rs`, `object.rs`, dunder
dispatch in `ops.rs`), integers (`pyint.rs`), exceptions and tracebacks, the code-point string
index.

## Standard library and native modules

- **Vendored pure-Python library**: `crates/lumen-py/lib/` holds CPython 3.14.8 `Lib/` files in
  CPython's layout (tag `v3.14.8`; see `lib/VENDORED.md`, refreshed by `scripts/cpython-fetch.sh`
  and `scripts/cpython-vendor.sh`). Never edit them; fix the engine. The embedded copy is
  Brotli-compressed and comment-stripped (`stdlib-exclude.txt` leaves out Tk, idlelib, ensurepip
  and similar unless feature `py-stdlib-full` is on).
- **Native modules** (`src/builtins/`, each declared through `lumen_bind`): builtins and types
  (`objectm`, `strm`, `bytesm`, `listm`, `dictm`, `numeric`, ...), `sys`, `posix`, `io`, `_thread`,
  `_sre`, `_struct`, `_json`, `_decimal`, `array`, `math`, `cmath`, `itertools`, `functools`,
  `collections`, `_hashlib`, `zlib`, `bz2`, `_lzma`, `socket`, `ssl` (via `lumen-tls`), `select`,
  `signal`, `fcntl`, `termios`, `mmap`, `pyexpat`, `_ast`, `_opcode`, `_tokenize`, `marshal`, test
  support modules (`_testcapi`, `_testbuffer`) and others. The directory listing is the
  authoritative list.
- Shared services: `lumen-common` (bigint, Unicode, codecs, compression, hashing, calendar and
  time-zone data) and `lumen-os` (file system and `vfs`, sockets, processes, scheduler).

## Saved states

`Interp::save_state` and `restore_state` ([embedding.md](../embedding.md#saving-the-state-of-a-runtime); `src/saved.rs`) take
`sys.modules` and everything that can be reached from it to another process: classes, closures, generators and coroutines
where they wait, exceptions, context variables, weak references, and the state of `random`, `decimal`, `re`, `json`, `csv`,
`functools` and other native modules. Natives and built-in types are in it by name.

Saving fails, and says where, while code or another thread runs or a tracer is set, and for:

- files, sockets, `memoryview`, hash and compressor objects, and locks that are held,
- iterators of native modules, such as those of `itertools` other than `count` and `repeat`. Iterators of the built-in
  types and `zip`, `map`, `filter`, `enumerate` and `reversed` can be saved,
- frames, and tracebacks that hold them.

`id()` tells the same of each object as before. The settings of `gc` belong to a thread, so loading a state changes them
for all interpreters of that thread.

The new interpreter keeps its own signal handlers, debug flags of `gc`, hooks for async generators and `os.environ` of the
`posix` module. A class whose instances remember their own `hash()` keeps the old one, which no longer fits:
the hash of text differs in each process.

## Conformance

- **Corpus** (`crates/lumen-py/tests/py`): scripts whose stdout (and, where `X.err` exists, exit
  code and last stderr line) must match output recorded from CPython. `cargo test -p lumen-py
  --test corpus`; `LUMEN_PY_CORPUS_FILTER=substr` runs a subset; `scripts/py-corpus.sh regen|run`
  regenerates or prints per-directory counts. Known failures are listed with reasons in
  `tests/py/expected-failures.txt`: currently 22. All but one fail only on Windows: they need a
  module that is missing there (`_socket`, `_ssl`, `mmap`, `fcntl`, `pwd`, `resource`), `os.fork`
  and other POSIX calls, or a C `long` of 8 bytes. The other one
  (`tracing/opcode_stack_effect.py`) was written for 3.12 opcodes.
- **CPython's own `Lib/test`**: `scripts/cpython-fetch.sh` checks out CPython 3.14.x into
  `./cpython`; `crates/cpython-test-runner` runs each `test_*.py` in its own process under
  `unittest -v`, compares to `baseline.txt` (`--check`) and rewrites it with `--bless`. The
  committed `summary.txt` (blessed 2 Oct 2026, before the 3.14 switch finished) records 436 files
  run: 160 ok, 222 failed, 33 import errors, 19 timeouts, 2 crashes; 25,885 tests passing. It has
  not been regenerated against 3.14, so treat it as indicative.
- **Diffing a failure**: `scripts/py-diff.py dir/name` shows expected versus actual output for corpus scripts. `scripts/py-corpus.sh regen` regenerates expected files from a local `python3`.

## Performance

No benchmark against CPython is recorded in the repository yet.

## Known gaps

- Python 3.14 language work: `frame.f_locals` of a function is a `dict` and no write-through proxy (PEP
  667), and type parameters have no defaults (PEP 696; `class A[T=int]` is a syntax error).
- 3.14 natives: `_zstd` (so `compression.zstd`), `_interpreters` and its queues, `_hmac`, `_ast` for
  3.14. `unicodedata` has Unicode 15.0 data.
- Modules without support: `_tkinter`, `_ctypes`, `_curses`, `_dbm`/`_gdbm`, `_sqlite3`, and
  platform modules that do not apply (`winreg`, `_winapi`, ...), as the CPython runner reports.
- `dir_fd` is emulated through the directory path (racy); real `*at` calls are needed.
- Output of a subinterpreter goes to the standard output of the process, also when the embedder
  captures the output of the interpreter that started it.
- Linux: `import ssl` and `import zoneinfo` fail (`_ssl.HAS_PSK` and the build data of `sysconfig` are
  missing).
- Windows: `subprocess` and `os` process calls work, but `pass_fds` and `preexec_fn` do not. There is no
  `_socket` and no `_ssl`, so no `socket`, `asyncio`, `ssl` or `multiprocessing`.

## CLI

[security.md](../security.md) says how to restrict what a script reaches, with `--permission` or when
embedding.

```sh
cargo build --release -p lumen-cli
lumen-cli script.py [args]                     # .py, or a python shebang, picks Python
lumen-cli --lang py [options] (-c command | -e command | -m module | -) [args]
lumen-cli --lang py                            # the REPL (stdin a terminal; else runs stdin)

cargo build --release -p lumen-py              # the standalone binary, same options
lumen-py [--timeout=MS] [--max-memory=MB] [-X int_max_str_digits=N] [-i] [<script.py> | -m module | -c command | -] [args]
```

Both call `lumen_py::run_main`. With no script, a terminal on stdin (or `-i`) gets the REPL, a
port of CPython's basic interactive loop; otherwise stdin runs as the script. `sys.exit(n)` is
the exit status and an uncaught exception prints a traceback and exits with 1.

Cargo features: `py-stdlib-full`, `py-stdlib-comments`, `py-stdlib-external` (read the stdlib from
`LUMEN_PY_STDLIB`). `LUMEN_PY_STDLIB_EXCLUDE=name1,name2` adds build-time exclusions.
