# WinterTC showcase

A single script touring lumen's implementation of the WinterTC **Minimum Common API** (51 of the
53 interfaces in the draft of 31 July 2026; `WebAssembly.Tag` and `WebAssembly.Exception` are missing): encoding, `structuredClone`, `URL`/`URLPattern`, `crypto`, `Blob`/`File`/`FormData`,
Streams (`TransformStream` + `CompressionStream`), `fetch` against a live server, `WebAssembly`,
and the platform globals.

```sh
../../target/release/lumen-cli showcase.mjs
```
