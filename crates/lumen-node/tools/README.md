# Generated glue modules

The files in `src/js/` named below are generated: each wraps Node's own
`lib/` sources (MIT, Copyright Node.js contributors; the vendored copies keep their headers) in
lumen's module table, with small `lumen:`-marked patches applied by the generator. Edit the
generator inputs here, never the generated file, then regenerate from the repository root:

    node crates/lumen-node/tools/netgen/gen.js crates/lumen-node/src/js/net.js
    node crates/lumen-node/tools/http2gen/gen.js crates/lumen-node/src/js/http2.js
    node crates/lumen-node/tools/urlgen/gen.js crates/lumen-node/src/js/url.js
    node crates/lumen-node/tools/fsgen/gen.js  crates/lumen-node/src/js/fs.js
    node crates/lumen-node/tools/tlsgen/gen.js crates/lumen-node/src/js/tls.js
    node crates/lumen-node/tools/cryptogen/gen.js crates/lumen-node/src/js/crypto.js
    node crates/lumen-node/tools/internalsgen/gen.js crates/lumen-node/src/js/internals.js
    node crates/lumen-node/tools/testrunnergen/gen.js crates/lumen-node/src/js/test_runner.js
    node crates/lumen-node/tools/webstreamsgen/gen.js crates/lumen-node/src/js/webstreams.js crates/lumen-node/src/js/webstreams_browser.js

| generator | shell (`head.js`/`tail.js`) | vendored Node sources            |
|-----------|-----------------------------|----------------------------------|
| `netgen`  | `netgen/`, plus `netgen/http_parser.js` (llhttp port) | `netgen/node/` (Node 20.11) |
| `urlgen`  | `urlgen/` (+ `constants.js`, also used by `netgen`)  | `nodeurl/`, `nodefs/internal_url.js` |
| `http2gen` | `http2gen/` (nghttp2 binding in JS) | `http2gen/node/` (Node 20.11) |
| `fsgen`   | `fsgen/`                    | `nodefs/` (Node 20.10)           |
| `tlsgen`  | `tlsgen/` (+ `x509.js`, `tlswrap.js`, `bindings.js`) | `tlsgen/node/` (Node 20.11) |
| `cryptogen` | `cryptogen/` (+ `binding/`) | `cryptogen/node/` (Node 20.11)   |
| `internalsgen` | `internalsgen/`        | `internalsgen/node/` (Node 20.11) |
| `testrunnergen` | `testrunnergen/`      | `testrunnergen/node/` (Node 20.11) |
| `webstreamsgen` | `webstreamsgen/` (a second shell, `browser_*.js`, for the browser build) | `webstreamsgen/node/` (Node 20.11) |

The output is deterministic; a regenerated file must be byte-identical to the checked-in one
unless an input changed.
