# Loading functions from an image

For an immutable, trusted JavaScript program, compile once and open the saved
image on demand. The normal invocation still loads the file into memory.
The optional streaming build can use a file instead.

~~~sh
cargo build --locked --profile fast -p lumen-cli --no-default-features --features js,streaming,jit
target/fast/lumen-cli compile app.js --tier bc -o app.lbc
LUMEN_BODY_CACHE_BYTES=32768 LUMEN_STARTUP_TIMING=1 target/fast/lumen-cli app.lbc
~~~

The file directory locates each module. Its function table maps an index to
a header and a pair of offsets in the logical body store. A compressed store
has a second index mapping blocks to file ranges. Opening the program retains
the file handle. Functions and imported modules can keep it alive after the
loader returns. Replacing the path does not redirect an existing closure.

For strict function-level demand loading set LUMEN_BODY_PREFETCH=0. With
LUMEN_BODY_PREFETCH=1 the compiler may scan nested functions in a loaded
module. CLI builds with the jit feature default to 1 for throughput. Other
CLI builds default to 0. The Rust API always starts in strict mode. Call
with_scope_prefetch() before loading to opt into compiler reads.

The cache limit counts retained decompressed payload bytes. Zero disables
retention. A miss can still allocate a temporary block, and nearby functions
can share that block. Indexes, live syntax trees, compiled code, the heap,
and the stack have separate costs. Source reflection can load kept text.
A lookup that cannot read the body fails. Make a new image and reload to pick
up changes. Do not edit an open file in place. File metadata checks cannot
detect every concurrent write.

The interpreter holds executing bodies across calls and coroutine suspension.
Compiled code can keep syntax nodes alive when scope data refers to them.
A scope that needs an unread nested function for capture analysis can run in
the interpreter. The engine can still compile eligible functions on call.
Measure that tradeoff before enabling streaming for a hot workload.

## Embedding

Use lumen-common's image-reader feature for positional ReadAt access to a
directory in an alloc build. The image-cache feature adds the hosted Stream
and section cache. The image-file feature in lumen-os provides ImageFile.
With lumen-js/streaming, pass the reader and StreamLimits to
precompiled::Streamed::open, then pass the image to Engine::load_streamed.
Runtime::run_streamed is available with lumen-runtime/streaming. Use stats()
to inspect file traffic and clear_cache() to drop cached blocks.

The adapter currently handles JavaScript split images (.lbc and .lmc).
It does not page native executable code or automatically convert source
files or other languages' bytecode formats.
