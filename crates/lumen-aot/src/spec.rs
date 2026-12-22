use std::path::PathBuf;

/// What to precompile. Relative paths resolve against the `base` handed to the bundler (the
/// invoking crate's `CARGO_MANIFEST_DIR` for the macro).
#[derive(Clone, Debug, Default)]
pub struct Spec {
    pub extra_inputs: Vec<PathBuf>,
    pub assets: Vec<String>,
    pub asset_root: Option<PathBuf>,
    /// Classic scripts, run in this order before the entry module.
    pub scripts: Vec<PathBuf>,
    /// The entry ES module (evaluated by `load_precompiled`).
    pub entry: Option<PathBuf>,
    /// More ES modules to include (e.g. targets of computed dynamic `import()`s, which the walk
    /// cannot see). Registered, not evaluated.
    pub modules: Vec<PathBuf>,
    /// Follow imports / re-exports, literal `import("…")`s and literal `require("…")`s from
    /// the entry and `modules`. The macro enables this by default.
    pub walk: bool,
    /// Also bundle bare package specifiers (`ws`, `@scope/pkg/sub`) resolved through
    /// `node_modules` (package.json `exports` / `main`), ES modules and CommonJS alike. Node
    /// builtins (`node:*`, `fs`, …) are never bundled. Off: bare specifiers are left to the
    /// host's module loader.
    pub node_modules: bool,
    /// Keep the source text of functions and classes (for `Function.prototype.toString`) in
    /// the files matching any of these globs (`**` = any number of path segments, `*` / `?`
    /// within one; matched against the path relative to the base directory, at any directory
    /// boundary — `"puppeteer-core/**"` matches `node_modules/puppeteer-core/lib/x.js`). `**`
    /// alone keeps every file's function text.
    pub keep_source: Vec<String>,
    /// Files never bundled, as globs (same syntax): an import of one is left to the host's
    /// module loader at run time.
    pub exclude: Vec<String>,
    /// The directory module keys are relative to (`aot:/<path from root>`). Default: the
    /// deepest directory containing every module of the bundle.
    pub root: Option<PathBuf>,
    /// Leave out the precompiled bytecode (AST only; functions compile at run time).
    pub no_bytecode: bool,
    /// Reject source imports whose target is not explicitly bundled.
    pub closed_world: bool,
    /// Disable source-store compression for size/decode comparisons.
    pub uncompressed_source: bool,
    /// Write a conservative module reachability report alongside host-tool output.
    pub trim_modules: bool,
    /// Ask for machine code in the image, which JavaScript units have none of (a warning says so).
    /// Requires `lumen-aot/jit`.
    pub shared_native: bool,
}
