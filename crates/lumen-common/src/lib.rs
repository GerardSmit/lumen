//! Shared services. The default features include the existing
//! desktop and browser primitives. Freestanding builds can independently
//! select Unicode and byte scanning, hashing, or integer formatting.

#![cfg_attr(not(feature = "hosted"), no_std)]

#[cfg(feature = "alloc")]
extern crate alloc;
#[cfg(all(test, not(feature = "hosted")))]
#[macro_use]
extern crate std;
pub mod access;
#[cfg(feature = "incremental")]
pub mod incremental;
pub mod shared;
pub mod short_bytes;
pub mod hexcolor;

#[cfg(any(feature = "hosted", feature = "portable-regex"))]
pub mod abort;
#[cfg(feature = "integer-text")]
pub mod integer;
#[cfg(any(feature = "hosted", feature = "portable-numbers"))]
#[path = "float/truncate.rs"]
pub mod arithmetic;
#[cfg(feature = "ecma-math")]
pub mod ecma_math;
#[cfg(feature = "graphics")]
pub mod affine;
#[cfg(feature = "graphics")]
pub mod dom_geometry;
#[cfg(feature = "hosted")]
pub mod aot;
#[cfg(any(feature = "hosted", feature = "portable-image"))]
pub mod image;
#[cfg(feature = "audio")]
pub mod audio;
#[cfg(feature = "text-layout")]
pub mod bidi;
#[cfg(any(feature = "hosted", feature = "portable-bigint"))]
pub mod bigint;
#[cfg(any(feature = "hosted", feature = "portable-buffer"))]
pub mod buffer;
#[cfg(feature = "caches")]
pub mod budget;
#[cfg(feature = "caches")]
pub mod byte_lru;
#[cfg(feature = "hosted")]
pub mod bytes;
#[cfg(any(feature = "hosted", feature = "portable-civil"))]
pub mod civil;
#[cfg(any(feature = "hosted", feature = "portable-civil"))]
pub mod datetext;
#[cfg(any(feature = "hosted", feature = "portable-civil"))]
pub mod time_value;
#[cfg(feature = "alloc")]
pub mod codec;
#[cfg(feature = "graphics")]
pub mod color;
#[cfg(feature = "graphics")]
pub mod pixel_color;
#[cfg(feature = "graphics")]
pub mod filter;
#[cfg(feature = "web-encoding")]
pub mod encoding;
#[cfg(any(
    feature = "deflate",
    feature = "brotli",
    feature = "zstd",
    feature = "bzip2",
    feature = "lzma"
))]
pub mod compress;
#[cfg(feature = "cookies")]
pub mod cookies;
#[cfg(feature = "url")]
pub mod cors;
#[cfg(feature = "csp")]
pub mod csp;
#[cfg(feature = "csp")]
pub mod csp_report;
#[cfg(feature = "csp")]
pub mod reporting;
#[cfg(feature = "csp")]
pub mod permissions_policy;
#[cfg(any(feature = "hosted", feature = "portable-crc32"))]
pub mod crc32;
#[cfg(feature = "portable-deflate")]
pub mod portable_deflate;
#[cfg(feature = "crypt")]
pub mod crypt;
#[cfg(feature = "python")]
pub mod csv;
#[cfg(feature = "hosted")]
pub mod cycle;
#[cfg(feature = "alloc")]
pub mod graph;
#[cfg(feature = "alloc")]
pub mod memo;
#[cfg(feature = "alloc")]
pub mod mro;
#[cfg(feature = "hosted")]
pub mod deadline;
#[cfg(any(feature = "python", feature = "portable-decimal"))]
pub mod decimal;
#[cfg(feature = "dedent")]
pub mod dedent;
#[cfg(feature = "python")]
pub mod editdist;
#[cfg(feature = "entities")]
pub mod entities;
#[cfg(feature = "web")]
pub mod indexed_db;
#[cfg(feature = "web")]
pub mod web_storage;
#[cfg(feature = "import-maps")]
pub mod import_maps;
#[cfg(feature = "executable")]
pub mod executable;
#[cfg(not(target_arch = "wasm32"))]
#[cfg(feature = "hosted")]
pub mod fastalloc;
#[cfg(feature = "class-lists")]
pub mod classlists;
#[cfg(feature = "mem-stats")]
pub mod memsites;
#[cfg(feature = "portable-hash")]
pub mod fasthash;
#[cfg(feature = "caches")]
pub mod name_table;
#[cfg(feature = "caches")]
pub mod lazy_index_table;
#[cfg(feature = "html")]
pub mod numeric;
#[cfg(feature = "caches")]
pub mod generations;
#[cfg(any(feature = "hosted", feature = "portable-numbers-text"))]
pub mod delphi_format;
#[cfg(any(feature = "hosted", feature = "portable-numbers-text"))]
pub mod delimited_text;
#[cfg(any(feature = "hosted", feature = "portable-numbers-text"))]
pub mod float;
#[cfg(any(feature = "hosted", feature = "portable-numbers-text"))]
pub mod numtext;
#[cfg(any(feature = "hosted", feature = "portable-buffer", feature = "portable-numbers-text"))]
pub mod float16;
#[cfg(any(feature = "python", feature = "portable-numbers-text"))]
pub mod fmtspec;
#[cfg(feature = "font")]
pub mod font;
#[cfg(any(feature = "hash", feature = "portable-digest"))]
pub mod hash;
#[cfg(feature = "sha2")]
pub mod integrity;
/// Fixed digests used by assembly metadata, native images and the web APIs.
/// The dynamic registry uses the same RustCrypto implementations.
#[cfg(any(feature = "sha1", feature = "sha2"))]
pub mod sha {
    pub use digest::Digest;
    #[cfg(feature = "sha1")]
    pub use sha1::Sha1;
    #[cfg(feature = "sha2")]
    pub use sha2::{Sha256, Sha384, Sha512};
}
#[cfg(feature = "python")]
pub mod history;
#[cfg(feature = "html")]
pub mod html_autofill;
#[cfg(feature = "html")]
pub mod html_numbers;
#[cfg(feature = "url")]
pub mod http_body;
#[cfg(any(feature = "hosted", feature = "json"))]
pub mod json;
#[cfg(feature = "hosted")]
pub mod limits;
#[cfg(feature = "graphics")]
pub mod raster;
#[cfg(feature = "ucd")]
mod linebreak;
#[cfg(feature = "python")]
pub mod lineno;
#[cfg(any(feature = "lua-patterns", feature = "portable-patterns"))]
pub mod luapat;
#[cfg(feature = "hosted")]
pub mod local_tz;
#[cfg(feature = "locale")]
pub mod locale;
#[cfg(feature = "hosted")]
pub mod memcat;
#[cfg(feature = "url")]
pub mod mime;
#[cfg(feature = "html")]
pub mod srcset;
#[cfg(feature = "graphics")]
pub mod svg_number;
#[cfg(feature = "url")]
pub mod referrer;
#[cfg(feature = "mt19937")]
pub mod mt19937;
#[cfg(feature = "braces")]
pub mod braces;
#[cfg(feature = "web")]
pub mod multipart;
#[cfg(feature = "native")]
pub mod native;
#[cfg(feature = "html")]
pub mod pointer;
#[cfg(feature = "public-key")]
pub mod pem;
#[cfg(feature = "python")]
pub mod pickle;
#[cfg(any(feature = "printf", feature = "portable-numbers-text"))]
pub mod printf;
#[cfg(feature = "python")]
pub mod pypath;
#[cfg(feature = "python")]
pub mod pytime;
#[cfg(any(feature = "regex", feature = "portable-regex"))]
pub mod regex;
#[cfg(any(feature = "hosted", feature = "portable-numbers-text"))]
pub mod rounding;
#[cfg(feature = "web")]
pub mod performance;
#[cfg(feature = "portable-text")]
pub mod scan;
#[cfg(feature = "html")]
pub mod scroll;
#[cfg(any(feature = "hosted", feature = "portable-search"))]
pub mod search;
#[cfg(feature = "python")]
pub mod siphash;
#[cfg(feature = "portable-text")]
pub mod smuggle;
#[cfg(feature = "portable-library")]
pub mod binary_format;
#[cfg(feature = "portable-library")]
pub mod bitfield;
#[cfg(feature = "portable-library")]
pub mod pcg;
#[cfg(all(feature = "portable-library", any(feature = "hosted", feature = "portable-special")))]
pub mod scalar;
#[cfg(feature = "portable-library")]
pub mod textops;
#[cfg(all(feature = "portable-library", any(feature = "hosted", feature = "portable-special")))]
pub mod geometry;
pub mod random;
#[cfg(feature = "portable-library")]
pub mod utf8_ops;
#[cfg(feature = "portable-sort")]
pub mod sort;
#[cfg(feature = "hosted")]
pub mod stack;
#[cfg(feature = "hosted")]
pub mod static_str;
#[cfg(feature = "html")]
pub mod toggle_task;
#[cfg(any(feature = "strftime", feature = "portable-civil"))]
pub mod strftime;
#[cfg(feature = "hosted")]
pub mod target;
#[cfg(feature = "python")]
pub mod text;
#[cfg(feature = "text-layout")]
pub mod case_transform;
#[cfg(feature = "hosted")]
pub mod tz;
#[rustfmt::skip]
#[cfg(feature = "hosted")]
pub mod tzdata;
#[cfg(feature = "python")]
pub mod tzrules;
#[cfg(feature = "ucd")]
pub mod ucd;
#[cfg(feature = "webgl")]
pub mod webgl_glsl;
#[cfg(feature = "web")]
pub mod worker;
#[rustfmt::skip]
#[cfg(feature = "ucd")]
pub mod unicode_db;
#[cfg(any(feature = "unicode", feature = "portable-unicode-norm"))]
pub mod collate;
#[cfg(any(feature = "unicode", feature = "portable-unicode-norm"))]
pub mod unicode_norm;
#[cfg(any(feature = "unicode", feature = "portable-unicode-norm"))]
pub mod unicode_norm_impl;
#[cfg(any(feature = "unicode", feature = "portable-unicode-props"))]
pub mod unicode_props;
#[cfg(feature = "file-url")]
pub mod file_url;
#[cfg(feature = "url")]
pub mod url;
#[cfg(feature = "portable-text")]
pub mod utf;
#[cfg(feature = "video")]
pub mod video;
#[cfg(feature = "hosted")]
pub mod wait;
pub mod work;
#[cfg(feature = "public-key")]
pub mod x509;
#[cfg(feature = "xml")]
pub mod xml;

#[cfg(feature="vector-path")]
pub mod svg_path;
#[cfg(feature="vector-path")]
pub mod svg_path_measure;
