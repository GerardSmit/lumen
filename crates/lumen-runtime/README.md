# Selecting a hosted JavaScript runtime

The default build includes the desktop engine and all existing host extensions.
For a smaller program, turn off dependency defaults and select the needed capabilities.

```toml
lumen-runtime = { path = "../lumen-runtime", default-features = false, features = ["compiler", "timers"] }
```

The example runs scripts and ES modules with a console, microtasks and timers.
With no features the engine still accepts native extensions, maintains the job
queue, handles interrupts and drives the event loop. Source evaluation and loading
JavaScript bundles require `compiler`.

| Runtime feature | What it adds | Prerequisites selected automatically |
|---|---|---|
| `compiler` | Script and ES module execution, application bundles and error reporting glue | JS compiler |
| `jit` | Native compilation | `compiler` |
| `typed`, `parallel` | Type checking and the parallel worker driver respectively | `compiler` |
| `intl` | Internationalization and locale data | JS internationalization support |
| `timers` | Hosted timers and browser timer callbacks | Hosted timer provider |
| `web` | URL, encoding, events, messaging and browser globals | Shared browser bindings |
| `fetch`, `webcrypto`, `wasm` | HTTP transport, Web Crypto and WebAssembly respectively | `web` |
| `streams` | Browser WHATWG streams, including text streams | `compiler`, `web` for encoding, AbortController and MessageChannel |
| `node` | Process, CommonJS, builtins, worker threads and Node's own stream globals | `compiler`, `web`, `timers` |
| `napi`, `sqlite`, `http2`, `cluster`, `dgram` | Corresponding Node add-ons | `node` |
| `wasi` | WASI imports and WebAssembly memory | `node`, `wasm` |
| `bundled-sqlite`, `bun` | Bundled database library and Bun APIs respectively | `sqlite`, plus `fetch` for `bun` |
| `dom` | Document task processing, rejection delivery and rendering hooks | HTML bindings and shared browser services |
| `image`, `text` | Canvas/image support or text and font loading | `dom` |
| `fonts` | Bundled fallback font data | `text` |
| `full-host` | Node, Web, network, Web Crypto, WebAssembly, standalone streams, DOM, image, text, fonts and timers | The providers above, including the compiler needed by Node and streams |
| `precompile` | Build-time snapshots of selected JS glue | `compiler` and the build-only `lumen-aot/bundle` compiler |

For WPT browser tests, select `testdriver` directly on `lumen-html-js`.
It includes timers to deliver the delayed input actions. Enabling ordinary
browser timers alone leaves out the WebDriver actions and cookie controls.
The default `lumen-html-js` feature set includes `testdriver`.

With `compiler` and source glue, the host evaluates the same scripts during
installation or on first access to lazy globals. Enabling `precompile` changes
that loading path independently of JIT and the chosen extensions. The
`crypto-*` flags select providers for Node's RSA, DSA, finite-field DH
and prime operations. With defaults disabled, select `crypto-rustcrypto`
for a portable provider or enable `crypto-cng`, `crypto-apple` or
`crypto-openssl` on a supported platform. With none selected, those
operations report `ERR_CRYPTO_UNSUPPORTED_OPERATION`. Hashes, ciphers
and the rest of the host remain usable.

`Runtime::new()` installs the standard profile with full access to the machine. To restrict
which files, network, processes and native code a program may use, create it with
`Runtime::with_access`, or set `access` on the `Embedding` of `Runtime::new_embedded`.
Workers get the access of their parent. See the [security guide](../../docs/security.md).

One drain of the event loop dispatches only the I/O completions that were queued when it started.
A `setImmediate` callback therefore runs before I/O that began after it.

Use `run_file` to select the
entry form by extension and package type. With the compiler and no Node
provider it also detects module syntax in ambiguous `.js` and `.ts` sources.
The CLI, module loader and bundler use the same syntax check. Use `run_main`
to execute a plain script or, when Node is enabled, a CommonJS entry.
`run_module` and `run_module_source` are available for ES modules in both profiles.
`Runtime::new_browser()` and `install_browser_realm` exclude Node and process
bindings. Select `streams` for stream-based Fetch bodies in these realms.

Web workers require `web` and `compiler`. Local files and blob workers can run
without network access. HTTP(S) workers, network module loading and remote
document resources require `fetch`. With `dom`, the embedder installs the document
using `lumen_html_js::install` and can register it with
`Runtime::register_browser_rejection_document`.

`lumen-repl` and `lumen-exe-runtime` forward the host features and always select
`compiler` for interactive input or linked JavaScript bundles. The executable's
`full` and `nojit` presets retain the broad desktop host. For a smaller linked
application, disable defaults and pick individual providers.

The `host_features` integration target covers the active selection, including
the featureless host. Run it in isolated builds to keep Cargo feature unification
from enabling services through other applications.
