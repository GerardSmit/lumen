# Debugging scripts

Lumen ships a [Debug Adapter Protocol](https://microsoft.github.io/debug-adapter-protocol/)
server, so VS Code (or any DAP client: nvim-dap, Zed, Helix, Emacs dap-mode) can debug scripts
that run on the shared bytecode loop. One debugger core in `lumen-vm` serves every language
(see "Debugging" in [lumen-vm.md](lumen-vm.md)); the server lives in `crates/lumen-dap`.

## Running the adapter

```
lumen-cli dap [--lang luau|py] [--tcp host:port]
```

The adapter speaks DAP on stdin/stdout. With `--tcp` it waits for one client on that address
instead (handy when the client launches nothing itself). `--lang` picks the language; Luau is
the default; Python (`py`) has an adapter too.

## VS Code

VS Code needs an extension that declares the debugger type. The smallest one is a folder
`lumen-debug` in `~/.vscode/extensions/` with this `package.json`:

```json
{
  "name": "lumen-debug",
  "publisher": "local",
  "version": "0.0.1",
  "engines": { "vscode": "^1.80.0" },
  "contributes": {
    "breakpoints": [{ "language": "luau" }, { "language": "lua" }],
    "debuggers": [
      {
        "type": "lumen",
        "label": "Lumen",
        "program": "lumen-cli",
        "args": ["dap", "--lang", "luau"],
        "languages": ["luau", "lua"]
      }
    ]
  }
}
```

(`program` must be on `PATH`, or an absolute path to `lumen-cli`.) Then in the project's
`.vscode/launch.json`:

```json
{
  "version": "0.2.0",
  "configurations": [
    {
      "type": "lumen",
      "request": "launch",
      "name": "Debug Luau script",
      "program": "${file}",
      "args": [],
      "cwd": "${workspaceFolder}",
      "stopOnEntry": false
    }
  ]
}
```

To attach VS Code to an adapter you started yourself (`lumen-cli dap --tcp 127.0.0.1:4711`),
add `"debugServer": 4711` to the configuration; VS Code then connects instead of spawning.

### Launch arguments

| Argument      | Meaning                                                        |
|---------------|----------------------------------------------------------------|
| `program`     | The script to run (required).                                  |
| `args`        | Script arguments (`...` and `arg` in Luau).                    |
| `cwd`         | Working directory for the script.                              |
| `stopOnEntry` | Stop at the first line before anything runs.                   |

Program output arrives as `output` events (the Debug Console), not on the adapter's stdout.

## What is supported

| Feature                              | Luau | JS (shared loop)        | Python   |
|--------------------------------------|------|-------------------------|----------|
| Line breakpoints                     | yes  | core only, no adapter   | yes      |
| Conditions and hit counts            | yes  | -                       | yes      |
| `debugger;` statement                | -    | stops in the debugger   | -        |
| Step in / over / out                 | yes  | core only (no twins yet)| yes      |
| Pause a running script               | yes  | -                       | untested |
| Call stack                           | yes  | core (`debug_frames`)   | shared frames |
| Locals, upvalues, table children     | yes  | locals                  | locals, cells |
| Evaluate (watch, hover, console)     | yes, full Luau expressions | - | `eval` over the locals |
| Set variable                         | yes  | -                       | untested |
| Exception breakpoints (all/uncaught) | yes  | -                       | untested |
| Attach to a running process          | no   | no                      | no       |

Requests: `initialize`, `launch`, `setBreakpoints`, `setExceptionBreakpoints`,
`configurationDone`, `threads`, `stackTrace`, `scopes`, `variables`, `evaluate`,
`setVariable`, `continue`, `next`, `stepIn`, `stepOut`, `pause`, `terminate`, `disconnect`.
Events: `initialized`, `stopped`, `breakpoint`, `output`, `exited`, `terminated`.

Notes:

- Hit conditions accept `N` / `==N` (the Nth hit), `>=N`, `>N` and `%N` (every Nth).
- Conditions, watches and `setVariable` values are evaluated as Luau with the frame's locals
  and upvalues in scope, so `t.count > 3 and name == "x"` works.
- Coroutines show their own frames when they stop; there is one DAP thread.
- While a debugger is attached Luau runs interpreted (no native code), as upstream Luau does.

## JavaScript

On the shared loop (`LUMEN_JS_LOOP=shared`, feature `shared-loop`), a `debugger;` statement
stops in the debugger attached through `Engine::js_debug_slot()`, with the frame's locals
named. The JS translator does not record line starts yet, so line breakpoints and stepping
wait for that, and there is no DAP adapter for JS yet.

## Python

`lumen-cli dap --lang py` runs the program on the shared loop (it sets `LUMEN_PY_LOOP=shared`;
the build needs `lumen-py`'s `shared-loop` feature, which `lumen-dap/python` turns on). The
adapter is `crates/lumen-dap/src/python.rs`. Conditions and watches are Python expressions
evaluated with `eval` over the frame's locals. Code registers with the debugger on its first
call, so a breakpoint in a function that has not run yet shows as unverified until then. Code
that stays on the legacy interpreter (more than 250 registers) is invisible to the debugger.
`sys.settrace` and the debugger share the same trap op and twins (see "Python `sys.settrace`
on the same mechanism" in [lumen-vm.md](lumen-vm.md)).

## Adding a language

Implement `lumen_dap::Adapter` (launch, run, map a prototype to its source file, evaluate an
expression with a frame's variables, truthiness), and on the language side the `Lang` debug
hooks: `debug_slot`, `DEBUG_TRAP` plus `twin_data` (stepping and pause), `debug_repr` /
`debug_children` (rendering), and a `debug::loaded` call when a chunk loads. The Luau adapter,
`crates/lumen-dap/src/luau.rs`, is the reference.
