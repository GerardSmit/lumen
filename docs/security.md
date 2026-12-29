# Restricting scripts

What a script can reach outside its language is decided by its runtime, not by the script. Every
runtime holds an `Access` (`lumen_os::access`): a set of capabilities and a file system. JavaScript,
Python, Luau, GDScript and Pascal all use the same one, and a native cannot skip it.

- [Defaults](#defaults)
- [Capabilities](#capabilities)
- [Files](#files)
- [Turning things off](#turning-things-off)
- [Setting it per language](#setting-it-per-language)
- [Command line](#command-line)
- [What a script sees](#what-a-script-sees)
- [Time and memory](#time-and-memory)
- [Scripts of players](#scripts-of-players)
- [Restricting the language itself](#restricting-the-language-itself)
- [Writing natives](#writing-natives)
- [What this does not protect against](#what-this-does-not-protect-against)

## Defaults

| Runtime | Without any setting |
| --- | --- |
| Pascal, Luau, GDScript embedded in an application | `Access::none()`: the language only |
| Python, `StdPlatform::new()` | `Access::full()` |
| Python, a `Platform` of your own | no capabilities, unless it implements `Platform::caps` |
| JavaScript, `Runtime::new()` | `Access::full()` |
| JavaScript, `Runtime::new_embedded` | whatever `Embedding::access` says; the field is required |
| Every command line | `Access::full()`, unless `--permission` is given |

Python and JavaScript start with full access because their programs expect the standard library and
Node's modules to work. **Set an `Access` yourself before you run a script you do not trust in them.**

## Capabilities

`Access::none()` allows nothing, `Access::full()` everything. `allow(caps)` and `deny(caps)` change
one step at a time.

| `Caps` | What it allows | Examples |
| --- | --- | --- |
| `PROCESS` | start, signal and wait for other programs | `child_process`, `process.kill` of another process, `subprocess`, `os.fork` |
| `NATIVE` | load shared libraries and call machine code | `process.dlopen`, `.node` addons, `bun:ffi`, `ctypes`, SQLite extensions |
| `NET` | connect, listen, look up names | `net`, `dgram`, `dns`, `fetch`, `WebSocket`, `Lumen.serve`, `socket` |
| `DISK` | natives that open files or raw descriptors themselves | `node:sqlite`, `bun:sqlite`, `sqlite3`, Unix socket paths, adopting a descriptor, `mmap` and `flock` of files in Python |
| `SYSTEM` | read and change the process and machine | environment variables, host and user names, priorities, `umask` |

`NET` is all or nothing. It includes services on this machine and on the internal network, which often
trust whoever can reach them. Where that matters, filter in a proxy or firewall.

Reading and writing files is not a capability. It goes through the runtime's file system, below.

> **Warning:** `PROCESS` and `NATIVE` each undo every other restriction. A program that a script
> starts, or a library that it loads, runs with the rights of your process and never asks the
> `Access`. Do not give either to a script you do not trust, whatever file system you chose.

## Files

`with_files(fs)` gives a runtime a file system. Every file operation of its scripts uses it, also
asynchronous ones, `require`, `import`, workers and the files a compiler includes.

| File system | Scripts see |
| --- | --- |
| none (`Access::none()`) | no files; every operation fails |
| `MemFs` | files that exist only in memory |
| `Restricted::folder(Arc::new(OsFs), "folder")` | that folder, to read and write, as their working directory |
| `Restricted::new(Arc::new(OsFs)).allow_read(..)?.allow_write(..)?` | the paths you list |
| `Access::full()` | the disk |

One folder and nothing else:

<!-- from: crates/lumen-runtime/tests/access.rs -->
```rust
fn folder(&self) -> Access {
    let app = self.0.join("app");
    let files = Restricted::folder(Arc::new(OsFs), &app.to_string_lossy()).unwrap();
    Access::none().with_files(Arc::new(files))
}
```

`Restricted` works as follows:

- A path covers itself and everything below it. `*` is every path, and a path ending in `*` is every
  path that starts like it (`/logs/app-*`).
- `allow_write` covers creating, changing and deleting. It does not allow reading.
- Paths are resolved before they are compared, so `..` and symbolic links do not lead outside. That
  includes links that were there before: Node's own `--permission` follows those, Lumen does not.
- A script can only make a symbolic link to an absolute path that it may read and write.
- On Windows, network shares, pipes and devices are refused without contacting them, unless a rule
  names that share.
- A descriptor that the script did not open is `EBADF`, so it cannot guess one your application has open.
- It has its own working directory. A `chdir` in a script does not move your process.

`with_files` takes `DISK` away, because the natives behind it do not look at the file system you
gave. If you add it back with `allow(Caps::DISK)`, SQLite can open any file on the disk again.

## Turning things off

| To turn off | Use |
| --- | --- |
| everything | `Access::none()` |
| other programs | `.deny(Caps::PROCESS)` |
| native addons, FFI | `.deny(Caps::NATIVE)` |
| SQLite | `.deny(Caps::DISK)` |
| the network | `.deny(Caps::NET)` |
| the environment, host and user names | `.deny(Caps::SYSTEM)` |
| the disk | `.with_files(..)`, together with denying `PROCESS` and `NATIVE` |

`Access::full().with_files(..)` on its own is **not** a sandbox: the script can still start a program
that reads the disk. For a script you do not trust, begin with `Access::none()` and add what it needs.

Some features can also be left out of the build, so their code is not in your binary. These are Cargo
features of `lumen-runtime`: `napi` (addons), `bun` (Bun's APIs with FFI), `sqlite`, `dgram`,
`cluster`, `http2`, `wasi` and `fetch`. `bun` includes `sqlite`.

## Setting it per language

**JavaScript**, for a program that is the process:

<!-- from: crates/lumen-runtime/tests/access.rs -->
```rust
let mut own = Runtime::with_access(access.clone());
```

It can still end your process (`process.exit`, `abort`). To run JavaScript inside an application, use
`Runtime::new_embedded` with `Embedding { access, .. }`, where `process.exit` only ends the realm
([embedding.md](embedding.md#run-a-program-as-a-guest)). Workers and child realms get the access of
the runtime that started them. A guest without `SYSTEM` does not receive the signals of your process:
`process.on('SIGINT', ..)` does nothing there. The bare `Engine` has no modules that reach the
machine; there the access counts for natives you register (`Ctx::set_access`).

**Python**:

<!-- from: crates/lumen-py/tests/access.rs -->
```rust
let mut it = Interp::with_platform(Box::new(StdPlatform::with_access(access)));
```

Threads and subinterpreters get the same access. The standard library that is built into Lumen can
always be imported.

**Pascal**:

<!-- from: crates/lumen-pascal/tests/access.rs -->
```rust
let mut rt = Runtime::with_options(Options {
    output: Box::new(move |line| sink.borrow_mut().push(line.to_string())),
    access,
    ..Options::default()
});
```

It decides about `TStringList.LoadFromFile` and `SaveToFile`, and natives you register. Units and
include files come from the `unit_loader` and `include_loader` you pass, so those are yours to limit.

**Luau**, where it decides about `require`:

<!-- from: crates/lumen-luau/tests/access.rs -->
```rust
let mem = MemFs::new();
let module = b"return 'from memory'".to_vec();
mem.insert("/app/m.luau", module, 0o644, 0o755);
rt.access = Access::none().with_files(Arc::new(mem));
```

**GDScript** has the same `rt.access` field. Its built-ins reach no files; `load` and `preload` use
the `rt.loader` you set.

## Command line

The options are Node's, and they are the same for every language. They go before the script.

```sh
lumen-cli --permission --allow-fs-read=/srv/data --allow-fs-write=/srv/out script.py
```

| Option | Allows |
| --- | --- |
| `--permission` | nothing but the options below |
| `--allow-fs-read=PATH` | reading `PATH` and what is below it; repeatable, `*` is everything |
| `--allow-fs-write=PATH` | creating, changing and deleting there |
| `--allow-child-process` | `PROCESS` |
| `--allow-addons` | `NATIVE` |
| `--allow-net` | `NET` |
| `--allow-system` | `SYSTEM` |

- An `--allow-..` option without `--permission` is an error in Pascal, Luau, GDScript and Python.
- The script itself may always be read, and for JavaScript the nearest `package.json`. Modules, units
  and include files next to it need `--allow-fs-read`.
- `DISK`, and SQLite with it, is allowed only when both `--allow-fs-read=*` and `--allow-fs-write=*`
  are given.
- JavaScript follows Node: paths must be absolute, a relative one allows nothing, and starting a worker
  needs `--allow-worker`. **`process.env` stays visible under `--permission`**: keep secrets out of the
  environment, or embed the runtime without `SYSTEM`.

## What a script sees

A call that needs a capability the runtime does not have fails before it does anything, also before
its arguments are checked.

| Language | A denied call | A file outside the file system |
| --- | --- | --- |
| JavaScript | an `Error` with `code` `ERR_ACCESS_DENIED` and `permission` | `code` `EACCES` |
| Python | `PermissionError` | `PermissionError` |
| Luau | an error table with `code` `ERR_ACCESS_DENIED` | `require` fails |
| Pascal | an exception | an exception (`Cannot open file "..."`) |

In JavaScript two APIs keep their own way of failing: sockets, servers and DNS lookups report `code`
`EACCES` (as an `'error'` event where they have one), and `fetch` rejects with a `TypeError` whose
message names the capability.

`permission` names the missing capabilities (`process`, `native`, `net`, `disk`, `system`). Without
`SYSTEM`, the environment is empty instead of an error, so programs that only look for an optional
variable keep working. With no file system at all, file operations fail with `ENOSYS`.

## Time and memory

An `Access` does not stop a script that loops or allocates forever. Use these with it:

| Language | Stop it from another thread | Memory |
| --- | --- | --- |
| JavaScript | `runtime.terminator()`, `engine.set_interrupt(flag)` | `set_heap_limit`, `Embedding::live_object_limit` |
| Python | `interp.interrupt_handle()` | `set_heap_limit` |
| Luau | `rt.set_interrupt(handle)`, or drop its `Script` | `set_heap_limit`, `set_alloc_limit` |
| Pascal | `rt.set_interrupt(handle)` | none |
| GDScript | `rt.set_interrupt(handle)` | none |

The limits differ in what they count:

- **Luau** counts what each runtime holds by itself, with any allocator, and
  [refuses large requests](embedding.md#memory-of-luau-scripts) before they are made.
- **JavaScript** counts what the whole process allocated, and only with `ClassAlloc` as the global allocator.
  Without it the limit does nothing.
- **Python** counts what the thread allocated through `ClassAlloc`, and without it only its objects. Every
  thread and subinterpreter a script starts may use that much, and anonymous `mmap` is not counted.
- **Pascal and GDScript** have none. Do not run scripts of strangers with them in a process that has to
  stay up.

Where the total matters, also limit the memory of the process.

A [tick budget](embedding.md#sharing-time-between-scripts-tick-budgets) limits how much a script runs per
turn, in every language, without ending it.

`--timeout=MS` does this on every command line. Python scripts can catch the interrupt; call it again,
or end the process, when one does. [embedding.md](embedding.md) has the examples.

## Scripts of players

Scripts that people write inside a game, such as programs for the computers of ComputerCraft, reach
only what you install: a runtime of Luau, GDScript or Pascal starts with `Access::none()`, and has no
functions for files, processes or the network. The natives you add are the border, so they have to check
what they are given: `lumen-bind` checks the types and the capabilities they [declare](#writing-natives),
not whether this script may use that path, address or block.

- Give each computer a runtime of its own. Scripts in one runtime share its libraries, and what one
  computer leaves behind is not there for the next. With `open_lua()` this is a must: `debug` reaches the
  other scripts of a runtime.
- Keep a path that a script gives inside the folder of its computer, after resolving `..` and links.
  `Restricted::folder` does that for natives that take [`Files`](#writing-natives).
- Decide which addresses a script may connect to after the name was looked up, so that a public name for a
  private address does not get through.
- Limit time with a tick budget and memory with `set_heap_limit` and `set_alloc_limit`. Natives are paid
  for by the time they take, but one that is at work cannot be stopped, so limit the sizes that yours accept.
  Lower `set_overdraft` as well: it is how long a script may run on where it cannot pause, such as in the
  handler of `xpcall`.
- For a server, 32 MB for a computer, 8 MB for one allocation and at most 256 KB of source are good
  starting points. The limit is what one computer may take, not what it takes: an idle one needs
  about 150 KB, and one that did a lot of work about 500 KB. Many computers can still be full at the same
  time, so also decide how many a player may run.

## Restricting the language itself

- **Luau**: `rt.sandbox()` makes the standard libraries read-only and gives each script its own
  globals. `rt.set_global(name, Value::Nil)` removes a global, but only **before** `rt.sandbox()`:
  after it, scripts still see the original.
- **Pascal**: a script can only name the functions and classes you registered and the
  [standard ones](languages/pascal.md).
- **JavaScript and Python** have no switch for `eval`, `Function`, `exec` or `compile`. Node's
  `--disallow-code-generation-from-strings` is accepted but has no effect. Code made with them has
  the access of its runtime and nothing more, so it is no way around the limits.
  Deleting a global or a builtin is not a security measure: scripts can often reach it another way.

## Writing natives

A native you register must say what it needs. Declare it with `needs(..)`, and take files as a
parameter in place of `std::fs`:

<!-- from: crates/lumen-bind/tests/mock_host.rs -->
```rust
#[op(needs(net))]
pub fn start_remote() -> f64 {
    2.0
}

#[op]
pub fn listing(files: Files, name: String) -> String {
```

`needs(..)` also works on `#[module]`, `#[methods]`, `#[method]` and `#[constructor]`.
[bind.md](bind.md#needs) has the details. The test `crates/lumen-os/tests/access_boundary.rs` fails
when a language crate starts to use `std::fs`, `Command`, sockets or the environment directly.

## What this does not protect against

- **`PROCESS` and `NATIVE`.** See the [warning above](#capabilities).
- **Bugs in the engine.** Scripts run in your process. A memory safety bug in an interpreter, the JIT
  or a native is not contained. For hostile code, also put the process in a sandbox of the operating
  system (a container, seccomp, AppContainer) with only the rights it needs.
- **Other programs changing the folder.** `Restricted` checks a path and then uses it. A program
  outside the runtime that replaces a directory by a link between the two can redirect it.
- **Your own natives.** One that uses `std::fs` without `needs(..)` is a way out.
- **What identifies the process.** `process.argv`, `process.execPath`, the process id and the clock
  stay readable. Timing attacks are not prevented.
- **Output of Python subinterpreters.** It goes to the standard output of your process, also when the
  embedder captures the output of the interpreter that started them.
- **The browser profile.** `Runtime::new_browser` has full access.
