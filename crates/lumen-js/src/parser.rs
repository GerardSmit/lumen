//! Recursive-descent parser with Pratt precedence for binary operators. Produces the [`crate::ast`]
//! tree. Any failure is a [`ParseError`], which the engine reports as a SyntaxError (parse phase).

use lumen_common::scan::{push_node, TokenStream};
use crate::ast::*;
use crate::fasthash::FastSet;
use crate::lexer::{
    tokenize_pieces, tokenize_pieces_with, LexOpts, LexScratch, SkimHints,
};
use crate::srctext::Src;
use crate::token::{BinaryOp, Keyword, Name, Punct, RegexTok, SubToks, Tok, TokVec, Token, TplPart, KEYWORDS};
use std::rc::Rc;

mod early_errors;
mod jsx;
mod preparse;
mod ts;
pub use crate::parser_support::*;
pub(crate) use ts::error_span as ts_error_span;
#[cfg(feature = "typed")]
pub(crate) use ts::side_analysis;
pub use ts::{error_code, side_table_for, ParamTy, SideFn, SideTable, Span as TsSpan};

thread_local! {
    static ERROR_SPAN: std::cell::Cell<(u32, u32)> = const { std::cell::Cell::new((0, 0)) };
}

/// Record the source byte range of the syntax error being raised.
pub(crate) fn set_error_span(start: u32, end: u32) {
    ERROR_SPAN.with(|s| s.set((start, end)));
}

/// The byte range of the last syntax error raised (for V8's `^^^` source decoration).
pub fn last_error_span() -> (u32, u32) {
    ERROR_SPAN.with(|s| s.get())
}

/// Parse a complete script. `strict` seeds strict mode (e.g. for the strict test262 variant); a
/// `"use strict"` directive prologue also turns it on.
pub fn parse_script(src: &str, strict: bool) -> Result<Vec<Stmt>, ParseError> {
    parse_script_inner(src, strict, false, false, &[], lazy_bodies(), false)
}

/// [`parse_script`] for TypeScript, with the text and the positions [`parse_module_ts`] leaves.
#[cfg(feature = "aot-dynamic")]
pub(crate) fn parse_script_ts(src: &str) -> Result<Vec<Stmt>, ParseError> {
    parse_script_impl(src, false, false, false, &[], lazy_bodies(), false, true, false, None)
        .map(|(body, ..)| body)
}

/// Classic-script hosts need the parser's actual directive-prologue result,
/// including later directives and escaped string literals.
pub(crate) fn parse_classic_script(src: &str) -> Result<(Vec<Stmt>, bool), ParseError> {
    parse_script_impl(src, false, false, false, &[], lazy_bodies(), false, false, false, None)
        .map(|(body, _, strict)| (body, strict))
}

/// [`parse_classic_script`] over a source already held as an `Rc<str>`, which the parser then
/// shares with every function parsed from it rather than copying.
pub(crate) fn parse_classic_script_shared(src: Src) -> Result<(Vec<Stmt>, bool), ParseError> {
    parse_script_shared("", Some(src), false, false, false, &[], lazy_bodies(), false, false, false, None)
        .map(|(body, _, strict)| (body, strict))
}

/// [`parse_script`] with function bodies skipped whatever the environment says: the parse a
/// snapshot is encoded from, so the snapshot's functions decode lazy even when the build runs
/// under `LUMEN_EAGER_PARSE=1`.
pub fn parse_script_lazy(src: &str) -> Result<Vec<Stmt>, ParseError> {
    parse_script_inner(src, false, false, false, &[], true, false)
}

/// Parse the source CreateDynamicFunction synthesizes (`new Function(...)`, a CommonJS module
/// wrapper): the outermost function's body is parsed now — it is about to be called, and its
/// syntax errors are reported at creation — while the functions inside it stay lazy.
pub fn parse_dynamic_function(src: &str) -> Result<Vec<Stmt>, ParseError> {
    parse_script_inner(src, false, false, false, &[], lazy_bodies(), true)
}

/// [`parse_dynamic_function`] taking ownership of the source, which the parser then shares
/// rather than copies.
pub fn parse_dynamic_function_shared(src: Src) -> Result<Vec<Stmt>, ParseError> {
    parse_script_shared(
        "",
        Some(src),
        false,
        false,
        false,
        &[],
        lazy_bodies(),
        true,
        false,
        false,
        None,
    )
    .map(|r| r.0)
}

/// Whether function bodies are skipped at parse time and parsed on first call. Off with
/// `LUMEN_EAGER_PARSE=1` (every early error is then reported at load, as test262 expects) or
/// inside [`with_eager_bodies`].
pub fn lazy_bodies() -> bool {
    static LAZY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    !EAGER_OVERRIDE.get()
        && *LAZY.get_or_init(|| {
            !std::env::var_os("LUMEN_EAGER_PARSE").is_some_and(|v| !v.is_empty() && v != "0")
        })
}

thread_local! {
    static EAGER_OVERRIDE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Run `f` with every function body parsed eagerly on this thread — for a test that asserts a
/// body-only early error is reported at load.
pub fn with_eager_bodies<R>(f: impl FnOnce() -> R) -> R {
    let prev = EAGER_OVERRIDE.replace(true);
    let r = f();
    EAGER_OVERRIDE.set(prev);
    r
}

/// Parse eval code. Like [`parse_script`], but `allow_new_target` permits a top-level `new.target`
/// (a direct eval whose caller is inside a function). Eval code is parsed eagerly: the caller
/// runs whole-tree early-error checks (super/arguments context) on the result.
pub fn parse_script_eval(
    src: &str,
    strict: bool,
    allow_new_target: bool,
    allow_super: bool,
    private_names: &[String],
) -> Result<Vec<Stmt>, ParseError> {
    parse_script_inner(
        src,
        strict,
        allow_new_target,
        allow_super,
        private_names,
        false,
        false,
    )
}

fn parse_script_inner(
    src: &str,
    strict: bool,
    allow_new_target: bool,
    allow_super: bool,
    private_names: &[String],
    lazy: bool,
    eager_outermost: bool,
) -> Result<Vec<Stmt>, ParseError> {
    parse_script_impl(
        src,
        strict,
        allow_new_target,
        allow_super,
        private_names,
        lazy,
        eager_outermost,
        false,
        false,
        None,
    )
    .map(|r| r.0)
}

/// Sources at least this long are lexed with their `function` bodies skimmed (see
/// [`LexOpts::skim_min_depth`]); a smaller token list is not worth the second lex.
// A second pass over medium files costs more than holding their tokens
// through the initial syntax check. Retain the tighter limit on 32-bit
// targets. In either case large bodies are still processed one by one.
const SKIM_MIN_BYTES: usize = if cfg!(target_pointer_width = "64") { 512 * 1024 } else { 256 * 1024 };

/// What lexing a whole source produced (see [`lex_source`]).
struct Lexed {
    tokens: TokVec,
    body_ends: crate::lexer::BodyEnds,
    ts: Option<Box<ts::TsState>>,
    docs: Vec<(u32, u32)>,
    skim_hints: SkimHints,
}

/// Lex a whole source for a parse, in TypeScript mode when `ts`. JSDoc comment spans are
/// recorded only with the `typed` feature.
fn lex_source(
    pieces: &[&str],
    html: bool,
    ts: bool,
    jsx: bool,
    lazy: bool,
    eager_outermost: bool,
) -> Result<Lexed, ParseError> {
    for piece in pieces {
        crate::bytecode::reflect::note_source(piece);
    }
    let len: usize = pieces.iter().map(|p| p.len()).sum();
    let skim = lazy && !ts && !jsx && len >= SKIM_MIN_BYTES;
    let opts = LexOpts {
        ts,
        jsx,
        docs: cfg!(feature = "typed"),
        start_div: false,
        offset: 0,
        skim_min_depth: skim.then_some(u32::from(eager_outermost)),
        record_hints: skim,
        record_bodies: lazy,
    };
    let lexed = tokenize_pieces(pieces, html, 1, opts).map_err(|e| ParseError {
        message: e.message,
        line: e.line,
        at_eof: e.at_eof,
    })?;
    let ts = ts.then(|| {
        let mut st = ts::TsState::new(html);
        st.soft_err = lexed.soft_err;
        st
    });
    Ok(Lexed {
        tokens: lexed.tokens,
        body_ends: lexed.body_ends,
        ts,
        docs: lexed.docs,
        skim_hints: lexed.skim_hints,
    })
}

/// After a parse: a TypeScript parse is finished (see `Parser::ts_finish`); a JavaScript one
/// registers its JSDoc spans.
fn finish_parse(
    p: &mut Parser,
    docs: &[(u32, u32)],
    result: Result<(), ParseError>,
    want_text: bool,
) -> Result<Option<String>, ParseError> {
    if let Some(t) = p.ts.as_mut() {
        // Where the parser's error was (the last one raised), for Node's code frame.
        let parse_at = ts::error_span();
        ts::set_error_offset(None);
        // A lexer error ended the tokens early: report it, unless the parser failed first.
        if let Some(le) = t.soft_err.take() {
            let lex = ParseError {
                message: le.message,
                line: le.line,
                at_eof: le.at_eof,
            };
            return Err(match result {
                Err(pe) if pe.line < lex.line && pe.line != 0 => {
                    ts::set_error_offset(parse_at.map(|s| s.0));
                    pe
                }
                _ => lex,
            });
        }
        if result.is_err() {
            ts::set_error_offset(parse_at.map(|s| s.0));
        }
        result?;
        let spans: Vec<(u32, u32)> = docs
            .iter()
            .filter_map(|&(s, e)| p.src.byte_range(s, e))
            .collect();
        p.ts.as_mut().expect("ts").docs = spans;
        return p.ts_finish(want_text);
    }
    result?;
    ts::note_js_docs(&p.src, docs);
    Ok(None)
}

#[allow(clippy::too_many_arguments)]
fn parse_script_impl(
    src: &str,
    strict: bool,
    allow_new_target: bool,
    allow_super: bool,
    private_names: &[String],
    lazy: bool,
    eager_outermost: bool,
    ts: bool,
    cjs: bool,
    jsx_options: Option<&JsxOptions>,
) -> Result<(Vec<Stmt>, Option<String>, bool), ParseError> {
    parse_script_shared(
        src,
        None,
        strict,
        allow_new_target,
        allow_super,
        private_names,
        lazy,
        eager_outermost,
        ts,
        cjs,
        jsx_options,
    )
}

/// The common enclosing scope of scripts, modules and editor parses.
fn program_parser(tokens: TokVec, src: SrcMap, module: bool) -> Parser {
    Parser {
        jsx: None,
        toks: Rc::new(tokens),
        bracket_tables: Default::default(),
        lex_scratch: LexScratch::default(),
        pos: 0,
        may_have_private: false,
        src,
        lazy: false,
        eager_outermost: false,
        private_scope: None,
        in_field_init: false,
        strict: module,
        stack_low: crate::stack::lowest(),
        depth: 0,
        chain: 0,
        in_generator: false,
        in_async: module,
        in_params: false,
        no_in: false,
        last_for_await: false,
        module,
        fn_depth: 0,
        nonarrow_fn_depth: 0,
        iter_depth: 0,
        switch_depth: 0,
        labels: Vec::new(),
        iter_labels: Vec::new(),
        decl_scopes: DeclScopes::program(),
        next_scope_is_fn_boundary: false,
        allow_new_target: false,
        top_level: false,
        super_prop_ok: false,
        super_call_ok: false,
        in_derived_class: false,
        in_case_clause: false,
        no_arguments_refs: false,
        proto_dups: Vec::new(),
        last_paren: false,
        single_stmt: false,
        in_static_block: false,
        check_skipped: true,
        checking: false,
        pending_private: Vec::new(),
        saw_super_call: false,
        ts: None,
    }
}

#[cfg(feature = "incremental")]
pub(crate) fn parse_for_editor(
    source: &str,
    module: bool,
    jsx_file: Option<&str>,
    inherited_strict: bool,
    goal: Option<crate::lexer::DeclarationGoal>,
    mut item: impl FnMut(&Stmt, std::ops::Range<usize>, bool, Option<&crate::lexer::DeclarationBounds>),
) -> Result<(), ParseError> {
    if source.len() > u32::MAX as usize {
        return Err(ParseError::unavailable("source exceeds the JavaScript byte offset limit"));
    }
    // A fragment inherits its module's JSX pragmas and import aliases.
    let jsx = jsx_file.map(|file| {
        let options = JsxOptions::default().with_pragmas(file)?;
        Ok::<_, ParseError>(Rc::new(jsx::JsxState::new(file, &options)))
    }).transpose()?;
    let (tokens, bounds) = crate::lexer::editor_tokens(source, !module, jsx.is_some(), goal)
        .map_err(|e| ParseError { message: e.message, line: e.line, at_eof: e.at_eof })?;
    // Eager validation, without registering script source, JSDoc, runtime
    // reflection, lazy bodies or template identities with a running engine.
    let mut p = program_parser(tokens, SrcMap::whole(source), module);
    p.src.editor = true;
    let local = jsx.as_ref().is_none_or(|state| state.local_declarations());
    p.may_have_private |= jsx.is_some();
    p.jsx = jsx;
    let strict = module || inherited_strict || p.has_use_strict_prologue();
    p.strict = strict;
    let mut body = p.parse_items(|stmt, p, first| {
        let start = p.toks[first].start;
        let end = p.prev_end();
        // `split_regex_as_division` can recover several statements from one
        // token. They share its offsets and have no independent lexer boundary.
        if (first != 0 && p.toks[first - 1].end > start) || p.cur_start() < end {
            return;
        }
        item(stmt, start as usize..end as usize, strict, local.then_some(&*bounds))
    })?;
    if let Some(jsx) = &p.jsx {
        jsx.imports(&mut body);
    }
    p.validate_program(&body, false, true)
}

/// [`parse_script_impl`] over a source already held as a [`Src`] (`shared`; `src` is then
/// ignored), so the parser records function text against it instead of copying the whole source.
#[allow(clippy::too_many_arguments)]
fn parse_script_shared(
    src: &str,
    shared: Option<Src>,
    strict: bool,
    allow_new_target: bool,
    allow_super: bool,
    private_names: &[String],
    lazy: bool,
    eager_outermost: bool,
    ts: bool,
    cjs: bool,
    jsx_options: Option<&JsxOptions>,
) -> Result<(Vec<Stmt>, Option<String>, bool), ParseError> {
    let _mem = crate::memstats::enter(crate::memstats::Cat::Parse);
    let _phase = crate::cpuprof::phase(crate::cpuprof::Phase::Parse);
    let whole;
    let pieces: &[&str] = match &shared {
        Some(s) => {
            whole = s.pieces(0, s.len()).expect("whole source");
            &whole
        }
        None => std::slice::from_ref(&src),
    };
    let src_len: usize = pieces.iter().map(|p| p.len()).sum();
    let Lexed {
        tokens,
        ts: ts_state,
        docs,
        skim_hints,
        body_ends,
    } = lex_source(pieces, true, ts, jsx_options.is_some(), lazy, eager_outermost)?;
    let private_scope = (!private_names.is_empty()).then(|| {
        Rc::new(PrivateScope {
            names: std::cell::OnceCell::from(private_names.to_vec()),
            parent: None,
        })
    });
    let mut p = Parser {
        jsx: jsx_options.map(|options| Rc::new(jsx::JsxState::new(src, options))),
        bracket_tables: BracketTable { body_ends, ..Default::default() }.into(),
        lex_scratch: LexScratch::with_hints(skim_hints),
        may_have_private: jsx_options.is_some() || (ts && has_hash(pieces)),
        lazy,
        eager_outermost,
        private_scope,
        strict,
        fn_depth: u32::from(cjs),
        nonarrow_fn_depth: u32::from(cjs),
        allow_new_target,
        super_prop_ok: allow_super,
        super_call_ok: allow_super,
        ts: ts_state,
        ..program_parser(tokens, shared.map_or_else(|| SrcMap::whole(src), SrcMap::whole_src), false)
    };
    let strict_prologue = p.has_use_strict_prologue();
    p.strict = p.strict || strict_prologue;
    let body = p.parse_stmts_until_eof();
    let (body, text) = match body {
        Ok(mut b) => {
            if let Some(jsx) = &p.jsx {
                jsx.requires(&mut b);
            }
            (b, finish_parse(&mut p, &docs, Ok(()), ts)?)
        }
        Err(e) => {
            finish_parse(&mut p, &docs, Err(e.clone()), ts)?;
            return Err(e);
        }
    };
    p.validate_program(&body, allow_super, false)?;
    // The caller running this script names its stack-trace frames after this source.
    crate::interpreter::stack_trace::note_parsed_source(p.src.src.clone(), None);
    drop(p);
    release_parse_scratch(src_len);
    Ok((body, text, strict_prologue))
}

/// A large parse leaves the token vector (≈7 bytes per source byte) freed but resident; hand the
/// pages back so a bundle load does not set the process's high-water mark.
#[cfg_attr(target_arch = "wasm32", allow(unused_variables))]
fn release_parse_scratch(src_len: usize) {
    const BIG_PARSE: usize = 256 * 1024;
    // wasm32 has no `fastalloc` (the page allocator is the module's linear memory).
    #[cfg(not(target_arch = "wasm32"))]
    if src_len >= BIG_PARSE {
        crate::fastalloc::trim_scratch();
    }
}

/// Parse a module (always strict; `import`/`export` are allowed only here). Modules permit top-level
/// `await`, so `await` is treated as a keyword at the module's top level.
pub fn parse_module(src: &str) -> Result<Vec<Stmt>, ParseError> {
    parse_module_impl(src, false, false, lazy_bodies(), None, false).map(|r| r.0)
}

/// Parse a TypeScript module with Node's strip-only semantics (see `parser/ts.rs`). The
/// erased TypeScript becomes whitespace in the functions' source text, so every position is
/// the file's.
pub fn parse_module_ts(src: &str) -> Result<Vec<Stmt>, ParseError> {
    parse_module_impl(src, true, false, lazy_bodies(), None, false).map(|r| r.0)
}

/// Parse JSX or TSX natively, with the same expression grammar and source coordinates as JS/TS.
pub fn parse_module_jsx(
    src: &str,
    ts: bool,
    options: &JsxOptions,
) -> Result<Vec<Stmt>, ParseError> {
    let options = options.with_pragmas(src)?;
    parse_module_impl(src, ts, false, false, Some(&options), false).map(|r| r.0)
}

/// Print lowered JSX from the native syntax tree, preserving other JS and erased TS positions.
pub fn transpile_jsx(src: &str, ts: bool, options: &JsxOptions) -> Result<String, ParseError> {
    let options = options.with_pragmas(src)?;
    parse_module_impl(src, ts, false, false, Some(&options), true).map(|r| r.1.unwrap_or_default())
}

/// A CommonJS module as the function `function (params…) { src }`, parsed with no synthesized
/// header: the body is the file itself, so every position (function text, stack frames, type
/// side table keys) is the file's. TypeScript when `ts`.
pub fn parse_cjs_function(src: &str, params: &[&str], ts: bool) -> Result<Function, ParseError> {
    parse_cjs_function_jsx(src, params, ts, None)
}

pub(crate) fn parse_cjs_function_jsx(
    src: &str,
    params: &[&str],
    ts: bool,
    jsx: Option<&JsxOptions>,
) -> Result<Function, ParseError> {
    let options = jsx.map(|options| options.with_pragmas(src)).transpose()?;
    let (body, _, strict) = parse_script_impl(
        src,
        false,
        false,
        false,
        &[],
        jsx.is_none() && lazy_bodies(),
        false,
        ts,
        true,
        options.as_ref(),
    )?;
    if let Some(dup) = params_body_lexical_clash(params, &body) {
        return Err(ParseError {
            message: format!("Identifier '{dup}' has already been declared"),
            line: 0,
            at_eof: false,
        });
    }
    let params: Vec<Param> = params
        .iter()
        .map(|p| Param {
            pattern: Pattern::Ident(p.to_string()),
            default: None,
            rest: false,
        })
        .collect();
    let source =
        crate::interpreter::stack_trace::take_parsed_source().map_or(FnSource::None, |(src, _)| {
            let end = src.len() as u32;
            FnSource::Range { src, start: 0, end }
        });
    Ok(Function {
        scan: std::cell::Cell::new(0),
        hoist: std::cell::RefCell::new(None),
        body_used: std::cell::Cell::new(false),
        calls: std::cell::Cell::new(0),
        code: std::cell::OnceCell::new(),
        fn_maps: std::cell::OnceCell::new(),
        lazy_error: std::cell::OnceCell::new(),
        name: None,
        params,
        body: std::cell::RefCell::new(Some(Rc::new(body))),
        lazy: std::cell::RefCell::new(None),
        is_arrow: false,
        is_strict: strict,
        expr_body: false,
        is_generator: false,
        is_async: false,
        is_method: false,
        fields: None,
        is_fn_expr: true,
        source,
    })
}

/// Node's `stripTypeScriptTypes`: the source with its TypeScript erased. Parsed as a module that
/// also allows a top-level `return` (as CommonJS code may have), else as a script. On failure,
/// the error and the byte offset of the unsupported syntax, when that is the cause.
pub fn strip_types(src: &str) -> Result<String, (ParseError, Option<(u32, u32)>)> {
    match parse_module_impl(src, true, true, true, None, false) {
        Ok((_, text)) => Ok(text.unwrap_or_default()),
        Err(e) => {
            let at = ts::error_span();
            match parse_script_impl(
                src,
                false,
                false,
                false,
                &[],
                true,
                false,
                true,
                false,
                None,
            ) {
                Ok((_, text, _)) => Ok(text.unwrap_or_default()),
                Err(_) => Err((e, at)),
            }
        }
    }
}

fn parse_module_impl(
    src: &str,
    ts: bool,
    allow_return: bool,
    lazy: bool,
    jsx_options: Option<&JsxOptions>,
    print_jsx: bool,
) -> Result<(Vec<Stmt>, Option<String>), ParseError> {
    let _mem = crate::memstats::enter(crate::memstats::Cat::Parse);
    let _phase = crate::cpuprof::phase(crate::cpuprof::Phase::Parse);
    let Lexed {
        tokens,
        ts: ts_state,
        docs,
        skim_hints,
        body_ends,
    } = lex_source(&[src], false, ts, jsx_options.is_some(), lazy, false)?;
    let mut p = Parser {
        jsx: jsx_options.map(|options| Rc::new(jsx::JsxState::new(src, options))),
        bracket_tables: BracketTable { body_ends, ..Default::default() }.into(),
        lex_scratch: LexScratch::with_hints(skim_hints),
        may_have_private: jsx_options.is_some() || (ts && has_hash(&[src])),
        lazy,
        fn_depth: u32::from(allow_return),
        ts: ts_state,
        ..program_parser(tokens, SrcMap::whole(src), true)
    };
    let body = p.parse_stmts_until_eof();
    let (body, mut text) = match body {
        Ok(mut b) => {
            if let Some(jsx) = &p.jsx {
                jsx.imports(&mut b);
            }
            (b, finish_parse(&mut p, &docs, Ok(()), ts)?)
        }
        Err(e) => {
            finish_parse(&mut p, &docs, Err(e.clone()), ts)?;
            return Err(e);
        }
    };
    // The TypeScript stripper does not link exported names.
    p.validate_program(&body, false, !(ts && allow_return))?;
    if print_jsx {
        text = Some(p.print_jsx(text.as_deref().unwrap_or(src))?);
    }
    // The caller running this module names its stack-trace frames after this source.
    crate::interpreter::stack_trace::note_parsed_source(p.src.src.clone(), None);
    drop(p);
    release_parse_scratch(src.len());
    Ok((body, text))
}

/// Module-level early errors: ExportedNames must be unique, top-level lexical+import bindings must be
/// unique (and disjoint from var names), and every `export { local }` must name a declared binding.
fn validate_module(body: &[Stmt]) -> Result<(), ParseError> {
    let mut exported: Vec<&str> = Vec::new(); // ExportedNames
    let mut lexical: Vec<&str> = Vec::new(); // let/const/class/function + imports
    let mut vars: Vec<&str> = Vec::new();
    let mut export_locals: Vec<&str> = Vec::new(); // `export { local }` (no source) must be bound

    for stmt in body {
        match stmt {
            Stmt::Import(decl) => {
                for spec in &decl.specs {
                    let name = match spec {
                        ImportSpec::Default(n)
                        | ImportSpec::Namespace(n)
                        | ImportSpec::DeferNamespace(n)
                        | ImportSpec::Source(n) => n,
                        ImportSpec::Named { local, .. } => local,
                    };
                    lexical.push(name);
                }
            }
            Stmt::ExportDefault(inner) => {
                exported.push("default");
                // `export default function f(){}` / `class C{}` also binds the name lexically.
                if matches!(&**inner, Stmt::FuncDecl(_) | Stmt::ClassDecl(_)) {
                    collect_top_decl(inner, &mut lexical, &mut vars);
                }
            }
            Stmt::ExportAll {
                exported: Some(n), ..
            } => exported.push(n),
            Stmt::ExportNamed { specs, source } => {
                for s in specs {
                    exported.push(&s.exported);
                    if source.is_none() {
                        export_locals.push(&s.local);
                    }
                }
            }
            Stmt::ExportDecl(inner) => {
                decl_bound_names(inner, &mut exported);
                collect_top_decl(inner, &mut lexical, &mut vars);
            }
            other => collect_top_decl(other, &mut lexical, &mut vars),
        }
    }

    if let Some(dup) = duplicate_name(&exported) {
        return Err(ParseError {
            at_eof: false,
            message: format!("duplicate export name '{dup}'"),
            line: 0,
        });
    }
    // Check in source order so the first reported error is independent of hash order.
    let mut declared = FastSet::default();
    declared.reserve(lexical.len());
    for name in lexical {
        if !declared.insert(name) {
            return Err(ParseError {
                at_eof: false,
                message: format!("Identifier '{name}' has already been declared"),
                line: 0,
            });
        }
    }
    for &v in &vars {
        if declared.contains(v) {
            return Err(ParseError {
                at_eof: false,
                message: format!("Identifier '{v}' has already been declared"),
                line: 0,
            });
        }
    }
    if !export_locals.is_empty() {
        declared.extend(vars);
    }
    for local in export_locals {
        if !declared.contains(local) {
            return Err(ParseError {
                at_eof: false,
                message: format!("export '{local}' is not declared in the module"),
                line: 0,
            });
        }
    }
    Ok(())
}

/// Report conflicts in declaration order. Generated functions can have
/// long lists on both sides, so avoid comparing every pair of names.
fn first_parameter_clash<'p, 'b>(
    params: impl ExactSizeIterator<Item = &'p str> + Clone,
    mut lexical: impl ExactSizeIterator<Item = &'b str>,
    include: impl Fn(&str) -> bool,
) -> Option<&'b str> {
    if params.len() == 0 || lexical.len() == 0 {
        return None;
    }
    if params.len() >= INDEX_NAMES_AT && lexical.len() >= INDEX_NAMES_AT {
        let names: FastSet<_> = params.collect();
        lexical.find(|name| names.contains(*name) && include(name))
    } else {
        lexical.find(|name| params.clone().any(|p| p == *name) && include(name))
    }
}

/// A function body's top-level lexically-declared name may not also be a formal parameter.
fn params_body_lexical_clash<'b>(params: &[&str], body: &'b [Stmt]) -> Option<&'b str> {
    if params.is_empty() {
        return None;
    }
    let mut lexical = Vec::new();
    for stmt in body {
        // Top-level function declarations are var-scoped in a function body, unlike in modules.
        if !matches!(stmt, Stmt::VarDecl { kind: DeclKind::Var, .. } | Stmt::FuncDecl(_)) {
            decl_bound_names(stmt, &mut lexical);
        }
    }
    first_parameter_clash(params.iter().copied(), lexical.into_iter(), |name| {
        !body.iter().any(|s| matches!(s, Stmt::FuncDecl(f) if f.name.as_deref() == Some(name)))
    })
}

/// Names bound by a top-level declaration statement (for ExportedNames of `export <decl>`).
fn decl_bound_names<'a>(stmt: &'a Stmt, out: &mut Vec<&'a str>) {
    match stmt {
        Stmt::VarDecl { decls, .. } => {
            for (pat, _) in decls {
                pattern_names(pat, out);
            }
        }
        Stmt::FuncDecl(f) => out.extend(f.name.as_deref()),
        Stmt::ClassDecl(c) => out.extend(c.name.as_deref()),
        _ => {}
    }
}

/// Partition a top-level declaration's bound names into lexical (let/const/class/function) vs var.
fn collect_top_decl<'a>(stmt: &'a Stmt, lexical: &mut Vec<&'a str>, vars: &mut Vec<&'a str>) {
    if matches!(stmt, Stmt::VarDecl { kind: DeclKind::Var, .. }) {
        decl_bound_names(stmt, vars);
    } else {
        decl_bound_names(stmt, lexical);
    }
}

/// Parse a body the parser skipped (see [`Parser::parse_function_body`]): re-lex the `{ ... }`
/// range, seed a parser from the context the body was written in, and run the body-dependent
/// early errors the eager path would have reported at load.
pub fn parse_lazy_body(lazy: &LazyBody, func: &Function) -> Result<Vec<Stmt>, ParseError> {
    let _mem = crate::memstats::enter(crate::memstats::Cat::Parse);
    let _phase = crate::cpuprof::phase(crate::cpuprof::Phase::LazyParse);
    let Some(cache) = &lazy.body_cache else {
        return parse_lazy_body_text(lazy, func);
    };
    if let Some(body) = cache.lookup(lazy, func.expr_body) {
        return Ok(body);
    }
    let _scope = crate::snapshot::BodyCacheScope::enter(Some(cache.clone()));
    let body = parse_lazy_body_text(lazy, func)?;
    cache.record(lazy, func.expr_body, &body);
    Ok(body)
}

fn parse_lazy_body_text(lazy: &LazyBody, func: &Function) -> Result<Vec<Stmt>, ParseError> {
    let (s, e) = (lazy.start as usize, lazy.end as usize);
    let pieces = lazy.src.pieces(s, e).ok_or_else(|| ParseError {
        message: "function body range lies outside its source".into(),
        line: lazy.line,
        at_eof: false,
    })?;
    let skim = e - s >= SKIM_MIN_BYTES;
    let opts = LexOpts {
        skim_min_depth: skim.then_some(0),
        record_hints: skim,
        ..LexOpts::default()
    };
    let mut scratch = crate::lexer::take_lazy_scratch();
    let lexed = tokenize_pieces_with(&pieces, lazy.html_comments, lazy.line, opts, &mut scratch)
        .map_err(|e| ParseError {
            message: e.message,
            line: e.line,
            at_eof: false,
        })?;
    let tokens = lexed.tokens;
    let ctx = lazy.ctx;
    let mut p = Parser {
        jsx: None,
        toks: Rc::new(tokens),
        bracket_tables: Default::default(),
        lex_scratch: scratch.with_new_hints(lexed.skim_hints),
        pos: 0,
        src: SrcMap::new(lazy.src.clone(), lazy.start, lazy.end),
        lazy: true,
        eager_outermost: false,
        may_have_private: false,
        private_scope: lazy.private_scope.clone(),
        in_field_init: ctx.in_field_init,
        strict: ctx.strict,
        stack_low: crate::stack::lowest(),
        depth: 0,
        chain: 0,
        in_generator: ctx.in_generator,
        in_async: ctx.in_async,
        in_params: false,
        no_in: false,
        last_for_await: false,
        module: ctx.module,
        fn_depth: 1,
        nonarrow_fn_depth: 0,
        iter_depth: 0,
        switch_depth: 0,
        labels: Vec::new(),
        iter_labels: Vec::new(),
        decl_scopes: DeclScopes::program(),
        next_scope_is_fn_boundary: true,
        allow_new_target: ctx.allow_new_target,
        top_level: false,
        super_prop_ok: ctx.super_prop_ok,
        super_call_ok: ctx.super_call_ok,
        in_derived_class: ctx.in_derived_class,
        in_case_clause: false,
        no_arguments_refs: ctx.no_arguments_refs,
        proto_dups: Vec::new(),
        last_paren: false,
        single_stmt: false,
        in_static_block: false,
        check_skipped: false,
        checking: false,
        pending_private: Vec::new(),
        saw_super_call: false,
        ts: None,
    };
    let body = if func.expr_body {
        vec![Stmt::Return(Some(p.parse_assign()?))]
    } else {
        p.expect_punct("{")?;
        p.parse_block_body()?
    };
    if !p.at_eof() {
        return p.err("unexpected token after function body");
    }
    if let Some(e) = p.proto_dups.pop() {
        return Err(e);
    }
    if let Some(dup) = params_body_lexical_clash(&param_names(&func.params, &mut [""; 4]), &body) {
        return p.err_semantic(format!("Identifier '{dup}' has already been declared"));
    }
    p.validate_private_names(&body, lazy.line)?;
    // A bundle's wrapper function body is the whole bundle, parsed here on first call.
    let toks = std::mem::replace(&mut p.toks, Rc::new(TokVec::default()));
    let mut scratch = std::mem::take(&mut p.lex_scratch);
    drop(p);
    if let Ok(toks) = Rc::try_unwrap(toks) {
        scratch.recycle(toks);
    }
    crate::lexer::give_lazy_scratch(scratch);
    release_parse_scratch(e - s);
    Ok(body)
}

/// Recursion-depth ceiling for the parser. Beyond this we bail with a SyntaxError rather than
/// overflow the native stack on pathologically nested input (test262 has deeply-nested fixtures).
pub(super) const MAX_PARSE_DEPTH: u32 = 1200;

/// Upper bound on the native stack a later AST pass spends per level of expression nesting (see
/// [`Parser::chain_link`]).
#[cfg(not(debug_assertions))]
pub(super) const CHAIN_LINK_BYTES: usize = 1024;
#[cfg(debug_assertions)]
pub(super) const CHAIN_LINK_BYTES: usize = 4 * 1024;

/// The source a parser records function text against: the whole file (shared by every function
/// and lazy body parsed from it, however deeply nested) plus where the lexed slice starts in it.
/// A lazily parsed body lexes only its own `{ ... }` slice, so its tokens' byte offsets count
/// from `base`.
#[derive(Clone)]
struct SrcMap {
    #[cfg(feature = "incremental")]
    editor: bool,
    src: Src,
    base: u32,
    /// End of the lexed slice in `src`.
    end: u32,
}

impl SrcMap {
    fn whole(src: &str) -> Self {
        Self::whole_src(Src::Flat(Rc::from(src)))
    }
    fn whole_src(src: Src) -> Self {
        let len = src.len() as u32;
        Self::new(src, 0, len)
    }
    fn new(src: Src, start: u32, end: u32) -> Self {
        SrcMap {
            #[cfg(feature = "incremental")]
            editor: false,
            src,
            base: start,
            end,
        }
    }
    fn site(&self, offset: u32, quasis: &[(Option<String>, String)]) -> u32 {
        #[cfg(feature = "incremental")]
        if self.editor {
            return offset;
        }
        template_site(&self.src, offset, quasis)
    }

    /// The byte range in `src` of a byte range in the lexed slice.
    fn byte_range(&self, start: u32, end: u32) -> Option<(u32, u32)> {
        if start > end || end > self.end - self.base {
            return None;
        }
        Some((self.base + start, self.base + end))
    }
}

/// Lookahead often asks about just one expression in a much larger token
/// list. Index only the balanced ranges requested, including nested pairs.
#[derive(Default)]
struct BracketTable {
    body_ends: crate::lexer::BodyEnds,
    /// Each opener's closer, zero if unvisited or u32::MAX if unclosed.
    /// A closer always has a positive token index.
    m: Vec<u32>,
    stack: Vec<(usize, bool)>,
    /// A brace met the wrong kind of bracket. The braces-only search
    /// preserves function-body boundaries on malformed input.
    mismatched: bool,
}

impl BracketTable {
    /// A short parameter list rarely justifies indexing every token.
    /// Bound the lookahead so deeply nested input still takes linear time.
    fn matching_paren(&mut self, toks: &TokVec, open: usize) -> Option<usize> {
        if !matches!(
            toks.get(open).map(|t| &t.kind),
            Some(Tok::Punct(Punct::LParen | Punct::LBracket | Punct::LBrace))
        ) {
            return scan_paren(toks, open, usize::MAX);
        }
        if self.m.is_empty() {
            if let Some(close) = scan_paren(toks, open, 24) {
                return Some(close);
            }
        }
        self.lookup(toks, open)
    }

    fn lookup(&mut self, toks: &TokVec, open: usize) -> Option<usize> {
        if self.m.is_empty() {
            self.m = vec![0; toks.len()];
        }
        let cached = self.m[open];
        if cached != 0 {
            return (cached != u32::MAX).then_some(cached as usize);
        }
        let mut i = open;
        while let Some(t) = toks.get(i) {
            match &t.kind {
                Tok::Punct(p @ (Punct::LParen | Punct::LBracket | Punct::LBrace)) => {
                    // A later query can enclose a range indexed earlier.
                    // Jump past it so each token is indexed at most once.
                    match self.m[i] {
                        0 => self.stack.push((i, *p == Punct::LBrace)),
                        u32::MAX => break,
                        close => i = close as usize,
                    }
                }
                Tok::Punct(p @ (Punct::RParen | Punct::RBracket | Punct::RBrace)) => {
                    let (at, brace) = self.stack.pop().expect("lookup starts at an opener");
                    self.mismatched |= brace != (*p == Punct::RBrace);
                    self.m[at] = i as u32;
                    if at == open {
                        return Some(i);
                    }
                }
                Tok::Eof => break,
                _ => {}
            }
            i += 1;
        }
        for (at, _) in self.stack.drain(..) {
            self.m[at] = u32::MAX;
        }
        None
    }
}

struct Parser {
    jsx: Option<Rc<jsx::JsxState>>,
    /// Shared with the template token a substitution's parser was made from (see `TplPart::Sub`).
    toks: Rc<TokVec>,
    /// Reset whenever the token list changes.
    bracket_tables: std::cell::RefCell<BracketTable>,
    /// Carried across the re-lexes of skimmed function bodies.
    lex_scratch: LexScratch,
    pos: usize,
    /// The source, for slicing function text by token offsets.
    src: SrcMap,
    /// Skip function bodies (see [`Parser::parse_function_body`]).
    lazy: bool,
    /// Parse a top-level function's body eagerly even so (see [`parse_dynamic_function`]).
    eager_outermost: bool,
    /// Mark private spellings as the grammar consumes them. Hashes in
    /// strings, regexes and comments need no walk over the completed AST.
    /// Keep a conservative initial value for JSX and TypeScript lowering.
    may_have_private: bool,
    /// The innermost class being parsed, handed to skipped bodies for their private-name check.
    private_scope: Option<Rc<PrivateScope>>,
    /// Inside a class field initializer (where `arguments` is an early error; survives arrows).
    in_field_init: bool,
    strict: bool,
    /// This parser is synchronous. A lazy body can run on a different stack,
    /// so only the parser itself keeps the lower bound, never the saved body.
    stack_low: usize,
    depth: u32,
    /// Open links of loop-built chains on the current path (see [`Parser::chain_link`]).
    chain: u32,
    /// Whether the body currently being parsed is a generator / async function — controls whether
    /// `yield` / `await` are keywords here.
    in_generator: bool,
    in_async: bool,
    /// Set while parsing a formal-parameter list: an `await` (async) or `yield` (generator)
    /// expression is not allowed in a parameter default, so this poisons those expressions.
    in_params: bool,
    /// Suppress `in` as a binary operator (the `[NoIn]` grammar productions in a `for` head, before
    /// `in`/`of` is reached). Reset inside any bracketed/parenthesized sub-expression.
    no_in: bool,
    /// Whether the innermost `for` head being parsed had `await` (see parse_for's of-form check).
    last_for_await: bool,
    /// Whether the top-level goal is a Module (so `import`/`export` declarations are allowed).
    module: bool,
    /// Context depths for early-error checks: `return` requires a function, `continue` an iteration,
    /// `break` an iteration or switch.
    fn_depth: u32,
    /// Like `fn_depth`, but arrows are transparent — `new.target` needs an enclosing non-arrow.
    nonarrow_fn_depth: u32,
    iter_depth: u32,
    switch_depth: u32,
    /// Active labels in scope (reset at function boundaries).
    labels: Vec<String>,
    /// The subset of `labels` whose labelled statement is an iteration statement (valid
    /// `continue` targets).
    iter_labels: Vec<String>,
    /// Per-scope declared names, for detecting lexical redeclaration.
    decl_scopes: DeclScopes,
    /// Set just before parsing a function body so the scope it pushes is marked a var boundary.
    next_scope_is_fn_boundary: bool,
    /// Seeds `new.target` validity at the top level of an `eval` whose caller is inside a function
    /// (direct eval in function code). `return`/`super()` stay gated separately, since they remain
    /// illegal in eval code even there.
    allow_new_target: bool,
    /// True while parsing a top-level `ModuleItem` / script statement — the only position where an
    /// `import`/`export` declaration is grammatically valid. Nested statement contexts clear it.
    top_level: bool,
    /// True where a `SuperProperty` (`super.x` / `super[e]`) is syntactically allowed: inside a
    /// method body, class field initializer, or class static block. An ordinary function clears it;
    /// an arrow inherits it. `super` outside any such context is a SyntaxError.
    super_prop_ok: bool,
    /// True where a `SuperCall` (`super(...)`) is syntactically allowed: the constructor body of a
    /// class with a heritage clause (an arrow inherits it; everything else resets it).
    super_call_ok: bool,
    /// True while parsing the members of a class that has an `extends` clause.
    in_derived_class: bool,
    /// True while parsing the statements directly inside a switch case/default clause.
    in_case_clause: bool,
    /// True while `arguments` may not be referenced (a class static block; unlike the `await`
    /// reservation this survives arrow bodies — `Contains` descends arrows).
    no_arguments_refs: bool,
    /// Deferred duplicate-`__proto__` errors from object literals. The Annex B early error does not
    /// apply when the literal turns out to be a destructuring assignment pattern, so `parse_assign`
    /// forgives entries recorded inside a reinterpreted pattern; leftovers surface at the end of the
    /// enclosing top-level statement.
    proto_dups: Vec<ParseError>,
    /// True when the expression just produced was a parenthesized primary (`(...)` with nothing
    /// consumed after it). Only used to let parens satisfy the `??` / `&&`,`||` no-mixing rule.
    last_paren: bool,
    /// Set for the immediately following `parse_stmt` when it parses a single-statement body
    /// (`if`/loop/`with`/label): there, `let` only commits to a declaration before `[`.
    single_stmt: bool,
    /// Inside a `static { … }` class block, where `await` is reserved entirely (neither an
    /// identifier nor an await expression). Cleared by nested function boundaries.
    in_static_block: bool,
    /// Check a body it skips for early errors before skipping it (see
    /// [`Parser::parse_function_body`]). Off in [`parse_lazy_body`], whose skipped bodies were
    /// checked with it when the enclosing source was parsed.
    check_skipped: bool,
    /// Parsing a body only for its early errors: the AST is dropped statement by statement, so
    /// the functions built here are never registered for cold-body release.
    checking: bool,
    /// Private names referenced in checked-then-skipped bodies that no class inside the body
    /// declares, with the class scope they must resolve in. Resolved once parsing finishes, when
    /// every enclosing class's names are known.
    pending_private: Vec<PendingPrivate>,
    /// A super-call walk can only find a call if we built a `super(...)`.
    /// Never reset this on backtracking: a false positive only costs a walk.
    saw_super_call: bool,
    /// TypeScript mode (see [`ts`]); `None` for JavaScript, which it costs nothing.
    ts: Option<Box<ts::TsState>>,
}

/// See [`Parser::pending_private`].
struct PendingPrivate {
    scope: Option<Rc<PrivateScope>>,
    names: Vec<String>,
    line: u32,
}

/// Template identities belong to a driver, including lazy parsing on its coroutine workers.
/// Thread-local counters would let worker site 1 alias driver site 1 in GetTemplateObject.
impl Parser {
    /// Wrap a parsed function node. Bodies with reload metadata register with the collector,
    /// which releases their AST once cold (see `Function::release_cold_body`). Explicit eager
    /// mode provides no reload metadata and keeps its parsed bodies.
    fn rc_fn(&mut self, mut f: Function) -> Rc<Function> {
        // Parsing grows this vector geometrically. Once shared, its parameter list is
        // immutable: avoid retaining three spare slots for every one-parameter export
        // in a large module graph.
        f.params.shrink_to_fit();
        let f = Rc::new(f);
        if !self.checking && f.lazy.borrow().is_some() {
            crate::value::register_lazy_function(&f);
        }
        f
    }
}

/// A parsed function body, or one skipped for [`parse_lazy_body`]. A checked body keeps only
/// its first parameter conflict, reported after the function's other parameter checks.
/// Immediately called and dynamic functions keep their first parse, but can reload it after GC.
enum Body {
    Eager(Vec<Stmt>),
    Reloadable(LazyBody, Vec<Stmt>),
    Lazy(LazyBody, Option<String>),
}

/// Whether a `function` binds a name in the current statement's scope.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FunctionSite {
    Expression,
    Declaration { single: bool },
    Labelled,
    DefaultExport,
}

impl Body {
    /// [`params_body_lexical_clash`] for a parsed (or checked) body; an unchecked lazy body runs
    /// it when parsed.
    fn params_lexical_clash(&self, params: &[&str]) -> Option<&str> {
        match self {
            Body::Eager(b) | Body::Reloadable(_, b) => params_body_lexical_clash(params, b),
            Body::Lazy(_, clash) => clash.as_deref(),
        }
    }
    fn cells(
        self,
    ) -> (
        std::cell::RefCell<Option<Rc<Vec<Stmt>>>>,
        std::cell::RefCell<Option<Box<LazyBody>>>,
    ) {
        match self {
            Body::Eager(b) => (
                std::cell::RefCell::new(Some(Rc::new(b))),
                std::cell::RefCell::new(None),
            ),
            Body::Reloadable(l, b) => (
                std::cell::RefCell::new(Some(Rc::new(b))),
                std::cell::RefCell::new(Some(Box::new(l))),
            ),
            Body::Lazy(l, _) => (
                std::cell::RefCell::new(None),
                std::cell::RefCell::new(Some(Box::new(l))),
            ),
        }
    }
}

const INDEX_NAMES_AT: usize = 16;

/// Preserve declaration order for diagnostics and parser checkpoints. Most scopes
/// need only a few comparisons. Build an index on demand for larger lookups.
#[derive(Default)]
struct DeclNames {
    ordered: Vec<Name>,
    index: Option<Box<FastSet<Name>>>,
}

impl DeclNames {
    fn len(&self) -> usize {
        self.ordered.len()
    }

    fn iter(&self) -> std::slice::Iter<'_, Name> {
        self.ordered.iter()
    }

    fn contains(&mut self, name: &Name) -> bool {
        if self.len() < INDEX_NAMES_AT {
            return self.ordered.contains(name);
        }
        let index = self.index.get_or_insert_with(|| Box::new(self.ordered.iter().cloned().collect()));
        index.contains(name)
    }

    fn push(&mut self, name: Name) {
        if let Some(index) = &mut self.index {
            index.insert(name.clone());
        }
        self.ordered.push(name);
    }

    fn truncate(&mut self, len: usize) {
        // A TypeScript checkpoint may roll back a duplicate var declaration.
        // Rebuild on the next lookup so earlier copies of the name survive.
        if len < self.len() {
            self.ordered.truncate(len);
            self.index = None;
        }
    }

    fn reset(&mut self) {
        // Keep short lists for the next sibling. A large scope should not
        // pin its storage (or a hash index) for the rest of the source.
        // A block's vars may already have been drained into its parent.
        self.index = None;
        if self.ordered.capacity() > INDEX_NAMES_AT {
            self.ordered = Vec::new();
        } else {
            self.ordered.clear();
        }
    }
}

#[derive(Default)]
struct DeclScope {
    lexical: DeclNames,
    var: DeclNames,
    /// Sloppy-mode plain function declarations in this block (Annex B): duplicates among
    /// themselves are fine, but they conflict with same-block lexicals and vars.
    fn_lexical: DeclNames,
    /// A `var` hoists up to (and conflicts with lexicals only up to) the nearest such boundary — the
    /// program/function top. Block / `for` / `switch` scopes are not boundaries.
    fn_boundary: bool,
}

impl DeclScope {
    fn parameter_clash<'p>(&self, params: impl ExactSizeIterator<Item = &'p str> + Clone) -> Option<&str> {
        first_parameter_clash(params, self.lexical.iter().map(Name::as_str), |_| true)
    }
}

/// Both passes use the same declaration stack. Only active scopes are
/// visible to redeclaration checks and TypeScript checkpoints. A syntax-only
/// pass can abandon any number of open scopes without hoisting their vars.
struct DeclScopes {
    frames: Vec<DeclScope>,
    depth: usize,
}

impl DeclScopes {
    fn program() -> Self {
        Self {
            frames: vec![DeclScope { fn_boundary: true, ..Default::default() }],
            depth: 1,
        }
    }

    fn active(&self) -> &[DeclScope] {
        &self.frames[..self.depth]
    }

    fn active_mut(&mut self) -> &mut [DeclScope] {
        &mut self.frames[..self.depth]
    }

    fn push(&mut self, fn_boundary: bool) {
        if self.depth == self.frames.len() {
            self.frames.push(DeclScope::default());
        }
        self.frames[self.depth].fn_boundary = fn_boundary;
        self.depth += 1;
    }

    fn truncate(&mut self, depth: usize) {
        while self.depth > depth {
            self.depth -= 1;
            let scope = &mut self.frames[self.depth];
            scope.lexical.reset();
            scope.var.reset();
            scope.fn_lexical.reset();
        }
    }

    /// VarDeclaredNames accumulate through blocks, up to a function boundary.
    fn pop(&mut self) -> Option<()> {
        let (scope, outer) = self.active_mut().split_last_mut()?;
        if !scope.fn_boundary && !scope.var.ordered.is_empty() {
            if let Some(parent) = outer.last_mut() {
                for name in scope.var.ordered.drain(..) {
                    parent.var.push(name);
                }
            }
        }
        self.truncate(self.depth - 1);
        Some(())
    }
}

/// Whether the directive prologue starting at token `from` contains a "use strict" directive.
/// The prologue is the leading run of string-literal expression statements (terminated by `;`
/// or ASI) — a later directive still makes the earlier prologue strings strict.
fn prologue_has_use_strict_in(toks: &TokVec, from: usize) -> bool {
    let mut i = from;
    loop {
        let Some(tok) = toks.get(i) else {
            return false;
        };
        let Tok::Str(str_val) = &tok.kind else {
            return false;
        };
        let next = toks.get(i + 1);
        let semi = matches!(next.map(|t| &t.kind), Some(Tok::Punct(Punct::Semi)));
        let asi = next.is_none_or(|t| {
            matches!(t.kind, Tok::Punct(Punct::RBrace) | Tok::Eof)
                || (t.nl_before() && !continues_expression(&t.kind))
        });
        if !semi && !asi {
            return false;
        }
        // The directive must be the exact code units `use strict` — a string that used
        // escapes or line continuations does not count.
        if &**str_val == "use strict" && !tok.escaped() {
            return true;
        }
        i += if semi { 2 } else { 1 };
    }
}

/// Whether a token after a complete expression continues it, so a line break before it does not
/// end the statement.
fn continues_expression(kind: &Tok) -> bool {
    match kind {
        Tok::Template(_) | Tok::Keyword(Keyword::In | Keyword::Instanceof) => true,
        Tok::Punct(p) => !matches!(
            p,
            Punct::LBrace
                | Punct::RBrace
                | Punct::Semi
                | Punct::Bang
                | Punct::Tilde
                | Punct::Inc
                | Punct::Dec
                | Punct::At
                | Punct::Colon
                | Punct::RParen
                | Punct::RBracket
        ),
        _ => false,
    }
}

/// Declare a function in the innermost scope; `false` on a redeclaration conflict. In a block a
/// strict, async or generator function is lexical; a sloppy plain one keeps Annex B var-like
/// semantics (duplicates among block functions are fine, but they conflict with same-block
/// lexicals and vars). At a function/program top level every function declaration is var-like.
fn scope_declare_fn(
    scopes: &mut DeclScopes,
    name: &Name,
    is_async: bool,
    is_generator: bool,
    strict: bool,
) -> bool {
    let in_block = !scopes.active().last().unwrap().fn_boundary;
    if in_block && (strict || is_async || is_generator) {
        scope_declare_lexical(scopes, name)
    } else if in_block {
        let s = scopes.active_mut().last_mut().unwrap();
        if s.lexical.contains(name) || s.var.contains(name) {
            return false;
        }
        s.fn_lexical.push(name.clone());
        true
    } else {
        scope_declare_var(scopes, name, false)
    }
}

fn scope_declare_binding(scopes: &mut DeclScopes, kind: DeclKind, name: &Name) -> bool {
    match kind {
        DeclKind::Var => scope_declare_var(scopes, name, true),
        _ => scope_declare_lexical(scopes, name),
    }
}

fn scope_declare_lexical(scopes: &mut DeclScopes, name: &Name) -> bool {
    let s = scopes.active_mut().last_mut().unwrap();
    if s.lexical.contains(name) || s.var.contains(name) || s.fn_lexical.contains(name) {
        return false;
    }
    s.lexical.push(name.clone());
    true
}

/// A var conflicts with lexicals in every scope it hoists through.
/// A function declaration only checks its own scope.
fn scope_declare_var(scopes: &mut DeclScopes, name: &Name, hoist_through: bool) -> bool {
    for scope in scopes.active_mut().iter_mut().rev() {
        if scope.lexical.contains(name) || scope.fn_lexical.contains(name) {
            return false;
        }
        if scope.fn_boundary || !hoist_through {
            break;
        }
    }
    scopes.active_mut().last_mut().unwrap().var.push(name.clone());
    true
}

impl Parser {
    #[inline(always)]
    fn stack_headroom(&self) -> Option<usize> {
        crate::stack::headroom_above(self.stack_low)
    }

    fn cur_start(&self) -> u32 {
        self.toks.get(self.pos).map(|t| t.start).unwrap_or(0)
    }
    /// The source position ([`NO_POS`] convention) of token `idx`: its byte offset in the file.
    fn tok_pos(&self, idx: usize) -> u32 {
        match self.toks.get(idx) {
            Some(t) => self
                .src
                .byte_range(t.start, t.start)
                .map_or(NO_POS, |(b, _)| b),
            None => NO_POS,
        }
    }
    /// The position of a call whose `(` is the current token: V8 reports an identifier-named
    /// callee (`f()`, `o.m()`, `super()`) at that name, anything else at the parenthesis.
    fn call_pos(&self) -> u32 {
        // TypeScript type arguments (`f<T>()`) are not there once erased.
        let at = if self.ts.is_some() {
            self.ts_skip_erased_back(self.pos)
        } else {
            self.pos
        };
        let named = at > 0
            && matches!(
                self.toks[at - 1].kind,
                Tok::Ident(_) | Tok::Keyword(Keyword::Super)
            );
        self.tok_pos(if named { at - 1 } else { self.pos })
    }
    fn prev_end(&self) -> u32 {
        if self.pos == 0 {
            0
        } else {
            self.toks[self.pos - 1].end
        }
    }
    /// The source text between two token offsets (a function's `toString` view), as a range into
    /// the shared source.
    fn src_slice(&self, start: u32, end: u32) -> FnSource {
        match self.src.byte_range(start, end) {
            Some((start, end)) => FnSource::Range {
                src: self.src.src.clone(),
                start,
                end,
            },
            None => FnSource::None,
        }
    }
    /// Whether the token before `idx` makes a function starting at `idx` look like an IIFE
    /// operand (`(function(){...})()`, `!function(){...}()`).
    fn call_prefix_before(&self, idx: usize) -> bool {
        idx > 0
            && matches!(
                self.toks[idx - 1].kind,
                Tok::Punct(Punct::LParen | Punct::Bang | Punct::Tilde | Punct::Plus | Punct::Minus) | Tok::Keyword(Keyword::Void)
            )
    }

    fn cur(&self) -> &Tok {
        &self.toks[self.pos].kind
    }
    fn toks_mut(&mut self) -> &mut TokVec {
        self.bracket_tables = Default::default();
        Rc::make_mut(&mut self.toks)
    }
    fn line(&self) -> u32 {
        self.toks[self.pos].line()
    }
    fn nl_before(&self) -> bool {
        self.toks[self.pos].nl_before()
    }
    /// Whether the current token contained a `\u` escape (so it can't be a contextual keyword).
    fn cur_escaped(&self) -> bool {
        self.toks[self.pos].escaped()
    }
    fn at_eof(&self) -> bool {
        matches!(self.cur(), Tok::Eof)
    }
    fn advance(&mut self) {
        self.toks.advance_token(&mut self.pos);
    }
    /// A parse error at the current token. `at_eof` (the "more input could fix this" signal a
    /// REPL keys on) is set when that token is Eof — right for expectation failures ("expected
    /// ')'", "unexpected token Eof"). Validation that runs AFTER consuming a construct must use
    /// [`err_semantic`](Parser::err_semantic) instead: it may sit at Eof coincidentally, and a
    /// spurious `at_eof` traps a REPL in its continuation prompt.
    fn err<T>(&self, msg: impl Into<String>) -> Result<T, ParseError> {
        if self.ts.is_some() {
            self.ts_note_error();
        }
        let message = msg.into();
        let message = if message.starts_with("expected ") || message.starts_with("unexpected token")
        {
            self.unexpected_message()
        } else {
            message
        };
        let t = &self.toks[self.pos];
        set_error_span(t.start, t.end);
        Err(ParseError {
            message,
            line: self.line(),
            at_eof: self.at_eof(),
        })
    }

    /// V8's wording for a token the grammar did not allow here.
    fn unexpected_message(&self) -> String {
        match self.cur() {
            Tok::Eof => "Unexpected end of input".to_string(),
            Tok::Num(_) | Tok::BigInt(_) => "Unexpected number".to_string(),
            Tok::Str(_) => "Unexpected string".to_string(),
            Tok::Template(_) => "Unexpected template string".to_string(),
            Tok::Jsx(_) => "Unexpected JSX element".to_string(),
            Tok::Ident(name) => format!("Unexpected identifier '{name}'"),
            Tok::Keyword(word) => format!("Unexpected token '{word}'"),
            Tok::Punct(p) => format!("Unexpected token '{p}'"),
            Tok::Regex(_) => "Unexpected regular expression".to_string(),
            Tok::Data(text) => format!("Unexpected token '{}'", &text[..1]),
            Tok::Skim => "Unexpected token '{'".to_string(),
        }
    }

    /// [`err`](Parser::err) for post-consumption semantic checks (duplicate bindings, `let` as
    /// a lexical name, ...): the input is complete — more of it can't fix the error.
    fn err_semantic<T>(&self, msg: impl Into<String>) -> Result<T, ParseError> {
        if self.ts.is_some() {
            self.ts_note_error();
        }
        let t = &self.toks[self.pos.saturating_sub(1)];
        set_error_span(t.start, t.end);
        Err(ParseError {
            message: msg.into(),
            line: self.line(),
            at_eof: false,
        })
    }

    #[inline(always)]
    fn is_punct(&self, p: &str) -> bool {
        matches!(self.cur(), Tok::Punct(x) if x.is(p))
    }
    #[inline(always)]
    fn is_kw(&self, k: &str) -> bool {
        // An escaped spelling (`d\u006f`) is never usable AS the keyword (only as e.g. a
        // property name, which matches `Tok::Keyword` directly).
        matches!(self.cur(), Tok::Keyword(x) if x.is(k)) && !self.cur_escaped()
    }
    /// True for a contextual keyword (`let`, `of`, `async`, ...) carried as an `Ident`.
    #[inline(always)]
    fn is_ident_word(&self, w: &str) -> bool {
        matches!(self.cur(), Tok::Ident(x) if x == w)
    }
    #[inline(always)]
    fn eat_punct(&mut self, p: &str) -> bool {
        if self.is_punct(p) {
            self.advance();
            true
        } else {
            false
        }
    }
    #[inline(always)]
    fn expect_punct(&mut self, p: &str) -> Result<(), ParseError> {
        if self.eat_punct(p) {
            Ok(())
        } else {
            self.expected_punct(p)
        }
    }
    #[cold]
    fn expected_punct(&self, p: &str) -> Result<(), ParseError> {
        self.err(format!("expected '{p}'"))
    }
    #[inline(always)]
    fn eat_kw(&mut self, k: &str) -> bool {
        if self.is_kw(k) {
            self.advance();
            true
        } else {
            false
        }
    }
    #[inline(always)]
    fn eat_ident_word(&mut self, w: &str) -> bool {
        if self.is_ident_word(w) {
            self.advance();
            true
        } else {
            false
        }
    }

    /// A property shorthand (`{ x }` / `{ x = d }`) binds/references `x`, so the name must be a valid
    /// identifier — not a reserved word (even one spelled with a `\u` escape, which lexes as a keyword).
    fn check_shorthand_ident(&self, name: &str) -> Result<(), ParseError> {
        if KEYWORDS.contains(&name) {
            return self.err(format!(
                "'{name}' is a reserved word and cannot be a shorthand property"
            ));
        }
        // eval/arguments are legal shorthand *references* even in strict mode — they are only
        // banned when the literal is reinterpreted as an assignment pattern (checked there).
        if self.strict && is_strict_reserved_word(name)
        {
            return self.err(format!(
                "'{name}' cannot be used as a shorthand property in strict mode"
            ));
        }
        if ((self.in_async || self.in_static_block || self.module) && name == "await")
            || (self.in_generator && name == "yield")
        {
            return self.err(format!(
                "'{name}' cannot be used as a shorthand property here"
            ));
        }
        Ok(())
    }

    fn push_decl_scope(&mut self) {
        let fn_boundary = std::mem::take(&mut self.next_scope_is_fn_boundary);
        self.decl_scopes.push(fn_boundary);
    }
    fn pop_decl_scope(&mut self) {
        self.decl_scopes.pop();
    }
    /// Record a lexical (`let`/`const`/`class`) binding; error on redeclaration in this scope.
    fn declare_lexical(&mut self, name: &str) -> Result<(), ParseError> {
        self.declare_binding(DeclKind::Let, name)
    }
    fn declare_binding(&mut self, kind: DeclKind, name: &str) -> Result<(), ParseError> {
        let name = Name::new(name);
        if scope_declare_binding(&mut self.decl_scopes, kind, &name) {
            Ok(())
        } else {
            self.err_semantic(format!("Identifier '{name}' has already been declared"))
        }
    }

    fn has_use_strict_prologue(&self) -> bool {
        self.prologue_has_use_strict(0)
    }

    /// Whether the directive prologue starting at token `from` contains a "use strict" directive.
    fn prologue_has_use_strict(&self, from: usize) -> bool {
        prologue_has_use_strict_in(&self.toks, from)
    }

    fn validate_program(&mut self, body: &[Stmt], allow_super: bool, link_module: bool) -> Result<(), ParseError> {
        self.resolve_pending_private()?;
        if self.module && link_module {
            validate_module(body)?;
        }
        self.validate_private_names(body, 0)?;
        // A super call is never valid in script/global code (only a derived constructor, or a direct
        // eval inside one, may contain it).
        if !self.module && !allow_super && self.saw_super_call {
            if let Some(message) = early_errors::top_level_super_call_error(body) {
                return Err(ParseError {
                    at_eof: false,
                    message: message.into(),
                    line: 0,
                });
            }
        }
        Ok(())
    }

    fn parse_stmts_until_eof(&mut self) -> Result<Vec<Stmt>, ParseError> {
        self.parse_items(|_, _, _| {})
    }

    fn parse_items(&mut self, mut item: impl FnMut(&Stmt, &Self, usize)) -> Result<Vec<Stmt>, ParseError> {
        let mut out = Vec::new();
        while !self.at_eof() {
            self.top_level = true;
            let first = self.pos;
            let stmt = self.parse_stmt()?;
            item(&stmt, self, first);
            out.push(stmt);
            // Any duplicate-__proto__ record not forgiven by a destructuring reinterpretation
            // inside this statement is a genuine object-literal early error.
            if let Some(e) = self.proto_dups.pop() {
                return Err(e);
            }
        }
        Ok(out)
    }

    // ----- statements -------------------------------------------------------------------------

    fn parse_stmt(&mut self) -> Result<Stmt, ParseError> {
        if self.stack_headroom().is_none() {
            return self.err("statement nesting too deep");
        }
        if self.ts.is_some() {
            return self.ts_parse_stmt();
        }
        self.parse_stmt_js()
    }

    fn parse_stmt_js(&mut self) -> Result<Stmt, ParseError> {
        if matches!(self.cur(), Tok::Keyword(_)) && self.cur_escaped() {
            return self.err("keywords must not contain escape sequences");
        }
        if self.in_static_block && self.is_kw("return") {
            return self.err("'return' is not allowed directly in a class static block");
        }
        // `import`/`export` declarations are valid only as top-level ModuleItems. Capture the flag
        // and clear it: any statement we recurse into (block, if/loop body, label, switch case) is a
        // nested context where an import/export declaration is a SyntaxError.
        let at_top = self.top_level;
        self.top_level = false;
        let in_case = std::mem::take(&mut self.in_case_clause);
        let single_stmt = std::mem::take(&mut self.single_stmt);
        match self.cur() {
            Tok::Punct(Punct::LBrace) => {
                self.advance();
                let body = self.parse_block_body()?;
                Ok(Stmt::Block(body))
            }
            Tok::Punct(Punct::Semi) => {
                self.advance();
                Ok(Stmt::Empty)
            }
            Tok::Keyword(Keyword::Var) => self.parse_var_decl(DeclKind::Var),
            Tok::Keyword(Keyword::Const) => self.parse_var_decl(DeclKind::Const),
            // In a single-statement (substatement) body only `let [` commits to a declaration —
            // ExpressionStatement's lookahead restriction is `let [` alone, so a bare `let` there
            // is an identifier reference (with ASI before a newline-separated binding name).
            Tok::Ident(w)
                if w == "let"
                    && !self.cur_escaped()
                    && self.starts_let_decl()
                    && (!single_stmt || matches!(self.peek_kind(1), Tok::Punct(Punct::LBracket))) =>
            {
                self.parse_var_decl(DeclKind::Let)
            }
            Tok::Ident(w) if w == "using" && self.starts_using_decl() => {
                self.check_using_context(at_top, in_case)?;
                self.parse_var_decl(DeclKind::Using)
            }
            Tok::Ident(w) if w == "await" && self.in_async && self.starts_await_using() => {
                self.check_using_context(at_top, in_case)?;
                self.parse_var_decl(DeclKind::AwaitUsing)
            }
            Tok::Keyword(Keyword::Function) => {
                let site = FunctionSite::Declaration { single: single_stmt };
                let f = self.parse_function(false, site, self.cur_start())?;
                Ok(Stmt::FuncDecl(self.rc_fn(f)))
            }
            // `async function f(){}` declaration (async is a contextual keyword).
            Tok::Ident(w)
                if w == "async"
                    && !self.cur_escaped()
                    && matches!(self.peek_kind(1), Tok::Keyword(Keyword::Function))
                    && !self
                        .toks
                        .get(self.pos + 1)
                        .map(|t| t.nl_before())
                        .unwrap_or(true) =>
            {
                let start = self.cur_start();
                self.advance();
                let site = FunctionSite::Declaration { single: single_stmt };
                let f = self.parse_function(true, site, start)?;
                Ok(Stmt::FuncDecl(self.rc_fn(f)))
            }
            Tok::Keyword(Keyword::Class) | Tok::Punct(Punct::At) => {
                let c = self.parse_class()?;
                let Some(n) = &c.name else {
                    return self.err("class declaration requires a name");
                };
                self.declare_lexical(n)?;
                Ok(Stmt::ClassDecl(Rc::new(c)))
            }
            Tok::Keyword(Keyword::If) => self.parse_if(),
            Tok::Keyword(Keyword::While) => self.parse_while(),
            Tok::Keyword(Keyword::With) => self.parse_with(),
            Tok::Keyword(Keyword::Do) => self.parse_do_while(),
            Tok::Keyword(Keyword::For) => self.parse_for(),
            Tok::Keyword(Keyword::Return) => {
                self.advance();
                if self.fn_depth == 0 {
                    return self.err("'return' outside of a function");
                }
                let arg = if self.can_end_stmt() {
                    None
                } else {
                    Some(self.parse_expr()?)
                };
                self.consume_semicolon()?;
                Ok(Stmt::Return(arg))
            }
            Tok::Keyword(Keyword::Break) => {
                self.advance();
                let label = self.parse_opt_label();
                match &label {
                    Some(l) if !self.labels.contains(l) => {
                        return self.err("undefined break label")
                    }
                    None if self.iter_depth == 0 && self.switch_depth == 0 => {
                        return self.err("illegal 'break' statement");
                    }
                    _ => {}
                }
                self.consume_semicolon()?;
                Ok(Stmt::Break(label))
            }
            Tok::Keyword(Keyword::Continue) => {
                self.advance();
                let label = self.parse_opt_label();
                match &label {
                    Some(l) if !self.labels.contains(l) => {
                        return self.err("undefined continue label")
                    }
                    // `continue label` must target a label on an iteration statement.
                    Some(l) if !self.iter_labels.contains(l) => {
                        return self.err("continue label does not target an iteration statement")
                    }
                    None if self.iter_depth == 0 => {
                        return self.err("illegal 'continue' statement")
                    }
                    _ => {}
                }
                self.consume_semicolon()?;
                Ok(Stmt::Continue(label))
            }
            Tok::Keyword(Keyword::Throw) => {
                self.advance();
                if self.nl_before() {
                    return self.err("illegal newline after throw");
                }
                let arg = self.parse_expr()?;
                self.consume_semicolon()?;
                Ok(Stmt::Throw(arg))
            }
            Tok::Keyword(Keyword::Try) => self.parse_try(),
            // `import …` declaration (but `import(` / `import.meta` are expressions).
            Tok::Keyword(Keyword::Import)
                if at_top
                    && self.module
                    && !matches!(self.peek_kind(1), Tok::Punct(Punct::LParen) | Tok::Punct(Punct::Dot)) =>
            {
                self.parse_import()
            }
            Tok::Keyword(Keyword::Export) if at_top && self.module => self.parse_export(),
            // An `export`/`import` declaration nested in a statement position is a SyntaxError.
            Tok::Keyword(Keyword::Export)
                if !matches!(self.peek_kind(1), Tok::Punct(Punct::LParen) | Tok::Punct(Punct::Dot)) =>
            {
                self.err("'export' declaration may only appear at the top level of a module")
            }
            Tok::Keyword(Keyword::Import)
                if self.module
                    && !matches!(self.peek_kind(1), Tok::Punct(Punct::LParen) | Tok::Punct(Punct::Dot)) =>
            {
                self.err("'import' declaration may only appear at the top level of a module")
            }
            Tok::Keyword(Keyword::Switch) => self.parse_switch(),
            Tok::Keyword(Keyword::Debugger) => {
                self.advance();
                self.consume_semicolon()?;
                Ok(Stmt::Debugger)
            }
            // Labeled statement: `ident :` with the ident not being a known expression start that
            // would otherwise consume the colon.
            Tok::Ident(_) if matches!(self.peek_kind(1), Tok::Punct(Punct::Colon)) => {
                // Collect the whole label chain, so an Annex B labelled FunctionDeclaration is
                // recognized through any number of labels.
                let mut chain: Vec<String> = Vec::new();
                loop {
                    let n = match self.cur() {
                        Tok::Ident(n) if matches!(self.peek_kind(1), Tok::Punct(Punct::Colon)) => n.clone(),
                        _ => break,
                    };
                    if let Err(e) = self.check_label_name(&n) {
                        for _ in 0..chain.len() {
                            self.labels.pop();
                        }
                        return Err(e);
                    }
                    if self.labels.iter().any(|l| n == *l) {
                        for _ in 0..chain.len() {
                            self.labels.pop();
                        }
                        return self.err_semantic(format!("label '{n}' has already been declared"));
                    }
                    self.advance();
                    self.advance();
                    self.labels.push(n.to_string());
                    chain.push(n.to_string());
                }
                // `continue label` may only target a label whose statement is (a label chain
                // over) an iteration statement.
                let iter_ahead = matches!(
                    self.cur(),
                    Tok::Keyword(Keyword::For) | Tok::Keyword(Keyword::While) | Tok::Keyword(Keyword::Do)
                );
                if iter_ahead {
                    for l in &chain {
                        self.iter_labels.push(l.clone());
                    }
                }
                // Annex B: LabelledItem may be a plain FunctionDeclaration in sloppy mode.
                let body = if !self.strict && self.is_kw("function") {
                    self.parse_function(false, FunctionSite::Labelled, self.cur_start())
                        .map(|f| Stmt::FuncDecl(self.rc_fn(f)))
                } else {
                    self.parse_substatement(true)
                };
                for _ in 0..chain.len() {
                    self.labels.pop();
                    if iter_ahead {
                        self.iter_labels.pop();
                    }
                }
                let mut stmt = body?;
                for label in chain.into_iter().rev() {
                    stmt = Stmt::Labeled {
                        label,
                        body: Box::new(stmt),
                    };
                }
                Ok(stmt)
            }
            _ => {
                let e = self.parse_expr()?;
                self.consume_semicolon()?;
                Ok(Stmt::Expr(e))
            }
        }
    }

    fn peek_kind(&self, ahead: usize) -> &Tok {
        &self.toks.ahead(self.pos, ahead).kind
    }

    /// After `let`, decide whether this is a `let` declaration (vs `let` used as an identifier).
    fn starts_let_decl(&self) -> bool {
        matches!(
            self.peek_kind(1),
            Tok::Ident(_) | Tok::Punct(Punct::LBracket) | Tok::Punct(Punct::LBrace)
        )
    }
    /// Whether token `pos + ahead` is preceded by a line terminator.
    fn nl_at(&self, ahead: usize) -> bool {
        self.toks
            .get(self.pos + ahead)
            .map(|t| t.nl_before())
            .unwrap_or(false)
    }
    /// `using x` is a declaration when an identifier follows on the same line (no `[no LT]` break);
    /// otherwise `using` is just an identifier reference.
    fn starts_using_decl(&self) -> bool {
        matches!(self.peek_kind(1), Tok::Ident(_)) && !self.nl_at(1)
    }
    /// `await using x` (async context only): `using` then a binding identifier, all on one line.
    fn starts_await_using(&self) -> bool {
        matches!(self.peek_kind(1), Tok::Ident(w) if w == "using")
            && matches!(self.peek_kind(2), Tok::Ident(_))
            && !self.nl_at(1)
            && !self.nl_at(2)
    }

    fn parse_block_body(&mut self) -> Result<Vec<Stmt>, ParseError> {
        self.push_decl_scope();
        let mut out = Vec::new();
        let r = (|| {
            while !self.is_punct("}") && !self.at_eof() {
                push_node(&mut out, self.parse_stmt()?, self.is_punct("}"));
            }
            self.expect_punct("}")
        })();
        self.pop_decl_scope();
        r?;
        Ok(out)
    }

    /// A `using`/`await using` declaration is illegal at the top level of a script (or eval) and
    /// directly inside a switch case/default statement list.
    fn check_using_context(&mut self, at_top: bool, in_case: bool) -> Result<(), ParseError> {
        if at_top && !self.module && self.fn_depth == 0 {
            return self.err("'using' declaration is not allowed at the top level of a script");
        }
        if in_case {
            return self.err("'using' declaration is not allowed directly in a case clause");
        }
        Ok(())
    }

    fn parse_var_decl(&mut self, kind: DeclKind) -> Result<Stmt, ParseError> {
        self.advance(); // var/let/const/using keyword (or `let`/`using`/`await` ident)
        if kind == DeclKind::AwaitUsing {
            self.advance(); // the `using` after `await`
        }
        let first = self.pos;
        let decls = self.parse_var_declarators()?;
        // A `const` declaration must have an initializer for each binding.
        if kind == DeclKind::Const && decls.iter().any(|(_, init)| init.is_none()) {
            return self.err("missing initializer in const declaration");
        }
        if decls
            .iter()
            .any(|(pat, init)| init.is_none() && !matches!(pat, Pattern::Ident(_)))
        {
            return self.err("missing initializer in destructuring declaration");
        }
        // `using`/`await using` bindings must be plain identifiers, each with an initializer.
        if matches!(kind, DeclKind::Using | DeclKind::AwaitUsing) {
            for (pat, init) in &decls {
                if !matches!(pat, Pattern::Ident(_)) {
                    return self.err("using declaration requires identifier bindings");
                }
                if init.is_none() {
                    return self.err("missing initializer in using declaration");
                }
            }
        }
        self.declare_patterns(kind, first, decls.iter().map(|(pat, _)| pat))?;
        self.consume_semicolon()?;
        Ok(Stmt::VarDecl { kind, decls })
    }

    /// Keep a plain declaration's interned name in both statements and loop
    /// heads. Collect every name in a list or pattern before reporting any
    /// redeclaration, so an illegal lexical `let` keeps diagnostic priority.
    fn declare_patterns<'a>(
        &mut self,
        kind: DeclKind,
        first: usize,
        mut patterns: impl ExactSizeIterator<Item = &'a Pattern>,
    ) -> Result<(), ParseError> {
        let Some(head) = patterns.next() else { return Ok(()) };
        if let (Pattern::Ident(_), 0, Tok::Ident(name)) = (head, patterns.len(), &self.toks[first].kind) {
            if kind != DeclKind::Var && name == "let" {
                return self.err_semantic("'let' is disallowed as a lexically bound name");
            }
            if !scope_declare_binding(&mut self.decl_scopes, kind, name) {
                return self.err_semantic(format!("Identifier '{name}' has already been declared"));
            }
        } else {
            let mut names = Vec::new();
            pattern_names(head, &mut names);
            for pat in patterns {
                pattern_names(pat, &mut names);
            }
            if kind != DeclKind::Var && names.contains(&"let") {
                return self.err_semantic("'let' is disallowed as a lexically bound name");
            }
            for n in names {
                self.declare_binding(kind, n)?;
            }
        }
        Ok(())
    }

    fn parse_var_declarators(&mut self) -> Result<Vec<(Pattern, Option<Expr>)>, ParseError> {
        let mut decls = Vec::new();
        loop {
            let pat_idx = self.pos;
            let pat = self.parse_binding_pattern()?;
            if self.ts.is_some() {
                self.ts_binding_suffix(pat_idx)?;
            }
            let init = if self.eat_punct("=") {
                Some(self.parse_assign()?)
            } else {
                None
            };
            let more = self.eat_punct(",");
            push_node(&mut decls, (pat, init), !more);
            if !more {
                break;
            }
        }
        Ok(decls)
    }

    fn parse_binding_ident(&mut self) -> Result<Pattern, ParseError> {
        Ok(Pattern::Ident(self.parse_binding_ident_name()?))
    }

    fn parse_binding_ident_name(&mut self) -> Result<String, ParseError> {
        match self.cur() {
            Tok::Ident(name) => {
                // A private name is never a binding identifier (`var #a` / `function f(#a)`).
                if name.starts_with('#') {
                    return self.err("private names cannot be used as binding identifiers");
                }
                // In strict mode `eval`/`arguments` and the strict-reserved words can't be bound.
                if self.strict && is_strict_reserved_binding(name) {
                    return self.err(format!(
                        "'{name}' cannot be used as a binding in strict mode"
                    ));
                }
                // `await`/`yield` are reserved as bindings inside async/generator bodies (and
                // `await` inside a class static block).
                if ((self.in_async || self.in_static_block || self.module) && name == "await")
                    || (self.in_generator && name == "yield")
                {
                    return self.err(format!("'{name}' cannot be used as a binding here"));
                }
                let name = name.as_str().to_owned();
                self.advance();
                Ok(name)
            }
            _ => self.err("expected binding identifier"),
        }
    }

    /// A binding target: a plain identifier, or an array/object destructuring pattern.
    fn parse_binding_pattern(&mut self) -> Result<Pattern, ParseError> {
        match self.cur() {
            Tok::Punct(Punct::LBracket) => self.nested(Self::parse_array_pattern),
            Tok::Punct(Punct::LBrace) => self.nested(Self::parse_object_pattern),
            _ => self.parse_binding_ident(),
        }
    }

    fn parse_array_pattern(&mut self) -> Result<Pattern, ParseError> {
        self.expect_punct("[")?;
        let mut elems = Vec::new();
        while !self.is_punct("]") {
            if self.is_punct(",") {
                self.advance();
                elems.push(ArrayPatElem::Hole);
                continue;
            }
            if self.eat_punct("...") {
                let pat = self.parse_binding_pattern()?;
                elems.push(ArrayPatElem::Rest(pat));
                break;
            }
            let pattern = self.parse_binding_pattern()?;
            let default = if self.eat_punct("=") {
                Some(self.parse_assign()?)
            } else {
                None
            };
            elems.push(ArrayPatElem::Elem { pattern, default });
            if !self.eat_punct(",") {
                break;
            }
        }
        self.expect_punct("]")?;
        Ok(Pattern::Array(elems))
    }

    fn parse_object_pattern(&mut self) -> Result<Pattern, ParseError> {
        self.expect_punct("{")?;
        let mut props = Vec::new();
        let mut rest = None;
        while !self.is_punct("}") {
            if self.eat_punct("...") {
                rest = Some(Box::new(Pattern::Ident(self.parse_binding_ident_name()?)));
                break;
            }
            let key = self.parse_prop_key()?;
            self.reject_private_key(&key)?;
            let (value, default) = if self.eat_punct(":") {
                let v = self.parse_binding_pattern()?;
                let d = if self.eat_punct("=") {
                    Some(self.parse_assign()?)
                } else {
                    None
                };
                (v, d)
            } else {
                // Shorthand `{ a }` or `{ a = default }` — key must be a plain identifier.
                let name = match &key {
                    PropKey::Ident(n) => n.clone(),
                    _ => return self.err("invalid shorthand destructuring target"),
                };
                self.check_shorthand_ident(&name)?;
                if self.strict && is_strict_reserved_binding(&name) {
                    return self.err(format!(
                        "'{name}' cannot be used as a binding in strict mode"
                    ));
                }
                let d = if self.eat_punct("=") {
                    Some(self.parse_assign()?)
                } else {
                    None
                };
                (Pattern::Ident(name), d)
            };
            props.push(ObjPatProp {
                key,
                value,
                default,
            });
            if !self.eat_punct(",") {
                break;
            }
        }
        self.expect_punct("}")?;
        Ok(Pattern::Object(ObjectPat { props, rest }))
    }

    fn parse_if(&mut self) -> Result<Stmt, ParseError> {
        self.advance();
        self.expect_punct("(")?;
        let test = self.parse_expr()?;
        self.expect_punct(")")?;
        let cons = Box::new(self.parse_substatement(true)?);
        let alt = if self.eat_kw("else") {
            Some(Box::new(self.parse_substatement(true)?))
        } else {
            None
        };
        Ok(Stmt::If { test, cons, alt })
    }

    /// Parse a statement that is the body of `if`/loop/`with`/label — a lexical (`let`/`const`) or
    /// `class` declaration is not allowed there. A plain `FunctionDeclaration` is allowed only in the
    /// `if`/`else`/label positions in sloppy mode (Annex B); async/generator functions never are.
    fn parse_substatement(&mut self, annexb_fn: bool) -> Result<Stmt, ParseError> {
        self.single_stmt = true;
        let s = self.parse_stmt()?;
        // A label chain is transparent for these checks, and the Annex B allowance only covers a
        // *direct* FunctionDeclaration: `if (0) l: function f(){}` is illegal even in sloppy mode.
        let mut labelled = false;
        let mut inner = &s;
        while let Stmt::Labeled { body, .. } = inner {
            labelled = true;
            inner = body;
        }
        match inner {
            Stmt::VarDecl {
                kind: DeclKind::Let | DeclKind::Const | DeclKind::Using | DeclKind::AwaitUsing,
                ..
            }
            | Stmt::ClassDecl(_) => {
                return self.err("lexical declaration cannot appear in a single-statement context");
            }
            Stmt::FuncDecl(f)
                if labelled || f.is_async || f.is_generator || !annexb_fn || self.strict =>
            {
                return self
                    .err("function declaration cannot appear in a single-statement context");
            }
            _ => {}
        }
        Ok(s)
    }

    /// Parse a loop body inside an iteration context (so `break`/`continue` are legal).
    fn parse_loop_body(&mut self) -> Result<Stmt, ParseError> {
        self.iter_depth += 1;
        let r = self.parse_substatement(false);
        self.iter_depth -= 1;
        r
    }

    fn parse_while(&mut self) -> Result<Stmt, ParseError> {
        self.advance();
        self.expect_punct("(")?;
        let test = self.parse_expr()?;
        self.expect_punct(")")?;
        let body = Box::new(self.parse_loop_body()?);
        Ok(Stmt::While { test, body })
    }

    fn parse_with(&mut self) -> Result<Stmt, ParseError> {
        self.advance();
        if self.strict {
            return self.err("'with' statements are not allowed in strict mode");
        }
        self.expect_punct("(")?;
        let obj = self.parse_expr()?;
        self.expect_punct(")")?;
        let body = Box::new(self.parse_substatement(false)?);
        Ok(Stmt::With { obj, body })
    }

    fn parse_do_while(&mut self) -> Result<Stmt, ParseError> {
        self.advance();
        let body = Box::new(self.parse_loop_body()?);
        if !self.eat_kw("while") {
            return self.err("expected 'while' after do-body");
        }
        self.expect_punct("(")?;
        let test = self.parse_expr()?;
        self.expect_punct(")")?;
        self.eat_punct(";");
        Ok(Stmt::DoWhile { body, test })
    }

    fn parse_for(&mut self) -> Result<Stmt, ParseError> {
        // A `for (let … )` head shares one lexical scope with the body.
        self.push_decl_scope();
        // A nested `for` in the body overwrites `last_for_await`; each loop restores the
        // enclosing loop's flag once it has checked its own.
        let enclosing_await = self.last_for_await;
        let r = self.parse_for_inner();
        self.pop_decl_scope();
        // `for await` only exists in the for-of form: a C-style or for-in head is a SyntaxError.
        if let Ok(stmt) = &r {
            fn body_is_await_of(stmt: &Stmt) -> bool {
                match stmt {
                    Stmt::ForInOf { of, .. } => *of,
                    // The Annex B lone-initializer for-in desugars into a block.
                    Stmt::Block(items) => items.iter().all(body_is_await_of),
                    _ => false,
                }
            }
            if self.last_for_await && !body_is_await_of(stmt) {
                return self.err("'for await' is only valid with a for-of head");
            }
        }
        self.last_for_await = enclosing_await;
        r
    }

    fn parse_for_inner(&mut self) -> Result<Stmt, ParseError> {
        self.advance();
        let is_await = self.eat_ident_word("await");
        self.last_for_await = is_await;
        if is_await && !self.in_async {
            return self.err("'for await' is only valid in an async context");
        }
        self.expect_punct("(")?;

        // Determine the head form. Parse an optional declaration kind or init expression, then look
        // for `in`/`of`.
        let decl_kind = if self.is_kw("var") {
            self.advance();
            Some(DeclKind::Var)
        } else if self.is_kw("const") {
            self.advance();
            Some(DeclKind::Const)
        } else if self.is_ident_word("let") && !self.cur_escaped() && self.starts_let_decl() {
            self.advance();
            Some(DeclKind::Let)
        } else if self.is_ident_word("using")
            && self.starts_using_decl()
            && (!matches!(self.peek_kind(1), Tok::Ident(w) if w == "of")
                || matches!(self.peek_kind(2), Tok::Punct(Punct::Assign)))
        {
            // `for (using of = ...)` declares a resource named `of`; any other `for (using of`
            // keeps `using` as a plain for-of left side.
            self.advance();
            Some(DeclKind::Using)
        } else if self.is_ident_word("await") && self.in_async && self.starts_await_using() {
            self.advance(); // await
            self.advance(); // using
            Some(DeclKind::AwaitUsing)
        } else {
            None
        };

        if let Some(kind) = decl_kind {
            let is_using = matches!(kind, DeclKind::Using | DeclKind::AwaitUsing);
            let first_idx = self.pos;
            let first = self.parse_binding_pattern()?;
            if self.ts.is_some() {
                self.ts_binding_suffix(first_idx)?;
            }
            if self.is_kw("in") || (self.is_ident_word("of") && !self.cur_escaped()) {
                let of = self.is_ident_word("of") && !self.cur_escaped();
                // `using`/`await using` are only valid in a for-of head, never for-in.
                if is_using && !of {
                    return self.err("'using' declaration is not allowed in a for-in head");
                }
                self.advance();
                // A let/const/using for-in/of head binds into the shared loop scope: its bound names
                // must be unique and must not clash with a `var` in the body.
                self.declare_patterns(kind, first_idx, std::iter::once(&first))?;
                let right = if of {
                    self.parse_assign()?
                } else {
                    // A for-in head's right side is a full Expression (comma allowed).
                    self.parse_expr_allow_in()?
                };
                self.expect_punct(")")?;
                let body = Box::new(self.parse_loop_body()?);
                return Ok(Stmt::ForInOf {
                    decl: Some(kind),
                    left: first,
                    right: Box::new(right),
                    of,
                    is_await,
                    body,
                });
            }
            // Plain C-style for with a declaration init (possibly multiple declarators). The
            // initializer is parsed [NoIn] so a for-in head's `in` stays visible.
            let init_expr = if self.eat_punct("=") {
                let saved = std::mem::replace(&mut self.no_in, true);
                let e = self.parse_assign();
                self.no_in = saved;
                Some(e?)
            } else {
                None
            };
            let mut decls = vec![(first, init_expr)];
            // Annex B: `for (var a = 0 in expr)` — a lone var declarator may carry an initializer
            // in a sloppy for-in head; it runs before the loop.
            if !self.strict
                && kind == DeclKind::Var
                && decls.len() == 1
                && decls[0].1.is_some()
                && matches!(decls[0].0, Pattern::Ident(_))
                && self.is_kw("in")
            {
                self.advance();
                let right = self.parse_expr_allow_in()?;
                self.expect_punct(")")?;
                let body = Box::new(self.parse_loop_body()?);
                let (pat, init) = decls.pop().unwrap();
                return Ok(Stmt::Block(vec![
                    Stmt::VarDecl {
                        kind: DeclKind::Var,
                        decls: vec![(pat.clone(), init)],
                    },
                    Stmt::ForInOf {
                        decl: Some(DeclKind::Var),
                        left: pat,
                        right: Box::new(right),
                        of: false,
                        is_await,
                        body,
                    },
                ]));
            }
            while self.eat_punct(",") {
                let pat_idx = self.pos;
                let pat = self.parse_binding_pattern()?;
                if self.ts.is_some() {
                    self.ts_binding_suffix(pat_idx)?;
                }
                let init = if self.eat_punct("=") {
                    // Every for-head initializer is [NoIn] — `for (var x, y = 3 in {};;)` is a
                    // SyntaxError (the exposed `in` fails the ';' expectation below).
                    let saved = std::mem::replace(&mut self.no_in, true);
                    let e = self.parse_assign();
                    self.no_in = saved;
                    Some(e?)
                } else {
                    None
                };
                decls.push((pat, init));
            }
            self.expect_punct(";")?;
            // A C-style head's `const` declarator always needs an initializer; a `let`/`var`
            // destructuring declarator does too.
            for (pat, init) in &decls {
                if init.is_none() && (kind == DeclKind::Const || !matches!(pat, Pattern::Ident(_)))
                {
                    return self.err("missing initializer in for-loop declaration");
                }
            }
            // The head's bound names live in the for statement's own scope: a lexical head name
            // redeclared by a `var` in the body is a SyntaxError.
            self.declare_patterns(kind, first_idx, decls.iter().map(|(pat, _)| pat))?;
            return self.finish_c_for(Some(Box::new(ForInit::VarDecl { kind, decls })));
        }

        // No declaration: either empty init or an expression init.
        if self.eat_punct(";") {
            return self.finish_c_for(None);
        }
        let proto_mark = self.proto_dups.len();
        // A head starting with the unescaped, unparenthesized token `async` can't be a plain
        // for-of LHS (ambiguity with an async arrow head); note it before parsing.
        let bare_async_head =
            matches!(self.cur(), Tok::Ident(w) if *w == "async") && !self.cur_escaped();
        let let_head = matches!(self.cur(), Tok::Ident(w) if *w == "let") && !self.cur_escaped();
        let init_expr = self.parse_expr_no_in()?;
        if self.is_kw("in") || (self.is_ident_word("of") && !self.cur_escaped()) {
            let of = self.is_ident_word("of") && !self.cur_escaped();
            if of && let_head {
                return self.err("the left side of a for-of loop may not start with 'let'");
            }
            self.advance();
            let right = if of {
                self.parse_assign()?
            } else {
                self.parse_expr_allow_in()?
            };
            self.expect_punct(")")?;
            let body = Box::new(self.parse_loop_body()?);
            // `for (async of ...)` is ambiguous with an async arrow head: a bare, unescaped
            // `async` LHS in a plain for-of is a SyntaxError (parenthesize or escape it;
            // for-await has no ambiguity).
            if of
                && !is_await
                && bare_async_head
                && matches!(&init_expr, Expr::Ident(n) if n.as_ref() == "async")
            {
                return Err(ParseError {
                    at_eof: false,
                    message: "'async' as a for-of left side must be parenthesized".into(),
                    line: self.line(),
                });
            }
            let left = match &init_expr {
                // A destructuring assignment head keeps its expression form: the full
                // AssignmentPattern semantics (iterator close, member and member-rest targets)
                // live in the runtime's assign_to_target.
                e @ (Expr::Array(_) | Expr::Object(_)) => {
                    if !valid_assignment_pattern(e) {
                        return Err(ParseError {
                            at_eof: false,
                            message: "invalid for-in/of target".into(),
                            line: self.line(),
                        });
                    }
                    // Reinterpreted as a pattern: forgive deferred literal-only errors
                    // (duplicate __proto__, CoverInitializedName).
                    self.proto_dups.truncate(proto_mark);
                    Pattern::Member(Box::new(init_expr.clone()))
                }
                _ => match expr_to_pattern(&init_expr) {
                    Some(p) => p,
                    // Annex B: a sloppy CallExpression head parses; assignment throws at runtime.
                    None if !self.strict && matches!(init_expr, Expr::Call { .. }) => {
                        Pattern::Member(Box::new(init_expr.clone()))
                    }
                    None => {
                        return Err(ParseError {
                            at_eof: false,
                            message: "invalid for-in/of target".into(),
                            line: self.line(),
                        })
                    }
                },
            };
            if self.strict && pattern_strict_banned(&init_expr) {
                return self.err("cannot assign to 'eval' or 'arguments' in strict mode");
            }
            return Ok(Stmt::ForInOf {
                decl: None,
                left,
                right: Box::new(right),
                of,
                is_await,
                body,
            });
        }
        self.expect_punct(";")?;
        self.finish_c_for(Some(Box::new(ForInit::Expr(init_expr))))
    }

    fn finish_c_for(&mut self, init: Option<Box<ForInit>>) -> Result<Stmt, ParseError> {
        let test = if self.is_punct(";") {
            None
        } else {
            Some(self.parse_expr()?)
        };
        self.expect_punct(";")?;
        let update = if self.is_punct(")") {
            None
        } else {
            Some(self.parse_expr()?)
        };
        self.expect_punct(")")?;
        let body = Box::new(self.parse_loop_body()?);
        Ok(Stmt::For {
            init,
            test: test.map(Box::new),
            update: update.map(Box::new),
            body,
        })
    }

    /// A ModuleExportName: an identifier/keyword, or a string literal (`export { x as "y" }`).
    fn parse_module_export_name(&mut self) -> Result<String, ParseError> {
        match self.cur().clone() {
            Tok::Str(s) => {
                // A StringLiteral ModuleExportName must be well-formed Unicode (no lone surrogates).
                if self.toks[self.pos].lone_surrogate() {
                    return self.err("module export name must be well-formed Unicode");
                }
                self.advance();
                Ok(s.to_string())
            }
            _ => self.parse_property_name_ident(),
        }
    }
    fn expect_keyword_word(&mut self, w: &str) -> Result<(), ParseError> {
        if self.is_ident_word(w) {
            // A contextual keyword in a syntactic position cannot use `\u` escapes.
            if self.cur_escaped() {
                return self.err(format!("'{w}' must not contain escape sequences"));
            }
            self.advance();
            Ok(())
        } else {
            self.err(format!("expected '{w}'"))
        }
    }
    fn parse_module_specifier(&mut self) -> Result<(Rc<str>, Option<String>), ParseError> {
        let spec = match self.cur() {
            Tok::Str(s) => {
                let spec = Rc::from(s);
                self.advance();
                spec
            }
            _ => return self.err("expected a module specifier string"),
        };
        let attr_type = self.parse_import_attributes()?;
        Ok((spec, attr_type))
    }
    /// Parse (and validate) an optional import-attributes clause: `with { key: "value", … }` (or the
    /// legacy `assert { … }`). The attribute values must be string literals and the keys must be
    /// unique — a duplicate key is an early SyntaxError.
    fn parse_import_attributes(&mut self) -> Result<Option<String>, ParseError> {
        if !self.is_kw("with") && !self.is_ident_word("assert") {
            return Ok(None);
        }
        // The legacy `assert { … }` clause has [no LineTerminator here] before `assert` — a
        // next-line `assert.sameValue(...)` statement is not an attributes clause.
        if self.is_ident_word("assert")
            && (self.nl_before() || !matches!(self.peek_kind(1), Tok::Punct(Punct::LBrace)))
        {
            return Ok(None);
        }
        self.advance(); // 'with' / 'assert'
        self.expect_punct("{")?;
        let mut keys: Vec<String> = Vec::new();
        let mut attr_type = None;
        while !self.is_punct("}") {
            let key = match self.cur().clone() {
                Tok::Str(s) => {
                    self.advance();
                    s.to_string()
                }
                _ => self.parse_property_name_ident()?,
            };
            if keys.contains(&key) {
                return self.err(format!("duplicate import attribute key '{key}'"));
            }
            keys.push(key.clone());
            self.expect_punct(":")?;
            match self.cur().clone() {
                Tok::Str(v) => {
                    if key == "type" {
                        attr_type = Some(v.to_string());
                    }
                    self.advance();
                }
                _ => return self.err("import attribute value must be a string literal"),
            }
            if !self.eat_punct(",") {
                break;
            }
        }
        self.expect_punct("}")?;
        Ok(attr_type)
    }

    /// Parse the `( specifier [, options] )` of a dynamic-import call (any phase). The optional
    /// second options argument is accepted and ignored.
    fn parse_import_call_args(&mut self) -> Result<(Expr, Option<Expr>), ParseError> {
        self.expect_punct("(")?;
        let spec = self.parse_assign_allow_in()?;
        let mut options = None;
        if self.eat_punct(",") && !self.is_punct(")") {
            options = Some(self.parse_assign_allow_in()?);
            self.eat_punct(",");
        }
        self.expect_punct(")")?;
        Ok((spec, options))
    }

    fn parse_import(&mut self) -> Result<Stmt, ParseError> {
        self.advance(); // 'import'
                        // Bare import: `import "spec";`
        if let Tok::Str(s) = self.cur() {
            let source = Rc::from(s);
            self.advance();
            let attr_type = self.parse_import_attributes()?;
            self.consume_semicolon()?;
            return Ok(Stmt::Import(ImportDecl {
                source,
                specs: Vec::new(),
                attr_type,
            }));
        }
        let mut specs = Vec::new();
        // `import source x from "spec"` — a source-phase import. `import source from "spec"` is
        // instead a *default* import named `source` (lookahead: `from` + a specifier string).
        if self.is_ident_word("source")
            && !self.cur_escaped()
            && matches!(self.peek_kind(1), Tok::Ident(_))
            && !(matches!(self.peek_kind(1), Tok::Ident(w) if w == "from")
                && matches!(self.peek_kind(2), Tok::Str(_)))
        {
            self.advance(); // source
            let local = self.parse_binding_ident_name()?;
            self.expect_keyword_word("from")?;
            let (source, attr_type) = self.parse_module_specifier()?;
            self.consume_semicolon()?;
            return Ok(Stmt::Import(ImportDecl {
                source,
                specs: vec![ImportSpec::Source(local)],
                attr_type,
            }));
        }
        // `import defer * as ns from "spec"` — a deferred namespace import.
        if self.is_ident_word("defer")
            && !self.cur_escaped()
            && matches!(self.peek_kind(1), Tok::Punct(Punct::Star))
        {
            self.advance(); // defer
            self.expect_punct("*")?;
            self.expect_keyword_word("as")?;
            specs.push(ImportSpec::DeferNamespace(self.parse_binding_ident_name()?));
            self.expect_keyword_word("from")?;
            let (source, attr_type) = self.parse_module_specifier()?;
            self.consume_semicolon()?;
            return Ok(Stmt::Import(ImportDecl {
                source,
                specs,
                attr_type,
            }));
        }
        // Default binding.
        if matches!(self.cur(), Tok::Ident(_)) {
            specs.push(ImportSpec::Default(self.parse_binding_ident_name()?));
            if self.eat_punct(",") && !self.is_punct("*") && !self.is_punct("{") {
                return self.err("expected '*' or '{' after the default import");
            }
        }
        if self.eat_punct("*") {
            self.expect_keyword_word("as")?;
            specs.push(ImportSpec::Namespace(self.parse_binding_ident_name()?));
        } else if self.is_punct("{") {
            self.advance();
            while !self.is_punct("}") {
                let imported_is_string = matches!(self.cur(), Tok::Str(_));
                let imported_is_keyword = matches!(self.cur(), Tok::Keyword(_));
                let imported = self.parse_module_export_name()?;
                let local = if self.is_ident_word("as") {
                    if self.cur_escaped() {
                        return self.err("'as' must not contain escape sequences");
                    }
                    self.advance();
                    self.parse_binding_ident_name()?
                } else {
                    // Without `as`, the imported name is also the local BindingIdentifier: it must be
                    // a plain identifier (not a string module export name) and a legal strict binding.
                    if imported_is_string {
                        return self.err("imported binding name must be an identifier");
                    }
                    if imported_is_keyword || imported == "await" || is_strict_reserved_binding(&imported) {
                        return self.err(format!(
                            "'{imported}' cannot be used as a binding in strict mode"
                        ));
                    }
                    imported.clone()
                };
                specs.push(ImportSpec::Named { imported, local });
                if !self.eat_punct(",") {
                    break;
                }
            }
            self.expect_punct("}")?;
        }
        self.expect_keyword_word("from")?;
        let (source, attr_type) = self.parse_module_specifier()?;
        self.consume_semicolon()?;
        for spec in &specs {
            if let ImportSpec::Default(n) | ImportSpec::Namespace(n) | ImportSpec::Named { local: n, .. } = spec {
                self.declare_lexical(n)?;
            }
        }
        Ok(Stmt::Import(ImportDecl {
            source,
            specs,
            attr_type,
        }))
    }

    fn parse_export(&mut self) -> Result<Stmt, ParseError> {
        self.advance(); // 'export'
                        // export default …
        if self.is_kw("default") && self.cur_escaped() {
            return self.err("'default' must not contain escape sequences");
        }
        if self.eat_kw("default") {
            let stmt = if self.is_kw("function")
                || (self.is_ident_word("async")
                    && !self.cur_escaped()
                    && matches!(self.peek_kind(1), Tok::Keyword(Keyword::Function)))
            {
                let start = self.cur_start();
                let is_async = self.eat_ident_word("async");
                let f = self.parse_function(is_async, FunctionSite::DefaultExport, start)?;
                Stmt::FuncDecl(self.rc_fn(f))
            } else if self.is_kw("class") {
                Stmt::ClassDecl(Rc::new(self.parse_class()?))
            } else {
                let e = self.parse_assign()?;
                self.consume_semicolon()?;
                Stmt::Expr(e)
            };
            return Ok(Stmt::ExportDefault(Box::new(stmt)));
        }
        // export * [as ns] from "spec"
        if self.eat_punct("*") {
            let exported = if self.is_ident_word("as") {
                if self.cur_escaped() {
                    return self.err("'as' must not contain escape sequences");
                }
                self.advance();
                Some(self.parse_module_export_name()?)
            } else {
                None
            };
            self.expect_keyword_word("from")?;
            let (source, _attr) = self.parse_module_specifier()?;
            self.consume_semicolon()?;
            return Ok(Stmt::ExportAll { source, exported });
        }
        // export { a, b as c } [from "spec"]
        if self.is_punct("{") {
            self.advance();
            let mut specs = Vec::new();
            // Track which `local` names were string literals: without a `from` clause, a local name
            // must be a plain IdentifierReference (a string module export name is only valid as the
            // re-exported *source* name of an `export … from`).
            let mut string_locals: Vec<String> = Vec::new();
            while !self.is_punct("}") {
                let local_is_string = matches!(self.cur(), Tok::Str(_));
                let local = self.parse_module_export_name()?;
                if local_is_string {
                    string_locals.push(local.clone());
                }
                let exported = if self.is_ident_word("as") {
                    if self.cur_escaped() {
                        return self.err("'as' must not contain escape sequences");
                    }
                    self.advance();
                    self.parse_module_export_name()?
                } else {
                    local.clone()
                };
                specs.push(ExportSpec { local, exported });
                if !self.eat_punct(",") {
                    break;
                }
            }
            self.expect_punct("}")?;
            let source = if self.is_ident_word("from") {
                if self.cur_escaped() {
                    return self.err("'from' must not contain escape sequences");
                }
                self.advance();
                Some(self.parse_module_specifier()?.0)
            } else {
                None
            };
            if source.is_none() {
                if let Some(name) = string_locals.first() {
                    return self.err(format!(
                        "'{name}' is a string literal and cannot be an exported local binding"
                    ));
                }
            }
            self.consume_semicolon()?;
            return Ok(Stmt::ExportNamed { specs, source });
        }
        // export const/let/var/function/class …
        if self.ts.is_none() {
            let is_decl = match self.cur() {
                Tok::Keyword(Keyword::Var | Keyword::Const | Keyword::Function | Keyword::Class) => true,
                Tok::Ident(w) if w == "let" => true,
                Tok::Ident(w) if w == "async" => {
                    !self.cur_escaped()
                        && matches!(self.peek_kind(1), Tok::Keyword(Keyword::Function))
                        && !self.toks[self.pos + 1].nl_before()
                }
                _ => false,
            };
            if !is_decl {
                return self.err("unexpected token after 'export'");
            }
        }
        let decl = self.parse_stmt()?;
        Ok(Stmt::ExportDecl(Box::new(decl)))
    }

    fn parse_try(&mut self) -> Result<Stmt, ParseError> {
        self.advance();
        self.expect_punct("{")?;
        let block = self.parse_block_body()?;
        let handler = if self.eat_kw("catch") {
            let param = if self.eat_punct("(") {
                let p_idx = self.pos;
                let p = self.parse_binding_pattern()?;
                if self.ts.is_some() {
                    self.ts_binding_suffix(p_idx)?;
                }
                self.expect_punct(")")?;
                // A destructuring catch parameter must bind each name only once.
                let mut names = Vec::new();
                pattern_names(&p, &mut names);
                if let Some(dup) = duplicate_name(&names) {
                    return self.err(format!("duplicate binding '{dup}' in catch parameter"));
                }
                Some(p)
            } else {
                None
            };
            self.expect_punct("{")?;
            // A destructured catch parameter is lexical to the whole block, so even a `var` of
            // the same name hoisting through it is a redeclaration (Annex B.3.4 spares only a
            // plain identifier parameter).
            let pattern_param = param.as_ref().is_some_and(|p| !matches!(p, Pattern::Ident(_)));
            if pattern_param {
                self.push_decl_scope();
                let mut names = Vec::new();
                if let Some(p) = &param {
                    pattern_names(p, &mut names);
                }
                for n in &names {
                    let _ = self.declare_lexical(n);
                }
            }
            let body = self.parse_block_body();
            if pattern_param {
                self.pop_decl_scope();
            }
            let body = body?;
            // A catch parameter name can't be re-declared by a lexical (`let`/`const`/`class`) in the
            // catch block (a `var` of the same name is allowed — Annex B.3.4).
            if let Some(p) = &param {
                let mut params = Vec::new();
                pattern_names(p, &mut params);
                let (mut lexical, mut vars) = (Vec::new(), Vec::new());
                for s in &body {
                    collect_top_decl(s, &mut lexical, &mut vars);
                }
                if let Some(name) = lexical.iter().find(|n| params.contains(n)) {
                    return self
                        .err_semantic(format!("Identifier '{name}' has already been declared"));
                }
            }
            Some((param, body))
        } else {
            None
        };
        let finalizer = if self.eat_kw("finally") {
            self.expect_punct("{")?;
            Some(self.parse_block_body()?)
        } else {
            None
        };
        if handler.is_none() && finalizer.is_none() {
            return self.err("missing catch or finally after try");
        }
        Ok(Stmt::Try {
            block,
            handler: handler.map(Box::new),
            finalizer,
        })
    }

    fn parse_switch(&mut self) -> Result<Stmt, ParseError> {
        self.push_decl_scope(); // a switch body is one lexical scope shared by all cases
        let r = self.parse_switch_inner();
        self.pop_decl_scope();
        r
    }

    fn parse_switch_inner(&mut self) -> Result<Stmt, ParseError> {
        self.advance();
        self.expect_punct("(")?;
        let disc = self.parse_expr()?;
        self.expect_punct(")")?;
        self.expect_punct("{")?;
        self.switch_depth += 1; // `break` is legal directly inside a switch
        let mut seen_default = false;
        let mut cases = Vec::new();
        while !self.is_punct("}") && !self.at_eof() {
            let test = if self.eat_kw("case") {
                let e = self.parse_expr()?;
                Some(e)
            } else if self.eat_kw("default") {
                if seen_default {
                    self.switch_depth -= 1;
                    return self.err("more than one default clause in switch statement");
                }
                seen_default = true;
                None
            } else {
                self.switch_depth -= 1;
                return self.err("expected 'case' or 'default'");
            };
            self.expect_punct(":")?;
            let mut body = Vec::new();
            while !self.is_punct("}")
                && !self.is_kw("case")
                && !self.is_kw("default")
                && !self.at_eof()
            {
                self.in_case_clause = true;
                body.push(self.parse_stmt()?);
                self.in_case_clause = false;
            }
            cases.push(SwitchCase { test, body });
        }
        self.switch_depth -= 1;
        self.expect_punct("}")?;
        Ok(Stmt::Switch {
            disc: Box::new(disc),
            cases,
        })
    }

    /// A label identifier is subject to the identifier-reference rules: `yield` is reserved in
    /// strict mode and generators, `await` in modules, async bodies and class static blocks.
    fn check_label_name(&self, name: &str) -> Result<(), ParseError> {
        if name.starts_with('#') {
            return self.err("private names cannot be used as labels");
        }
        if name == "yield" && (self.strict || self.in_generator) {
            return self.err("'yield' cannot be used as a label here");
        }
        // Strict-mode reserved words (and `let`) cannot label a statement.
        if self.strict
            && matches!(
                name,
                "let"
                    | "implements"
                    | "interface"
                    | "package"
                    | "private"
                    | "protected"
                    | "public"
                    | "static"
            )
        {
            return self.err(format!("'{name}' cannot be used as a label in strict mode"));
        }
        if name == "await" && (self.module || self.in_async || self.in_static_block) {
            return self.err("'await' cannot be used as a label here");
        }
        Ok(())
    }

    /// If the current token is a regex literal, re-lex its text as `/`-division followed by the
    /// pattern/flags source (used after `yield`/`await` in identifier position — see caller).
    fn split_regex_as_division(&mut self) {
        let Tok::Regex(re) = self.cur() else {
            return;
        };
        let RegexTok { body, flags } = &**re;
        let tok = &self.toks[self.pos];
        let (line, start, end) = (tok.line(), tok.start, tok.end);
        let rest = format!("{body}/{flags}");
        let Ok(mut relexed) = crate::lexer::tokenize(&rest) else {
            return;
        };
        // Drop the sub-lex's EOF token — splicing it mid-stream would truncate the program.
        relexed.retain(|t| !matches!(t.kind, Tok::Eof));
        for t in &mut relexed {
            t.set_line(line);
            t.start = start;
            t.end = end;
            t.set_nl_before(false);
        }
        let mut spliced = vec![Token::new(Tok::Punct(Punct::Slash), line, start, end, false)];
        spliced.extend(relexed);
        let pos = self.pos;
        self.toks_mut().splice(pos..pos + 1, spliced);
    }

    fn parse_opt_label(&mut self) -> Option<String> {
        if self.nl_before() {
            return None;
        }
        if let Tok::Ident(name) = self.cur() {
            let name = name.as_str().to_owned();
            self.advance();
            Some(name)
        } else {
            None
        }
    }

    // ----- ASI -------------------------------------------------------------------------------

    fn can_end_stmt(&self) -> bool {
        self.is_punct(";") || self.is_punct("}") || self.at_eof() || self.nl_before()
    }

    fn consume_semicolon(&mut self) -> Result<(), ParseError> {
        if self.eat_punct(";") {
            return Ok(());
        }
        if self.is_punct("}") || self.at_eof() || self.nl_before() {
            return Ok(()); // automatic semicolon insertion
        }
        self.err("expected ';'")
    }

    // ----- expressions -----------------------------------------------------------------------

    fn parse_expr(&mut self) -> Result<Expr, ParseError> {
        let first = self.parse_assign()?;
        if self.is_punct(",") {
            let mut seq = vec![first];
            while self.eat_punct(",") {
                seq.push(self.parse_assign()?);
            }
            Ok(Expr::Seq(seq))
        } else {
            Ok(first)
        }
    }

    /// Parse a sub-expression with `in` re-enabled (inside brackets/parens/args, where the for-head
    /// `[NoIn]` restriction no longer applies).
    fn parse_expr_allow_in(&mut self) -> Result<Expr, ParseError> {
        let saved = self.no_in;
        self.no_in = false;
        let e = self.parse_expr();
        self.no_in = saved;
        e
    }

    fn parse_assign_allow_in(&mut self) -> Result<Expr, ParseError> {
        let saved = self.no_in;
        self.no_in = false;
        let e = self.parse_assign();
        self.no_in = saved;
        e
    }

    fn parse_expr_no_in(&mut self) -> Result<Expr, ParseError> {
        // Parse the for-head initializer with `in` suppressed at the top level, so a bare
        // `for (x in obj)` detects the `in` keyword instead of consuming it as an operator.
        let saved = self.no_in;
        self.no_in = true;
        let e = self.parse_expr();
        self.no_in = saved;
        e
    }

    fn parse_assign(&mut self) -> Result<Expr, ParseError> {
        // `yield` / `yield*` (only a keyword inside a generator body).
        if self.in_generator && self.is_ident_word("yield") {
            if self.cur_escaped() {
                return self.err("'yield' must not contain escape sequences");
            }
            return self.parse_yield();
        }
        if self.ts.is_some() {
            if let Some(arrow) = self.ts_try_arrow(self.cur_start(), self.call_prefix_before(self.pos))? {
                return Ok(arrow);
            }
        }
        let proto_mark = self.proto_dups.len();
        let head = assignment_head(&self.toks, self.pos, self.ts.is_some(), |i| self.matching_paren(i));
        let mut left = match head {
            Some(AssignHead::Arrow(is_async)) => return self.parse_arrow(is_async),
            Some(AssignHead::Atom) => return self.nested(|p| p.chained(|p| {
                let value = p.parse_primary()?;
                p.chain_link()?;
                Ok(value)
            })),
            Some(AssignHead::Postfix) => self.nested(Self::parse_postfix)?,
            None => self.parse_unary()?,
        };
        // Most calls, accesses and literals already form the whole expression.
        if self.ts.is_none() && expression_end(self.cur()) {
            return Ok(left);
        }
        left = self.parse_cond(left)?;
        let left_paren = self.last_paren;
        if let Tok::Punct(op) = self.cur() {
            if op.is_assignment() {
                let op = *op;
                // `undefined` is an ordinary identifier as an assignment target: the write fails
                // at runtime (strict TypeError on the non-writable global), not at parse.
                if matches!(left, Expr::Undefined) {
                    left = Expr::Ident("undefined".into());
                }
                self.advance();
                let mut value = self.nested(Self::parse_assign)?;
                // NamedEvaluation applies only to an IdentifierReference target: `(x) = fn` does
                // not name the function. A transparent one-element Seq hides the anonymity.
                if matches!(op, Punct::Assign | Punct::AndAssign | Punct::OrAssign | Punct::NullishAssign)
                    && left_paren
                    && matches!(left, Expr::Ident(_))
                    && (matches!(&value, Expr::Func(f) if f.name.is_none())
                        || matches!(&value, Expr::Class(c) if c.name.is_none()))
                {
                    value = Expr::Seq(vec![value]);
                }
                // Plain `=` also accepts an array/object literal reinterpreted as a destructuring
                // assignment target — but only an unparenthesized, *valid* pattern (`({}) = x`
                // stays a PrimaryExpression, which is not a target).
                let destructuring =
                    op == Punct::Assign && !left_paren && matches!(left, Expr::Array(_) | Expr::Object(_));
                if destructuring {
                    if !is_valid_assign_pattern(&left) {
                        return self.err("invalid destructuring assignment target");
                    }
                    if pattern_has_stray_cover(&left) {
                        return self.err(
                            "invalid shorthand property initializer outside a pattern position",
                        );
                    }
                    if self.strict && pattern_strict_banned(&left) {
                        return self.err("cannot assign to 'eval' or 'arguments' in strict mode");
                    }
                    // A pattern may repeat `__proto__:` — forgive dups recorded inside it.
                    self.proto_dups.truncate(proto_mark);
                } else if !is_valid_assign_target(&left) {
                    // Annex B web compat: a CallExpression is a grammatically valid target in
                    // sloppy mode; the assignment throws a ReferenceError at runtime instead.
                    // Logical assignment (&&=, ||=, ??=) has no such legacy carve-out.
                    if self.strict
                        || matches!(op, Punct::AndAssign | Punct::OrAssign | Punct::NullishAssign)
                        || !matches!(left, Expr::Call { .. })
                    {
                        return self.err("invalid assignment target");
                    }
                }
                // Assigning to `eval`/`arguments` is a SyntaxError in strict mode.
                if self.strict {
                    if let Expr::Ident(n) = &left {
                        if matches!(n.as_ref(), "eval" | "arguments") {
                            return self
                                .err("cannot assign to 'eval' or 'arguments' in strict mode");
                        }
                    }
                }
                return Ok(Expr::Assign {
                    op: op.as_str(),
                    target: Box::new(left),
                    value: Box::new(value),
                });
            }
        }
        Ok(left)
    }

    fn parse_yield(&mut self) -> Result<Expr, ParseError> {
        if self.in_params {
            return self.err("yield expression is not allowed in formal parameters");
        }
        self.advance(); // yield
                        // No LineTerminator is allowed between `yield` and `*` (ASI would split them).
        let delegate = !self.nl_before() && self.eat_punct("*");
        // A bare `yield` has no argument (before a line terminator or a token that can't start one).
        let no_arg = !delegate
            && (self.nl_before()
                || matches!(
                    self.cur(),
                    Tok::Punct(Punct::Semi | Punct::RParen | Punct::RBracket | Punct::RBrace | Punct::Comma | Punct::Colon) | Tok::Eof
                ));
        let arg = if no_arg {
            None
        } else {
            Some(Box::new(self.nested(Self::parse_assign)?))
        };
        Ok(Expr::Yield { delegate, arg })
    }

    fn parse_cond(&mut self, left: Expr) -> Result<Expr, ParseError> {
        let test = self.parse_binary(left, 0)?;
        if self.eat_punct("?") {
            // The consequent is always `AssignmentExpression[+In]`; the alternative keeps the outer
            // `[?In]`, so a `for (a ? b in c : d ;;)` head allows `in` in the consequent branch.
            let saved = self.ts.as_mut().map(|t| t.set_no_ret_arrow(true));
            let cons = self.nested(Self::parse_assign_allow_in);
            if let (Some(t), Some(v)) = (self.ts.as_mut(), saved) {
                t.set_no_ret_arrow(v);
            }
            let cons = cons?;
            self.expect_punct(":")?;
            let alt = self.nested(Self::parse_assign)?;
            Ok(Expr::Cond {
                test: Box::new(test),
                cons: Box::new(cons),
                alt: Box::new(alt),
            })
        } else {
            Ok(test)
        }
    }

    fn parse_binary(&mut self, left: Expr, min_prec: u8) -> Result<Expr, ParseError> {
        self.chained(|p| p.parse_binary_chain(left, min_prec))
    }

    fn parse_binary_chain(&mut self, mut left: Expr, min_prec: u8) -> Result<Expr, ParseError> {
        let mut left_paren = self.last_paren;
        loop {
            if self.ts.is_some() {
                if self.ts_as(min_prec)? {
                    left_paren = false;
                    self.last_paren = false;
                    continue;
                }
                if matches!(self.cur(), Tok::Regex(_)) {
                    self.ts_relex(false)?;
                }
            }
            let Some((op, prec)) = binary_op(&self.toks[self.pos], self.no_in) else {
                break;
            };
            if prec < min_prec {
                break;
            }
            // ShortCircuitExpression: `??` cannot mix with `&&`/`||` without parentheses.
            if op == BinaryOp::Punct(Punct::Nullish)
                && !left_paren
                && matches!(
                    &left,
                    Expr::Logical {
                        op: "&&" | "||",
                        ..
                    }
                )
            {
                return self.err("cannot mix '??' with '&&' or '||' without parentheses");
            }
            let left_paren_in = left_paren;
            self.advance();
            self.chain_link()?;
            let right = self.parse_unary()?;
            let right = if self.ts.is_none() && expression_end(self.cur()) {
                right
            } else {
                self.parse_binary(right, op.rhs_precedence(prec))?
            };
            if op == BinaryOp::Punct(Punct::Nullish)
                && !self.last_paren
                && matches!(
                    &right,
                    Expr::Logical {
                        op: "&&" | "||",
                        ..
                    }
                )
            {
                return self.err("cannot mix '??' with '&&' or '||' without parentheses");
            }
            left_paren = false;
            self.last_paren = false;
            left = if matches!(op, BinaryOp::Punct(Punct::Nullish | Punct::AndAnd | Punct::OrOr)) {
                Expr::Logical {
                    op: op.as_str(),
                    left: Box::new(left),
                    right: Box::new(right),
                }
            } else if op == BinaryOp::In {
                // `#field in obj` is the ergonomic brand check, not a normal `in`; the RHS
                // itself may not be a bare private name (`#f in #f in x` is a SyntaxError).
                if matches!(&right, Expr::Ident(r) if r.starts_with('#')) {
                    return self.err("a private name may only appear to the left of 'in'");
                }
                if let Expr::Ident(n) = &left {
                    if n.starts_with('#') {
                        if left_paren_in {
                            return self.err("a private name may not be parenthesized");
                        }
                        left = Expr::PrivateIn {
                            name: n.to_string(),
                            obj: Box::new(right),
                        };
                        continue;
                    }
                }
                Expr::Binary {
                    op: op.as_str(),
                    left: Box::new(left),
                    right: Box::new(right),
                }
            } else {
                Expr::Binary {
                    op: op.as_str(),
                    left: Box::new(left),
                    right: Box::new(right),
                }
            };
        }
        Ok(left)
    }

    /// Guard a unary operand for the duration of its nested primaries and suffixes.
    /// Assignment and conditional operands outlive this scope and guard their own recursion.
    fn parse_unary(&mut self) -> Result<Expr, ParseError> {
        self.nested(Self::parse_unary_inner)
    }

    /// Run `f` one nesting level deeper: the guard for every recursion that can bypass
    /// [`parse_unary`](Parser::parse_unary) (arrow and `yield` operands, `new` callees, binding
    /// patterns, class heritage).
    fn nested<T>(
        &mut self,
        f: impl FnOnce(&mut Self) -> Result<T, ParseError>,
    ) -> Result<T, ParseError> {
        self.depth += 1;
        if self.depth > MAX_PARSE_DEPTH || self.stack_headroom().is_none() {
            self.depth -= 1;
            return self.err("expression nesting too deep");
        }
        let r = f(self);
        self.depth -= 1;
        r
    }

    /// Run `f`, which builds a left-nested chain in a loop (operators, calls, member accesses,
    /// template parts) with [`chain_link`](Parser::chain_link) per link.
    fn chained<T>(
        &mut self,
        f: impl FnOnce(&mut Self) -> Result<T, ParseError>,
    ) -> Result<T, ParseError> {
        let saved = self.chain;
        let r = f(self);
        self.chain = saved;
        r
    }

    /// Count one more link of AST nesting that the parser builds without recursing. Every later
    /// pass (early errors, compilation, evaluation, drop) recurses once per link, so the open
    /// links on the current path must fit in the native stack left here (the parser's own
    /// recursion already paid for the rest of the path).
    fn chain_link(&mut self) -> Result<(), ParseError> {
        self.chain += 1;
        let fits = self.stack_headroom()
            .is_some_and(|room| room / CHAIN_LINK_BYTES > self.chain as usize);
        if fits {
            Ok(())
        } else {
            self.err("expression nesting too deep")
        }
    }

    fn parse_unary_inner(&mut self) -> Result<Expr, ParseError> {
        // `await expr` (only a keyword inside an async function body / module top level). A `\u`-
        // escaped spelling is never the `await` keyword, so it can't form an await expression.
        if self.in_async && self.is_ident_word("await") {
            if self.cur_escaped() {
                return self.err("'await' keyword must not contain escape sequences");
            }
            if self.in_params {
                return self.err("await expression is not allowed in formal parameters");
            }
            if self.in_static_block {
                return self.err("await is not allowed in a class static block");
            }
            self.advance();
            let arg = self.parse_unary()?;
            // An await expression is a UnaryExpression: it cannot be an exponentiation base.
            if self.is_punct("**") {
                return self
                    .err("an await expression cannot be the base of '**' (use parentheses)");
            }
            return Ok(Expr::Await(Box::new(arg)));
        }
        if self.ts.is_some() && self.is_punct("<") {
            return self.ts_angle_assertion();
        }
        let op = match self.cur() {
            Tok::Punct(p @ (Punct::Plus | Punct::Minus | Punct::Bang | Punct::Tilde)) => Some(p.as_str()),
            Tok::Keyword(k @ (Keyword::Typeof | Keyword::Void | Keyword::Delete)) => Some(k.as_str()),
            _ => None,
        };
        if let Some(op) = op {
            if self.cur_escaped() {
                return self.err(format!("'{op}' must not contain escape sequences"));
            }
            self.advance();
            let mut arg = self.parse_unary()?;
            // `undefined` is an ordinary identifier reference as a delete operand (the global
            // property is non-configurable, so the delete evaluates to false).
            if op == "delete" && matches!(arg, Expr::Undefined) {
                arg = Expr::Ident("undefined".into());
            }
            // Deleting a bare variable reference is a SyntaxError in strict mode.
            if op == "delete" && self.strict && matches!(arg, Expr::Ident(_)) {
                return self.err("delete of an unqualified identifier in strict mode");
            }
            // Deleting a private member (`delete obj.#x`) is always a SyntaxError.
            if op == "delete" && deletes_private_member(&arg) {
                return self.err("private fields cannot be deleted");
            }
            // A UnaryExpression cannot be an exponentiation base: `-x ** 2` is a SyntaxError.
            if self.is_punct("**") {
                return self.err("a unary expression cannot be the base of '**' (use parentheses)");
            }
            return Ok(Expr::Unary {
                op,
                arg: Box::new(arg),
            });
        }
        // Prefix ++/--
        if self.is_punct("++") || self.is_punct("--") {
            let op = if self.is_punct("++") { "++" } else { "--" };
            self.advance();
            let arg = self.parse_unary()?;
            self.check_strict_update_target(&arg)?;
            return Ok(Expr::Update {
                op,
                prefix: true,
                arg: Box::new(arg),
            });
        }
        self.parse_postfix()
    }

    fn check_strict_update_target(&self, arg: &Expr) -> Result<(), ParseError> {
        // The operand of `++`/`--` must be a simple assignment target (Identifier or member access).
        match arg {
            Expr::Ident(n) => {
                if self.strict && matches!(n.as_ref(), "eval" | "arguments") {
                    return self
                        .err("cannot increment/decrement 'eval' or 'arguments' in strict mode");
                }
            }
            Expr::Member { .. } | Expr::Index { .. } => {}
            // Annex B: a CallExpression operand parses in sloppy mode (runtime ReferenceError).
            Expr::Call { .. } if !self.strict => {}
            _ => return self.err("invalid increment/decrement operand"),
        }
        Ok(())
    }

    fn parse_postfix(&mut self) -> Result<Expr, ParseError> {
        let expr = self.parse_lhs()?;
        if !self.nl_before() && (self.is_punct("++") || self.is_punct("--")) {
            let op = if self.is_punct("++") { "++" } else { "--" };
            self.advance();
            self.check_strict_update_target(&expr)?;
            return Ok(Expr::Update {
                op,
                prefix: false,
                arg: Box::new(expr),
            });
        }
        Ok(expr)
    }

    fn parse_lhs(&mut self) -> Result<Expr, ParseError> {
        self.chained(|p| p.parse_lhs_chain(true))
    }

    fn parse_member_expr(&mut self) -> Result<Expr, ParseError> {
        self.chained(|p| p.parse_lhs_chain(false))
    }

    fn parse_lhs_chain(&mut self, calls: bool) -> Result<Expr, ParseError> {
        let mut expr = if self.is_kw("new") { self.parse_new()? } else { self.parse_primary()? };
        let mut member_depth = Some(self.chain);
        let mut had_optional = false;
        loop {
            self.chain_link()?;
            let tok = &self.toks[self.pos].kind;
            let Some(mut tail) = suffix(tok, calls, self.ts.is_some(), &mut member_depth, &mut self.chain) else {
                break;
            };
            let optional = matches!(tail, Suffix::Optional);
            if optional {
                had_optional = true;
                self.advance();
                if self.ts.is_some() && self.is_punct("<") {
                    self.ts_type_args()?;
                    if !self.is_punct("(") {
                        return self.err("expected '(' after the type arguments of an optional call");
                    }
                }
                tail = match self.cur() {
                    Tok::Punct(Punct::LParen) => Suffix::Call,
                    Tok::Punct(Punct::LBracket) => Suffix::Index,
                    _ => Suffix::Dot,
                };
            }
            expr = match tail {
                Suffix::Dot => {
                    if !optional { self.advance(); }
                    let prop = self.parse_property_name_ident::<Rc<str>>()?;
                    if !optional && prop.starts_with('#') && matches!(expr, Expr::Super) {
                        return self.err("cannot access a private member through 'super'");
                    }
                    Expr::Member { obj: Box::new(expr), prop, optional }
                }
                Suffix::Index => {
                    self.advance();
                    let index = self.parse_expr_allow_in()?;
                    self.expect_punct("]")?;
                    Expr::Index { obj: Box::new(expr), index: Box::new(index), optional }
                }
                Suffix::Call => {
                    let pos = self.call_pos();
                    let args = self.parse_args()?;
                    Expr::Call { callee: Box::new(expr), args, optional, pos }
                }
                Suffix::Template => {
                    if had_optional {
                        return self.err("tagged template cannot appear in an optional chain");
                    }
                    self.parse_template(Some(expr))?
                }
                Suffix::Type => {
                    if self.ts_lhs_suffix()? { continue; }
                    break;
                }
                Suffix::Optional => unreachable!(),
            };
        }
        Ok(if had_optional { Expr::OptionalChain(Box::new(expr)) } else { expr })
    }

    fn parse_new(&mut self) -> Result<Expr, ParseError> {
        let new_pos = self.tok_pos(self.pos);
        let new_escaped = self.cur_escaped();
        if new_escaped {
            return self.err("'new' must not contain escape sequences");
        }
        self.advance();
        Ok(if self.eat_punct(".") {
            // `new.target` — no escape sequences, and only valid inside a function.
            if !self.is_ident_word("target") {
                return self.err("expected 'target' after 'new.'");
            }
            if new_escaped || self.cur_escaped() {
                return self.err("'new.target' must not contain escape sequences");
            }
            self.advance();
            if self.nonarrow_fn_depth == 0 && !self.allow_new_target {
                return self.err("new.target is only valid inside a function");
            }
            Expr::NewTarget
        } else {
            // `new await …` is a SyntaxError where `await` is the keyword: an await expression is
            // a UnaryExpression, not the MemberExpression that `new` requires.
            if self.in_async && self.is_ident_word("await") && !self.cur_escaped() {
                return self.err("'await' expression cannot be the operand of 'new'");
            }
            if self.is_kw("super") && matches!(self.peek_kind(1), Tok::Punct(Punct::LParen)) {
                return self.err("'super' call cannot be the operand of 'new'");
            }
            // The import arguments or a computed key may itself end in
            // parentheses. Only grouping at the start covers the callee.
            let grouped = self.is_punct("(");
            let callee = self.nested(Self::parse_member_expr)?;
            if self.ts.is_some() {
                self.ts_new_type_args();
            }
            // `new import(...)` is a SyntaxError — an ImportCall (`import()`) is a
            // CallExpression, so it can't be the MemberExpression base of `new` — but a
            // parenthesized `new (import(...))` covers it into a valid PrimaryExpression.
            if !grouped && callee_has_import_call(&callee) {
                return self.err("'import(...)' cannot be used with 'new'");
            }
            // An optional chain is a CallExpression, never the MemberExpression `new` needs.
            if !grouped && matches!(callee, Expr::OptionalChain(_)) {
                return self.err("an optional chain cannot be the callee of 'new'");
            }
            let had_args = self.is_punct("(");
            let args = if had_args {
                self.parse_args()?
            } else {
                Vec::new()
            };
            // Without arguments this is a NewExpression, not a MemberExpression — an optional
            // chain cannot attach to it (`new C?.()` / `new o?.C()` are SyntaxErrors).
            if !had_args && self.is_punct("?.") {
                return self.err("an optional chain cannot follow 'new' without arguments");
            }
            Expr::New {
                callee: Box::new(callee),
                args,
                pos: new_pos,
            }
        })
    }

    fn parse_args(&mut self) -> Result<Vec<ArrayElem>, ParseError> {
        self.expect_punct("(")?;
        let saved = self.no_in;
        self.no_in = false; // arguments are a fresh expression context
        let mut args = Vec::new();
        while !self.is_punct(")") {
            let arg = if self.eat_punct("...") {
                ArrayElem::Spread(self.parse_assign()?)
            } else {
                ArrayElem::Item(self.parse_assign()?)
            };
            let more = self.eat_punct(",");
            push_node(&mut args, arg, !more);
            if !more {
                break;
            }
        }
        self.no_in = saved;
        self.expect_punct(")")?;
        Ok(args)
    }

    /// A property name after `.`: any identifier or keyword is allowed (`x.if` is legal).
    fn parse_property_name_ident<T>(&mut self) -> Result<T, ParseError>
    where
        T: for<'a> From<&'a Name> + From<&'static str>,
    {
        let name = match &self.toks[self.pos].kind {
            Tok::Ident(name) => {
                if name.starts_with('#') {
                    self.may_have_private = true;
                }
                T::from(name)
            }
            Tok::Keyword(k) => T::from(k.as_str()),
            _ => return self.err("expected property name"),
        };
        self.advance();
        Ok(name)
    }

    /// Common primaries consume one token and build no recursive structure.
    /// Keep them in their caller, outside the frame that handles declarations,
    /// templates and the other recursive forms.
    #[inline(always)]
    fn parse_primary(&mut self) -> Result<Expr, ParseError> {
        self.last_paren = false;
        let token = &self.toks[self.pos];
        if self.strict && token.legacy_octal() {
            return self.err("legacy octal literals are not allowed in strict mode");
        }
        let value = match &token.kind {
            Tok::Ident(name) => {
                if self.no_arguments_refs && name == "arguments" {
                    return self.err(if self.in_field_init {
                        "'arguments' is not allowed in a class field initializer"
                    } else {
                        "'arguments' is not allowed in a class static block"
                    });
                }
                if name == "async" && !token.escaped()
                    && self.toks.get(self.pos + 1).is_some_and(|next| {
                        matches!(next.kind, Tok::Keyword(Keyword::Function)) && !next.nl_before()
                    })
                {
                    return self.function_expression(true);
                }
                if name == "undefined" {
                    Expr::Undefined
                } else {
                    let name = Rc::<str>::from(name);
                    self.may_have_private |= name.starts_with('#');
                    self.advance();
                    // Identifier errors refer to the position after the name.
                    // `eval` and `arguments` are allowed as references in strict mode.
                    if self.strict && is_strict_reserved_word(&name) {
                        return self.err(format!("'{name}' is a reserved word in strict mode"));
                    }
                    if matches!(name.as_ref(), "yield" | "await") {
                        return self.contextual_reference(name);
                    }
                    return Ok(Expr::Ident(name));
                }
            }
            Tok::Num(n) => Expr::Num(n.get()),
            Tok::Str(s) => Expr::Str(Rc::from(s)),
            Tok::BigInt(n) => Expr::BigInt((**n).clone()),
            Tok::Keyword(k @ (Keyword::True | Keyword::False | Keyword::Null | Keyword::This)) => {
                if token.escaped() {
                    return self.err(format!("'{k}' must not contain escape sequences"));
                }
                match k {
                    Keyword::True => Expr::Bool(true),
                    Keyword::False => Expr::Bool(false),
                    Keyword::This => Expr::This,
                    _ => Expr::Null,
                }
            }
            _ => return self.compound_primary(),
        };
        self.advance();
        Ok(value)
    }

    fn contextual_reference(&mut self, name: Rc<str>) -> Result<Expr, ParseError> {
        // `yield` and `await` are reserved here even if spelled with escapes.
        if name.as_ref() == "yield" && self.in_generator {
            return self.err("'yield' is not a valid identifier in a generator");
        }
        if name.as_ref() == "await" && (self.in_async || self.in_static_block || self.module) {
            return self.err("'await' is not a valid identifier here");
        }
        // A slash here is division when the name was a plain identifier.
        self.split_regex_as_division();
        Ok(Expr::Ident(name))
    }

    fn function_expression(&mut self, is_async: bool) -> Result<Expr, ParseError> {
        let start = self.cur_start();
        if is_async {
            self.advance();
        }
        let f = self.parse_function(is_async, FunctionSite::Expression, start)?;
        Ok(Expr::Func(self.rc_fn(f)))
    }

    fn compound_primary(&mut self) -> Result<Expr, ParseError> {
        if self.ts.is_some() && (self.is_punct("/") || self.is_punct("/=")) {
            // The lexer took a regex for a division after TypeScript syntax.
            self.ts_relex(true)?;
            if !matches!(self.cur(), Tok::Regex(_)) {
                return self.err("unexpected token '/'");
            }
        }
        match self.cur() {
            Tok::Template(_) => self.parse_template(None),
            Tok::Jsx(element) => {
                let element = element.clone().into_inner();
                self.advance();
                self.jsx
                    .as_ref()
                    .expect("JSX parser context")
                    .elements
                    .borrow_mut()
                    .push(element.clone());
                self.build_jsx(&element)
            }
            Tok::Data(text) => {
                let text = text.clone().into_inner();
                self.advance();
                Ok(Expr::Data(text))
            }
            Tok::Regex(re) => {
                let RegexTok { body, flags } = &**re;
                // A regex literal is validated when parsed: an invalid pattern/flags is an early
                // (parse-phase) SyntaxError, not a runtime one.
                if let Err(msg) = crate::regex::Regex::new(body, flags) {
                    self.advance();
                    return self.err(msg);
                }
                let expr = Expr::Regex {
                    body: Rc::from(body.as_str()),
                    flags: Rc::from(flags.as_str()),
                };
                self.advance();
                Ok(expr)
            }
            Tok::Keyword(Keyword::Function) => self.function_expression(false),
            Tok::Keyword(Keyword::Class) | Tok::Punct(Punct::At) => {
                let c = self.parse_class()?;
                Ok(Expr::Class(Rc::new(c)))
            }
            Tok::Keyword(Keyword::Super) => {
                if self.cur_escaped() {
                    return self.err("'super' must not contain escape sequences");
                }
                self.advance();
                // `super` is only valid as a SuperProperty (`super.x` / `super[e]`) or a SuperCall
                // (`super(...)`). A SuperProperty requires a method/field/static-block context; a bare
                // `super` (neither form) is always a SyntaxError. (SuperCall validity — a derived
                // constructor — is checked later.)
                if self.is_punct(".") || self.is_punct("[") {
                    if !self.super_prop_ok {
                        return self.err("'super' keyword unexpected here");
                    }
                } else if self.is_punct("(") {
                    // A SuperCall is only valid in a derived class constructor (or an arrow there).
                    if !self.super_call_ok {
                        return self.err("'super' call unexpected here");
                    }
                } else {
                    return self.err("'super' keyword unexpected here");
                }
                self.saw_super_call |= self.is_punct("(");
                Ok(Expr::Super)
            }
            // `import(specifier)` (dynamic import), `import.meta`, or the phased forms
            // `import.source(specifier)` / `import.defer(specifier)`.
            Tok::Keyword(Keyword::Import) => {
                // Neither `import` in an ImportCall/ImportMeta nor the `meta` after it may be
                // spelled with escape sequences.
                if self.cur_escaped() {
                    return self.err("'import' must not contain escape sequences");
                }
                self.advance();
                if self.eat_punct(".") {
                    let phase = match self.cur() {
                        Tok::Ident(w) if w == "source" => ImportPhase::Source,
                        Tok::Ident(w) if w == "defer" => ImportPhase::Defer,
                        Tok::Ident(w) if w == "meta" => {
                            if self.cur_escaped() {
                                return self.err("'import.meta' must not contain escape sequences");
                            }
                            self.advance();
                            if !self.module {
                                return self.err("'import.meta' is only valid in a module");
                            }
                            return Ok(Expr::ImportMeta);
                        }
                        _ => {
                            return self
                                .err("expected 'meta', 'source', or 'defer' after 'import.'")
                        }
                    };
                    self.advance(); // 'source' / 'defer'
                    let (spec, options) = self.parse_import_call_args()?;
                    Ok(Expr::ImportCall {
                        spec: Box::new(spec),
                        phase,
                        options: options.map(Box::new),
                    })
                } else {
                    let (spec, options) = self.parse_import_call_args()?;
                    Ok(Expr::ImportCall {
                        spec: Box::new(spec),
                        phase: ImportPhase::Evaluation,
                        options: options.map(Box::new),
                    })
                }
            }
            Tok::Punct(Punct::LParen) => {
                self.advance();
                let e = self.parse_expr_allow_in()?;
                self.expect_punct(")")?;
                self.last_paren = true;
                // A parenthesized array/object literal or assignment can never be reinterpreted
                // as a destructuring (sub)target — the wrapper blocks the pattern refinement.
                Ok(match e {
                    e @ (Expr::Array(_) | Expr::Object(_) | Expr::Assign { .. }) => {
                        Expr::Paren(P::new(e))
                    }
                    e => e,
                })
            }
            Tok::Punct(Punct::LBracket) => {
                let e = self.parse_array();
                // An inner parenthesized element must not mark the literal itself as covered.
                self.last_paren = false;
                e
            }
            Tok::Punct(Punct::LBrace) => {
                let e = self.parse_object();
                self.last_paren = false;
                e
            }
            Tok::Punct(Punct::Percent) if crate::builtins::natives::syntax_allowed() => {
                self.parse_native_call()
            }
            other => self.err(format!("unexpected token {other:?}")),
        }
    }

    /// `%Name(args)` under `--allow-natives-syntax`: a call of the realm's runtime function
    /// `%Name` (see `builtins::natives`).
    fn parse_native_call(&mut self) -> Result<Expr, ParseError> {
        self.advance();
        let Tok::Ident(name) = self.cur().clone() else {
            return self.err("unexpected token '%'");
        };
        if !crate::builtins::natives::NAMES.contains(&name.as_str()) {
            return self.err(format!("Unknown runtime function: %{}", name.as_str()));
        }
        self.advance();
        if !self.is_punct("(") {
            return self.err("unexpected token '%'");
        }
        let pos = self.call_pos();
        let args = self.parse_args()?;
        Ok(Expr::Call {
            callee: Box::new(Expr::Ident(format!("%{}", name.as_str()).into())),
            args,
            optional: false,
            pos,
        })
    }

    /// Parse a template substitution from its tokens (see [`TplPart::Sub`]).
    fn parse_template_sub(&mut self, toks: &SubToks) -> Result<Expr, ParseError> {
        let end = toks
            .0
            .get(toks.0.len().wrapping_sub(1))
            .map_or(0, |t| t.start);
        let mut sub = Parser {
            jsx: self.jsx.clone(),
            toks: toks.0.clone(),
            bracket_tables: Default::default(),
            lex_scratch: Default::default(),
            pos: 0,
            src: SrcMap { end: self.src.base + end, ..self.src.clone() },
            lazy: self.lazy,
            eager_outermost: false,
            private_scope: self.private_scope.clone(),
            in_field_init: self.in_field_init,
            strict: self.strict,
            may_have_private: self.may_have_private,
            stack_low: self.stack_low,
            depth: self.depth,
            chain: self.chain,
            in_generator: self.in_generator,
            in_async: self.in_async,
            in_params: self.in_params,
            no_in: false,
            last_for_await: false,
            module: self.module,
            fn_depth: self.fn_depth,
            nonarrow_fn_depth: self.nonarrow_fn_depth,
            iter_depth: self.iter_depth,
            switch_depth: self.switch_depth,
            labels: Vec::new(),
            iter_labels: Vec::new(),
            decl_scopes: DeclScopes::program(),
            next_scope_is_fn_boundary: false,
            allow_new_target: self.allow_new_target,
            top_level: false,
            super_prop_ok: self.super_prop_ok,
            super_call_ok: self.super_call_ok,
            in_derived_class: false,
            in_case_clause: false,
            no_arguments_refs: self.no_arguments_refs,
            proto_dups: Vec::new(),
            last_paren: false,
            single_stmt: false,
            in_static_block: self.in_static_block,
            check_skipped: self.check_skipped,
            checking: self.checking,
            pending_private: Vec::new(),
            saw_super_call: false,
            ts: self.ts.take(),
        };
        let e = sub.parse_expr();
        self.ts = sub.ts.take();
        let e = e?;
        if !matches!(sub.cur(), Tok::Eof) {
            return sub.err(format!("unexpected token {:?}", sub.cur()));
        }
        self.proto_dups.append(&mut sub.proto_dups);
        self.pending_private.append(&mut sub.pending_private);
        self.may_have_private |= sub.may_have_private;
        self.saw_super_call |= sub.saw_super_call;
        Ok(e)
    }

    /// Keep a handle to the tokens while parsing substitutions. Borrow the chunks and
    /// substitution token lists instead of copying the entire template out of the token.
    fn parse_template(&mut self, tag: Option<Expr>) -> Result<Expr, ParseError> {
        let toks = self.toks.clone();
        let Tok::Template(parts) = &toks[self.pos].kind else {
            unreachable!()
        };
        self.advance();
        match tag {
            Some(tag) => self.build_tagged_template(tag, parts),
            None => self.chained(|p| p.build_template_chain(parts)),
        }
    }

    /// Desugar a template literal into a string concatenation: cooked chunks become string
    /// literals, `${...}` holes are sub-parsed as expressions. Starting from a string literal makes
    /// every `+` a string concatenation (which ToString-coerces each substitution).
    fn build_template_chain(&mut self, parts: &[TplPart]) -> Result<Expr, ParseError> {
        let mut expr: Option<Expr> = None;
        for part in parts {
            self.chain_link()?;
            let piece = match part {
                TplPart::Str { cooked, .. } => match cooked {
                    Some(c) => Expr::Str(Rc::from(c.as_str())),
                    // An invalid escape is only legal in a *tagged* template.
                    None => {
                        return self.err("invalid escape sequence in template literal");
                    }
                },
                TplPart::Sub(toks) => {
                    let e = self.parse_template_sub(toks)?;
                    // A substitution is ToString'd (string hint), not concatenated raw.
                    Expr::ToStr(Box::new(e))
                }
            };
            expr = Some(match expr {
                None => piece,
                Some(left) => Expr::Binary {
                    op: "+",
                    left: Box::new(left),
                    right: Box::new(piece),
                },
            });
        }
        Ok(expr.unwrap_or_else(|| Expr::Str(Rc::from(""))))
    }

    fn build_tagged_template(
        &mut self,
        tag: Expr,
        parts: &[TplPart],
    ) -> Result<Expr, ParseError> {
        let mut quasis = Vec::new();
        let mut subs = Vec::new();
        for part in parts {
            match part {
                TplPart::Str { cooked, raw } => quasis.push((cooked.clone(), raw.clone())),
                TplPart::Sub(toks) => {
                    let e = self.parse_template_sub(toks)?;
                    subs.push(e);
                }
            }
        }
        let start = self.toks[self.pos - 1].start;
        let offset = self.src.byte_range(start, start).map_or(0, |(b, _)| b);
        Ok(Expr::TaggedTemplate {
            tag: Box::new(tag),
            site: self.src.site(offset, &quasis),
            quasis: quasis.into_boxed_slice(),
            subs,
        })
    }

    fn parse_array(&mut self) -> Result<Expr, ParseError> {
        self.expect_punct("[")?;
        let saved = self.no_in;
        self.no_in = false;
        let mut elems = Vec::new();
        while !self.is_punct("]") {
            if self.is_punct(",") {
                self.advance();
                elems.push(ArrayElem::Hole);
                continue;
            }
            if self.eat_punct("...") {
                let inner = self.parse_assign()?;
                // A spread followed by a comma is a valid literal but can't be a rest element in
                // a destructuring pattern; the transparent Seq wrapper marks that for validation.
                let followed = self.is_punct(",");
                elems.push(ArrayElem::Spread(if followed {
                    Expr::Seq(vec![inner])
                } else {
                    inner
                }));
            } else {
                elems.push(ArrayElem::Item(self.parse_assign()?));
            }
            if !self.eat_punct(",") {
                break;
            }
        }
        self.no_in = saved;
        self.expect_punct("]")?;
        Ok(Expr::Array(elems))
    }

    /// A private name is only a valid member name inside a class body, never an object literal.
    fn reject_private_key(&self, key: &PropKey) -> Result<(), ParseError> {
        if let PropKey::Ident(n) = key {
            if n.starts_with('#') {
                return self.err("private names are only allowed in class bodies");
            }
        }
        Ok(())
    }

    fn parse_object(&mut self) -> Result<Expr, ParseError> {
        self.expect_punct("{")?;
        let saved = self.no_in;
        self.no_in = false;
        let mut props = Vec::new();
        let mut proto_seen = false;
        while !self.is_punct("}") {
            if self.eat_punct("...") {
                let inner = self.parse_assign()?;
                if !self.eat_punct(",") {
                    props.push(PropDef::Spread(inner));
                    break;
                }
                // `{...x,}` is a valid literal but a rest property can't carry a trailing comma
                // in a destructuring pattern; the transparent Seq wrapper marks that for
                // validation (a spread followed by more properties is already not last).
                props.push(PropDef::Spread(if self.is_punct("}") {
                    Expr::Seq(vec![inner])
                } else {
                    inner
                }));
                continue;
            }
            // The property-definition start: a method's `toString` source begins here.
            let member_start = self.cur_start();
            // get/set accessors
            if (self.is_ident_word("get") || self.is_ident_word("set"))
                && !self.cur_escaped()
                && !matches!(
                    self.peek_kind(1),
                    Tok::Punct(Punct::Colon)
                        | Tok::Punct(Punct::Comma)
                        | Tok::Punct(Punct::RBrace)
                        | Tok::Punct(Punct::LParen)
                        | Tok::Punct(Punct::Assign)
                )
            {
                let is_get = self.is_ident_word("get");
                self.advance();
                let key = self.parse_prop_key()?;
                self.reject_private_key(&key)?;
                let scall = std::mem::replace(&mut self.super_call_ok, false);
                let func = self.parse_accessor_function(is_get, member_start);
                self.super_call_ok = scall;
                let func = func?;
                props.push(if is_get {
                    PropDef::Getter {
                        key,
                        func: self.rc_fn(func),
                    }
                } else {
                    PropDef::Setter {
                        key,
                        func: self.rc_fn(func),
                    }
                });
                if !self.eat_punct(",") {
                    break;
                }
                continue;
            }
            // `async` / generator `*` method prefixes (async only when followed by a key start).
            let is_async = self.is_ident_word("async")
                && !self.cur_escaped()
                && !matches!(
                    self.peek_kind(1),
                    Tok::Punct(Punct::Colon)
                        | Tok::Punct(Punct::Comma)
                        | Tok::Punct(Punct::RBrace)
                        | Tok::Punct(Punct::LParen)
                        | Tok::Punct(Punct::Assign)
                );
            if is_async {
                self.advance();
                // `async` must be followed by the method name on the same line.
                if self.nl_before() {
                    return self.err("line terminator not allowed after 'async' in a method");
                }
            }
            let is_generator = self.eat_punct("*");
            let key_pos = self.pos;
            let key = self.parse_prop_key()?;
            self.reject_private_key(&key)?;
            if (is_async || is_generator) && !self.at_params() {
                return self.err("expected a method after 'async'/'*' in an object literal");
            }
            if self.at_params() {
                // Method shorthand.
                let scall = std::mem::replace(&mut self.super_call_ok, false);
                let func = if is_async || is_generator {
                    self.parse_method_function_kind(is_generator, is_async, member_start)
                } else {
                    self.parse_method_function(member_start)
                };
                self.super_call_ok = scall;
                let func = func?;
                self.check_object_method_bindings(&func)?;
                // An object-literal method is never a derived constructor, so `super(...)` is illegal.
                if self.saw_super_call {
                    if let Some(msg) = early_errors::method_super_call_error_full(&func) {
                        return self.err(msg);
                    }
                }
                props.push(PropDef::Method {
                    key,
                    func: self.rc_fn(func),
                });
            } else if self.eat_punct(":") {
                // Two `__proto__: value` data properties in one literal are a SyntaxError — but
                // only if this stays a literal, so the error is deferred (see `proto_dups`): a
                // destructuring assignment pattern may repeat the key.
                let is_proto = matches!(&key, PropKey::Ident(n) if n == "__proto__")
                    || matches!(&key, PropKey::Str(s) if &**s == "__proto__");
                if is_proto {
                    if proto_seen {
                        self.proto_dups.push(ParseError {
                            at_eof: false,
                            message: "duplicate __proto__ property in object literal".into(),
                            line: self.line(),
                        });
                    }
                    proto_seen = true;
                }
                let value = self.parse_assign()?;
                // The colon-form `__proto__:` sets the prototype (as a value literal); a
                // destructuring pattern reinterprets it as a normal keyed target later.
                if is_proto {
                    props.push(PropDef::Proto(value));
                } else {
                    props.push(PropDef::KeyValue { key, value });
                }
            } else {
                // Shorthand `{ x }`, or CoverInitializedName `{ x = default }` (only meaningful in
                // a destructuring assignment target). Only valid when key is a plain identifier.
                match &key {
                    PropKey::Ident(name) => {
                        self.check_shorthand_ident(name)?;
                        if name == "arguments" && self.no_arguments_refs {
                            return self.err("'arguments' is not allowed in a class field initializer");
                        }
                        let ident = Expr::Ident(match &self.toks[key_pos].kind {
                            Tok::Ident(n) => Rc::from(n),
                            _ => Rc::from(name.as_str()),
                        });
                        let value = if self.eat_punct("=") {
                            // CoverInitializedName: only valid when the literal is reinterpreted
                            // as a destructuring pattern; as a plain literal it is a SyntaxError
                            // (deferred exactly like duplicate `__proto__`).
                            self.proto_dups.push(ParseError {
                                at_eof: false,
                                message: "invalid shorthand property initializer".into(),
                                line: self.line(),
                            });
                            let default = self.parse_assign()?;
                            let value = Expr::Assign {
                                op: "=",
                                target: Box::new(ident),
                                value: Box::new(default),
                            };
                            props.push(PropDef::Cover { key, value });
                            if !self.eat_punct(",") {
                                break;
                            }
                            continue;
                        } else {
                            ident
                        };
                        props.push(PropDef::KeyValue { key, value });
                    }
                    _ => return self.err("expected ':' after property key"),
                }
            }
            if !self.eat_punct(",") {
                break;
            }
        }
        self.no_in = saved;
        self.expect_punct("}")?;
        Ok(Expr::Object(props))
    }

    fn parse_prop_key(&mut self) -> Result<PropKey, ParseError> {
        match self.cur() {
            Tok::Ident(_) | Tok::Keyword(_) => self.parse_property_name_ident().map(PropKey::Ident),
            Tok::Str(s) => {
                let s = Rc::from(s);
                self.advance();
                Ok(PropKey::Str(s))
            }
            Tok::Num(n) => {
                let n = n.get();
                self.advance();
                Ok(PropKey::Num(n))
            }
            // A BigInt literal property key (`{1n: x}`) uses its integer string as the key.
            Tok::BigInt(n) => {
                let text = n.to_string_radix_checked(10, crate::interpreter::MAX_STR_LEN);
                self.advance();
                match text {
                    Some(s) => Ok(PropKey::Str(Rc::from(s.as_str()))),
                    None => self.err("Invalid string length"),
                }
            }
            Tok::Punct(Punct::LBracket) => {
                self.advance();
                // A computed key is `AssignmentExpression[+In]` — `in` is always allowed inside the
                // brackets, even in a `for` head's `[NoIn]` context.
                let e = self.parse_assign_allow_in()?;
                self.expect_punct("]")?;
                Ok(PropKey::Computed(e))
            }
            _ => self.err("expected property key"),
        }
    }

    // ----- functions --------------------------------------------------------------------------

    fn parse_function(
        &mut self,
        is_async: bool,
        site: FunctionSite,
        start: u32,
    ) -> Result<Function, ParseError> {
        let is_expr = site == FunctionSite::Expression;
        let call_prefix = self.call_prefix_before(self.pos - usize::from(is_async));
        self.eat_kw("function");
        let is_generator = self.eat_punct("*");
        let name = if let Tok::Ident(n) = self.cur() {
            // A private name is never a function name.
            if n.starts_with('#') {
                return self.err("private names cannot be used as binding identifiers");
            }
            // A *declaration*'s name is a BindingIdentifier in the enclosing context: `await`
            // is reserved in async bodies / static blocks / modules, `yield` in generators.
            // (An expression's name binds inside the function, past those boundaries.)
            if !is_expr
                && ((n == "await" && (self.in_async || self.in_static_block || self.module))
                    || (n == "yield" && (self.in_generator || self.strict)))
            {
                return self.err(format!("'{n}' cannot be used as a function name here"));
            }
            let name = n.clone();
            self.advance();
            Some(name)
        } else {
            None
        };
        // A function *expression*'s own name binds inside the function, so a generator expression
        // cannot be named `yield` and an async one cannot be named `await`. (A declaration's name
        // binds in the enclosing scope and follows the enclosing context's rules instead.)
        if is_expr {
            if let Some(n) = &name {
                if (is_generator && n == "yield") || (is_async && n == "await") {
                    return self.err(format!("'{n}' cannot name this function expression"));
                }
            }
        }
        let (sg, sa) = (self.in_generator, self.in_async);
        self.in_generator = is_generator;
        self.in_async = is_async;
        // An ordinary function body is not a super-property context (a nested arrow would inherit
        // from here, correctly seeing no super) — and it leaves a static block's await reservation.
        let ssuper = std::mem::replace(&mut self.super_prop_ok, false);
        let scall = std::mem::replace(&mut self.super_call_ok, false);
        let ssb = std::mem::replace(&mut self.in_static_block, false);
        let sargs = std::mem::replace(&mut self.no_arguments_refs, false);
        let sfi = std::mem::replace(&mut self.in_field_init, false);
        if self.ts.is_some() {
            self.ts_fn_start(start);
        }
        let params = self.parse_params_fn()?;
        let complex = params_complex(&params);
        let mut short = [""; 4];
        let names = param_names(&params, &mut short);
        let (body, is_strict) =
            self.parse_function_body(&names, !complex, false, is_expr && call_prefix)?;
        self.super_prop_ok = ssuper;
        self.super_call_ok = scall;
        self.in_static_block = ssb;
        self.no_arguments_refs = sargs;
        self.in_field_init = sfi;
        self.in_generator = sg;
        self.in_async = sa;
        let strict = is_strict || self.strict;
        // A function whose own body is strict ("use strict") also subjects its name and parameters
        // to the strict reserved-word rules (eval/arguments/yield/…), even in non-strict surroundings.
        if strict {
            if let Some(n) = &name {
                if is_strict_reserved_binding(n) {
                    return self.err(format!("'{n}' can't be a function name in strict mode"));
                }
            }
            for &pn in names.iter() {
                if is_strict_reserved_binding(pn) {
                    return self.err(format!("'{pn}' can't be a parameter name in strict mode"));
                }
            }
        }
        // Duplicate parameters are an error in strict mode, or whenever the list is non-simple
        // (defaults / rest / destructuring).
        if strict || complex {
            if let Some(dup) = duplicate_name(&names) {
                return self.err(format!("duplicate parameter name '{dup}'"));
            }
        }
        if let Some(dup) = body.params_lexical_clash(&names) {
            return self.err_semantic(format!("Identifier '{dup}' has already been declared"));
        }
        drop(names);
        let (body, lazy) = body.cells();
        let func = Function {
            scan: std::cell::Cell::new(0),
            hoist: std::cell::RefCell::new(None),
            body_used: std::cell::Cell::new(false),
            calls: std::cell::Cell::new(0),
            code: std::cell::OnceCell::new(),
            fn_maps: std::cell::OnceCell::new(),
            lazy_error: std::cell::OnceCell::new(),
            name: name.as_ref().map(String::from),
            params,
            body,
            lazy,
            is_arrow: false,
            is_strict: strict,
            expr_body: false,
            is_generator,
            is_async,
            is_method: false,
            fields: None,
            is_fn_expr: is_expr,
            source: self.src_slice(start, self.prev_end()),
        };
        // A function declaration/expression is never a derived constructor, so a `super(...)` call
        // in its body or parameters is an early SyntaxError.
        if self.saw_super_call {
            if let Some(msg) = early_errors::method_super_call_error_full(&func) {
                return self.err(msg);
            }
        }
        // Keep the lexer's interned name for the scope. Only the AST needs
        // an owned string. Check the declaration after all body errors.
        if site == FunctionSite::Labelled && (is_generator || is_async) {
            return self.err("a labelled function declaration must be a plain function");
        }
        if matches!(site, FunctionSite::Declaration { .. } | FunctionSite::Labelled) {
            let Some(name) = name else {
                return self.err("function statement requires a name");
            };
            // An Annex B substatement-position declaration binds in its own implicit block.
            if !matches!(site, FunctionSite::Declaration { single: true })
                && !scope_declare_fn(&mut self.decl_scopes, &name, is_async, is_generator, self.strict)
            {
                return self.err_semantic(format!("Identifier '{name}' has already been declared"));
            }
        }
        Ok(func)
    }

    // ----- classes ----------------------------------------------------------------------------

    /// Parse a run of `@decorator` prefixes (a class or class-element may carry several).
    fn parse_decorators(&mut self) -> Result<Vec<Expr>, ParseError> {
        let mut out = Vec::new();
        while self.is_punct("@") {
            self.advance();
            out.push(self.chained(Self::parse_decorator)?);
        }
        Ok(out)
    }

    /// A single decorator: `@( Expression )`, or a `DecoratorMemberExpression` (an identifier with a
    /// `.name`/`.#private` chain) optionally ending in one call `(...)`.
    fn parse_decorator(&mut self) -> Result<Expr, ParseError> {
        if self.is_punct("(") {
            self.advance();
            let e = self.parse_expr()?;
            self.expect_punct(")")?;
            return Ok(e);
        }
        if !matches!(self.cur(), Tok::Ident(_) | Tok::Keyword(_)) {
            return self.err("expected a decorator expression after '@'");
        }
        let mut expr = Expr::Ident(self.parse_property_name_ident()?);
        while self.eat_punct(".") {
            self.chain_link()?;
            let prop = self.parse_property_name_ident()?;
            expr = Expr::Member {
                obj: Box::new(expr),
                prop,
                optional: false,
            };
        }
        if self.ts.is_some() && self.is_punct("<") {
            self.ts_type_args()?;
        }
        if self.is_punct("(") {
            self.chain_link()?;
            let pos = self.call_pos();
            let args = self.parse_args()?;
            expr = Expr::Call {
                callee: Box::new(expr),
                args,
                optional: false,
                pos,
            };
        }
        Ok(expr)
    }

    fn parse_class(&mut self) -> Result<Class, ParseError> {
        let saved_no_in = std::mem::replace(&mut self.no_in, false);
        let result = self.parse_class_inner();
        self.no_in = saved_no_in;
        result
    }

    fn parse_class_inner(&mut self) -> Result<Class, ParseError> {
        let mut class_start = self.cur_start();
        let first = self.pos;
        let mut decorators = self.parse_decorators()?;
        if self.ts.is_some()
            && !decorators.is_empty()
            && self.is_ident_word("abstract")
            && first > 0
            && matches!(
                self.toks[first - 1].kind,
                Tok::Keyword(Keyword::Export | Keyword::Default)
            )
        {
            // Node (swc) rejects `export @dec abstract class` (decorators go before `export`).
            return self.err("Expected '{', got 'abstract'");
        }
        if self.ts.is_some() && decorators.is_empty() {
            if let Some((d, at)) = self.ts_take_decorators() {
                decorators = d;
                class_start = at;
            }
        }
        if self.ts.is_some() && self.is_ident_word("abstract") {
            self.ts_erase_abstract();
        }
        self.eat_kw("class");
        let name = if let Tok::Ident(n) = self.cur() {
            if n.starts_with('#') {
                return self.err("private names cannot be used as binding identifiers");
            }
            let n = n.as_str().to_owned();
            self.advance();
            // A class definition is always strict, so its name can't be a reserved word;
            // `await` is additionally reserved in modules, async bodies and static blocks.
            if is_strict_reserved_binding(&n) {
                return self.err(format!("'{n}' cannot be used as a class name"));
            }
            if n == "await" && (self.module || self.in_async || self.in_static_block) {
                return self.err("'await' cannot be used as a class name here");
            }
            Some(n)
        } else {
            None
        };
        // All class code — the heritage clause included — is strict mode.
        let saved = self.strict;
        self.strict = true;
        if self.ts.is_some() {
            let r = self.ts_class_heritage(false);
            if r.is_err() {
                self.strict = saved;
            }
            r?;
        }
        let superclass = if self.eat_kw("extends") {
            let mut sc = self.nested(Self::parse_lhs);
            if sc.is_ok() && self.ts.is_some() {
                if let Err(e) = self.ts_class_heritage(true) {
                    sc = Err(e);
                }
            }
            if sc.is_err() {
                self.strict = saved;
            }
            Some(Box::new(sc?))
        } else {
            None
        };
        self.expect_punct("{")?;
        let sderived = std::mem::replace(&mut self.in_derived_class, superclass.is_some());
        let scope = Rc::new(PrivateScope {
            names: std::cell::OnceCell::new(),
            parent: self.private_scope.take(),
        });
        self.private_scope = Some(scope.clone());
        let mut members = Vec::new();
        let r = (|| {
            while !self.is_punct("}") && !self.at_eof() {
                members.extend(self.parse_class_member()?);
            }
            Ok(())
        })();
        self.private_scope = scope.parent.clone();
        self.in_derived_class = sderived;
        self.strict = saved;
        r?;
        let _ = scope.names.set(
            members
                .iter()
                .filter_map(|m| match &m.key {
                    PropKey::Ident(n) if n.starts_with('#') => Some(n.clone()),
                    _ => None,
                })
                .collect(),
        );
        self.expect_punct("}")?;
        // The class constructor's `toString` is the whole class's source text.
        let class_src = self.src_slice(class_start, self.prev_end());
        let mut remap = None;
        for m in &mut members {
            if matches!(m.kind, MemberKind::Constructor) {
                if let Some(f) = &mut m.func {
                    if let Some(fm) = Rc::get_mut(f) {
                        if let (
                            FnSource::Range { start: from, .. },
                            FnSource::Range { start: to, .. },
                        ) = (&fm.source, &class_src)
                        {
                            remap = Some((*from, *to));
                        }
                        fm.source = class_src.clone();
                    }
                }
            }
        }
        if let (Some((from, to)), true) = (remap, self.ts.is_some()) {
            self.ts_remap_fn(from, to);
        }
        validate_class(&members, self.saw_super_call).map_err(|m| ParseError {
            at_eof: false,
            message: m,
            line: self.line(),
        })?;
        Ok(Class {
            name,
            superclass,
            members,
            decorators,
            source: class_src,
        })
    }

    /// True when the token `ahead` of the cursor ends a member head — i.e. the current contextual
    /// word (`static`/`get`/`set`/`async`) is actually the member *name*, not a modifier.
    fn next_is_member_terminator(&self, ahead: usize) -> bool {
        matches!(
            self.peek_kind(ahead),
            Tok::Punct(Punct::LParen) | Tok::Punct(Punct::Assign) | Tok::Punct(Punct::Semi) | Tok::Punct(Punct::RBrace)
        ) || (self.ts.is_some()
            && matches!(self.peek_kind(ahead), Tok::Punct(Punct::Question | Punct::Bang | Punct::Colon | Punct::Lt)))
    }

    /// A method's parameter list starts here (`(`, or TypeScript type parameters).
    fn at_params(&self) -> bool {
        self.is_punct("(") || (self.ts.is_some() && self.is_punct("<"))
    }

    fn parse_class_member(&mut self) -> Result<Vec<ClassMember>, ParseError> {
        if self.eat_punct(";") {
            return Ok(vec![]);
        }
        if self.ts.is_some() {
            return self.ts_class_member();
        }
        let decorators = self.parse_decorators()?;
        let mut is_static = false;
        if self.is_ident_word("static") && !self.cur_escaped() && !self.next_is_member_terminator(1)
        {
            self.advance();
            is_static = true;
        }
        self.parse_class_member_rest(decorators, is_static)
    }

    /// A class member after its decorators and `static`.
    fn parse_class_member_rest(
        &mut self,
        decorators: Vec<Expr>,
        is_static: bool,
    ) -> Result<Vec<ClassMember>, ParseError> {
        // `static { ... }` initialization block — a super-property context and function-like code
        // where `new.target` is valid (evaluates to undefined).
        // (get/set before a `*` is a *field* named get/set followed by a generator method.)
        if is_static && self.is_punct("{") {
            self.advance();
            let ssuper = std::mem::replace(&mut self.super_prop_ok, true);
            let scall = std::mem::replace(&mut self.super_call_ok, false);
            let snt = std::mem::replace(&mut self.allow_new_target, true);
            let ssb = std::mem::replace(&mut self.in_static_block, true);
            let sargs = std::mem::replace(&mut self.no_arguments_refs, true);
            // The block is function-like code: not generator/async, and a
            // break/continue/label boundary.
            let sg = std::mem::take(&mut self.in_generator);
            let sa = std::mem::take(&mut self.in_async);
            let sid = std::mem::take(&mut self.iter_depth);
            let ssd = std::mem::take(&mut self.switch_depth);
            let slabels = std::mem::take(&mut self.labels);
            let sil = std::mem::take(&mut self.iter_labels);
            self.next_scope_is_fn_boundary = true;
            let body = self.parse_block_body();
            self.in_generator = sg;
            self.in_async = sa;
            self.iter_depth = sid;
            self.switch_depth = ssd;
            self.labels = slabels;
            self.iter_labels = sil;
            self.super_prop_ok = ssuper;
            self.super_call_ok = scall;
            self.allow_new_target = snt;
            self.in_static_block = ssb;
            self.no_arguments_refs = sargs;
            let body = body?;
            let func = Function {
                scan: std::cell::Cell::new(0),
                hoist: std::cell::RefCell::new(None),
                body_used: std::cell::Cell::new(false),
                calls: std::cell::Cell::new(0),
                code: std::cell::OnceCell::new(),
                fn_maps: std::cell::OnceCell::new(),
                lazy_error: std::cell::OnceCell::new(),
                name: None,
                params: Vec::new(),
                body: std::cell::RefCell::new(Some(Rc::new(body))),
                lazy: std::cell::RefCell::new(None),
                is_arrow: false,
                is_strict: true,
                expr_body: false,
                is_generator: false,
                is_async: false,
                is_method: false,
                fields: None,
                is_fn_expr: false,
                source: FnSource::None,
            };
            return Ok(vec![ClassMember {
                key: PropKey::Ident(String::new()),
                kind: MemberKind::StaticBlock,
                is_static: true,
                func: Some(self.rc_fn(func)),
                value: None,
                decorators,
            }]);
        }
        // `accessor x = init;` (auto-accessor): desugar to a private backing field plus a getter and
        // setter that read/write it, reusing the ordinary class-element machinery.
        if self.is_ident_word("accessor") && !self.next_is_member_terminator(1) && !self.nl_at(1) {
            self.advance(); // `accessor`
            let key_idx = self.pos;
            let key = self.parse_prop_key()?;
            if self.ts.is_some() {
                self.ts_member_after_key(key_idx)?;
            }
            let init = if self.eat_punct("=") {
                Some(self.parse_assign()?)
            } else {
                None
            };
            self.consume_semicolon()?;
            return Ok(vec![ClassMember {
                key,
                kind: MemberKind::Accessor,
                is_static,
                func: None,
                value: init,
                decorators,
            }]);
        }
        // The MethodDefinition start (excludes `static`): `toString` source begins here.
        let member_start = self.cur_start();
        let mut kind = MemberKind::Method;
        if (self.is_ident_word("get") || self.is_ident_word("set"))
            && !self.cur_escaped()
            && !self.next_is_member_terminator(1)
            // `get` followed by `*` is a *field* named get and a generator method (ASI).
            && !matches!(self.peek_kind(1), Tok::Punct(Punct::Star))
        {
            kind = if self.is_ident_word("get") {
                MemberKind::Get
            } else {
                MemberKind::Set
            };
            self.advance();
        }
        let is_async = self.is_ident_word("async")
            && !self.cur_escaped()
            && !self.next_is_member_terminator(1)
            && !self.toks.get(self.pos + 1).is_some_and(|t| t.nl_before());
        if is_async {
            self.advance();
        }
        let is_generator = self.eat_punct("*");

        let key_idx = self.pos;
        let key = self.parse_prop_key()?;
        if self.ts.is_some() {
            self.ts_member_after_key(key_idx)?;
        }

        if self.at_params() {
            // Only a derived class's `constructor` body is a SuperCall context.
            let is_ctor = kind == MemberKind::Method && !is_static && key_is(&key, "constructor");
            let scall =
                std::mem::replace(&mut self.super_call_ok, is_ctor && self.in_derived_class);
            let func = self.parse_method_function_kind(is_generator, is_async, member_start);
            self.super_call_ok = scall;
            let mut func = func?;
            if matches!(kind, MemberKind::Get | MemberKind::Set) {
                check_accessor_arity(&func, kind == MemberKind::Get).map_err(|m| ParseError {
                    at_eof: false,
                    message: m,
                    line: self.line(),
                })?;
            }
            let kind = if kind == MemberKind::Method && !is_static && key_is(&key, "constructor") {
                // The class `constructor` is the class's [[Construct]] — not a mere method.
                func.is_method = false;
                MemberKind::Constructor
            } else {
                kind
            };
            Ok(vec![ClassMember {
                key,
                kind,
                is_static,
                func: Some(self.rc_fn(func)),
                value: None,
                decorators,
            }])
        } else {
            if kind != MemberKind::Method || is_async || is_generator {
                return self.err("expected '(' after the method name");
            }
            // Field declaration. A field initializer is a super-property context and function-like
            // code where `new.target` is valid (it evaluates to undefined).
            let value = if self.eat_punct("=") {
                let ssuper = std::mem::replace(&mut self.super_prop_ok, true);
                let scall = std::mem::replace(&mut self.super_call_ok, false);
                let snt = std::mem::replace(&mut self.allow_new_target, true);
                // `arguments` is an early error here, through arrows (whose bodies may be
                // parsed lazily, so the flag travels with them rather than a post-parse walk).
                let sargs = std::mem::replace(&mut self.no_arguments_refs, true);
                let sfi = std::mem::replace(&mut self.in_field_init, true);
                // Field initializers are their own function-like context: an enclosing async
                // function's [+Await] (or a generator's [+Yield]) does not apply. In modules
                // `await` stays reserved regardless.
                let sasync = std::mem::replace(&mut self.in_async, false);
                let sgen = std::mem::replace(&mut self.in_generator, false);
                let ssb = std::mem::replace(&mut self.in_static_block, false);
                let v = self.parse_assign();
                self.in_static_block = ssb;
                self.super_prop_ok = ssuper;
                self.super_call_ok = scall;
                self.allow_new_target = snt;
                self.no_arguments_refs = sargs;
                self.in_field_init = sfi;
                self.in_async = sasync;
                self.in_generator = sgen;
                Some(v?)
            } else {
                None
            };
            self.consume_semicolon()?;
            Ok(vec![ClassMember {
                key,
                kind: MemberKind::Field,
                is_static,
                func: None,
                value,
                decorators,
            }])
        }
    }

    fn parse_method_function(&mut self, start: u32) -> Result<Function, ParseError> {
        self.parse_method_function_kind(false, false, start)
    }

    fn parse_method_function_kind(
        &mut self,
        is_generator: bool,
        is_async: bool,
        start: u32,
    ) -> Result<Function, ParseError> {
        let (sg, sa) = (self.in_generator, self.in_async);
        self.in_generator = is_generator;
        self.in_async = is_async;
        // A method body (and any parameter default) is a super-property context. Whether it is a
        // SuperCall context was decided by the caller (only a derived class constructor is).
        let ssuper = std::mem::replace(&mut self.super_prop_ok, true);
        // A method body is a function boundary: it leaves a static block's `await` and
        // `arguments` reservations.
        let ssb = std::mem::replace(&mut self.in_static_block, false);
        let sargs = std::mem::replace(&mut self.no_arguments_refs, false);
        let sfi = std::mem::replace(&mut self.in_field_init, false);
        if self.ts.is_some() {
            self.ts_fn_start(start);
        }
        let params = self.parse_params_fn()?;
        // A method has UniqueFormalParameters: duplicate parameter names are always an error.
        let mut short = [""; 4];
        let names = param_names(&params, &mut short);
        if let Some(dup) = duplicate_name(&names) {
            self.in_generator = sg;
            self.in_async = sa;
            self.super_prop_ok = ssuper;
            self.in_static_block = ssb;
            self.no_arguments_refs = sargs;
            self.in_field_init = sfi;
            return self.err(format!("duplicate parameter name '{dup}'"));
        }
        let (body, is_strict) = self.parse_function_body(&names, !params_complex(&params), false, false)?;
        self.super_prop_ok = ssuper;
        self.in_static_block = ssb;
        self.no_arguments_refs = sargs;
        self.in_field_init = sfi;
        self.in_generator = sg;
        self.in_async = sa;
        if let Some(dup) = body.params_lexical_clash(&names) {
            return self.err_semantic(format!("Identifier '{dup}' has already been declared"));
        }
        drop(names);
        let (body, lazy) = body.cells();
        Ok(Function {
            scan: std::cell::Cell::new(0),
            hoist: std::cell::RefCell::new(None),
            body_used: std::cell::Cell::new(false),
            calls: std::cell::Cell::new(0),
            code: std::cell::OnceCell::new(),
            fn_maps: std::cell::OnceCell::new(),
            lazy_error: std::cell::OnceCell::new(),
            name: None,
            params,
            body,
            lazy,
            is_arrow: false,
            is_strict: is_strict || self.strict,
            expr_body: false,
            is_generator,
            is_async,
            is_method: true,
            fields: None,
            is_fn_expr: false,
            source: self.src_slice(start, self.prev_end()),
        })
    }

    fn parse_accessor_function(
        &mut self,
        is_get: bool,
        start: u32,
    ) -> Result<Function, ParseError> {
        let f = self.parse_method_function(start)?;
        check_accessor_arity(&f, is_get).map_err(|m| ParseError {
            at_eof: false,
            message: m,
            line: self.line(),
        })?;
        self.check_object_method_bindings(&f)?;
        Ok(f)
    }

    /// The method body can introduce strict mode after its bindings were parsed.
    fn check_object_method_bindings(&self, f: &Function) -> Result<(), ParseError> {
        if f.is_strict && !self.strict {
            for &n in param_names(&f.params, &mut [""; 4]).iter() {
                if is_strict_reserved_binding(n) {
                    return self.err(format!("'{n}' cannot be used as a binding in strict mode"));
                }
            }
        }
        Ok(())
    }

    fn parse_params(&mut self) -> Result<Vec<Param>, ParseError> {
        if self.ts.is_some() && self.is_punct("<") {
            self.ts_type_params()?;
        }
        self.expect_punct("(")?;
        let saved_in_params = self.in_params;
        self.in_params = true;
        let saved_no_in = std::mem::replace(&mut self.no_in, false);
        let result = self.parse_params_inner();
        self.no_in = saved_no_in;
        self.in_params = saved_in_params;
        result
    }

    /// Parameters of a non-arrow function: default expressions are inside the function for
    /// `new.target` purposes (an arrow's parameters instead see the enclosing context).
    fn parse_params_fn(&mut self) -> Result<Vec<Param>, ParseError> {
        self.fn_depth += 1;
        self.nonarrow_fn_depth += 1;
        let r = self.parse_params();
        self.fn_depth -= 1;
        self.nonarrow_fn_depth -= 1;
        r
    }

    fn parse_params_inner(&mut self) -> Result<Vec<Param>, ParseError> {
        if self.ts.is_some() {
            return self.ts_params_inner();
        }
        let mut params = Vec::new();
        while !self.is_punct(")") {
            let rest = self.eat_punct("...");
            let pattern = self.parse_binding_pattern()?;
            let default = if !rest && self.eat_punct("=") {
                // A default can start another arrow's parameter list before
                // either body or any unary operand has been entered.
                Some(self.nested(Self::parse_assign)?)
            } else {
                None
            };
            let more = !rest && self.eat_punct(",");
            let param = Param { pattern, default: default.map(Box::new), rest };
            push_node(&mut params, param, !more);
            if !more {
                break;
            }
        }
        self.expect_punct(")")?;
        Ok(params)
    }

    fn lazy_context(&self, is_arrow: bool) -> LazyCtx {
        LazyCtx {
            strict: self.strict,
            in_generator: self.in_generator,
            in_async: self.in_async,
            module: self.module,
            allow_new_target: !is_arrow || self.nonarrow_fn_depth > 0 || self.allow_new_target,
            super_prop_ok: self.super_prop_ok,
            super_call_ok: self.super_call_ok,
            in_derived_class: self.in_derived_class,
            no_arguments_refs: self.no_arguments_refs,
            in_field_init: self.in_field_init,
        }
    }

    /// Parse a `{ ... }` function body, or — when bodies are lazy — skip it: walk the tokens to
    /// the matching `}` (the lexer has already resolved strings, templates, regexes and comments,
    /// so a brace count is exact) and record the range with the context the body inherits, for
    /// [`parse_lazy_body`] on first call. `call_prefix` says the function is an expression sitting
    /// after `(`/`!`/…: with a call right after the body it is an IIFE, parsed eagerly since it
    /// runs at load anyway.
    fn parse_function_body(
        &mut self,
        params: &[&str],
        params_simple: bool,
        is_arrow: bool,
        call_prefix: bool,
    ) -> Result<(Body, bool), ParseError> {
        let skimmed = self.is_punct("{")
            && matches!(self.toks.get(self.pos + 1).map(|t| &t.kind), Some(Tok::Skim));
        if skimmed {
            return self.parse_skimmed_body(params, params_simple, is_arrow, call_prefix);
        }
        self.parse_function_body_in(params, params_simple, is_arrow, call_prefix, None)
    }

    /// [`parse_function_body`](Parser::parse_function_body) for a body the lexer kept no tokens
    /// for (`{`, [`Tok::Skim`], `}`): re-lex its range into a token list of its own, parse the
    /// body from that list as if it had been in the stream, then resume after the closing `}`.
    /// A range of [`SKIM_MIN_BYTES`] or more is skimmed in turn, so the nested function bodies
    /// of a huge body are re-lexed one at a time as the parse reaches them. The tokens are
    /// dropped again when the body is done.
    fn parse_skimmed_body(
        &mut self,
        params: &[&str],
        params_simple: bool,
        is_arrow: bool,
        call_prefix: bool,
    ) -> Result<(Body, bool), ParseError> {
        let open = self.pos;
        let stub = &self.toks[open + 1];
        let (start, end, line) = (stub.start, stub.end, stub.line());
        let after = |i: usize| self.toks.get(i).map(|t| &t.kind);
        let tail = (
            matches!(after(open + 3), Some(Tok::Punct(Punct::LParen))),
            matches!(after(open + 3), Some(Tok::Punct(Punct::RParen)))
                && matches!(after(open + 4), Some(Tok::Punct(Punct::LParen | Punct::Dot))),
        );
        let (s, e) = self
            .src
            .byte_range(start, end)
            .expect("skimmed range lies inside the lexed source");
        let opts = LexOpts {
            offset: start,
            skim_min_depth: ((e - s) as usize >= SKIM_MIN_BYTES).then_some(0),
            ..LexOpts::default()
        };
        let pieces = self
            .src
            .src
            .pieces(s as usize, e as usize)
            .expect("skimmed range lies inside the source");
        let lexed = tokenize_pieces_with(&pieces, !self.module, line, opts, &mut self.lex_scratch)
            .map_err(|e| ParseError {
                message: e.message,
                line: e.line,
                at_eof: false,
            })?;
        let outer_toks = std::mem::replace(&mut self.toks, Rc::new(lexed.tokens));
        let outer_tables = std::mem::take(&mut self.bracket_tables);
        self.pos = 0;
        let result = self.parse_function_body_in(params, params_simple, is_arrow, call_prefix, Some(tail));
        let body_toks = std::mem::replace(&mut self.toks, outer_toks);
        if let Ok(tokens) = Rc::try_unwrap(body_toks) {
            self.lex_scratch.recycle(tokens);
        }
        self.bracket_tables = outer_tables;
        self.pos = open + 3;
        result
    }

    /// The body of [`parse_function_body`](Parser::parse_function_body) over the current token
    /// list. `tail` is `(`-follows and `)`-then-`(`/`.`-follows for the closing brace when the
    /// list holds only the body (see [`parse_skimmed_body`](Parser::parse_skimmed_body)).
    fn parse_function_body_in(
        &mut self,
        params: &[&str],
        params_simple: bool,
        is_arrow: bool,
        call_prefix: bool,
        tail: Option<(bool, bool)>,
    ) -> Result<(Body, bool), ParseError> {
        self.expect_punct("{")?;
        let open = self.pos - 1;
        let saved_strict = self.strict;
        let inner_strict = self.prologue_has_use_strict(self.pos);
        // A function with a non-simple parameter list (defaults / rest / destructuring) can't apply a
        // `"use strict"` directive to its own body.
        if inner_strict && !params_simple {
            return self.err(
                "illegal 'use strict' directive in a function with a non-simple parameter list",
            );
        }
        if inner_strict {
            self.strict = true;
        }
        let ctx = self.lazy_context(is_arrow);
        let private_scope = self.private_scope.clone();
        let mut skipped = None;
        if self.lazy && !(self.eager_outermost && self.fn_depth == 0) {
            // Validation already walks to the matching brace. Avoid first indexing
            // the entire body just to discover that same token. Keep lookahead
            // for likely IIFEs and inside eager functions, where speculatively
            // checking each nested immediate call would repeat work at every level.
            let validate_first = self.check_skipped && tail.is_none()
                && (self.checking || (self.fn_depth == 0 && !call_prefix));
            let mut checked = if validate_first { self.preparse_body(open, params) } else { None };
            let close = if let Some(done) = &checked {
                Some(done.close)
            } else if tail.is_some() && self.toks.len() >= 3
                && matches!(self.toks[self.toks.len() - 2].kind, Tok::Punct(Punct::RBrace))
            {
                Some(self.toks.len() - 2)
            } else {
                self.matching_brace(open)
            };
            if let Some(close) = close {
                let next = |i: usize| self.toks.get(i).map(|t| &t.kind);
                let called_after = match tail {
                    Some((call, wrapped_call)) => call || (call_prefix && wrapped_call),
                    None => {
                        matches!(next(close + 1), Some(Tok::Punct(Punct::LParen)))
                            || (call_prefix
                                && matches!(next(close + 1), Some(Tok::Punct(Punct::RParen)))
                                && matches!(next(close + 2), Some(Tok::Punct(Punct::LParen | Punct::Dot))))
                    }
                };
                // A body checked only for its early errors keeps no AST, even an IIFE's.
                if !called_after || self.checking {
                    let (start, end) = self
                        .src
                        .byte_range(self.toks[open].start, self.toks[close].end)
                        .expect("brace tokens lie inside the lexed source");
                    let lazy = LazyBody {
                        #[cfg(feature = "compiler")]
                        pins: Default::default(),
                        src: self.src.src.clone(),
                        start,
                        end,
                        line: self.toks[open].line(),
                        html_comments: !self.module,
                        ctx,
                        private_scope: self.private_scope.clone(),
                        aot: None,
                        body_cache: crate::snapshot::current_body_cache(),
                    };
                    if !self.check_skipped {
                        self.pos = close + 1;
                        self.strict = saved_strict;
                        return Ok((Body::Lazy(lazy, None), ctx.strict));
                    }
                    if !validate_first {
                        // On a re-lex the entire token list must be consumed.
                        checked = self.preparse_body(open, params).filter(|done| done.close == close);
                    }
                    if let Some(done) = checked {
                        self.pos = close + 1;
                        self.next_scope_is_fn_boundary = false;
                        if !done.private.is_empty() {
                            self.pending_private.push(PendingPrivate {
                                scope: self.private_scope.clone(),
                                names: done.private,
                                line: lazy.line,
                            });
                        }
                        self.strict = saved_strict;
                        return Ok((Body::Lazy(lazy, done.clash), ctx.strict));
                    }
                    skipped = Some(lazy);
                }
            }
        }
        // If syntax-only validation was inconclusive, check each statement
        // with the full parser and discard its AST as soon as it is checked.
        let saved_lazy = self.lazy;
        let saved_checking = self.checking;
        if skipped.is_some() {
            self.checking = true;
        }
        // A function body is a fresh context for return/break/continue and labels.
        let (siter, sswitch) = (self.iter_depth, self.switch_depth);
        let slabels = std::mem::take(&mut self.labels);
        let saved_in_params = self.in_params;
        self.in_params = false;
        self.fn_depth += 1;
        if !is_arrow {
            self.nonarrow_fn_depth += 1;
        }
        self.iter_depth = 0;
        self.switch_depth = 0;
        self.next_scope_is_fn_boundary = true;
        let body = match &skipped {
            Some(lazy) => self.check_block_body(lazy.line, params).map(Err),
            None => self.parse_block_body().map(Ok),
        };
        self.checking = saved_checking;
        self.fn_depth -= 1;
        if !is_arrow {
            self.nonarrow_fn_depth -= 1;
        }
        self.iter_depth = siter;
        self.switch_depth = sswitch;
        self.labels = slabels;
        self.in_params = saved_in_params;
        let body = body?;
        let result_strict = self.strict;
        self.strict = saved_strict;
        let body = match body {
            Ok(body) => body,
            Err(clash) => {
                let lazy = skipped.expect("checked bodies are skipped");
                return Ok((Body::Lazy(lazy, clash), result_strict));
            }
        };
        if saved_lazy {
            let close = self.pos - 1;
            let (start, end) = self
                .src
                .byte_range(self.toks[open].start, self.toks[close].end)
                .expect("brace tokens lie inside the lexed source");
            let lazy = LazyBody {
                #[cfg(feature = "compiler")]
                pins: Default::default(),
                src: self.src.src.clone(),
                start,
                end,
                line: self.toks[open].line(),
                html_comments: !self.module,
                ctx,
                private_scope,
                aot: None,
                body_cache: crate::snapshot::current_body_cache(),
            };
            return Ok((Body::Reloadable(lazy, body), result_strict));
        }
        Ok((Body::Eager(body), result_strict))
    }

    /// Parse a function body only for its early errors, dropping each statement once checked.
    /// Return the first lexical binding that conflicts with a parameter, if any.
    fn check_block_body(&mut self, line: u32, params: &[&str]) -> Result<Option<String>, ParseError> {
        self.push_decl_scope();
        let mut unresolved = Vec::new();
        let r = (|| {
            while !self.is_punct("}") && !self.at_eof() {
                let stmt = self.parse_stmt()?;
                if !self.may_have_private {
                    continue;
                }
                // The private-name check [`parse_lazy_body`] runs: names a class inside the body
                // declares resolve now; the rest wait in `pending_private` until the enclosing
                // classes are complete.
                let outer =
                    PN_UNRESOLVED.with(|u| u.replace(Some(std::mem::take(&mut unresolved))));
                let r = pn_stmt(&stmt, &mut Vec::new());
                unresolved = PN_UNRESOLVED.with(|u| u.replace(outer)).unwrap_or_default();
                r.map_err(|message| ParseError {
                    at_eof: false,
                    message,
                    line,
                })?;
            }
            self.expect_punct("}")
        })();
        let clash = r.map(|()| {
            let scope = self.decl_scopes.active().last().expect("function body scope");
            scope.parameter_clash(params.iter().copied()).map(str::to_owned)
        });
        self.pop_decl_scope();
        let clash = clash?;
        if !unresolved.is_empty() {
            self.pending_private.push(PendingPrivate {
                scope: self.private_scope.clone(),
                names: unresolved,
                line,
            });
        }
        Ok(clash)
    }

    fn resolve_pending_private(&mut self) -> Result<(), ParseError> {
        for p in std::mem::take(&mut self.pending_private) {
            let st = p
                .scope
                .as_ref()
                .map(PrivateScope::visible_names)
                .unwrap_or_default();
            if let Some(n) = p.names.iter().find(|n| !pn_declared(&st, n)) {
                return Err(ParseError {
                    at_eof: false,
                    message: format!("Private name '{n}' is not declared in an enclosing class"),
                    line: p.line,
                });
            }
        }
        Ok(())
    }

    // ----- arrow functions --------------------------------------------------------------------

    fn parse_arrow(&mut self, is_async: bool) -> Result<Expr, ParseError> {
        let start = self.cur_start();
        let call_prefix = self.call_prefix_before(self.pos);
        if is_async {
            self.advance();
        }
        // Both forms use BindingIdentifier with the same Await context.
        let sa = self.in_async;
        self.in_async = sa || is_async;
        let params = if matches!(self.cur(), Tok::Ident(_)) {
            self.parse_binding_ident().map(|pattern| vec![Param {
                pattern,
                default: None,
                rest: false,
            }])
        } else {
            self.parse_params()
        };
        self.in_async = sa;
        let params = params?;
        self.expect_punct("=>")?;
        self.finish_arrow(params, is_async, start, call_prefix)
    }

    fn finish_arrow(
        &mut self,
        params: Vec<Param>,
        is_async: bool,
        start: u32,
        call_prefix: bool,
    ) -> Result<Expr, ParseError> {
        // Arrow parameters must always be unique (the list is treated as if it had a `[+Strict]`).
        let mut short = [""; 4];
        let names = param_names(&params, &mut short);
        if let Some(dup) = duplicate_name(&names) {
            return self.err(format!("duplicate parameter name '{dup}'"));
        }
        // Arrow parameters inherit Yield, but neither a block nor an
        // expression body is a generator. Record that in the lazy context too.
        let sg = std::mem::replace(&mut self.in_generator, false);
        let sa = self.in_async;
        self.in_async = is_async;
        // An arrow body is a function boundary for a static block's `await` reservation
        // (the parameters, parsed by the caller, are not).
        let ssb = std::mem::replace(&mut self.in_static_block, false);
        let result = if self.is_punct("{") {
            let (body, is_strict) =
                self.parse_function_body(&names, !params_complex(&params), true, call_prefix)?;
            // A body-level lexical may not redeclare a parameter name.
            if let Some(dup) = body.params_lexical_clash(&names) {
                self.in_generator = sg;
                self.in_async = sa;
                self.in_static_block = ssb;
                return self.err_semantic(format!("Identifier '{dup}' has already been declared"));
            }
            // A "use strict" body subjects the parameter names to the strict binding rules.
            if is_strict && !self.strict {
                for &n in names.iter() {
                    if is_strict_reserved_binding(n) {
                        return self
                            .err(format!("'{n}' cannot be used as a binding in strict mode"));
                    }
                }
            }
            drop(names);
            let (body, lazy) = body.cells();
            Function {
                scan: std::cell::Cell::new(0),
                hoist: std::cell::RefCell::new(None),
                body_used: std::cell::Cell::new(false),
                calls: std::cell::Cell::new(0),
                code: std::cell::OnceCell::new(),
                fn_maps: std::cell::OnceCell::new(),
                lazy_error: std::cell::OnceCell::new(),
                name: None,
                params,
                body,
                lazy,
                is_arrow: true,
                is_strict: is_strict || self.strict,
                expr_body: false,
                is_generator: false,
                is_async,
                is_method: false,
                fields: None,
                is_fn_expr: false,
                source: self.src_slice(start, self.prev_end()),
            }
        } else {
            drop(names);
            let expression_start = self.cur_start();
            let expression_line = self.toks[self.pos].line();
            let ctx = self.lazy_context(true);
            let private_scope = self.private_scope.clone();
            let saved_in_params = std::mem::replace(&mut self.in_params, false);
            let expr = self.nested(Self::parse_assign);
            self.in_params = saved_in_params;
            let expr = expr?;
            let lazy = if self.lazy {
                let (start, end) = self
                    .src
                    .byte_range(expression_start, self.prev_end())
                    .expect("expression tokens lie inside the lexed source");
                Some(Box::new(LazyBody {
                    #[cfg(feature = "compiler")]
                    pins: Default::default(),
                    src: self.src.src.clone(),
                    start,
                    end,
                    line: expression_line,
                    html_comments: !self.module,
                    ctx,
                    private_scope,
                    aot: None,
                    body_cache: crate::snapshot::current_body_cache(),
                }))
            } else {
                None
            };
            Function {
                scan: std::cell::Cell::new(0),
                hoist: std::cell::RefCell::new(None),
                body_used: std::cell::Cell::new(false),
                calls: std::cell::Cell::new(0),
                code: std::cell::OnceCell::new(),
                fn_maps: std::cell::OnceCell::new(),
                lazy_error: std::cell::OnceCell::new(),
                name: None,
                params,
                body: std::cell::RefCell::new(Some(Rc::new(vec![Stmt::Return(Some(expr))]))),
                lazy: std::cell::RefCell::new(lazy),
                is_arrow: true,
                is_strict: self.strict,
                expr_body: true,
                is_generator: false,
                is_async,
                is_method: false,
                fields: None,
                is_fn_expr: false,
                source: self.src_slice(start, self.prev_end()),
            }
        };
        self.in_generator = sg;
        self.in_async = sa;
        self.in_static_block = ssb;
        Ok(Expr::Func(self.rc_fn(result)))
    }

    /// Index of the `}` matching the `{` at `open`.
    fn matching_brace(&self, open: usize) -> Option<usize> {
        if matches!(self.toks.get(open).map(|t| &t.kind), Some(Tok::Punct(Punct::LBrace))) {
            let mut table = self.bracket_tables.borrow_mut();
            if let Some(&close) = table.body_ends.get(&open) {
                return Some(close);
            }
            let close = table.lookup(&self.toks, open);
            if !table.mismatched {
                return close;
            }
            // Brackets of another kind interleave unevenly: braces alone must be matched.
        }
        let mut depth = 0i32;
        for (i, t) in self.toks.iter_from(open).enumerate() {
            match &t.kind {
                Tok::Punct(Punct::LBrace) => depth += 1,
                Tok::Punct(Punct::RBrace) => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(open + i);
                    }
                }
                Tok::Eof => return None,
                _ => {}
            }
        }
        None
    }

    /// Index of the `)` matching the `(` at `open`, scanning balanced brackets.
    fn matching_paren(&self, open: usize) -> Option<usize> {
        self.bracket_tables.borrow_mut().matching_paren(&self.toks, open)
    }
}

fn scan_paren(toks: &TokVec, open: usize, limit: usize) -> Option<usize> {
    let mut depth = 0i32;
    for (i, t) in toks.iter_from(open).take(limit).enumerate() {
        match &t.kind {
            Tok::Punct(Punct::LParen) | Tok::Punct(Punct::LBracket) | Tok::Punct(Punct::LBrace) => depth += 1,
            Tok::Punct(Punct::RParen) | Tok::Punct(Punct::RBracket) | Tok::Punct(Punct::RBrace) => {
                depth -= 1;
                if depth == 0 {
                    return Some(open + i);
                }
            }
            Tok::Eof => return None,
            _ => {}
        }
    }
    None
}

/// A member expression can have property, index and tagged template
/// suffixes even as the operand of `new`. Calls and optional chains belong
/// to the enclosing expression. Both parsers make that decision here.
#[derive(Clone, Copy)]
enum Suffix {
    Dot,
    Index,
    Template,
    Call,
    Optional,
    Type,
}

#[inline(always)]
fn suffix(tok: &Tok, calls: bool, typed: bool, member_depth: &mut Option<u32>, depth: &mut u32) -> Option<Suffix> {
    let tail = match tok {
        Tok::Punct(Punct::Dot) => return Some(Suffix::Dot),
        Tok::Punct(Punct::LBracket) => return Some(Suffix::Index),
        Tok::Template(_) => return Some(Suffix::Template),
        Tok::Punct(Punct::LParen) if calls => Suffix::Call,
        Tok::Punct(Punct::OptChain) if calls => Suffix::Optional,
        Tok::Punct(Punct::Bang | Punct::Lt) if calls && typed => Suffix::Type,
        _ => return None,
    };
    // A chain of calls has its own nesting budget. The caller has
    // already checked the just-finished member chain and this link.
    if let Some(base) = member_depth.take() {
        *depth = base + 1;
    }
    Some(tail)
}

#[inline]
fn expression_end(tok: &Tok) -> bool {
    matches!(
        tok,
        Tok::Punct(Punct::Comma | Punct::Semi | Punct::Colon | Punct::RParen | Punct::RBrace | Punct::RBracket)
            | Tok::Eof
    )
}

enum AssignHead {
    Arrow(bool),
    Atom,
    Postfix,
}

/// Decide from a single lookahead whether an arrow starts here, or
/// whether the first operand starts with a plain primary. In the latter
/// case there's no prefix operator. Keep the normal primary checks and
/// parse suffixes and updates unless a delimiter rules them out.
#[inline]
fn assignment_head(
    toks: &TokVec,
    pos: usize,
    typed: bool,
    matching_paren: impl FnOnce(usize) -> Option<usize>,
) -> Option<AssignHead> {
    let first = &toks[pos];
    let next = toks.get(pos + 1)?;
    // Skip the matching-bracket walk when the group cannot start a
    // parameter list. A grouped expression can enclose an entire script.
    // Leave type annotations and contextual keywords to the grammar.
    let params = |open: usize| {
        if !typed {
            match &toks.get(open + 1)?.kind {
                Tok::Punct(Punct::LParen) | Tok::Keyword(Keyword::Function | Keyword::Class) => return None,
                _ => {}
            }
        }
        matching_paren(open)
    };
    let arrow_after = |last: usize, is_async| {
        let arrow = toks.get(last + 1)?;
        (matches!(arrow.kind, Tok::Punct(Punct::Arrow)) && !arrow.nl_before())
            .then_some(AssignHead::Arrow(is_async))
    };
    match &first.kind {
        Tok::Ident(name) => {
            if !next.nl_before() {
                match next.kind {
                    // In "async =>" the parameter happens to be named async.
                    Tok::Punct(Punct::Arrow) => return Some(AssignHead::Arrow(false)),
                    Tok::Ident(_) | Tok::Punct(Punct::LParen) if name == "async" && !first.escaped() => {
                        let last = if matches!(next.kind, Tok::Ident(_)) {
                            pos + 1
                        } else {
                            params(pos + 1)?
                        };
                        return arrow_after(last, true);
                    }
                    _ => {}
                }
            }
            if matches!(name.as_str(), "yield" | "await") || name.starts_with('#') {
                return None;
            }
        }
        Tok::Punct(Punct::LParen) => return arrow_after(params(pos)?, false),
        Tok::Num(_) | Tok::Str(_) | Tok::BigInt(_) | Tok::Data(_)
        | Tok::Keyword(Keyword::This | Keyword::True | Keyword::False | Keyword::Null) => {}
        _ => return None,
    }
    if typed {
        None
    } else if expression_end(&next.kind) {
        Some(AssignHead::Atom)
    } else {
        Some(AssignHead::Postfix)
    }
}

#[inline]
fn binary_op(token: &Token, no_in: bool) -> Option<(BinaryOp, u8)> {
    let op = match token.kind {
        Tok::Punct(p) => BinaryOp::Punct(p),
        Tok::Keyword(Keyword::Instanceof) if !token.escaped() => BinaryOp::Instanceof,
        Tok::Keyword(Keyword::In) if !no_in && !token.escaped() => BinaryOp::In,
        _ => return None,
    };
    Some((op, op.precedence()?))
}

fn is_valid_assign_target(e: &Expr) -> bool {
    matches!(e, Expr::Ident(_) | Expr::Member { .. } | Expr::Index { .. })
}

/// Whether an array/object literal is a valid *destructuring assignment* pattern. Unlike a binding
/// pattern (see `expr_to_pattern`), an object `AssignmentRestProperty` target may be any simple
/// `LeftHandSideExpression` (e.g. a member expression) — never a nested pattern — and
/// element/property targets may be member expressions too.
fn valid_assignment_pattern(e: &Expr) -> bool {
    fn simple(e: &Expr) -> bool {
        matches!(
            e,
            Expr::Ident(_)
                | Expr::Member {
                    optional: false,
                    ..
                }
                | Expr::Index {
                    optional: false,
                    ..
                }
        )
    }
    fn target_ok(e: &Expr) -> bool {
        simple(e) || valid_assignment_pattern(e)
    }
    match e {
        Expr::Array(elems) => elems.iter().enumerate().all(|(idx, el)| match el {
            ArrayElem::Hole => true,
            ArrayElem::Spread(t) => {
                // A rest element must be last (the parser's Seq wrapper marks one followed
                // by a comma) and can't carry a default.
                idx == elems.len() - 1
                    && !matches!(t, Expr::Seq(_) | Expr::Assign { op: "=", .. })
                    && target_ok(t)
            }
            ArrayElem::Item(Expr::Assign {
                op: "=", target, ..
            }) => target_ok(target),
            ArrayElem::Item(t) => target_ok(t),
        }),
        Expr::Object(props) => props.iter().enumerate().all(|(idx, p)| match p {
            PropDef::KeyValue { value, .. }
            | PropDef::Cover { value, .. }
            | PropDef::Proto(value) => match value {
                Expr::Assign {
                    op: "=", target, ..
                } => target_ok(target),
                v => target_ok(v),
            },
            // AssignmentRestProperty: last, and a simple target (never a nested pattern).
            PropDef::Spread(t) => idx == props.len() - 1 && simple(t),
            _ => false,
        }),
        _ => false,
    }
}

/// Whether a destructuring assignment pattern targets `eval`/`arguments` (a strict-mode
/// SyntaxError). Walks target positions only, not keys or defaults.
fn pattern_strict_banned(e: &Expr) -> bool {
    let banned = |n: &str| n == "eval" || n == "arguments";
    match e {
        Expr::Ident(n) => banned(n),
        Expr::Array(elems) => elems.iter().any(|el| match el {
            ArrayElem::Hole => false,
            ArrayElem::Spread(t) => pattern_strict_banned(t),
            ArrayElem::Item(Expr::Assign {
                op: "=", target, ..
            }) => pattern_strict_banned(target),
            ArrayElem::Item(t) => pattern_strict_banned(t),
        }),
        Expr::Object(props) => props.iter().any(|p| match p {
            PropDef::KeyValue {
                value: Expr::Assign {
                    op: "=", target, ..
                },
                ..
            }
            | PropDef::Cover {
                value: Expr::Assign {
                    op: "=", target, ..
                },
                ..
            } => pattern_strict_banned(target),
            PropDef::KeyValue { value, .. } => pattern_strict_banned(value),
            PropDef::Proto(Expr::Assign {
                op: "=", target, ..
            }) => pattern_strict_banned(target),
            PropDef::Proto(v) => pattern_strict_banned(v),
            PropDef::Spread(t) => pattern_strict_banned(t),
            _ => false,
        }),
        _ => false,
    }
}

/// Whether a reinterpreted assignment pattern contains a CoverInitializedName in a
/// *non-pattern* position (e.g. the member base in `[{a = 0}.x] = []`) — a SyntaxError the
/// blanket cover-forgiveness must not absorb.
fn pattern_has_stray_cover(e: &Expr) -> bool {
    // Generic-expression positions: any object literal with a Cover prop (at any depth) is bad.
    fn generic(e: &Expr) -> bool {
        crate::eval::expr_contains(e, |x| {
            matches!(x, Expr::Object(props)
                if props.iter().any(|p| matches!(p, PropDef::Cover { .. })))
        })
    }
    fn target(t: &Expr) -> bool {
        match t {
            Expr::Array(_) | Expr::Object(_) => pattern_has_stray_cover(t),
            other => generic(other),
        }
    }
    match e {
        Expr::Array(elems) => elems.iter().any(|el| match el {
            ArrayElem::Hole => false,
            ArrayElem::Spread(t) => target(t),
            ArrayElem::Item(Expr::Assign {
                op: "=",
                target: t,
                value,
            }) => target(t) || generic(value),
            ArrayElem::Item(t) => target(t),
        }),
        Expr::Object(props) => props.iter().any(|p| match p {
            PropDef::KeyValue {
                value:
                    Expr::Assign {
                        op: "=",
                        target: t,
                        value,
                    },
                ..
            }
            | PropDef::Cover {
                value:
                    Expr::Assign {
                        op: "=",
                        target: t,
                        value,
                    },
                ..
            }
            | PropDef::Proto(Expr::Assign {
                op: "=",
                target: t,
                value,
            }) => target(t) || generic(value),
            PropDef::KeyValue { value, .. } | PropDef::Proto(value) => target(value),
            PropDef::Spread(t) => target(t),
            _ => false,
        }),
        _ => false,
    }
}

fn is_valid_assign_pattern(e: &Expr) -> bool {
    match e {
        Expr::Ident(_) => true,
        Expr::Member {
            optional: false, ..
        }
        | Expr::Index {
            optional: false, ..
        } => true,
        Expr::Array(elems) => elems.iter().enumerate().all(|(idx, el)| match el {
            ArrayElem::Hole => true,
            ArrayElem::Spread(t) => {
                idx == elems.len() - 1
                    && !matches!(t, Expr::Assign { op: "=", .. })
                    && is_valid_assign_pattern(t)
            }
            ArrayElem::Item(Expr::Assign {
                op: "=", target, ..
            }) => is_valid_assign_pattern(target),
            ArrayElem::Item(t) => is_valid_assign_pattern(t),
        }),
        Expr::Object(props) => props.iter().enumerate().all(|(idx, p)| match p {
            PropDef::KeyValue {
                value: Expr::Assign {
                    op: "=", target, ..
                },
                ..
            }
            | PropDef::Cover {
                value: Expr::Assign {
                    op: "=", target, ..
                },
                ..
            } => is_valid_assign_pattern(target),
            PropDef::KeyValue { value, .. } => is_valid_assign_pattern(value),
            // `__proto__: t` as a pattern is a plain keyed target (`t` may itself carry a default).
            PropDef::Proto(Expr::Assign {
                op: "=", target, ..
            }) => is_valid_assign_pattern(target),
            PropDef::Proto(value) => is_valid_assign_pattern(value),
            // Rest must be last and its target must not be a nested pattern.
            PropDef::Spread(t) => {
                idx == props.len() - 1
                    && !matches!(t, Expr::Array(_) | Expr::Object(_))
                    && is_valid_assign_pattern(t)
            }
            _ => false,
        }),
        _ => false,
    }
}

fn key_is(key: &PropKey, name: &str) -> bool {
    match key {
        PropKey::Ident(s) => s == name,
        PropKey::Str(s) => &**s == name,
        _ => false,
    }
}

/// Class early errors: at most one constructor, no `#constructor`, and each private name is declared
/// once (a get/set accessor pair for the same name being the only exception).
fn validate_class(members: &[ClassMember], saw_super_call: bool) -> Result<(), String> {
    let mut ctor_count = 0;
    // private name → the (kind, is_static) of each declaration under it.
    let mut private: Vec<(String, Vec<(MemberKind, bool)>)> = Vec::new();
    for m in members {
        if matches!(m.kind, MemberKind::Constructor) {
            ctor_count += 1;
            if ctor_count > 1 {
                return Err("a class may only have one constructor".into());
            }
        }
        // A non-constructor method body may not contain a `super(...)` call.
        if let Some(func) = &m.func {
            if saw_super_call && !matches!(m.kind, MemberKind::Constructor) {
                if let Some(msg) = early_errors::method_super_call_error_full(func) {
                    return Err(msg.into());
                }
            }
            // The constructor can't be a generator, async, getter, or setter.
            if !m.is_static
                && key_is(&m.key, "constructor")
                && (matches!(m.kind, MemberKind::Get | MemberKind::Set)
                    || func.is_generator
                    || func.is_async)
            {
                return Err("class constructor can't be a generator, async, or accessor".into());
            }
            // A static method (any kind) may not be named "prototype".
            if m.is_static && key_is(&m.key, "prototype") {
                return Err("classes may not have a static method named 'prototype'".into());
            }
        }
        // Field name rules: no field may be named "constructor"; a static field can't be "prototype".
        if matches!(m.kind, MemberKind::Field) {
            if key_is(&m.key, "constructor") {
                return Err("classes may not have a field named 'constructor'".into());
            }
            if m.is_static && key_is(&m.key, "prototype") {
                return Err("classes may not have a static field named 'prototype'".into());
            }
            // A field's computed name and its initializer may not use `arguments` or `super()`.
            if let PropKey::Computed(e) = &m.key {
                if let Some(msg) = early_errors::computed_key_error(e) {
                    return Err(msg.into());
                }
            }
            if let Some(v) = &m.value {
                if let Some(msg) = early_errors::field_init_error(v) {
                    return Err(msg.into());
                }
            }
        }
        // A `static { … }` block may not contain `arguments` (nor a `super(...)` call).
        if matches!(m.kind, MemberKind::StaticBlock) {
            if let Some(func) = &m.func {
                if let Some(msg) = early_errors::static_block_error(func) {
                    return Err(msg.into());
                }
            }
        }
        if let PropKey::Ident(name) = &m.key {
            if name.starts_with('#') {
                if name == "#constructor" {
                    return Err("'#constructor' is a reserved private name".into());
                }
                // A private name occupies one slot for the whole class, regardless of static-ness.
                let entry = private.iter_mut().find(|(n, _)| n == name);
                match entry {
                    Some((_, kinds)) => kinds.push((m.kind, m.is_static)),
                    None => private.push((name.clone(), vec![(m.kind, m.is_static)])),
                }
            }
        }
    }
    for (name, kinds) in &private {
        // Valid: a single declaration, or a get/set accessor pair with matching static-ness.
        let ok = kinds.len() == 1
            || (kinds.len() == 2
                && kinds[0].1 == kinds[1].1
                && kinds.iter().any(|(k, _)| matches!(k, MemberKind::Get))
                && kinds.iter().any(|(k, _)| matches!(k, MemberKind::Set)));
        if !ok {
            return Err(format!("duplicate private name '{name}'"));
        }
    }
    Ok(())
}

fn has_hash(pieces: &[&str]) -> bool {
    pieces.iter().any(|s| s.as_bytes().contains(&b'#'))
}

impl Parser {
    /// Each reference (`obj.#x`, `#x in obj`) must have a declaration in its class
    /// or an enclosing one. Start with the visible names of the calling scope
    /// (direct eval or a deferred body). The walk also sees forward declarations.
    fn validate_private_names(&self, stmts: &[Stmt], line: u32) -> Result<(), ParseError> {
        if self.may_have_private {
            let mut scopes = self.private_scope.as_ref().map(PrivateScope::visible_names).unwrap_or_default();
            pn_stmts(stmts, &mut scopes).map_err(|message| ParseError { at_eof: false, message, line })?;
        }
        Ok(())
    }
}

thread_local! {
    /// While set, [`pn_undeclared`] collects names here instead of failing (see
    /// [`Parser::check_block_body`]).
    static PN_UNRESOLVED: std::cell::RefCell<Option<Vec<String>>> =
        const { std::cell::RefCell::new(None) };
}

/// A private name no class on the walk's stack declares.
fn pn_undeclared(name: &str) -> Result<(), String> {
    PN_UNRESOLVED.with(|u| match &mut *u.borrow_mut() {
        Some(names) => {
            names.push(name.to_string());
            Ok(())
        }
        None => Err(format!(
            "Private name '{name}' is not declared in an enclosing class"
        )),
    })
}

fn pn_declared(st: &[Vec<String>], name: &str) -> bool {
    st.iter().any(|s| s.iter().any(|n| n == name))
}

fn pn_class(class: &Class, st: &mut Vec<Vec<String>>) -> Result<(), String> {
    // The class decorators are parsed in the enclosing private scope.
    for decorator in &class.decorators {
        pn_expr(decorator, st)?;
    }
    if let Some(s) = &class.superclass {
        pn_expr(s, st)?;
    }
    let names = class
        .members
        .iter()
        .filter_map(|m| match &m.key {
            PropKey::Ident(n) if n.starts_with('#') => Some(n.clone()),
            _ => None,
        })
        .collect();
    st.push(names);
    for m in &class.members {
        for decorator in &m.decorators {
            pn_expr(decorator, st)?;
        }
        if let PropKey::Computed(e) = &m.key {
            pn_expr(e, st)?;
        }
        if let Some(f) = &m.func {
            pn_params(&f.params, st)?;
            if let Some(b) = f.parsed_body() {
                pn_stmts(&b, st)?;
            }
        }
        if let Some(v) = &m.value {
            pn_expr(v, st)?;
        }
    }
    st.pop();
    Ok(())
}

fn pn_params(params: &[Param], st: &mut Vec<Vec<String>>) -> Result<(), String> {
    for p in params {
        pn_pattern(&p.pattern, st)?;
        if let Some(d) = &p.default {
            pn_expr(d, st)?;
        }
    }
    Ok(())
}

fn pn_pattern(pat: &Pattern, st: &mut Vec<Vec<String>>) -> Result<(), String> {
    match pat {
        Pattern::Array(elems) => {
            for e in elems {
                match e {
                    ArrayPatElem::Elem { pattern, default } => {
                        pn_pattern(pattern, st)?;
                        if let Some(d) = default {
                            pn_expr(d, st)?;
                        }
                    }
                    ArrayPatElem::Rest(p) => pn_pattern(p, st)?,
                    ArrayPatElem::Hole => {}
                }
            }
        }
        Pattern::Object(o) => {
            for p in &o.props {
                if let PropKey::Computed(key) = &p.key {
                    pn_expr(key, st)?;
                }
                pn_pattern(&p.value, st)?;
                if let Some(d) = &p.default {
                    pn_expr(d, st)?;
                }
            }
            if let Some(rest) = &o.rest {
                pn_pattern(rest, st)?;
            }
        }
        Pattern::Member(e) => pn_expr(e, st)?,
        Pattern::Ident(_) => {}
    }
    Ok(())
}

fn pn_stmts(stmts: &[Stmt], st: &mut Vec<Vec<String>>) -> Result<(), String> {
    for s in stmts {
        pn_stmt(s, st)?;
    }
    Ok(())
}

fn pn_stmt(stmt: &Stmt, st: &mut Vec<Vec<String>>) -> Result<(), String> {
    match stmt {
        Stmt::Expr(e) | Stmt::Throw(e) => pn_expr(e, st)?,
        Stmt::VarDecl { decls, .. } => {
            for (pat, init) in decls {
                pn_pattern(pat, st)?;
                if let Some(e) = init {
                    pn_expr(e, st)?;
                }
            }
        }
        Stmt::FuncDecl(f) => {
            pn_params(&f.params, st)?;
            if let Some(b) = f.parsed_body() {
                pn_stmts(&b, st)?;
            }
        }
        Stmt::Return(Some(e)) => pn_expr(e, st)?,
        Stmt::If { test, cons, alt } => {
            pn_expr(test, st)?;
            pn_stmt(cons, st)?;
            if let Some(a) = alt {
                pn_stmt(a, st)?;
            }
        }
        Stmt::Block(b) => pn_stmts(b, st)?,
        Stmt::While { test, body } | Stmt::DoWhile { body, test } => {
            pn_expr(test, st)?;
            pn_stmt(body, st)?;
        }
        Stmt::For {
            init,
            test,
            update,
            body,
        } => {
            if let Some(fi) = init {
                match &**fi {
                    ForInit::VarDecl { decls, .. } => {
                        for (pat, e) in decls {
                            pn_pattern(pat, st)?;
                            if let Some(x) = e {
                                pn_expr(x, st)?;
                            }
                        }
                    }
                    ForInit::Expr(e) => pn_expr(e, st)?,
                }
            }
            if let Some(e) = test {
                pn_expr(e, st)?;
            }
            if let Some(e) = update {
                pn_expr(e, st)?;
            }
            pn_stmt(body, st)?;
        }
        Stmt::ForInOf {
            left, right, body, ..
        } => {
            pn_pattern(left, st)?;
            pn_expr(right, st)?;
            pn_stmt(body, st)?;
        }
        Stmt::Try {
            block,
            handler,
            finalizer,
        } => {
            pn_stmts(block, st)?;
            if let Some((param, body)) = handler.as_deref() {
                if let Some(p) = param {
                    pn_pattern(p, st)?;
                }
                pn_stmts(body, st)?;
            }
            if let Some(f) = finalizer {
                pn_stmts(f, st)?;
            }
        }
        Stmt::Switch { disc, cases } => {
            pn_expr(disc, st)?;
            for c in cases {
                if let Some(t) = &c.test {
                    pn_expr(t, st)?;
                }
                pn_stmts(&c.body, st)?;
            }
        }
        Stmt::Labeled { body, .. } => pn_stmt(body, st)?,
        Stmt::With { obj, body } => {
            pn_expr(obj, st)?;
            pn_stmt(body, st)?;
        }
        Stmt::ClassDecl(c) => pn_class(c, st)?,
        Stmt::ExportDecl(inner) | Stmt::ExportDefault(inner) => pn_stmt(inner, st)?,
        _ => {}
    }
    Ok(())
}

fn pn_args(args: &[ArrayElem], st: &mut Vec<Vec<String>>) -> Result<(), String> {
    for a in args {
        match a {
            ArrayElem::Item(e) | ArrayElem::Spread(e) => pn_expr(e, st)?,
            ArrayElem::Hole => {}
        }
    }
    Ok(())
}

fn pn_expr(expr: &Expr, st: &mut Vec<Vec<String>>) -> Result<(), String> {
    match expr {
        // A bare private name is only grammatical as `#x in obj` (parsed as PrivateIn); anywhere
        // else — `#x`, `!#x`, `1 + #x` — it is a SyntaxError.
        Expr::Ident(n) if n.starts_with('#') => {
            return Err(format!(
                "private name '{n}' may only be used in a member access or 'in' expression"
            ));
        }
        Expr::Member { obj, prop, .. } => {
            if prop.starts_with('#') && !pn_declared(st, prop) {
                pn_undeclared(prop)?;
            }
            pn_expr(obj, st)?;
        }
        Expr::PrivateIn { name, obj } => {
            if !pn_declared(st, name) {
                pn_undeclared(name)?;
            }
            pn_expr(obj, st)?;
        }
        Expr::Index { obj, index, .. } => {
            pn_expr(obj, st)?;
            pn_expr(index, st)?;
        }
        Expr::Class(c) => pn_class(c, st)?,
        Expr::Func(f) => {
            pn_params(&f.params, st)?;
            if let Some(b) = f.parsed_body() {
                pn_stmts(&b, st)?;
            }
        }
        Expr::Unary { arg, .. }
        | Expr::Update { arg, .. }
        | Expr::Await(arg)
        | Expr::Paren(arg)
        | Expr::ToStr(arg)
        | Expr::OptionalChain(arg) => pn_expr(arg, st)?,
        Expr::Binary { left, right, .. } | Expr::Logical { left, right, .. } => {
            pn_expr(left, st)?;
            pn_expr(right, st)?;
        }
        Expr::Assign { target, value, .. } => {
            pn_expr(target, st)?;
            pn_expr(value, st)?;
        }
        Expr::Cond { test, cons, alt } => {
            pn_expr(test, st)?;
            pn_expr(cons, st)?;
            pn_expr(alt, st)?;
        }
        Expr::Call { callee, args, .. } => {
            pn_expr(callee, st)?;
            pn_args(args, st)?;
        }
        Expr::New { callee, args, .. } => {
            pn_expr(callee, st)?;
            pn_args(args, st)?;
        }
        Expr::Array(elems) => pn_args(elems, st)?,
        Expr::Object(props) => {
            for p in props {
                match p {
                    PropDef::KeyValue { key, value } | PropDef::Cover { key, value } => {
                        if let PropKey::Computed(e) = key {
                            pn_expr(e, st)?;
                        }
                        pn_expr(value, st)?;
                    }
                    PropDef::Method { key, func }
                    | PropDef::Getter { key, func }
                    | PropDef::Setter { key, func } => {
                        if let PropKey::Computed(e) = key {
                            pn_expr(e, st)?;
                        }
                        pn_params(&func.params, st)?;
                        if let Some(b) = func.parsed_body() {
                            pn_stmts(&b, st)?;
                        }
                    }
                    PropDef::Spread(e) | PropDef::Proto(e) => pn_expr(e, st)?,
                }
            }
        }
        Expr::Seq(v) => {
            for e in v {
                pn_expr(e, st)?;
            }
        }
        Expr::Yield { arg: Some(a), .. } => pn_expr(a, st)?,
        Expr::TaggedTemplate { tag, subs, .. } => {
            pn_expr(tag, st)?;
            for s in subs {
                pn_expr(s, st)?;
            }
        }
        Expr::ImportCall { spec, options, .. } => {
            pn_expr(spec, st)?;
            if let Some(e) = options {
                pn_expr(e, st)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// A bare `import(...)` remains a CallExpression through each member suffix.
fn callee_has_import_call(mut e: &Expr) -> bool {
    loop {
        e = match e {
            Expr::ImportCall { .. } => return true,
            Expr::Member { obj, .. } | Expr::Index { obj, .. } => obj,
            Expr::TaggedTemplate { tag, .. } => tag,
            _ => return false,
        };
    }
}

/// Whether `delete <arg>` targets a private member (`obj.#x`), which is a SyntaxError.
fn deletes_private_member(arg: &Expr) -> bool {
    match arg {
        Expr::Member { prop, .. } => prop.starts_with('#'),
        Expr::OptionalChain(inner) => deletes_private_member(inner),
        _ => false,
    }
}

/// A getter takes no parameters; a setter takes exactly one (non-rest) parameter.
fn check_accessor_arity(f: &Function, is_get: bool) -> Result<(), String> {
    if is_get {
        if !f.params.is_empty() {
            return Err("getter functions must have no arguments".into());
        }
    } else if f.params.len() != 1 || f.params[0].rest {
        return Err("setter functions must have exactly one argument".into());
    }
    Ok(())
}

fn pattern_names<'a>(pat: &'a Pattern, out: &mut Vec<&'a str>) {
    match pat {
        Pattern::Ident(n) => out.push(n.as_str()),
        Pattern::Array(elems) => {
            for e in elems {
                match e {
                    ArrayPatElem::Elem { pattern, .. } => pattern_names(pattern, out),
                    ArrayPatElem::Rest(p) => pattern_names(p, out),
                    ArrayPatElem::Hole => {}
                }
            }
        }
        Pattern::Object(o) => {
            for p in &o.props {
                pattern_names(&p.value, out);
            }
            if let Some(r) = &o.rest {
                pattern_names(r, out);
            }
        }
        Pattern::Member(_) => {} // an assignment target binds no new names
    }
}

/// The same names serve strict mode, duplicate and body-scope checks.
/// Borrow a short list of ordinary identifiers from the caller's stack.
/// Destructuring can introduce any number of names, in pattern order.
fn param_names<'a, 'b>(
    params: &'a [Param],
    short: &'b mut [&'a str; 4],
) -> std::borrow::Cow<'b, [&'a str]> {
    if params.len() <= short.len() && params.iter().zip(short.iter_mut()).all(|(param, slot)| {
        let Pattern::Ident(id) = &param.pattern else { return false };
        *slot = id.as_str();
        true
    }) {
        return std::borrow::Cow::Borrowed(&short[..params.len()]);
    }
    let mut names = Vec::with_capacity(params.len());
    for p in params {
        pattern_names(&p.pattern, &mut names);
    }
    std::borrow::Cow::Owned(names)
}

fn params_complex(params: &[Param]) -> bool {
    params
        .iter()
        .any(|p| p.default.is_some() || p.rest || !matches!(p.pattern, Pattern::Ident(_)))
}
fn duplicate_name<T: Eq + std::hash::Hash>(names: &[T]) -> Option<&T> {
    if names.len() < INDEX_NAMES_AT {
        for (i, n) in names.iter().enumerate() {
            if names[..i].contains(n) {
                return Some(n);
            }
        }
        None
    } else {
        let mut seen = FastSet::default();
        seen.reserve(names.len());
        names.iter().find(|&name| !seen.insert(name))
    }
}

/// Future-reserved words that may not appear as an identifier *reference* in strict mode (unlike
/// eval/arguments, which are only restricted as assignment/binding targets).
#[inline]
fn is_strict_reserved_word(name: &str) -> bool {
    lumen_common::keyword!(name,
        "implements" => (), "interface" => (), "let" => (), "package" => (),
        "private" => (), "protected" => (), "public" => (), "static" => (), "yield" => (),
    ).is_some()
}

/// Identifiers that may not be bound (or assigned) in strict mode.
#[inline]
fn is_strict_reserved_binding(name: &str) -> bool {
    matches!(name, "eval" | "arguments") || is_strict_reserved_word(name)
}

/// The destructuring pattern an assignment target literal (`[a, b]`, `{x, y: z}`) denotes, or
/// `None` when it is not a valid simple pattern.
pub(crate) fn destructuring_target(e: &Expr) -> Option<Pattern> {
    expr_to_pattern(e)
}

fn expr_to_pattern(e: &Expr) -> Option<Pattern> {
    match e {
        // A bare private name is never an assignment target.
        Expr::Ident(name) if name.starts_with('#') => None,
        Expr::Ident(name) => Some(Pattern::Ident(name.to_string())),
        Expr::Array(elems) => {
            let mut out = Vec::new();
            for (idx, el) in elems.iter().enumerate() {
                match el {
                    ArrayElem::Hole => out.push(ArrayPatElem::Hole),
                    ArrayElem::Spread(t) => {
                        // A rest element must be last and can't carry a default.
                        if idx != elems.len() - 1 || matches!(t, Expr::Assign { op: "=", .. }) {
                            return None;
                        }
                        out.push(ArrayPatElem::Rest(expr_to_pattern(t)?));
                    }
                    ArrayElem::Item(Expr::Assign {
                        op: "=",
                        target,
                        value,
                    }) => out.push(ArrayPatElem::Elem {
                        pattern: expr_to_pattern(target)?,
                        default: Some((**value).clone()),
                    }),
                    ArrayElem::Item(t) => out.push(ArrayPatElem::Elem {
                        pattern: expr_to_pattern(t)?,
                        default: None,
                    }),
                }
            }
            Some(Pattern::Array(out))
        }
        Expr::Object(props) => {
            let mut pat = ObjectPat {
                props: Vec::new(),
                rest: None,
            };
            for p in props {
                match p {
                    PropDef::KeyValue { key, value } | PropDef::Cover { key, value } => {
                        let (value, default) = match value {
                            Expr::Assign {
                                op: "=",
                                target,
                                value: d,
                            } => (expr_to_pattern(target)?, Some((**d).clone())),
                            v => (expr_to_pattern(v)?, None),
                        };
                        pat.props.push(ObjPatProp {
                            key: key.clone(),
                            value,
                            default,
                        });
                    }
                    // As a pattern, `__proto__: target` is a plain keyed property named "__proto__".
                    PropDef::Proto(value) => {
                        let (value, default) = match value {
                            Expr::Assign {
                                op: "=",
                                target,
                                value: d,
                            } => (expr_to_pattern(target)?, Some((**d).clone())),
                            v => (expr_to_pattern(v)?, None),
                        };
                        pat.props.push(ObjPatProp {
                            key: PropKey::Ident("__proto__".to_string()),
                            value,
                            default,
                        });
                    }
                    PropDef::Spread(t @ (Expr::Ident(_) | Expr::Member { .. } | Expr::Index { .. })) => {
                        pat.rest = Some(Box::new(expr_to_pattern(t)?));
                    }
                    _ => return None,
                }
            }
            Some(Pattern::Object(pat))
        }
        // A member expression (`o.p` / `o[k]`) is a valid assignment target.
        Expr::Member {
            optional: false, ..
        }
        | Expr::Index {
            optional: false, ..
        } => Some(Pattern::Member(Box::new(e.clone()))),
        _ => None,
    }
}

#[cfg(test)]
mod preparse_tests {
    use super::*;

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn lazy_body_respects_stack_bounds_at_the_time_of_parsing() {
        std::thread::Builder::new()
            .stack_size(4 << 20)
            .spawn(|| {
                let expr = "x + ".repeat(160);
                let body = parse_script_lazy(&format!("function f() {{ return {expr}x; }}")).unwrap();
                let Stmt::FuncDecl(f) = &body[0] else { panic!() };
                let lazy = f.lazy.borrow().clone().expect("lazy body");

                // A host can give the same thread a smaller stack on its next entry.
                let size = 128 * 1024;
                let low = crate::stack::stack_pointer().saturating_sub(size);
                crate::stack::set_thread_stack_bounds(low, size);
                let limited = parse_lazy_body(&lazy, f);
                crate::stack::set_thread_stack_bounds(0, 0);
                assert!(limited.unwrap_err().message.contains("nesting too deep"));
                assert!(parse_lazy_body(&lazy, f).is_ok());
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn right_recursive_expressions_keep_the_nesting_guard() {
        // Put the chain inside another expression: if the pre-parser only
        // samples stack depth on the head, each operand would run at depth 2.
        let n = MAX_PARSE_DEPTH as usize + 1;
        for (prefix, suffix) in [
            ("x = ", ""),
            ("x ? 1 : ", ""),
            ("x ? ", " : 1"),
            ("[x] = ", ""),
            ("(x = ", ") => x"),
        ] {
            let source = |n: usize| format!(
                "function f() {{ return [{}0{}]; }}", prefix.repeat(n), suffix.repeat(n),
            );
            let small = source(3);
            assert!(parse_script_lazy(&small).is_ok(), "{prefix}");
            assert!(with_eager_bodies(|| parse_script(&small, false)).is_ok(), "{prefix}");
            assert!(with_eager_bodies(|| parse_module_ts(&small)).is_ok(), "{prefix}");
            let deep = source(n);
            for result in [
                parse_script_lazy(&deep),
                with_eager_bodies(|| parse_module_ts(&deep)),
                with_eager_bodies(|| parse_script(&deep, false)),
            ] {
                let err = result.unwrap_err();
                assert!(err.message.contains("nesting too deep"), "{prefix}: {}", err.message);
            }
        }
    }

    #[test]
    fn arrow_bodies_do_not_inherit_the_enclosing_generators_yield() {
        for (expr, ok) in [
            ("() => yield 1", false),
            ("() => { yield 1; }", false),
            ("async () => yield 1", false),
            ("(yield) => 1", false),
            ("(x = yield 1) => x", false),
            ("() => { let yield = 1; return yield; }", true),
            ("() => { 'use strict'; return yield; }", false),
            ("() => function* inner() { yield 2; }", true),
            ("async () => await 1", true),
        ] {
            let src = format!("function* g() {{ const f = {expr}; yield f; }}");
            assert_eq!(parse_script_lazy(&src).is_ok(), ok, "{expr}");
            assert_eq!(with_eager_bodies(|| parse_script(&src, false)).is_ok(), ok, "{expr}");
        }
    }

    #[test]
    fn operator_precedence_and_context_agree_in_both_parsers() {
        let stmts = parse_script("a + b * c ** d ** e;", false).unwrap();
        let Stmt::Expr(Expr::Binary { op: "+", right, .. }) = &stmts[0] else { panic!() };
        let Expr::Binary { op: "*", right, .. } = &**right else { panic!() };
        let Expr::Binary { op: "**", right, .. } = &**right else { panic!() };
        assert!(matches!(&**right, Expr::Binary { op: "**", .. }));

        for (expr, valid) in [
            ("for (k in o) { a |= k; }", true),
            ("for (let x = (k in o);; ) break;", true),
            ("return a instanceof b && c in d;", true),
            ("return a ?? (b || c);", true),
            ("return (a && b) ?? c;", true),
            ("return a && b ?? c;", false),
            ("return a ?? b || c;", false),
            (r"return a \u0069n o;", false),
            (r"return a inst\u0061nceof b;", false),
        ] {
            let src = format!("function f() {{ {expr} }}");
            assert_eq!(parse_script_lazy(&src).is_ok(), valid, "{src}");
            assert_eq!(with_eager_bodies(|| parse_script(&src, false)).is_ok(), valid, "{src}");
        }
        for op in [
            "=", "+=", "-=", "*=", "/=", "%=", "**=", "<<=", ">>=", ">>>=", "&=", "^=", "|=",
            "&&=", "||=", "??=",
        ] {
            let src = format!("a {op} b;");
            let stmts = parse_script(&src, false).unwrap();
            assert!(matches!(&stmts[0], Stmt::Expr(Expr::Assign { op: got, .. }) if *got == op));
            assert!(parse_script_lazy(&format!("function f() {{ {src} }}")).is_ok(), "{src}");
        }
    }

    #[test]
    fn object_method_directives_apply_to_parameter_names() {
        for (method, ok) in [
            ("m(eval) { 'use strict'; }", false),
            (r"m(\u0065val) { 'use strict'; }", false),
            ("*m(arguments) { 'use strict' }", false),
            ("async m(implements) { 'use strict'; }", false),
            ("['name'](static) { 'use strict'; }", false),
            ("set field(arguments) { 'use strict'; }", false),
            ("m(eval) { return eval; }", true),
            (r"m(eval) { 'use\x20strict'; }", true),
            ("m(value) { 'use strict'; return value; }", true),
        ] {
            let src = format!("function f() {{ return ({{ {method} }}); }}");
            for result in [parse_script_lazy(&src), with_eager_bodies(|| parse_script(&src, false))] {
                assert_eq!(result.is_ok(), ok, "{method}");
                if let Err(e) = result {
                    assert!(e.message.contains("binding in strict mode"), "{method}: {}", e.message);
                }
            }
        }
    }

    #[test]
    fn lexical_conflicts_keep_binding_order_with_short_and_destructured_lists() {
        for (src, ok) in [
            ("function f(a, b, c, d) { var a; let e; }", true),
            ("function f(a, b, c, d) { let d; }", false),
            ("function f(a, b, c, d, e) { const e = 1; }", false),
            ("function f(a, b, c, d, a) { 'use strict'; }", false),
            ("function f(a, {x:b}, ...rest) { let b; }", false),
            ("function f({a, b}, [c, d]) { let x, {y} = obj; }", true),
            ("function f({a, b}, [c, d]) { const {q:d} = obj; }", false),
            ("const f = (a, b, c, d) => { let d; };", false),
            ("const o = { f(a, b, c, d) { const d = 0; } };", false),
            (r"function f() { let apple; var \u0061pple; }", false),
            ("function f() { const n = 1; { var n; } }", false),
            ("function f() { const n = 1; { let n; } }", true),
            ("function f() { for (let x of items) { var x; } }", false),
            ("function f() { for (const {x} of items) { var x; } }", false),
            ("function f() { for (var x in items) {} let x; }", false),
            ("function f() { for (let i = 0, j = 1; i < j; i++) { var j; } }", false),
            ("function f() { for (let x of items) {} for (let x = 0;;) break; let x; }", true),
        ] {
            assert_eq!(parse_script_lazy(src).is_ok(), ok, "{src}");
            assert_eq!(with_eager_bodies(|| parse_script(src, false)).is_ok(), ok, "{src}");
        }
        let src = "function f() { let x; let x, let; }";
        let err = with_eager_bodies(|| parse_script(src, false)).unwrap_err();
        assert_eq!(err.message, "'let' is disallowed as a lexically bound name");
    }

    #[test]
    fn large_scope_lookups_preserve_order_and_rollback() {
        let mut vars = DeclNames::default();
        for i in 0..=INDEX_NAMES_AT {
            vars.push(Name::new(&format!("v{i}")));
        }
        let saved = vars.len();
        let dup = Name::new("v1");
        let extra = Name::new("extra");
        assert!(vars.contains(&dup));
        vars.push(dup.clone());
        vars.push(extra.clone());
        assert!(vars.contains(&extra));
        vars.truncate(saved);
        assert!(vars.contains(&dup));
        assert!(!vars.contains(&extra));

        let decls: String = (0..64).map(|i| format!("let v{i};")).collect();
        let ok = format!("function f(a) {{ {decls} {{ let a; }} function a() {{}} }}");
        let clash = format!("function f(v63) {{ {decls} }}");
        let hoist = format!("function f() {{ {decls} {{ var v0; }} }}");
        for (src, valid) in [(ok, true), (clash, false), (hoist, false)] {
            assert_eq!(parse_script_lazy(&src).is_ok(), valid, "{src}");
            assert_eq!(with_eager_bodies(|| parse_script(&src, false)).is_ok(), valid, "{src}");
        }
    }

    #[test]
    fn abandoned_preparse_does_not_hoist_or_keep_inner_bindings() {
        // The class makes the syntax-only pass give up with several open
        // scopes. Its caller and a later sibling use the same names.
        let src = "{
            let first;
            { var hidden; function local(a) { const only = a; { var inside; class C {} } } }
        } {
            const first = 1; { var hidden; function local(a) { const only = a; } }
        }";
        let tokens = crate::lexer::tokenize_goal(src, true).unwrap();
        let mut p = program_parser(tokens, SrcMap::whole(src), false);
        p.push_decl_scope();
        p.declare_lexical("hidden").unwrap();
        let next = p.matching_brace(0).unwrap() + 1;
        for _ in 0..2 {
            assert!(p.preparse_body(0, &[]).is_none());
            assert_eq!(p.decl_scopes.depth, 2);
            let done = p.preparse_body(next, &["first"]).expect("checked sibling");
            assert_eq!(done.clash.as_deref(), Some("first"));
            assert_eq!(p.decl_scopes.depth, 2);
        }
        p.declare_lexical("inside").unwrap();
        p.declare_lexical("first").unwrap();
        assert!(p.declare_binding(DeclKind::Var, "hidden").is_err());
    }

    #[test]
    fn declaration_reuse_preserves_hoisting_and_typescript_checkpoints() {
        let tokens = crate::lexer::tokenize_goal("", true).unwrap();
        let mut p = program_parser(tokens, SrcMap::whole(""), false);
        p.ts = Some(ts::TsState::new(true));
        p.declare_lexical("outer").unwrap();
        p.push_decl_scope();
        for i in 0..INDEX_NAMES_AT {
            p.declare_binding(DeclKind::Var, &format!("v{i}")).unwrap();
        }
        // Force a name index in the block, then drain its vars into the parent.
        p.declare_lexical("block").unwrap();
        p.pop_decl_scope();
        let checkpoint = p.ts_snapshot();
        p.push_decl_scope();
        for i in 0..INDEX_NAMES_AT {
            p.declare_binding(DeclKind::Var, &format!("w{i}")).unwrap();
        }
        p.declare_lexical("v0").unwrap();
        p.declare_lexical("block").unwrap();
        p.pop_decl_scope();
        p.push_decl_scope();
        p.declare_lexical("temporary").unwrap();
        p.ts_restore(checkpoint);
        assert_eq!(p.decl_scopes.depth, 1);
        assert!(p.declare_lexical("v0").is_err());
        assert!(p.declare_binding(DeclKind::Var, "outer").is_err());
        p.declare_lexical("w0").unwrap();
        p.push_decl_scope();
        p.declare_lexical("temporary").unwrap();
    }

    #[test]
    fn nested_parameter_lists_survive_defaults_and_lazy_reparse() {
        let src = r#"
            function* first(input) {
                function load({a = (x) => { let keep = x; return keep; }}, [b]) {
                    for (let [x, y] of b) { const {q} = x; }
                    return { m(x = (a, b) => a + b) { let keep = x; return keep; } };
                }
                yield load;
            }
            async function second(input) {
                const {a = function load(x) { let keep = x; return keep; }} = input;
                try { await a(); } catch (keep) { var keep; }
            }
        "#;
        let program = parse_script_lazy(src).unwrap();
        assert_eq!(program.len(), 2);
        for stmt in &program {
            let Stmt::FuncDecl(f) = stmt else { panic!() };
            assert!(f.body.borrow().is_none());
            let lazy = f.lazy.borrow().clone().expect("lazy function");
            assert_eq!(parse_lazy_body(&lazy, f).unwrap().len(), 2);
        }
        assert!(with_eager_bodies(|| parse_script(src, false)).is_ok());
    }

    #[test]
    fn declaration_conflicts_keep_error_priority_and_spans() {
        for (src, message) in [
            ("function f(a, b) { const b = 1; let a; }", "Identifier 'b'"),
            ("function f(a, b) { class C {} let b, a; }", "Identifier 'b'"),
            ("function f(a, a) { 'use strict'; let a; }", "duplicate parameter name 'a'"),
            ("function f() { const g = (a = (b) => b, a) => 0; }", "duplicate parameter name 'a'"),
            ("function f() { function g(a = (b) => b) { let a; } }", "Identifier 'a'"),
            ("function f() { const g = a => { let a; }; }", "Identifier 'a'"),
            ("function f() { try {} catch (e) { function e() {} } }", "Identifier 'e'"),
            ("let f; function f(a, a) { 'use strict'; }", "duplicate parameter name 'a'"),
            ("let f; label: function f() {}", "Identifier 'f'"),
            ("label: function* f() {}", "a labelled function declaration"),
            (r"let apple; async function* \u0061pple() {}", "Identifier 'apple'"),
        ] {
            let lazy = parse_script_lazy(src).unwrap_err();
            let span = last_error_span();
            let eager = with_eager_bodies(|| parse_script(src, false)).unwrap_err();
            assert!(lazy.message.starts_with(message), "{src}: {}", lazy.message);
            assert_eq!(lazy.message, eager.message, "{src}");
            assert_eq!((lazy.line, lazy.at_eof), (eager.line, eager.at_eof), "{src}");
            assert_eq!(span, last_error_span(), "{src}");
        }
        assert!(parse_script_lazy("let f; if (ok) function f() {}").is_ok());
        assert!(parse_module("export default function () {}").is_ok());
    }

    #[test]
    fn indexed_parameter_clashes_follow_lexical_order_in_both_passes() {
        let params = (0..32).map(|i| format!("p{i}")).collect::<Vec<_>>().join(", ");
        let locals: String = (0..32).map(|i| format!("let local{i};")).collect();
        for prefix in ["", "class C {}"] {
            let body = format!("{prefix} {locals} let p31, p0;");
            let src = format!("function f({params}) {{ {body} }}");
            for result in [parse_script_lazy(&src), with_eager_bodies(|| parse_script(&src, false))] {
                assert_eq!(result.unwrap_err().message, "Identifier 'p31' has already been declared");
            }
        }
        let nested = format!("function f() {{ function g({params}) {{ {locals} }} }}");
        assert!(parse_script_lazy(&nested).is_ok());
        assert!(with_eager_bodies(|| parse_script(&nested, false)).is_ok());
    }

    #[test]
    fn arrow_heads_keep_line_breaks_and_async_bindings() {
        for (expr, valid) in [
            ("async => async + 1", true),
            ("async x => x", true),
            ("async (x, y) => x + y", true),
            ("async(x)", true),
            ("(x, y)", true),
            ("((x) => x)(42)", true),
            ("x\n=> x", false),
            ("async(x)\n=> x", false),
            ("async await => 1", false),
            (r"\u0061sync x => x", false),
        ] {
            let src = format!("function f() {{ return {expr}; }}");
            assert_eq!(parse_script_lazy(&src).is_ok(), valid, "{src}");
            assert_eq!(with_eager_bodies(|| parse_script(&src, false)).is_ok(), valid, "{src}");
        }
    }

    #[test]
    fn member_suffixes_and_call_suffixes_keep_their_grammar_boundaries() {
        for (expr, valid) in [
            ("new box[key].C().a?.b?.(x)?.[i]", true),
            ("new factory`a`().x", true),
            ("new new C()().x[y](a)", true),
            ("new foo?.bar()", false),
            ("new (foo?.bar)()", true),
            ("new import(('x'))", false),
            ("new import('x')[(key)]()", false),
            ("new import('x')`tag`()", false),
            ("new (import('x'))[key]()", true),
            ("new (import('x'))`tag`()", true),
            ("a?.b.c`tag`", false),
            ("(a?.b).c`tag`", true),
            ("a?.(x).b[c](d)", true),
        ] {
            let src = format!("function z() {{ return {expr}; }}");
            assert_eq!(parse_script_lazy(&src).is_ok(), valid, "{src}");
            assert_eq!(with_eager_bodies(|| parse_script(&src, false)).is_ok(), valid, "{src}");
        }
    }

    #[test]
    fn super_call_checks_include_nested_expressions_and_keep_other_field_rules() {
        for (src, ok) in [
            ("class A extends B { constructor() { (() => super())(); } }", true),
            ("class A extends B { bad() { return `${super()}`; } }", false),
            ("class A { x = arguments; }", false),
            ("class A extends B { static { (() => super())(); } }", false),
            ("class A extends B { m() { return super.x; } }", true),
        ] {
            assert_eq!(parse_script_lazy(src).is_ok(), ok, "{src}");
            assert_eq!(with_eager_bodies(|| parse_script(src, false)).is_ok(), ok, "{src}");
        }
    }

    #[test]
    fn checked_body_stops_at_its_own_brace_and_preserves_immediate_calls() {
        let body = r#"{ const f = ({x}) => { return `${{x}.x}}`; }; if (a) { f({x: "}"}); } return /}/; }"#;
        let src = format!("function f(a) {body}\nfunction g() {{ return 2; }}");
        let program = parse_script_lazy(&src).unwrap();
        assert_eq!(program.len(), 2);
        let Stmt::FuncDecl(f) = &program[0] else { panic!() };
        assert!(f.body.borrow().is_none());
        let lazy = f.lazy.borrow().clone().unwrap();
        assert_eq!(lazy.src.get(lazy.start as usize, lazy.end as usize).unwrap(), body);
        assert_eq!(parse_lazy_body(&lazy, f).unwrap().len(), 3);

        for src in [
            "const result = function () { return {x: 1}; }();",
            "const result = (function () { return {x: 1}; })();",
        ] {
            let program = parse_script_lazy(src).unwrap();
            let Stmt::VarDecl { decls, .. } = &program[0] else { panic!() };
            let Some(Expr::Call { callee, .. }) = &decls[0].1 else { panic!() };
            let Expr::Func(f) = &**callee else { panic!() };
            assert!(f.body.borrow().is_some(), "{src}");
        }
    }

    #[test]
    fn incomplete_checked_bodies_report_the_full_parser_error() {
        for src in [
            "function f() { if (x) { return {x}; }",
            "function f() { return ({x: 1} } function g() {}",
            "function f() { return () => { const x; }; }",
            "function f() { class C { m() { const n; } } }",
            "function f(x) { const x = 1; }",
        ] {
            let lazy = parse_script_lazy(src).unwrap_err();
            let eager = with_eager_bodies(|| parse_script(src, false)).unwrap_err();
            assert_eq!(lazy.line, eager.line, "{src}");
            assert_eq!(lazy.at_eof, eager.at_eof, "{src}");
            assert_eq!(lazy.message, eager.message, "{src}");
        }
    }

    #[test]
    fn bracket_lookahead_reuses_nested_ranges_and_remembers_unclosed_pairs() {
        use Punct::*;
        let mut toks = TokVec::with_capacity(16);
        let tokens = [
            LParen, LBracket, LBrace, RBrace, RBracket, RParen,
            LBrace, LParen, RBrace, RParen, LParen, LBrace, RBrace, LBracket,
        ];
        for (i, p) in tokens.into_iter().enumerate() {
            toks.push(Token::new(Tok::Punct(p), 1, i as u32, i as u32 + 1, false));
        }
        let mut table = BracketTable::default();
        assert_eq!(table.lookup(&toks, 1), Some(4));
        assert_eq!(table.lookup(&toks, 2), Some(3));
        assert_eq!(table.lookup(&toks, 0), Some(5));
        assert_eq!(table.m[6], 0);
        assert!(!table.mismatched);
        assert_eq!(table.lookup(&toks, 13), None);
        assert_eq!(table.lookup(&toks, 10), None);
        assert_eq!(table.lookup(&toks, 11), Some(12));
        assert_eq!(table.lookup(&toks, 6), Some(9));
        assert!(table.mismatched);
        for open in [0, 1, 2, 6, 7, 10, 11, 13] {
            assert_eq!(table.lookup(&toks, open), scan_paren(&toks, open, usize::MAX));
        }
    }

    #[test]
    fn arrow_lookahead_distinguishes_groups_from_bindings() {
        for expr in [
            "((x) => x + 1)(1)", "(function (x) { return () => x })(3)",
            "(class { m() { return 1 } })", "async(x.y, z => z)",
            "async({x} = {}, [y] = [], ...r) => r", "(x, y = () => x, ...z) => z",
            "({x: [a], ...rest}) => a", "async (\\u0078 = 3) => x", "(...xs) => xs",
        ] {
            let src = format!("function f() {{ return {expr}; }}");
            assert!(parse_script_lazy(&src).is_ok(), "{src}");
            assert!(with_eager_bodies(|| parse_script(&src, false)).is_ok(), "{src}");
        }
        for expr in ["((x)) => x", "(x.y) => x", "async(a + b) => 0", "(x, ...a, b) => 0"] {
            let src = format!("function f() {{ return {expr}; }}");
            assert!(parse_script_lazy(&src).is_err(), "{src}");
            assert!(with_eager_bodies(|| parse_script(&src, false)).is_err(), "{src}");
        }
    }

    #[test]
    fn short_and_deep_arrow_lookahead_find_the_same_delimiters() {
        for n in [0, 1, 21, 22, 23, 24, 25, 50] {
            let args = (0..n).map(|i| format!("p{i}")).collect::<Vec<_>>().join(",");
            let src = format!("function f() {{ return (({args}) => [1, (a+b)])(); }}");
            assert!(parse_script_lazy(&src).is_ok(), "{src}");
            assert!(with_eager_bodies(|| parse_script(&src, false)).is_ok(), "{src}");
            let broken = src.replace("=>", "=> )");
            assert!(parse_script_lazy(&broken).is_err(), "{broken}");
        }
    }

    #[test]
    fn private_checks_track_real_references_including_templates_and_deferred_bodies() {
        let cases = [
            ("const x = '#x'; /#x/.test(x); /* #x */", true),
            ("class C { get() { return this.#x } #x; }", true),
            ("class C { test(o) { return #x in o } #x; }", true),
            ("class C { #x; get() { return `${this.#x}` } }", true),
            ("o.#missing", false),
            (r"o.#\u006dissing", false),
            ("#missing in o", false),
            ("o?.#missing", false),
            ("`${obj.#missing}`", false),
            ("function f() { return `${#missing in o}`; }", false),
            ("class C { test(o) { return o.#missing } }", false),
            ("function f() { class C { m(x = o.#missing) {} } }", false),
        ];
        for (src, valid) in cases {
            for result in [parse_script_lazy(src), with_eager_bodies(|| parse_script(src, false))] {
                assert_eq!(result.is_ok(), valid, "{src}");
                if let Err(e) = result {
                    assert!(e.message.contains("Private name '#missing'"), "{src}: {}", e.message);
                    assert!(!e.at_eof);
                }
            }
        }
    }

    #[test]
    fn primary_references_preserve_context_and_error_positions() {
        for (src, ok) in [
            ("function f() { return [undefined, this, true, false, 8n, 'x']; }", true),
            ("function f() { const await = 6; return await / 2 / 3; }", true),
            ("function f() { return async function () { return this; }(); }", true),
            ("function f() { async\nfunction g() {} }", true),
            ("function f() { return [async, async(), async function named() {}]; }", true),
            ("function f() { 'use strict'; return [eval, arguments, undefined]; }", true),
            ("function f() { 'use strict'; return [private, arguments]; }", false),
            (r"function f() { return \u0074his; }", false),
            (r"async function f() { return aw\u0061it; }", false),
            (r"function* f() { return y\u0069eld; }", false),
            ("class C { static { arguments } }", false),
            ("class C { x = arguments; }", false),
            ("class C { #p; m(o) { return #p in o && o.#p; } }", true),
        ] {
            assert_eq!(parse_script_lazy(src).is_ok(), ok, "{src}");
            assert_eq!(with_eager_bodies(|| parse_script(src, false)).is_ok(), ok, "{src}");
        }
        let src = "'use strict';\nlet x = private + 1;";
        let error = with_eager_bodies(|| parse_script(src, false)).unwrap_err();
        assert_eq!(error.line, 2);
        assert!(error.message.contains("reserved word"));
        let plus = src.find('+').unwrap() as u32;
        assert_eq!(last_error_span(), (plus, plus + 1));
    }

    #[test]
    fn strict_reference_and_binding_restrictions_remain_distinct() {
        for name in [
            "let", "public", "private", "protected", "implements", "interface", "yield",
            "package", "static", "eval", "arguments", "length", "letter", "evals", "įnterface",
        ] {
            let restricted = matches!(name, "eval" | "arguments");
            let valid = matches!(name, "length" | "letter" | "evals" | "įnterface");
            assert_eq!(parse_script(&format!("'use strict'; f({name});"), false).is_ok(), valid || restricted, "{name}");
            assert_eq!(parse_script(&format!("'use strict'; var {name};"), false).is_ok(), valid, "{name}");
        }
    }

    #[test]
    fn postfix_operands_continue_into_operators_and_assignments() {
        for (src, ok) in [
            ("function f() { return obj.x = f(y.z++) + k[i] ** g(); }", true),
            ("function f() { return n ? (x => x.a)(o) : obj?.f?.(x); }", true),
            ("function f() { return (a() ?? b.c) || d; }", true),
            ("function f() { return a() ?? b.c || d; }", false),
            ("function f() { return obj?.x = y; }", false),
            ("function f() { 'use strict'; return arguments += 1; }", false),
            ("function f() { 'use strict'; return eval++; }", false),
            ("function f() { return x\n++y; }", true),
            ("function f() { return async function() { return await g(x); }; }", true),
            ("async function f() { return await x ** y; }", false),
            ("class C { #x; m(o) { return #x in o ? o.#x : null; } }", true),
            ("class C { #x; m(o) { return x + #x in o; } }", false),
        ] {
            assert_eq!(parse_script_lazy(src).is_ok(), ok, "{src}");
            assert_eq!(with_eager_bodies(|| parse_script(src, false)).is_ok(), ok, "{src}");
        }
        let src = "function f() {\n  'use strict';\n  eval += g(x);\n}";
        let end = src.rfind(';').unwrap() as u32;
        for eager in [false, true] {
            let err = if eager {
                with_eager_bodies(|| parse_script(src, false)).unwrap_err()
            } else {
                parse_script_lazy(src).unwrap_err()
            };
            assert_eq!(err.message, "cannot assign to 'eval' or 'arguments' in strict mode");
            assert_eq!(err.line, 3);
            assert!(!err.at_eof);
            assert_eq!(last_error_span(), (end, end + 1));
        }
    }

    #[test]
    fn standalone_operands_still_check_restricted_names_and_literals() {
        for (src, ok) in [
            ("function f() { 'use strict'; return 010; }", false),
            ("function f() { 'use strict'; return g(x, static); }", false),
            ("function f() { return [a, this, true, null, 0x10, 't', 2n]; }", true),
            ("function* f() { return yield; }", true),
            ("async function f() { return await; }", false),
            ("function f() { return a ? b : c; }", true),
            ("function f() { return (a) => a; }", true),
            ("function f() { return #key; }", false),
            ("function f() { return (() => i)(); }", true),
        ] {
            assert_eq!(parse_script_lazy(src).is_ok(), ok, "{src}");
            assert_eq!(with_eager_bodies(|| parse_script(src, false)).is_ok(), ok, "{src}");
        }
    }

    #[test]
    fn early_errors_in_expressions_apply_before_lazy_calls() {
        for (src, ok) in [
            ("const f = #x => 1;", false),
            ("function f() { return async #x => 1; }", false),
            ("class C { #x; m() { return #x => 1; } }", false),
            ("class C { #x; m() { return x => x.#x; } }", true),
            ("class #C {}", false),
            ("const C = class #D {};", false),
            (r"function f() { return th\u0069s; }", false),
            (r"function f() { return typ\u0065of x; }", false),
            (r"class C extends B { m() { return sup\u0065r.x; } }", false),
            (r"function f(o) { return o.th\u0069s + o.typ\u0065of; }", true),
            ("class C { x = () => { return `${arguments}`; } }", false),
            ("class C { static { `${await}`; } }", false),
            ("class C { x = `${function () { return arguments; }}`; }", true),
        ] {
            assert_eq!(parse_script_lazy(src).is_ok(), ok, "{src}");
            assert_eq!(with_eager_bodies(|| parse_script(src, false)).is_ok(), ok, "{src}");
        }
    }

    #[test]
    fn private_checks_see_escaped_names_substitutions_and_lazy_scopes() {
        let good = r"class A { f() { return `${this.#\u0078}`; } #x = 42; }";
        let bad = r"class A { f() { return `${this.#\u0079}`; } #x = 42; }";
        for (src, ok) in [
            (good, true),
            (bad, false),
            ("function f() { return #missing; }", false),
            ("class A { f() { return ([this.#no]); } }", false),
            ("class A { f() { return import('m', this.#no); } }", false),
            ("class A { f() { let {[this.#no]: x} = this; } }", false),
            ("class A { f() { let {[this.#ok]: x} = this; } #ok; }", true),
        ] {
            assert_eq!(parse_script_lazy(src).is_ok(), ok, "{src}");
            assert_eq!(with_eager_bodies(|| parse_script(src, false)).is_ok(), ok, "{src}");
            assert_eq!(parse_module(src).is_ok(), ok, "{src}");
        }
    }

    #[test]
    fn private_names_in_decorator_expressions_follow_their_class_scopes() {
        for (src, ok) in [
            ("@obj.#missing class C {}", false),
            ("@obj.#x class C { #x; }", false),
            ("class C { @obj.#missing x; }", false),
            ("class C { @dec(obj.#x) m() {} #x; }", true),
            ("function f() { @dec(obj.#missing) class C {} }", false),
            ("class A { f() { @obj.#x class C {} } #x; }", true),
        ] {
            assert_eq!(parse_script_lazy(src).is_ok(), ok, "{src}");
            assert_eq!(with_eager_bodies(|| parse_script(src, false)).is_ok(), ok, "{src}");
        }
    }

    #[test]
    fn large_export_lists_report_the_first_duplicate_in_source_order() {
        let decls: String = (0..64).map(|i| format!("export let v{i};")).collect();
        assert!(parse_module(&decls).is_ok());
        let err = parse_module(&format!("{decls} export {{ v31, v3 }};")).unwrap_err();
        assert_eq!(err.message, "duplicate export name 'v31'");
        assert!(parse_module("export var a, b; export { a as c, b as d };").is_ok());
        assert!(parse_module("export { missing };").is_err());
    }

    #[test]
    fn identifier_and_member_text_survive_the_tokens_without_copying() {
        let src = r#"repeat.repeat; \u0072epeat; "repeat"; repeat.default;"#;
        let body = parse_script(src, false).unwrap();
        let Stmt::Expr(Expr::Member { obj, prop, .. }) = &body[0] else { panic!() };
        let Expr::Ident(id) = &**obj else { panic!() };
        let Stmt::Expr(Expr::Ident(escaped)) = &body[1] else { panic!() };
        let Stmt::Expr(Expr::Str(literal)) = &body[2] else { panic!() };
        assert_eq!(id.as_ref(), "repeat");
        assert!(Rc::ptr_eq(id, prop));
        assert!(Rc::ptr_eq(id, escaped));
        assert!(Rc::ptr_eq(id, literal));
        let Stmt::Expr(Expr::Member { prop, .. }) = &body[3] else { panic!() };
        assert_eq!(prop.as_ref(), "default");

        let encoded = crate::snapshot::encode(&body, src);
        let decoded = crate::snapshot::decode(&encoded, src).unwrap();
        assert_eq!(crate::snapshot::encode(&decoded, src), encoded);
    }

    #[test]
    fn lookahead_preserves_literal_payloads_and_binding_checks() {
        for src in [
            "const f = async x => x.default; const o = {default: 3n, 4n: 5, 's': 6};",
            "function f(a) { function a() {} var a; return a; }",
            "tag`before${nested`x${n}`}after`; new tag`x`; `plain${x}`; /ab+/gi;",
            "function g(t) { return [t`k${t.x}`, /ab+/gi, 7n, `raw${t}`]; }",
        ] {
            assert!(parse_script_lazy(src).is_ok(), "{src}");
            assert!(with_eager_bodies(|| parse_script(src, false)).is_ok(), "{src}");
        }
        for src in [
            "function f(a) { let a; }",
            "function f({a}) { const a = 1; }",
            "async await => 1;",
            "a?.b`tag`;",
            "/x/gg;",
        ] {
            assert!(with_eager_bodies(|| parse_script(src, false)).is_err(), "{src}");
        }
    }

    /// A function body that fails the syntax-only pass inside a loop body must not leave the
    /// pass's loop depth reset (it underflowed: `attempt to subtract with overflow`).
    #[test]
    fn failed_nested_body_inside_loop_does_not_underflow_loop_depth() {
        let sources = [
            "function f() { while (0) (() => { let a; let a; }); }",
            "function f() { do (() => { let a; let a; }); while (0) }",
            "function f() { for (;;) (function () { let a; let a; }); }",
            // The fuzz input that found it (js_parse).
            "t(uY=>{{{{(t(uI=>{{t(uY=>{{\u{c}\u{c}\u{c}\u{c}\u{c}-\u{c}f\u{c}\u{c}\u{c}\u{c}}do{{(t(uY=>{{Y>=\u{c}\u{c}}}}}}}}\u{c}\u{c}\u{c}\u{c}\u{c}\u{c}\u{c}-\u{c}f\u{c}\u{c}\u{c}\u{c}}dor(;MiY=t(uu",
        ];
        for src in sources {
            assert!(parse_script(src, false).is_err(), "{src}");
            assert!(parse_script(src, true).is_err(), "{src}");
            assert!(parse_script_lazy(src).is_err(), "{src}");
        }
    }
}

#[cfg(test)]
mod src_map_tests {
    use super::*;

    /// Token offsets are bytes: function text and lazily re-parsed bodies line up with the
    /// source around multi-byte characters.
    #[test]
    fn function_text_spans_non_ascii_source() {
        let src = "var s = 'h\u{e9}llo \u{1F600}';\nfunction f(\u{e9}) { return `\u{fc}${\u{e9}}` + function g() { return '\u{2603}'; }; }\nfunction h() {}";
        let body = parse_script_lazy(src).unwrap();
        let funcs: Vec<&Rc<Function>> = body
            .iter()
            .filter_map(|s| match s {
                Stmt::FuncDecl(f) => Some(f),
                _ => None,
            })
            .collect();
        let text = |f: &Function| f.source.text().unwrap().to_string();
        assert!(text(funcs[0]).starts_with("function f(\u{e9}) {"));
        assert!(text(funcs[0]).ends_with("'\u{2603}'; }; }"));
        assert_eq!(text(funcs[1]), "function h() {}");
        let lazy = funcs[0].lazy.borrow().clone().expect("lazy body");
        let inner = parse_lazy_body(&lazy, funcs[0]).unwrap();
        let Stmt::Return(Some(Expr::Binary { right, .. })) = &inner[0] else {
            panic!("{inner:?}");
        };
        let Expr::Func(g) = &**right else {
            panic!("{right:?}");
        };
        assert_eq!(text(g), "function g() { return '\u{2603}'; }");
    }
}

#[cfg(test)]
mod parameter_storage_tests {
    use super::*;

    #[test]
    fn loaded_function_graph_has_no_spare_parameter_slots() {
        let source: String = (0..1024)
            .map(|index| format!("function f{index}(value) {{ return value; }}\n"))
            .collect();
        for body in [
            parse_script(&source, false).unwrap(),
            parse_script_lazy(&source).unwrap(),
        ] {
            let (mut used, mut capacity) = (0, 0);
            for statement in body {
                let Stmt::FuncDecl(function) = statement else {
                    panic!("expected function");
                };
                used += function.params.len();
                capacity += function.params.capacity();
            }
            assert_eq!(used, 1024);
            assert_eq!(
                capacity, used,
                "loaded functions must not retain parser growth capacity"
            );
        }
    }

    #[test]
    fn compact_parameters_keep_defaults_patterns_rest_and_reflection() {
        let mut engine = crate::Engine::new();
        let value = engine
            .eval(
                r#"
            function ordinary({value}, multiplier = 3, ...rest) {
                return value * multiplier + rest.length;
            }
            const arrow = ([value], ...rest) => value + rest.length;
            const object = { method(value, increment = 1) { return value + increment; } };
            ordinary({value: 7}, undefined, 1, 2) + arrow([4], 9) + object.method(2)
                + ordinary.length + arrow.length + object.method.length;
        "#,
                false,
            )
            .unwrap();
        assert!(matches!(value, crate::Completion::Value(number) if number == "34"));
    }
}

#[cfg(test)]
mod reloadable_eager_body_tests {
    use super::*;

    #[test]
    fn dynamic_wrapper_releases_and_reparses_its_initial_body() {
        let source = "function anonymous({value}, multiplier = 3, ...rest) { return value * multiplier + rest.length; }";
        let mut program = parse_script_inner(source, false, false, false, &[], true, true).unwrap();
        let Stmt::FuncDecl(function) = program.remove(0) else {
            panic!("function required")
        };
        let original = Rc::downgrade(function.body.borrow().as_ref().unwrap());
        assert!(function.lazy.borrow().is_some());
        assert!(function.release_body());
        assert!(
            original.upgrade().is_none(),
            "cold AST must actually be freed"
        );
        function.ensure_body().unwrap();
        assert!(!function.body.borrow().as_ref().unwrap().is_empty());
        assert!(function.source().unwrap().contains("multiplier = 3"));
        assert!(function.release_body());
        function.ensure_body().unwrap();
    }

    #[test]
    fn eager_mode_and_dynamic_creation_errors_are_preserved() {
        let source = "function anonymous() { return 7; }";
        let program = parse_script_inner(source, false, false, false, &[], false, true).unwrap();
        let Stmt::FuncDecl(function) = &program[0] else {
            panic!("function required")
        };
        assert!(function.lazy.borrow().is_none());
        assert!(!function.release_body());
        for source in [
            "function anonymous() { const x; }",
            "function anonymous(value = 1) { 'use strict'; return value; }",
            "function anonymous(value) { let value; }",
        ] {
            assert!(parse_script_inner(source, false, false, false, &[], true, true).is_err());
        }
    }

    #[test]
    fn repeated_collection_keeps_dynamic_semantics_and_iife_captures() {
        let mut engine = crate::Engine::new();
        let value = engine
            .eval(
                r#"
            const dynamic = new Function('{value}', 'multiplier = 3', '...rest',
                'return value * multiplier + rest.length + arguments.length;');
            const strict = new Function('"use strict"; return this === undefined;');
            const capture = (function () { let value = 40; return () => ++value; })();
            const gen = new (Object.getPrototypeOf(function*(){}).constructor)('yield 8;');
            const template = new Function('tag', 'return tag`hello`;');
            const tag = strings => strings;
            const first = template(tag);
            let total = 0;
            for (let i = 0; i < 3; ++i) {
                $262.gc(); $262.gc();
                if (!strict() || template(tag) !== first || gen().next().value !== 8)
                    throw new Error('reload changed execution context or template identity');
                total += dynamic({value: 7}, undefined, 1, 2) + capture();
            }
            total + dynamic.length;
        "#,
                false,
            )
            .unwrap();
        assert!(matches!(value, crate::Completion::Value(number) if number == "208"));
    }
}

#[cfg(test)]
mod reloadable_expression_body_tests {
    use super::*;

    #[test]
    fn concise_arrow_ast_is_released_and_reloaded_from_original_source() {
        let source = "const arrow = value => ({text: 'é', value: value + 3});";
        let program = parse_script_lazy(source).unwrap();
        let Stmt::VarDecl { decls, .. } = &program[0] else {
            panic!("declaration")
        };
        let Some(Expr::Func(function)) = &decls[0].1 else {
            panic!("arrow")
        };
        let body = Rc::downgrade(function.body.borrow().as_ref().unwrap());
        assert!(function.expr_body);
        {
            let guard = function.lazy.borrow();
            let lazy = guard.as_ref().unwrap();
            assert_eq!(
                lazy.src.get(lazy.start as usize, lazy.end as usize).unwrap(),
                "({text: 'é', value: value + 3})"
            );
        }
        assert!(function.release_body());
        assert!(body.upgrade().is_none());
        function.ensure_body().unwrap();
        assert!(matches!(
            &function.body.borrow().as_ref().unwrap()[0],
            Stmt::Return(Some(_))
        ));
        assert_eq!(
            function.source().unwrap().as_ref(),
            "value => ({text: 'é', value: value + 3})"
        );
    }

    #[test]
    fn reloaded_arrows_keep_lexical_context_and_template_identity() {
        let mut engine = crate::Engine::new();
        let value = engine
            .eval(
                r#"
            class Base { value() { return 4; } }
            class Derived extends Base {
                #value = 7;
                reader = (increment = 2) => this.#value + super.value() + increment;
            }
            function Capture() { this.reader = () => new.target === Capture; }
            function scope(value) { return increment => eval('value + increment + arguments[0]'); }
            const object = new Derived();
            const capture = new Capture();
            const scoped = scope(4);
            const tag = strings => strings;
            const template = () => tag`é`;
            const first = template();
            let total = 0;
            for (let index = 0; index < 3; ++index) {
                $262.gc(); $262.gc();
                if (!capture.reader() || template() !== first) throw new Error('lexical identity');
                total += object.reader() + scoped(1);
            }
            total;
        "#,
                false,
            )
            .unwrap();
        assert!(matches!(value, crate::Completion::Value(value) if value == "66"));
    }
}

#[cfg(test)]
mod skimmed_body_tests {
    use super::*;

    fn big_source(extra: &str) -> String {
        let mut src = String::from("var seed = 0;\n");
        let mut i = 0;
        while src.len() < SKIM_MIN_BYTES + 1024 {
            src.push_str(&format!(
                "function f{i}(a, b) {{ \"use strict\"; var r = /x{i}/.test(a) ? [1, 2].map(function (v) {{ return v * b; }}) : `t${{a}}`; return r; }}\n"
            ));
            i += 1;
        }
        src.push_str(extra);
        src
    }

    fn lazy_text(f: &Function) -> String {
        let guard = f.lazy.borrow();
        let lazy = guard.as_ref().expect("lazy body");
        lazy.src.get(lazy.start as usize, lazy.end as usize).unwrap().to_string()
    }

    #[test]
    fn large_script_bodies_stay_lazy_with_exact_ranges() {
        let src = big_source("(function () { return seed; })();\n");
        let program = parse_script_lazy(&src).unwrap();
        let Stmt::FuncDecl(first) = &program[1] else {
            panic!("function declaration")
        };
        let text = lazy_text(first);
        assert!(text.starts_with("{ \"use strict\"; var r = /x0/"), "{text}");
        assert!(text.ends_with("return r; }"), "{text}");
        assert!(program.iter().skip(1).filter(|s| matches!(s, Stmt::FuncDecl(_))).count() > 100);
    }

    #[test]
    fn large_script_body_errors_are_reported_at_load() {
        let src = big_source("function bad() { let a; let a; }\n");
        assert!(parse_script_lazy(&src).is_err());
        let src = big_source("function bad() { return @; }\n");
        assert!(parse_script_lazy(&src).is_err());
    }

    #[test]
    fn lex_errors_in_a_skimmed_lazy_body_match_the_unskimmed_ones() {
        for bad in [
            "function bad() { var s = \"abc;\n return 1; }\n",
            "function bad() { return /abc\n/; }\n",
            "function bad() { return `abc; }\n",
            "function bad() { return \"\\u{zz}\"; }\n",
            "function bad() { return 08n; }\n",
        ] {
            let small = parse_script_lazy(&format!("var a;\n{bad}")).expect_err("small error");
            let src = big_source(bad);
            let before = src[..src.len() - bad.len()].matches('\n').count();
            let big = parse_script_lazy(&src).expect_err("large error");
            assert_eq!(big.message, small.message, "{bad:?}");
            assert_eq!(big.line as usize, small.line as usize - 1 + before, "{bad:?}");
        }
    }

    fn padding(tag: &str) -> String {
        let mut pad = String::new();
        let mut i = 0;
        while pad.len() < SKIM_MIN_BYTES + 1024 {
            pad.push_str(&format!("function {tag}{i}(a, b) {{ return a * {i} + b; }}\n"));
            i += 1;
        }
        pad
    }

    fn nested_source(innermost: &str) -> String {
        let (p1, p2, p3) = (padding("p"), padding("q"), padding("r"));
        format!(
            "var out;\n(function l1() {{\n{p1}\n(function l2() {{\n{p2}\n(function l3() {{\n{p3}\n{innermost}\n}})();\n}})();\n}})();\n"
        )
    }

    #[test]
    fn skim_nests_three_levels_and_keeps_function_text() {
        let src = nested_source("out = function inner( x ) { return x * 2; };");
        let mut engine = crate::Engine::new();
        let value = engine
            .eval(&format!("{src}[out.toString(), out(21)].join('|');"), false)
            .unwrap();
        assert!(
            matches!(value, crate::Completion::Value(value) if value == "function inner( x ) { return x * 2; }|42")
        );
    }

    #[test]
    fn early_error_deep_in_nested_skimmed_bodies_is_reported() {
        let src = nested_source("out = function inner() { let a; let a; };");
        assert!(parse_script_lazy(&src).is_err());
        let (p1, p2, p3) = (padding("p"), padding("q"), padding("r"));
        let src = format!(
            "var l1 = function () {{\n{p1}\nvar l2 = function () {{\n{p2}\nvar l3 = function () {{\n{p3}\nlet a; let a;\n}};\n}};\n}};\n"
        );
        assert!(parse_script_lazy(&src).is_err());
        let ok = src.replace("let a; let a;", "let a; let b;");
        assert!(parse_script_lazy(&ok).is_ok());
    }

    #[test]
    fn early_error_line_deep_in_hinted_bodies_is_exact() {
        let src = nested_source("out = function inner() {\n\n let a;\n let a; };");
        let want = src[..src.find("let a;\n let a;").unwrap()].matches('\n').count() as u32 + 1;
        let err = parse_script_lazy(&src).expect_err("redeclaration");
        assert_eq!(err.line, want + 1, "{}", err.message);
    }

    #[test]
    fn huge_function_argument_never_holds_all_its_tokens() {
        let mut body = String::new();
        let mut i = 0;
        while body.len() < SKIM_MIN_BYTES + 1024 {
            body.push_str(&format!(
                "function g{i}(a, b) {{ var r = 0; {} return r; }}\n",
                "r += a * b + 1; ".repeat(20)
            ));
            i += 1;
        }
        let src = format!("f(function () {{\n{body}}});\n");
        let total = crate::lexer::tokenize(&src).unwrap().len();
        crate::lexer::PEAK_TOKENS.with(|p| p.set(0));
        parse_script_lazy(&src).unwrap();
        let peak = crate::lexer::PEAK_TOKENS.with(|p| p.get());
        assert!(peak > 0);
        assert!(peak * 4 < total, "peak {peak} of {total} tokens");
    }

    #[test]
    fn huge_lazy_body_never_holds_all_its_tokens() {
        let mut body = String::new();
        let mut count = 0;
        while body.len() < SKIM_MIN_BYTES + 1024 {
            body.push_str(&format!(
                "function g{count}(a, b) {{ var r = 0; {} return r; }}\n",
                "r += a * b + 1; ".repeat(20)
            ));
            count += 1;
        }
        let src = format!("var w = function () {{\n{body}}};\n");
        let total = crate::lexer::tokenize(&src).unwrap().len();
        let program = parse_script_lazy(&src).unwrap();
        let Stmt::VarDecl { decls, .. } = &program[0] else {
            panic!("var declaration")
        };
        let Some(Expr::Func(w)) = &decls[0].1 else {
            panic!("function expression")
        };
        let lazy = w.lazy.borrow().clone().expect("lazy body");
        crate::lexer::PEAK_TOKENS.with(|p| p.set(0));
        let stmts = parse_lazy_body(&lazy, w).unwrap();
        let peak = crate::lexer::PEAK_TOKENS.with(|p| p.get());
        assert_eq!(stmts.len(), count);
        assert!(peak > 0);
        assert!(peak * 4 < total, "peak {peak} of {total} tokens");
        let Stmt::FuncDecl(g) = &stmts[3] else {
            panic!("function declaration")
        };
        assert!(lazy_text(g).ends_with("return r; }"));
    }

    #[test]
    fn large_dynamic_function_parses_outer_body_eagerly() {
        let body = big_source("");
        let wrapped = format!("(function anonymous(\n) {{\n{body}\n}})");
        let program = parse_dynamic_function(&wrapped).unwrap();
        assert!(!program.is_empty());
    }
}
