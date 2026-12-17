//! Assemble the selected Node builtins once. With `precompile` the executable
//! embeds a snapshot. With just `compiler` it embeds the same source instead.
//!
//! The snapshot is an ahead-of-time blob (`lumen_aot::precompile_glue`): the glue's
//! AST, its bytecode, and its function text compressed (for `Function.prototype.toString`, which
//! shows a builtin's source as Node's JS builtins do) — no plain glue text in the binary.
//!
//! Files of optional builtins are left out when their cargo feature is off (see [`GATED`]).

use std::path::PathBuf;

#[cfg(feature = "compiler")]
#[path = "src/glue.rs"]
mod glue;

/// Order matters: preamble first; each builtin registers itself into `__builtins` as it loads, so
/// dependencies must come first (events ← stream ← http; util/crypto/shims before their users);
/// module.js follows the builtins because it snapshots their keys as the core-module set.
///
/// `wrap` puts a file's body in its own `{ }` block so its top-level `const`/`class` names stay
/// private (the whole glue is one IIFE, so unwrapped files share a scope and would collide). The
/// original files kept names globally unique; the newer module files reuse names (EventEmitter,
/// Readable, …) and rely on block isolation, talking to each other only through `__builtins`.
#[cfg(feature = "compiler")]
struct GlueFile {
    name: &'static str,
    wrap: bool,
}
#[cfg(feature = "compiler")]
const JS_FILES: &[GlueFile] = &[
    GlueFile {
        name: "preamble.js",
        wrap: false,
    },
    GlueFile {
        name: "buffer.js",
        wrap: false,
    },
    GlueFile {
        name: "path.js",
        wrap: true,
    },
    GlueFile {
        name: "os.js",
        wrap: true,
    },
    GlueFile {
        name: "events.js",
        wrap: true,
    },
    GlueFile {
        name: "diagnostics_channel.js",
        wrap: true,
    },
    GlueFile {
        name: "domain.js",
        wrap: true,
    },
    GlueFile {
        name: "trace_events.js",
        wrap: true,
    },
    GlueFile {
        name: "perf_hooks.js",
        wrap: true,
    },
    GlueFile {
        name: "util.js",
        wrap: true,
    },
    GlueFile {
        name: "util_types.js",
        wrap: true,
    },
    GlueFile {
        name: "console.js",
        wrap: true,
    },
    GlueFile {
        name: "timers.js",
        wrap: true,
    },
    GlueFile {
        name: "crypto.js",
        wrap: true,
    },
    GlueFile {
        name: "punycode.js",
        wrap: true,
    },
    GlueFile {
        name: "shims.js",
        wrap: true,
    },
    GlueFile {
        name: "async_hooks.js",
        wrap: true,
    },
    GlueFile {
        name: "url.js",
        wrap: true,
    },
    GlueFile {
        name: "assert.js",
        wrap: true,
    },
    GlueFile {
        name: "stream.js",
        wrap: true,
    },
    GlueFile {
        name: "zlib.js",
        wrap: true,
    },
    // webstreams.js is Node's WHATWG streams (generated; see its header).
    GlueFile {
        name: "webstreams.js",
        wrap: true,
    },
    // net.js is Node's net/http/https stack (generated; see its header).
    GlueFile {
        name: "net.js",
        wrap: true,
    },
    // fs.js runs Node's fs sources over `stream`/`events`/`url`/`os`, so it loads after them.
    GlueFile {
        name: "fs.js",
        wrap: true,
    },
    GlueFile {
        name: "http2_huffman.js",
        wrap: true,
    },
    GlueFile {
        name: "http2_codec.js",
        wrap: true,
    },
    GlueFile {
        name: "http2.js",
        wrap: true,
    },
    GlueFile {
        name: "child_process.js",
        wrap: true,
    },
    GlueFile {
        name: "dns.js",
        wrap: true,
    },
    GlueFile {
        name: "stdlib_extras.js",
        wrap: true,
    },
    GlueFile {
        name: "tty.js",
        wrap: true,
    },
    GlueFile {
        name: "readline.js",
        wrap: true,
    },
    GlueFile {
        name: "tls.js",
        wrap: true,
    },
    // Loaded after stdlib_extras so the real implementation replaces its compatibility stub.
    GlueFile {
        name: "worker_threads.js",
        wrap: true,
    },
    GlueFile {
        name: "vm.js",
        wrap: true,
    },
    GlueFile {
        name: "repl.js",
        wrap: true,
    },
    GlueFile {
        name: "cluster.js",
        wrap: true,
    },
    GlueFile {
        name: "dgram.js",
        wrap: true,
    },
    GlueFile {
        name: "wasi.js",
        wrap: true,
    },
    GlueFile {
        name: "constants.js",
        wrap: true,
    },
    GlueFile {
        name: "bun_ffi.js",
        wrap: true,
    },
    GlueFile {
        name: "bun_jsc.js",
        wrap: true,
    },
    GlueFile {
        name: "node_sqlite.js",
        wrap: true,
    },
    GlueFile {
        name: "bun_sqlite.js",
        wrap: true,
    },
    GlueFile {
        name: "bun_postgres.js",
        wrap: true,
    },
    GlueFile {
        name: "bun_mysql.js",
        wrap: true,
    },
    GlueFile {
        name: "bun_sql.js",
        wrap: true,
    },
    GlueFile {
        name: "bun_redis.js",
        wrap: true,
    },
    GlueFile {
        name: "bun_cookies.js",
        wrap: true,
    },
    GlueFile {
        name: "bun_router.js",
        wrap: true,
    },
    GlueFile {
        name: "bun_s3.js",
        wrap: true,
    },
    GlueFile {
        name: "bun.js",
        wrap: true,
    },
    GlueFile {
        name: "typescript_strip.js",
        wrap: true,
    },
    // The builtins' ESM export names, for module.js.
    GlueFile {
        name: "esm_exports.js",
        wrap: true,
    },
    GlueFile {
        name: "permission.js",
        wrap: true,
    },
    // Node's internal modules and bindings, for --expose-internals (generated; see its header).
    GlueFile {
        name: "internals.js",
        wrap: true,
    },
    // Node's test runner (node:test, node:test/reporters, --test; generated, see its header).
    GlueFile {
        name: "test_runner.js",
        wrap: true,
    },
    GlueFile {
        name: "module.js",
        wrap: false,
    },
    // Adds the .node loader to the extension table created by module.js.
    GlueFile {
        name: "napi.js",
        wrap: true,
    },
    // After module.js: registers the node_modules-first fallback addons (bufferutil, ...), which
    // must stay out of the core-module set module.js snapshots.
    GlueFile {
        name: "addons.js",
        wrap: true,
    },
];

/// Glue files that run on first use rather than at startup (see preamble.js `__lazyGlue`): the
/// file becomes a closure, registered under the `__builtins`/`__internals` names it sets and the
/// globals it defines, and runs when one of them is first looked up. A file qualifies when its
/// top level only defines things and registers them — no patching of `process`, prototypes or
/// globals other than the ones it defines. Each lazy file costs nothing (not even its decoded
/// AST) until a program touches it, which is most of the node glue for most programs.
#[cfg(feature = "compiler")]
const LAZY: &[&str] = &[
    "path.js",
    "events.js",
    "os.js",
    "esm_exports.js",
    "diagnostics_channel.js",
    "domain.js",
    "typescript_strip.js",
    "async_hooks.js",
    "trace_events.js",
    "perf_hooks.js",
    "util.js",
    "util_types.js",
    "crypto.js",
    "punycode.js",
    "shims.js",
    "url.js",
    "assert.js",
    "stream.js",
    "zlib.js",
    "webstreams.js",
    "net.js",
    "fs.js",
    "http2_huffman.js",
    "http2_codec.js",
    "http2.js",
    "child_process.js",
    "dns.js",
    "tty.js",
    "readline.js",
    "tls.js",
    "worker_threads.js",
    "vm.js",
    "repl.js",
    "permission.js",
    "internals.js",
    "test_runner.js",
    "cluster.js",
    "dgram.js",
    "wasi.js",
    "constants.js",
    "bun_ffi.js",
    "bun_jsc.js",
    "node_sqlite.js",
    "bun_sqlite.js",
    "bun_postgres.js",
    "bun_mysql.js",
    "bun_sql.js",
    "bun_redis.js",
    "bun_cookies.js",
    "bun_router.js",
    "bun_s3.js",
    "bun.js",
];

/// Glue files that belong to an optional cargo feature (`CARGO_FEATURE_<NAME>`), left out of
/// the glue when it is off.
const GATED: &[(&str, &str)] = &[
    ("http2_huffman.js", "HTTP2"),
    ("http2_codec.js", "HTTP2"),
    ("http2.js", "HTTP2"),
    ("cluster.js", "CLUSTER"),
    ("dgram.js", "DGRAM"),
    ("wasi.js", "WASI"),
    ("node_sqlite.js", "SQLITE"),
    ("napi.js", "NAPI"),
    ("bun_ffi.js", "BUN"),
    ("bun_jsc.js", "BUN"),
    ("bun_sqlite.js", "BUN"),
    ("bun_postgres.js", "BUN"),
    ("bun_mysql.js", "BUN"),
    ("bun_sql.js", "BUN"),
    ("bun_redis.js", "BUN"),
    ("bun_cookies.js", "BUN"),
    ("bun_router.js", "BUN"),
    ("bun_s3.js", "BUN"),
    ("bun.js", "BUN"),
];

fn enabled(file: &str) -> bool {
    GATED.iter().find(|(name, _)| *name == file).is_none_or(|(_, feature)| {
        std::env::var_os(format!("CARGO_FEATURE_{feature}")).is_some()
    })
}

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let src_dir = manifest.join("src/js");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let exports = src_dir.join("esm_exports.js");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed={}", exports.display());
    std::fs::write(out.join("esm_exports.rs"), generate_esm_exports(&std::fs::read_to_string(exports).unwrap())).unwrap();

    #[cfg(feature = "compiler")]
    write_glue(&src_dir, &out);
}

#[cfg(feature = "compiler")]
fn write_glue(src_dir: &std::path::Path, out: &std::path::Path) {
    println!("cargo:rerun-if-changed=src/glue.rs");
    println!("cargo:rerun-if-env-changed=LUMEN_GLUE_MEM_MARKS");
    // Keep the developer override, source and snapshot on one manifest.
    let entries: Vec<glue::Entry> = JS_FILES
        .iter()
        .filter(|file| enabled(file.name))
        .map(|file| glue::Entry {
            name: file.name,
            wrap: file.wrap,
            lazy: LAZY.contains(&file.name),
        })
        .collect();
    let read = |name: &str| {
        let path = src_dir.join(name);
        println!("cargo:rerun-if-changed={}", path.display());
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
    };
    let mem_marks = std::env::var_os("LUMEN_GLUE_MEM_MARKS").is_some();
    let glue = glue::assemble(&entries, read, mem_marks);

    #[cfg(feature = "precompile")]
    {
        let blob = lumen_aot::precompile_glue(&glue, "node-glue")
            .unwrap_or_else(|e| panic!("node glue failed to precompile: {e}"));
        std::fs::write(out.join("node_glue.aot"), blob).unwrap();
    }
    #[cfg(not(feature = "precompile"))]
    std::fs::write(out.join("node_glue.js"), glue).unwrap();

    // The same file list for `LUMEN_NODE_GLUE_DIR` (src/glue_dev.rs), which assembles the glue
    // from disk at startup so a JS-only change needs no rebuild.
    let mut list = String::from("pub const MANIFEST: &[glue::Entry] = &[\n");
    for e in &entries {
        list.push_str(&format!(
            "    glue::Entry {{ name: {:?}, wrap: {}, lazy: {} }},\n",
            e.name, e.wrap, e.lazy
        ));
    }
    list.push_str("];\n");
    std::fs::write(out.join("glue_manifest.rs"), list).unwrap();
}

/// The builtins' ESM export lists as a Rust table, read from `esm_exports.js` (the single
/// source): the `"name": "a b c",` entries of `__ESM_EXPORTS` plus `process`, whose names are
/// the `PROCESS_EXPORTS` array. The module loader reads them without evaluating any glue.
fn generate_esm_exports(js: &str) -> String {
    let mut entries: Vec<(String, String)> = Vec::new();
    let mut process: Vec<String> = Vec::new();
    let mut in_table = false;
    let mut in_process = false;
    for line in js.lines() {
        if line.starts_with("const __ESM_EXPORTS = {") {
            in_table = true;
        } else if in_table && line.starts_with("};") {
            in_table = false;
        } else if line.starts_with("const PROCESS_EXPORTS = [") {
            in_process = true;
        } else if in_process && line.starts_with("];") {
            in_process = false;
        } else if in_table {
            let line = line.trim();
            let (key, rest) = line
                .strip_prefix('"')
                .and_then(|l| l.split_once("\": \""))
                .unwrap_or_else(|| panic!("esm_exports.js: unexpected entry {line:?}"));
            let list = rest
                .strip_suffix("\",")
                .unwrap_or_else(|| panic!("esm_exports.js: unexpected entry {line:?}"));
            let file = if key == "sqlite" { "node_sqlite" } else { key };
            if enabled(&format!("{file}.js")) {
                entries.push((key.to_string(), list.to_string()));
            }
        } else if in_process {
            process.extend(
                line.split(',')
                    .map(|n| n.trim().trim_matches('"'))
                    .filter(|n| !n.is_empty())
                    .map(str::to_string),
            );
        }
    }
    assert!(
        !entries.is_empty() && !process.is_empty(),
        "esm_exports.js: nothing parsed"
    );
    entries.push(("process".to_string(), process.join(" ")));
    let mut out = String::from("/// Each builtin's ESM named exports, space-separated (generated from esm_exports.js).\npub static ESM_EXPORTS: &[(&str, &str)] = &[\n");
    for (name, list) in &entries {
        out.push_str(&format!("    ({name:?}, {list:?}),\n"));
    }
    out.push_str("];\n");
    out
}
