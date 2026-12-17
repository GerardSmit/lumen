//! Host-independent WHATWG Streams installation.
//!
//! Stream algorithms are generated from the same vendored Node 20.11 sources used by
//! `lumen-node`, but this extension installs only the browser-compatible `stream/web` surface.
//! It has no Node, filesystem, networking, TLS, or cryptography runtime dependency. Compression
//! streams are omitted because their upstream implementation requires Node's zlib/Duplex backend.

#[cfg(feature = "compiler")]
use lumen_host::Extension;

const JS_GLUE: &str = include_str!("../../lumen-node/src/js/webstreams_browser.js");
#[cfg(feature = "precompile")]
const JS_GLUE_AOT: Option<&[u8]> = Some(include_bytes!(concat!(env!("OUT_DIR"), "/webstreams_browser.aot")));
#[cfg(all(feature = "compiler", not(feature = "precompile")))]
const JS_GLUE_AOT: Option<&[u8]> = None;

/// Every global the glue publishes (the tail of `webstreams_browser.js`); they are installed
/// lazily, so the glue runs on first access to any of them rather than at realm boot.
#[cfg(feature = "compiler")]
const GLOBALS: &[&str] = &[
    "ReadableStream",
    "ReadableStreamDefaultReader",
    "ReadableStreamBYOBReader",
    "ReadableStreamBYOBRequest",
    "ReadableByteStreamController",
    "ReadableStreamDefaultController",
    "WritableStream",
    "WritableStreamDefaultWriter",
    "WritableStreamDefaultController",
    "TransformStream",
    "TransformStreamDefaultController",
    "ByteLengthQueuingStrategy",
    "CountQueuingStrategy",
    "TextEncoderStream",
    "TextDecoderStream",
];

/// Extension installing Readable/Writable/Transform streams, byte/BYOB readers, queuing
/// strategies, and text encoder/decoder streams. Install after host globals such as
/// `TextEncoder`, `TextDecoder`, `AbortController`, `DOMException`, and `queueMicrotask` are
/// available when the glue first runs (on first access to any published global).
#[cfg(feature = "compiler")]
pub fn extension() -> Extension {
    Extension {
        name: "web-streams",
        modules: &[],
        state_init: None,
        js_init: Some(JS_GLUE),
        js_init_snapshot: JS_GLUE_AOT,
        lazy_globals: GLOBALS,
    }
}

/// Source used by the extension's compiler-mode fallback and diagnostics.
pub fn source() -> &'static str {
    JS_GLUE
}

#[test]
fn source_is_available_with_or_without_the_optional_snapshot() {
    assert!(source().contains("ReadableStream"));
    #[cfg(feature = "compiler")]
    {
        let streams = extension();
        assert_eq!(streams.js_init, Some(source()));
        assert_eq!(streams.js_init_snapshot.is_some(), cfg!(feature = "precompile"));
    }
}
