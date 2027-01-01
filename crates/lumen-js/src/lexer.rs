//! Hand-written tokenizer over the UTF-8 source (token offsets are bytes). Produces the full
//! token list up front and resolves the classic `/`-is-it-a-regex-or-division ambiguity by
//! tracking whether the previously emitted token can end an expression.

use crate::spelling::dispatch::*;
use crate::token::{
    Keyword, Name, Num, Packed, Punct, RegexTok, SubToks, Tok, TokVec, Token, TplPart,
};
use lumen_common::float::text::{radix_prefixed, without_separators};
use lumen_common::scan::{ascii_identifier_part, ascii_identifier_prefix, decimal_prefix, quoted_prefix};
use std::borrow::Cow;
use std::rc::Rc;

mod data;
mod jsx;

#[derive(Debug, Clone)]
pub struct LexError {
    pub message: String,
    pub line: u32,
    /// The lexer ran out of input mid-construct (unterminated template/comment/...). A REPL uses
    /// this to keep reading lines instead of reporting a SyntaxError.
    pub at_eof: bool,
}

/// Tokens of a skimmed body kept before its middle is dropped as the lexer goes, and the
/// trailing tokens always kept for the lexer's look-behind.
const SKIM_WINDOW: usize = 512;
const SKIM_TAIL: usize = 48;

#[cfg(test)]
thread_local! {
    /// The most tokens any lexer on this thread held at once.
    pub(crate) static PEAK_TOKENS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// The bodies [`Lexer::skip_body`] jumped over on this thread.
    pub(crate) static SKIPPED_BODIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// The bodies [`Lexer::skip_body`] jumped over on this thread by a recorded hint.
    pub(crate) static HINTED_BODIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The body being skimmed: where its `{` sits in the output and the source.
#[derive(Clone, Copy)]
struct SkimMark {
    brace_depth: usize,
    out_len: usize,
    line: u32,
    start: u32,
}

/// What the previous token says about a following `/`, `{` or `function`.
#[derive(Clone, Copy, PartialEq)]
enum Prev {
    /// No token yet.
    Start,
    /// A literal, or the `Eof`/`Skim` stand-ins: an operand has ended.
    Operand,
    Ident,
    /// `async` at the start of a statement: `async function` there is a declaration.
    AsyncStmt,
    Await,
    Yield,
    Kw(Keyword),
    Punct(Punct),
}

impl Prev {
    fn of(kind: &Tok) -> Prev {
        match kind {
            Tok::Num(_)
            | Tok::BigInt(_)
            | Tok::Str(_)
            | Tok::Template(_)
            | Tok::Jsx(_)
            | Tok::Data(_)
            | Tok::Regex(_)
            | Tok::Skim
            | Tok::Eof => Prev::Operand,
            Tok::Ident(w) => Prev::of_ident(w),
            Tok::Keyword(k) => Prev::Kw(*k),
            Tok::Punct(p) => Prev::Punct(*p),
        }
    }

    fn of_ident(word: &str) -> Prev {
        match word {
            "await" => Prev::Await,
            "yield" => Prev::Yield,
            _ => Prev::Ident,
        }
    }

    /// Whether a `/` after this token begins a regex literal (we are at the start of an
    /// expression) rather than a division.
    fn regex_allowed(self, start_div: bool, br: &Brackets) -> bool {
        match self {
            Prev::Start => !start_div,
            Prev::Operand | Prev::Ident | Prev::AsyncStmt => false,
            // `await`/`yield` are contextual: when they are keywords (module top level, async or
            // generator bodies) they prefix an expression, so a following `/` starts a regex. They
            // are identifiers here since the lexer lacks that context; allow the regex form —
            // division right after a bare `await`/`yield` identifier is vanishingly rare.
            Prev::Await | Prev::Yield => true,
            Prev::Kw(k) => !matches!(
                k,
                Keyword::This | Keyword::Super | Keyword::True | Keyword::False | Keyword::Null
            ),
            // Calls/grouping and brackets produce values; a control header ends a statement
            // prefix. Braces distinguish a block (regex) from an object literal (division).
            Prev::Punct(Punct::RParen) => br.last_close_control,
            Prev::Punct(Punct::RBracket) => false,
            Prev::Punct(Punct::RBrace) => br.last_close_block,
            Prev::Punct(_) => true,
        }
    }

    /// Whether a `function`/`class` keyword after this token sits at statement position (a
    /// declaration, whose body's closing `}` ends a statement).
    fn at_statement_start(self, br: &Brackets) -> bool {
        match self {
            Prev::Start | Prev::AsyncStmt => true,
            Prev::Punct(Punct::Semi | Punct::LBrace) => true,
            Prev::Punct(Punct::RBrace) => br.last_close_block,
            Prev::Kw(k) => matches!(
                k,
                Keyword::Else
                    | Keyword::Do
                    | Keyword::Try
                    | Keyword::Finally
                    | Keyword::Export
                    | Keyword::Default
            ),
            _ => false,
        }
    }

    /// Whether a `{` after this token (other than a `)`) opens a block or control body rather
    /// than an object literal.
    fn block_follows(self) -> bool {
        match self {
            Prev::Start => true,
            Prev::Punct(p) => matches!(p, Punct::Semi | Punct::LBrace | Punct::RBrace | Punct::Arrow),
            Prev::Kw(k) => matches!(
                k,
                Keyword::Else | Keyword::Do | Keyword::Try | Keyword::Finally | Keyword::Catch
            ),
            _ => false,
        }
    }

    /// Whether a `(` after this token (and `before` it) opens a control-statement header.
    fn opens_control_paren(self, before: Prev) -> bool {
        match self {
            Prev::Kw(
                Keyword::If
                | Keyword::For
                | Keyword::While
                | Keyword::With
                | Keyword::Switch
                | Keyword::Catch,
            ) => !matches!(before, Prev::Punct(Punct::Dot | Punct::OptChain)),
            Prev::Await => before == Prev::Kw(Keyword::For),
            _ => false,
        }
    }
}

/// A lazy parser may need the end of a function before it can decide
/// whether to build its body. The lexer already knows the brace depth
/// to resolve slashes. Remember long ranges to avoid indexing every
/// token in those bodies again. A substitution has its own brackets.
pub(super) type BodyEnds = crate::fasthash::FastMap<usize, usize>;

#[derive(Default)]
struct BodyMarks {
    // Limit auxiliary storage for deeply nested or malformed sources.
    // The parser still matches deeper braces by ordinary lookahead.
    opens: [usize; 16],
    ends: BodyEnds,
}

/// Declaration boundaries an editor can lex in isolation. Only the grammar
/// can determine whether a head and closing brace delimit the same statement.
#[cfg(feature = "incremental")]
#[derive(Default)]
pub(crate) struct DeclarationBounds {
    expression_start: bool,
    starts: Vec<(u32, bool)>,
    ends: Vec<(u32, bool)>,
    assignments: Vec<u32>,
    binding_ends: Vec<(u32, Option<bool>)>,
}

/// The lexical goal can differ from the grammar after an implicit
/// semicolon. Preserve the lexer's actual choice on both boundaries.
#[cfg(feature = "incremental")]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DeclarationGoal {
    Braced { expression_start: bool, closes_block: bool },
    // An explicit semicolon resets the slash goal. At an implicit end,
    // a following function or class can still depend on the last token.
    Binding { implicit: Option<bool> },
}

#[cfg(feature = "incremental")]
impl DeclarationBounds {
    pub(crate) fn goal(&self, start: u32, end: u32) -> Option<DeclarationGoal> {
        let i = self.starts.binary_search_by_key(&start, |t| t.0).ok()?;
        let j = self.ends.binary_search_by_key(&end, |t| t.0).ok()?;
        Some(DeclarationGoal::Braced { expression_start: self.starts[i].1, closes_block: self.ends[j].1 })
    }

    /// The grammar has already established a single identifier binding.
    /// Its assignment is the only one before the initializer, even if a
    /// default parameter or a concise arrow body also uses `=`.
    pub(crate) fn binding(&self, first: u32, initializer: u32, end: u32) -> Option<DeclarationGoal> {
        let i = self.assignments.partition_point(|&at| at < first);
        if *self.assignments.get(i)? >= initializer {
            return None;
        }
        let j = self.binding_ends.binary_search_by_key(&end, |t| t.0).ok()?;
        Some(DeclarationGoal::Binding { implicit: self.binding_ends[j].1 })
    }
}

/// Both grammars insert semicolons. At a missing semicolon require EOF
/// or a declaration head on a new line. A parenthesis, bracket, slash,
/// template or operator on the next line might extend the new initializer.
/// Inspect the current suffix on every edit, including after a repair.
#[cfg(feature = "incremental")]
pub(crate) fn implicit_binding_end(rest: &str) -> bool {
    let next = rest.trim_start_matches(|c| matches!(c, ' ' | '\t') || is_line_terminator(c));
    if next.is_empty() {
        return true;
    }
    let gap = &rest[..rest.len() - next.len()];
    gap.contains(is_line_terminator)
        && matches!(
            next.split_once(char::is_whitespace),
            Some(("const" | "let" | "var" | "export" | "function" | "class", _))
        )
}

/// The open brackets as far as the `/` ambiguity needs them.
#[derive(Default)]
struct Brackets {
    #[cfg(feature = "incremental")]
    declarations: Option<Box<DeclarationBounds>>,
    bodies: Option<Box<BodyMarks>>,
    /// One entry per open `{`: `true` if it opened a block/function body (statement position),
    /// `false` if an object literal (expression position). Used to disambiguate a `/` after `}`.
    braces: Vec<bool>,
    /// One entry per open `(`: it opens a control header. Call/grouping parentheses produce
    /// values; a following slash must tell those apart before scanning a regex body.
    parens: Vec<bool>,
    /// One entry per `function` keyword whose body has not opened yet: `true` if the function is
    /// an *expression* (so its body `}` is followed by division), `false` if a *declaration*
    /// (its `}` ends a statement, so a `/` after it is a regex).
    pending_fn: Vec<bool>,
    /// Set by a `class` keyword: the next `{` is the class body, classified by whether the class
    /// is a declaration (statement position) or an expression.
    pending_class: Option<bool>,
    /// A `/` after a block-closing `}` begins a regex; after an object-literal-closing `}` it is
    /// division.
    last_close_block: bool,
    last_close_control: bool,
    /// The token list is a template substitution: its start is an expression, not a statement.
    expr_start: bool,
}

/// Where [`Brackets`] stood, to rewind to.
struct BracketsMark {
    lens: [usize; 3],
    pending_class: Option<bool>,
    last_close: [bool; 2],
}

impl Brackets {
    /// A template substitution starts with an expression. In particular,
    /// `{}`, `function() {}` and `class {}` can be followed by division.
    fn substitution() -> Self {
        Self { expr_start: true, ..Self::default() }
    }

    fn mark(&self) -> BracketsMark {
        BracketsMark {
            lens: [self.braces.len(), self.parens.len(), self.pending_fn.len()],
            pending_class: self.pending_class,
            last_close: [self.last_close_block, self.last_close_control],
        }
    }

    /// Back to `mark`, provided nothing below it was popped since.
    fn rewind(&mut self, mark: &BracketsMark) {
        self.braces.truncate(mark.lens[0]);
        self.parens.truncate(mark.lens[1]);
        self.pending_fn.truncate(mark.lens[2]);
        self.pending_class = mark.pending_class;
        [self.last_close_block, self.last_close_control] = mark.last_close;
    }

    fn open_paren(&mut self, prev: Prev, before: Prev) {
        self.parens.push(prev.opens_control_paren(before));
    }

    fn close_paren(&mut self) {
        self.last_close_control = self.parens.pop().unwrap_or(false);
    }

    // A keyword used as an object key may leave a pending class or
    // function head even when the surrounding braces all match.
    #[cfg(feature = "incremental")]
    fn clear_for_declaration(&self) -> bool {
        self.declarations.is_some() && self.braces.is_empty() && self.parens.is_empty()
            && self.pending_fn.is_empty() && self.pending_class.is_none()
    }

    #[cfg(feature = "incremental")]
    fn record_declaration(&mut self, start: u32, prev: Prev) {
        if self.clear_for_declaration() {
            let expression = !self.statement_position(prev);
            if let Some(bounds) = &mut self.declarations {
                bounds.starts.push((start, expression));
            }
        }
    }

    fn statement_position(&self, prev: Prev) -> bool {
        prev.at_statement_start(self) && !(prev == Prev::Start && self.expr_start)
    }

    fn function_keyword(&mut self, prev: Prev) {
        let is_expr = !self.statement_position(prev);
        self.pending_fn.push(is_expr);
    }

    fn class_keyword(&mut self, prev: Prev) {
        self.pending_class = Some(self.statement_position(prev));
    }

    /// Classify an opening `{` (about to be pushed): does the matching `}` end at statement
    /// position (a block, control body, or function *declaration* body → a following `/` is a
    /// regex) or at value position (an object literal or function *expression* body → division)?
    /// Returns whether it opens a class body.
    fn open_brace(&mut self, prev: Prev) -> bool {
        let class_body = self.pending_class.is_some();
        let ends_stmt = match self.pending_class.take() {
            Some(is_decl) => is_decl,
            None if prev == Prev::Punct(Punct::RParen) => {
                // A body after `)` — either a function body (classified by `pending_fn`) or a
                // control block / method (statement position).
                self.pending_fn.pop().is_none_or(|is_expr| !is_expr)
            }
            None if prev == Prev::Start && self.expr_start => false,
            None => prev.block_follows(),
        };
        self.braces.push(ends_stmt);
        class_body
    }

    /// Whether a `{` after the token `prev`, where an expression may start, opens an object literal.
    fn literal_follows(&self, prev: Prev) -> bool {
        let body = prev == Prev::Punct(Punct::RParen) || prev.block_follows() && !(prev == Prev::Start && self.expr_start);
        !body && self.pending_class.is_none()
    }

    fn close_brace(&mut self) {
        self.last_close_block = self.braces.pop().unwrap_or(false);
    }
}

struct Lexer<'a> {
    src: &'a str,
    bytes: &'a [u8],
    /// Byte offset of the cursor in `src`.
    pos: usize,
    line: u32,
    out: TokVec,
    nl_pending: bool,
    /// Script goal: Annex B HTML-like comments are recognised. Off for modules.
    html_comments: bool,
    /// Set while reading a string that contained a legacy octal / `\8` / `\9` escape.
    pending_legacy: bool,
    /// Set while reading a string that contained a lone (unpaired) surrogate `\u` escape.
    pending_lone_surrogate: bool,
    /// Byte offset where the token currently being scanned began.
    tok_start: usize,
    br: Brackets,
    /// Parallel to `br.parens`: the `(` opens the parameter list of a `function`.
    fn_paren_stack: Vec<bool>,
    last_close_fn_head: bool,
    /// Parallel to `br.braces`: the `{` opens a `function` body.
    fn_brace_stack: Vec<bool>,
    /// `function` bodies currently open.
    fn_depth: u32,
    /// Replace the tokens of each `function` body nested in at least this many others with
    /// [`Tok::Skim`] (see [`LexOpts::skim_min_depth`]).
    skim_min_depth: Option<u32>,
    skim_open: Option<SkimMark>,
    /// TypeScript source: a postfix non-null `!` (`x!`) ends an expression, so a `/` after it is
    /// a division.
    ts: bool,
    jsx: bool,
    /// Where `/**` comments go (their byte ranges), when the caller asked for them (the typed
    /// tier's JSDoc side table). Only a JSDoc comment costs anything.
    docs: Option<Vec<(u32, u32)>>,
    /// The range starts in operator position: a leading `/` is a division (the parser re-lexing a
    /// regex it met where an operator belongs).
    start_div: bool,
    /// Identifier names seen so far (see `Tok::Ident`).
    idents: crate::fasthash::FastSet<Name>,
    words: lumen_common::scan::WordCache<Result<Name, Keyword>>,
    /// See [`LexOpts::offset`].
    offset: u32,
    /// Where the function bodies a skim jumped over end, from the lex that already scanned them.
    hints_in: Option<Rc<SkimHints>>,
    /// The function bodies the skim scans cross, recorded for later re-lexes of enclosing bodies.
    hints_out: Option<SkimHints>,
    hints_paused: bool,
    scan_heads: Vec<bool>,
    scan_fns: Vec<(u32, u32)>,
    tries: data::Tries,
}

/// The `function` bodies seen while skimming, sorted by the offset of their `{`: with each, the
/// offset of its `}` shifted left once, with the low bit set if a line break precedes that `}`.
/// A body re-lexed later jumps to the recorded `}` instead of scanning to it again.
pub(crate) type SkimHints = Vec<(u32, u32)>;

const HINT_OPEN: u32 = u32::MAX;
const HINT_MIN_BYTES: u32 = 512;

/// Tokenize `src`. A lex error is reported as a SyntaxError by the caller.
pub fn tokenize(src: &str) -> Result<Vec<Token>, LexError> {
    tokenize_goal(src, true).map(TokVec::into_vec)
}

/// Tokenize with an explicit goal: `html_comments` is true for Scripts (Annex B `<!--`/`-->`
/// comments apply) and false for Modules (where they are ordinary punctuation, i.e. errors).
pub fn tokenize_goal(src: &str, html_comments: bool) -> Result<TokVec, LexError> {
    tokenize_range(src, html_comments, 1)
}

/// Tokenize a range cut out of a larger source (a function body parsed lazily): `line` is the
/// line its first char is on, so the tokens carry the same lines they would have had in a
/// whole-file tokenization. Token offsets are bytes into `src`; the parser maps them back
/// to byte offsets in the whole file. The range must start at a token boundary where no
/// regex/division ambiguity carries over — a body's `{` does.
pub fn tokenize_range(src: &str, html_comments: bool, line: u32) -> Result<TokVec, LexError> {
    tokenize_opts(src, html_comments, line, LexOpts::default()).map(|l| l.tokens)
}

/// What [`tokenize_opts`] produced.
pub(crate) struct Lexed {
    pub tokens: TokVec,
    pub body_ends: BodyEnds,
    /// Byte ranges of the `/** */` comments, when asked for.
    pub docs: Vec<(u32, u32)>,
    pub skim_hints: SkimHints,
    /// TypeScript only: the error the lexer stopped at. The tokens end there (with an `Eof`), and
    /// the parser reports it unless re-lexing a mis-guessed `/` from an earlier token gets past
    /// it (a regex misread as a division can run into a string or template).
    pub soft_err: Option<LexError>,
}

/// Lexer options beyond the goal (see [`tokenize_opts`]).
#[derive(Clone, Copy, Default)]
pub(crate) struct LexOpts {
    /// TypeScript source (see `Lexer::ts`).
    pub ts: bool,
    pub jsx: bool,
    /// Record the byte ranges of `/** */` comments.
    pub docs: bool,
    /// A leading `/` is a division.
    pub start_div: bool,
    /// Added to every token's byte offsets (the range starts this far into the parser's source).
    pub offset: u32,
    /// Keep no tokens for the body of a `function` nested in at least this many other function
    /// bodies: the lexer still lexes it (so its errors surface), then replaces its tokens with a
    /// single [`Tok::Skim`] spanning the braces. The parser re-lexes the range when it reaches the
    /// body, so a huge script never holds the tokens of all its function bodies at once. The
    /// tokens of a body being skimmed are dropped as they are lexed, so even one huge body is
    /// never held whole.
    pub skim_min_depth: Option<u32>,
    /// Record the bodies skimmed over (see [`SkimHints`]) in [`Lexed::skim_hints`].
    pub record_hints: bool,
    /// Record long brace pairs for lazy lookahead.
    pub record_bodies: bool,
}

/// [`tokenize_range`] with [`LexOpts`]; also returns the recorded JSDoc comment ranges.
pub(crate) fn tokenize_opts(
    src: &str,
    html_comments: bool,
    line: u32,
    opts: LexOpts,
) -> Result<Lexed, LexError> {
    tokenize_pieces(&[src], html_comments, line, opts)
}

/// Most identifier names a [`LexScratch`] keeps between lexes.
const SCRATCH_IDENTS: usize = 32 * 1024;

/// What a parser re-lexing many ranges of one source (the skimmed function bodies) carries from
/// one lex to the next, so each does not start from nothing: the interned identifier names, which
/// then are one allocation per name rather than per name per body, and the first token chunk.
#[derive(Default)]
pub(crate) struct LexScratch {
    #[cfg(feature = "incremental")]
    declarations: Option<Box<DeclarationBounds>>,
    idents: crate::fasthash::FastSet<Name>,
    words: lumen_common::scan::WordCache<Result<Name, Keyword>>,
    chunk: Option<Vec<Token>>,
    hints: Option<Rc<SkimHints>>,
}

impl LexScratch {
    /// A scratch whose lexes jump over the bodies `hints` records.
    pub(crate) fn with_hints(hints: SkimHints) -> Self {
        LexScratch {
            hints: (!hints.is_empty()).then(|| Rc::new(hints)),
            ..Self::default()
        }
    }

    /// This scratch with its skim hints replaced by `hints`.
    pub(crate) fn with_new_hints(mut self, hints: SkimHints) -> Self {
        self.hints = (!hints.is_empty()).then(|| Rc::new(hints));
        self
    }

    /// Keep the allocation of `tokens`, which the caller is done with, for the next lex.
    pub(crate) fn recycle(&mut self, tokens: TokVec) {
        if let Some(chunk) = tokens.into_first_chunk() {
            if self.chunk.as_ref().is_none_or(|c| c.capacity() < chunk.capacity()) {
                self.chunk = Some(chunk);
            }
        }
    }
}

/// Largest token chunk (in tokens) the lazy-body pool keeps between calls.
const POOLED_CHUNK_MAX: usize = 8 * 1024;

thread_local! {
    static LAZY_SCRATCH: std::cell::Cell<Option<LexScratch>> = const { std::cell::Cell::new(None) };
}

/// The scratch left by the previous lazy body parse on this thread (empty if none).
pub(crate) fn take_lazy_scratch() -> LexScratch {
    LAZY_SCRATCH
        .try_with(std::cell::Cell::take)
        .ok()
        .flatten()
        .unwrap_or_default()
}

/// Keep `scratch` for the next lazy body parse, unless its token chunk is large enough to be
/// worth freeing rather than pinning.
pub(crate) fn give_lazy_scratch(mut scratch: LexScratch) {
    if scratch.chunk.as_ref().is_some_and(|c| c.capacity() > POOLED_CHUNK_MAX) {
        scratch.chunk = None;
    }
    if scratch.idents.len() > SCRATCH_IDENTS {
        scratch.idents.clear();
        scratch.words = Default::default();
    }
    scratch.hints = None;
    let _ = LAZY_SCRATCH.try_with(|c| c.set(Some(scratch)));
}

pub(crate) fn tokenize_pieces(
    pieces: &[&str],
    html_comments: bool,
    line: u32,
    opts: LexOpts,
) -> Result<Lexed, LexError> {
    tokenize_pieces_with(pieces, html_comments, line, opts, &mut LexScratch::default())
}

pub(crate) fn tokenize_pieces_with(
    pieces: &[&str],
    html_comments: bool,
    line: u32,
    opts: LexOpts,
    scratch: &mut LexScratch,
) -> Result<Lexed, LexError> {
    let src = pieces.first().copied().unwrap_or("");
    if scratch.idents.len() > SCRATCH_IDENTS {
        scratch.idents.clear();
        scratch.words = Default::default();
    }
    let bytes = pieces.iter().map(|p| p.len()).sum::<usize>();
    let capacity = lumen_common::scan::token_capacity(bytes);
    // Initial space for larger files, bounded for data and comments.
    // Growing this set rehashes the full spelling of every old entry.
    if bytes >= 4096 {
        let names = (bytes / 256).min(2048);
        scratch.idents.reserve(names.saturating_sub(scratch.idents.len()));
    }
    let out = match scratch.chunk.take() {
        Some(mut chunk) => {
            chunk.reserve(capacity.min(POOLED_CHUNK_MAX));
            TokVec::from_chunk(chunk)
        }
        None => TokVec::with_capacity(capacity),
    };
    let mut lx = Lexer {
        src,
        bytes: src.as_bytes(),
        pos: 0,
        line,
        out,
        nl_pending: false,
        html_comments,
        pending_legacy: false,
        pending_lone_surrogate: false,
        br: Brackets {
            #[cfg(feature = "incremental")]
            expr_start: scratch.declarations.as_ref().is_some_and(|d| d.expression_start),
            #[cfg(feature = "incremental")]
            declarations: scratch.declarations.take(),
            bodies: (opts.record_bodies && capacity >= 128).then(Box::default),
            ..Brackets::default()
        },
        tok_start: 0,
        fn_paren_stack: Vec::new(),
        last_close_fn_head: false,
        fn_brace_stack: Vec::new(),
        fn_depth: 0,
        skim_min_depth: opts.skim_min_depth,
        skim_open: None,
        ts: opts.ts,
        jsx: opts.jsx,
        docs: opts.docs.then(Vec::new),
        start_div: opts.start_div,
        idents: std::mem::take(&mut scratch.idents),
        words: std::mem::take(&mut scratch.words),
        offset: opts.offset,
        hints_in: scratch.hints.clone(),
        hints_out: opts.record_hints.then(Vec::new),
        hints_paused: false,
        scan_heads: Vec::new(),
        scan_fns: Vec::new(),
        tries: data::Tries::new(bytes),
    };
    let ran = lx.run(pieces);
    #[cfg(feature = "incremental")]
    {
        scratch.declarations = lx.br.declarations.take();
    }
    scratch.idents = std::mem::take(&mut lx.idents);
    scratch.words = std::mem::take(&mut lx.words);
    let soft_err = match ran {
        Ok(()) => None,
        Err(e) if lx.ts => {
            lx.tok_start = lx.pos.min(lx.src.len());
            lx.push(Tok::Eof);
            Some(e)
        }
        Err(e) => return Err(e),
    };
    Ok(Lexed {
        tokens: lx.out,
        body_ends: lx.br.bodies.map(|marks| marks.ends).unwrap_or_default(),
        docs: lx.docs.unwrap_or_default(),
        skim_hints: lx.hints_out.take().map_or_else(Vec::new, finish_hints),
        soft_err,
    })
}

#[cfg(feature = "incremental")]
pub(crate) fn editor_tokens(
    src: &str,
    html: bool,
    jsx: bool,
    goal: Option<DeclarationGoal>,
) -> Result<(TokVec, Box<DeclarationBounds>), LexError> {
    let bounds = DeclarationBounds {
        expression_start: matches!(goal, Some(DeclarationGoal::Braced { expression_start: true, .. })),
        ..Default::default()
    };
    let mut scratch = LexScratch { declarations: Some(Box::new(bounds)), ..Default::default() };
    // Use the source-preserving lexer. Like a JSDoc caller, the editor
    // needs ordinary tokens inside large constant literals, independent
    // of the file-wide speculation budget for compressing them.
    let opts = LexOpts { docs: true, jsx, ..Default::default() };
    let lexed = tokenize_pieces_with(&[src], html, 1, opts, &mut scratch)?;
    Ok((lexed.tokens, scratch.declarations.expect("editor lexical boundaries")))
}

fn finish_hints(mut hints: SkimHints) -> SkimHints {
    hints.retain(|&(open, close)| close != HINT_OPEN && (close >> 1) - open >= HINT_MIN_BYTES);
    hints.shrink_to_fit();
    hints
}

impl<'a> Lexer<'a> {
    /// The token `k` places before the last one pushed (`0` = the last).
    fn tok_back(&self, k: usize) -> Option<&Token> {
        self.out.get(self.out.len().checked_sub(k + 1)?)
    }
    #[inline]
    fn char_at(&self, at: usize) -> Option<char> {
        let b = *self.bytes.get(at)?;
        if b < 0x80 {
            Some(b as char)
        } else {
            self.src[at..].chars().next()
        }
    }
    /// The byte at `pos + k` as a char: exact for ASCII, and never ASCII for a byte of a
    /// multi-byte char — for matching ASCII syntax a few bytes ahead.
    #[inline]
    fn byte_at(&self, k: usize) -> Option<char> {
        self.bytes.get(self.pos + k).map(|&b| b as char)
    }
    #[inline]
    fn peek(&self) -> Option<char> {
        self.char_at(self.pos)
    }
    fn peek2(&self) -> Option<char> {
        self.peek_at(1)
    }
    fn peek_at(&self, ahead: usize) -> Option<char> {
        let mut at = self.pos;
        for _ in 0..ahead {
            at += self.char_at(at)?.len_utf8();
        }
        self.char_at(at)
    }
    #[inline]
    fn bump(&mut self) -> Option<char> {
        let c = self.peek();
        if let Some(c) = c {
            self.pos += c.len_utf8();
            if c == '\n' {
                self.line += 1;
            }
        }
        c
    }
    fn err(&self, message: impl Into<String>) -> LexError {
        let start = self.pos as u32 + self.offset;
        crate::parser::set_error_span(start, start + u32::from(self.pos < self.bytes.len()));
        LexError {
            message: message.into(),
            line: self.line,
            at_eof: self.pos >= self.bytes.len(),
        }
    }

    /// Whether the previously emitted token permits a regex literal to follow (i.e. we are at the
    /// start of an expression). After a value-producing token (`)`, `]`, identifier, number, etc.)
    /// a `/` is division; otherwise it begins a regex.
    fn regex_allowed(&self) -> bool {
        let prev = self.prev(0);
        if self.ts && prev == Prev::Punct(Punct::Bang) {
            return !self.bang_is_postfix();
        }
        if prev == Prev::Punct(Punct::Inc) || prev == Prev::Punct(Punct::Dec) {
            let postfix = self.tok_back(0).is_some_and(|t| !t.nl_before())
                && self.tok_back(1).is_some()
                && !self.prev(1).regex_allowed(self.start_div, &self.br);
            if postfix {
                return false;
            }
        }
        prev.regex_allowed(self.start_div, &self.br)
    }

    /// The class of the token `k` places before the last one pushed.
    fn prev(&self, k: usize) -> Prev {
        let Some(token) = self.tok_back(k) else {
            return Prev::Start;
        };
        let class = Prev::of(&token.kind);
        let after_dot = || {
            matches!(
                self.tok_back(k + 1).map(|t| &t.kind),
                Some(Tok::Punct(Punct::Dot | Punct::OptChain))
            )
        };
        match class {
            Prev::Kw(_) | Prev::Await | Prev::Yield if after_dot() => Prev::Ident,
            Prev::Ident if matches!(&token.kind, Tok::Ident(w) if w == "async") => {
                // An arbitrary number of `async` expression statements can
                // precede the next declaration. Their classification depends
                // on the same first non-async token. Walk back without recursion.
                let mut before = k + 1;
                while matches!(self.tok_back(before).map(|t| &t.kind), Some(Tok::Ident(w)) if w == "async") {
                    before += 1;
                }
                if self.br.statement_position(self.prev(before)) {
                    Prev::AsyncStmt
                } else {
                    Prev::Ident
                }
            }
            _ => class,
        }
    }

    /// Certain declarations end at a line break before a JSX expression. In those cases
    /// `<tag>` starts the next statement even though the preceding token normally makes `/`
    /// a division operator (or `<` a relational operator).
    fn jsx_after_asi_declaration(&self) -> bool {
        let lexical_declaration = matches!(
            self.tok_back(1).map(|token| &token.kind),
            Some(Tok::Keyword(Keyword::Const | Keyword::Var))
        ) || matches!(
            self.tok_back(1).map(|token| &token.kind),
            Some(Tok::Ident(word)) if word == "let"
        );
        let import_declaration =
            matches!(self.tok_back(0).map(|token| &token.kind), Some(Tok::Str(_)))
                && matches!(
                    self.tok_back(1).map(|token| &token.kind),
                    Some(Tok::Ident(word)) if word == "from"
                )
                && (0..self.out.len().saturating_sub(2))
                    .rev()
                    .take(32)
                    .any(|index| {
                        self.out
                            .get(index)
                            .is_some_and(|token| matches!(&token.kind, Tok::Keyword(Keyword::Import)))
                    });
        let bare_binding = matches!(
            self.tok_back(0).map(|token| &token.kind),
            Some(Tok::Ident(_))
        ) && lexical_declaration;
        self.nl_pending && (bare_binding || import_declaration)
    }

    /// In TypeScript, whether the `!` just pushed is a non-null assertion (`x!`): it follows a
    /// token that ends an operand on the same line, where a prefix `!` could not stand.
    fn bang_is_postfix(&self) -> bool {
        let (Some(last), Some(before)) = (self.tok_back(0), self.tok_back(1)) else {
            return false;
        };
        if last.nl_before() {
            return false;
        }
        match &before.kind {
            Tok::Ident(_) | Tok::Num(_) | Tok::BigInt(_) | Tok::Str(_) | Tok::Template(_) | Tok::Data(_) => true,
            Tok::Keyword(k) => matches!(k.as_str(), "this" | "super" | "null" | "true" | "false"),
            Tok::Punct(p) => matches!(p.as_str(), ")" | "]" | "!"),
            _ => false,
        }
    }

    /// Only delimiters and function/class heads affect slash disambiguation.
    fn nesting(&mut self, kind: &Tok) -> bool {
        let mut skim_here = false;
        match kind {
            Tok::Punct(Punct::LParen) => {
                // Only keywords and `for await` can open a control header.
                // The ordinary call path needs no lookbehind past the callee.
                let (prev, before) = match self.tok_back(0).map(|t| &t.kind) {
                    Some(Tok::Keyword(_)) => (self.prev(0), Prev::Start),
                    Some(Tok::Ident(w)) if w == "await" => (Prev::Await, self.prev(1)),
                    _ => (Prev::Start, Prev::Start),
                };
                self.br.open_paren(prev, before);
                if self.skim_min_depth.is_some() {
                    let head = self.paren_opens_function_params();
                    self.fn_paren_stack.push(head);
                }
            }
            Tok::Punct(Punct::RParen) => {
                self.br.close_paren();
                if self.skim_min_depth.is_some() {
                    self.last_close_fn_head = self.fn_paren_stack.pop().unwrap_or(false);
                }
            }
            Tok::Keyword(Keyword::Function) => {
                let prev = self.prev(0);
                if !matches!(prev, Prev::Punct(Punct::Dot | Punct::OptChain)) {
                    #[cfg(feature = "incremental")]
                    if self.br.declarations.is_some() {
                        let start = match self.tok_back(0) {
                            Some(t) if !self.nl_pending && matches!(&t.kind, Tok::Ident(w) if w == "async") => t.start,
                            _ => self.tok_start as u32,
                        };
                        self.br.record_declaration(start, prev);
                    }
                    self.br.function_keyword(prev);
                }
            }
            Tok::Keyword(Keyword::Class) => {
                let prev = self.prev(0);
                if !matches!(prev, Prev::Punct(Punct::Dot | Punct::OptChain)) {
                    #[cfg(feature = "incremental")]
                    self.br.record_declaration(self.tok_start as u32, prev);
                    self.br.class_keyword(prev);
                }
            }
            Tok::Punct(Punct::LBrace) => {
                let prev = self.prev(0);
                let brace_depth = self.br.braces.len();
                if let Some(marks) = &mut self.br.bodies {
                    if let Some(slot) = marks.opens.get_mut(brace_depth) {
                        *slot = self.out.len();
                    }
                }
                let class_body = self.br.open_brace(prev);
                if let Some(min) = self.skim_min_depth {
                    let fn_body = !class_body
                        && self.last_close_fn_head
                        && prev == Prev::Punct(Punct::RParen);
                    self.fn_brace_stack.push(fn_body);
                    if fn_body {
                        if self.skim_open.is_none() && self.fn_depth >= min {
                            self.skim_open = Some(SkimMark {
                                brace_depth,
                                out_len: self.out.len() + 1,
                                line: self.line,
                                start: self.tok_start as u32 + self.offset,
                            });
                            skim_here = true;
                        }
                        self.fn_depth += 1;
                    }
                }
            }
            Tok::Punct(Punct::RBrace) => {
                let paired = !self.br.braces.is_empty();
                self.br.close_brace();
                #[cfg(feature = "incremental")]
                if self.br.clear_for_declaration() {
                    if let Some(bounds) = &mut self.br.declarations {
                        bounds.ends.push((self.pos as u32, self.br.last_close_block));
                    }
                }
                // The tokens inside a skimmed body will be discarded.
                if let Some(marks) = &mut self.br.bodies {
                    if let Some(&open) = marks.opens.get(self.br.braces.len()) {
                        if paired && self.skim_open.is_none() && self.out.len() >= open + 128 {
                            marks.ends.insert(open, self.out.len());
                        }
                    }
                }
                if self.skim_min_depth.is_some() && self.fn_brace_stack.pop().unwrap_or(false) {
                    self.fn_depth = self.fn_depth.saturating_sub(1);
                    if let Some(mark) = self.skim_open.filter(|m| m.brace_depth == self.br.braces.len()) {
                        self.skim_open = None;
                        self.out.truncate(mark.out_len);
                        self.out.push(Token::new(
                            Tok::Skim,
                            mark.line,
                            mark.start,
                            self.pos as u32 + self.offset,
                            false,
                        ));
                    }
                }
            }
            _ => {}
        }
        skim_here
    }

    #[cfg(feature = "incremental")]
    fn binding_boundary(&mut self, kind: &Tok) {
        if !self.br.clear_for_declaration() {
            return;
        }
        // Only actual tokens count. A semicolon in a comment cannot
        // close an initializer. Leave gaps containing comments to the
        // complete parser, which knows which statement they belong to.
        let implicit = if self.nl_pending || matches!(kind, Tok::Eof) {
            self.tok_back(0)
                .filter(|t| !matches!(t.kind, Tok::Punct(Punct::Semi)))
                .filter(|t| self.src.get(t.end as usize..self.tok_start).is_some_and(|s| s.trim().is_empty()))
                .map(|t| (t.end, Some(self.br.statement_position(self.prev(0)))))
        } else {
            None
        };
        let Some(bounds) = &mut self.br.declarations else { return };
        if let Some(edge) = implicit {
            bounds.binding_ends.push(edge);
        }
        match kind {
            Tok::Punct(Punct::Assign) => bounds.assignments.push(self.tok_start as u32),
            Tok::Punct(Punct::Semi) => bounds.binding_ends.push((self.pos as u32, None)),
            _ => {}
        }
    }

    #[inline(always)]
    fn push(&mut self, kind: Tok) {
        #[cfg(feature = "incremental")]
        if self.br.declarations.is_some() {
            self.binding_boundary(&kind);
        }
        let skim_here = matches!(
            kind,
            Tok::Punct(Punct::LParen | Punct::RParen | Punct::LBrace | Punct::RBrace)
                | Tok::Keyword(Keyword::Function | Keyword::Class)
        ) && self.nesting(&kind);
        self.emit(kind, skim_here);
    }

    #[inline(always)]
    fn emit(&mut self, kind: Tok, skim_here: bool) {
        let nl = std::mem::take(&mut self.nl_pending);
        self.out.push(Token::new(
            kind,
            self.line,
            self.tok_start as u32 + self.offset,
            self.pos as u32 + self.offset,
            nl,
        ));
        #[cfg(test)]
        PEAK_TOKENS.with(|p| p.set(p.get().max(self.out.len())));
        if skim_here {
            self.skip_body();
        } else if let Some(mark) = self.skim_open {
            if self.out.len() - mark.out_len >= SKIM_WINDOW + SKIM_TAIL {
                self.discard_skimmed(mark.out_len);
            }
        }
    }

    #[cold]
    fn discard_skimmed(&mut self, start: usize) {
        self.out.splice(start..self.out.len() - SKIM_TAIL, None);
    }

    /// With the cursor just past the `{` of a body being skimmed, jump to its closing `}` (left
    /// for the ordinary lexer to produce the [`Tok::Skim`]) without building tokens. Anything the
    /// byte scan is not sure about (a construct that looks malformed, non-ASCII code, HTML-like
    /// comments, running out of input) leaves the cursor and bracket state as they were, so the
    /// body is lexed token by token and any lex error comes out as it always did.
    fn skip_body(&mut self) {
        let start = self.pos;
        if let Some((close, nl)) = self.hinted_close() {
            self.pos = close;
            self.line += self.bytes[start..close].iter().filter(|&&b| b == b'\n').count() as u32;
            self.nl_pending = nl;
            #[cfg(test)]
            {
                SKIPPED_BODIES.with(|n| n.set(n.get() + 1));
                HINTED_BODIES.with(|n| n.set(n.get() + 1));
            }
            return;
        }
        let mark = self.br.mark();
        let docs = self.docs.as_ref().map(Vec::len);
        let hints = self.hints_out.as_ref().map(Vec::len);
        let mut nl = false;
        let skipped = self.skip_to_close(Prev::Punct(Punct::LBrace), &mut nl);
        self.scan_heads.clear();
        self.scan_fns.clear();
        if skipped.is_none() {
            self.br.rewind(&mark);
            if let (Some(found), Some(len)) = (self.docs.as_mut(), docs) {
                found.truncate(len);
            }
            if let (Some(found), Some(len)) = (self.hints_out.as_mut(), hints) {
                found.truncate(len);
            }
            self.pos = start;
            return;
        }
        self.line += self.bytes[start..self.pos].iter().filter(|&&b| b == b'\n').count() as u32;
        self.nl_pending = nl;
        #[cfg(test)]
        SKIPPED_BODIES.with(|n| n.set(n.get() + 1));
    }

    /// The `}` (and whether a line break precedes it) that a previous scan found closing the body
    /// whose `{` was just lexed.
    fn hinted_close(&self) -> Option<(usize, bool)> {
        let hints = self.hints_in.as_ref().filter(|_| self.docs.is_none())?;
        let open = self.tok_start as u32 + self.offset;
        let at = hints.binary_search_by_key(&open, |h| h.0).ok()?;
        let packed = hints[at].1;
        let close = ((packed >> 1).checked_sub(self.offset)?) as usize;
        (close >= self.pos && self.bytes.get(close) == Some(&b'}')).then_some((close, packed & 1 == 1))
    }

    /// Advance to the `}` that closes the brace level the lexer is at (not consuming it),
    /// tracking just enough of the token stream to tell a regex from a division. `nl` ends up
    /// whether a line terminator separates the last token from that `}`. Line numbers are left
    /// to the caller.
    #[allow(unused_assignments)]
    fn skip_to_close(&mut self, start: Prev, nl: &mut bool) -> Option<()> {
        let (bytes, src) = (self.bytes, self.src);
        let (base_braces, base_parens, base_fns) =
            (self.br.braces.len(), self.br.parens.len(), self.br.pending_fn.len());
        let (mut prev, mut before) = (start, Prev::Start);
        let mut pos = self.pos;
        let rec = self.hints_out.is_some()
            && !self.hints_paused
            && self.offset as usize + bytes.len() < 1 << 30;
        // After `function`, `function *`, `function name` / `function * name`: 1, 2, 3.
        let mut fn_head = 0u8;
        let mut last_head = false;
        macro_rules! token {
            ($class:expr) => {{
                before = prev;
                prev = $class;
                *nl = false;
                fn_head = 0;
            }};
        }
        // Do not scan a run twice when its final token needs the ordinary path.
        let mut scanned_to = pos;
        loop {
            if pos >= scanned_to && fn_head == 0 {
                let end = plain_end(bytes, pos, self.html_comments);
                let next = *bytes.get(end)?;
                scanned_to = end + 1;
                if end > pos && skip_plain(src, pos, end, next, &mut prev, nl) {
                    pos = end;
                }
            }
            let b = *bytes.get(pos)?;
            match SCAN_CLASS[b as usize] {
                SC_SPACE => {
                    pos += 1;
                    continue;
                }
                SC_NEWLINE => {
                    *nl = true;
                    pos += 1;
                    continue;
                }
                SC_QUOTE => {
                    pos = string_end(bytes, pos)?;
                    token!(Prev::Operand);
                    continue;
                }
                SC_TEMPLATE => {
                    self.pos = pos + 1;
                    self.skip_template()?;
                    pos = self.pos;
                    token!(Prev::Operand);
                    continue;
                }
                SC_DIGIT => {
                    pos = number_end(bytes, pos);
                    token!(Prev::Operand);
                    continue;
                }
                SC_IDENT | SC_HASH => {
                    let from = pos + usize::from(b == b'#');
                    if !bytes.get(from).is_some_and(|&c| IDENT_START_BYTE[c as usize]) {
                        return None;
                    }
                    let end = ident_end(bytes, from + 1);
                    if bytes.get(end).is_some_and(|&c| c == b'\\' || c >= 0x80) {
                        return None;
                    }
                    let word = &src[pos..end];
                    let head = fn_head;
                    let mut next_head = 0;
                    let class = match (end - pos > 1 && b != b'#').then(|| keyword(word)).flatten() {
                        Some(kw) => {
                            match kw {
                                Keyword::Function => {
                                    if !matches!(prev, Prev::Punct(Punct::Dot | Punct::OptChain)) {
                                        self.br.function_keyword(prev);
                                    }
                                    next_head = u8::from(!matches!(
                                        prev,
                                        Prev::Punct(Punct::Dot | Punct::OptChain)
                                    ));
                                }
                                Keyword::Class
                                    if !matches!(prev, Prev::Punct(Punct::Dot | Punct::OptChain)) =>
                                {
                                    self.br.class_keyword(prev)
                                }
                                _ => {}
                            }
                            if matches!(prev, Prev::Punct(Punct::Dot | Punct::OptChain)) {
                                Prev::Ident
                            } else {
                                Prev::Kw(kw)
                            }
                        }
                        None => {
                            next_head = if matches!(head, 1 | 2) { 3 } else { 0 };
                            if matches!(prev, Prev::Punct(Punct::Dot | Punct::OptChain)) {
                                Prev::Ident
                            } else if word == "async" && self.br.statement_position(prev) {
                                Prev::AsyncStmt
                            } else if end - pos == 5 {
                                Prev::of_ident(word)
                            } else {
                                Prev::Ident
                            }
                        }
                    };
                    pos = end;
                    token!(class);
                    fn_head = next_head;
                    continue;
                }
                SC_DOT if bytes.get(pos + 1).is_some_and(u8::is_ascii_digit) => {
                    pos = number_end(bytes, pos + 1);
                    token!(Prev::Operand);
                    continue;
                }
                SC_SLASH => {
                    match bytes.get(pos + 1) {
                        Some(b'/') => {
                            pos = line_comment_end(bytes, pos);
                            continue;
                        }
                        Some(b'*') => {
                            let (end, has_nl, _) = block_comment_end(bytes, pos)?;
                            if let Some(docs) = &mut self.docs {
                                if bytes.get(pos + 2) == Some(&b'*') && end - pos > 4 {
                                    docs.push((pos as u32, end as u32));
                                }
                            }
                            *nl |= has_nl;
                            pos = end;
                            continue;
                        }
                        _ => {}
                    }
                    // The full lexer uses the line break *before* ++ or -- to
                    // recognize postfix division. The skimmer has discarded it.
                    // A false regex here could run into the next function.
                    if matches!(prev, Prev::Punct(Punct::Inc | Punct::Dec)) {
                        return None;
                    }
                    if prev.regex_allowed(false, &self.br) {
                        pos = regex_end(bytes, pos)?;
                        token!(Prev::Operand);
                        continue;
                    }
                }
                SC_LT if self.html_comments && bytes[pos..].starts_with(b"<!--") => return None,
                SC_MINUS
                    if self.html_comments
                        && bytes[pos..].starts_with(b"-->")
                        && (*nl || prev == Prev::Start) =>
                {
                    return None
                }
                SC_E2 => {
                    if !is_ls_ps(bytes, pos) {
                        return None;
                    }
                    *nl = true;
                    pos += 3;
                    continue;
                }
                SC_BAIL => return None,
                _ => {}
            }
            let p = Punct::scan(&bytes[pos..])?;
            let head = fn_head;
            match p {
                Punct::LParen => {
                    self.br.open_paren(prev, before);
                    if rec {
                        self.scan_heads.push(head != 0);
                    }
                }
                Punct::RParen => {
                    if self.br.parens.len() <= base_parens {
                        return None;
                    }
                    self.br.close_paren();
                    if rec {
                        last_head = self.scan_heads.pop().unwrap_or(false);
                    }
                }
                Punct::LBrace => {
                    let pops_outer_fn = prev == Prev::Punct(Punct::RParen)
                        && self.br.pending_class.is_none()
                        && base_fns > 0
                        && self.br.pending_fn.len() <= base_fns;
                    if pops_outer_fn {
                        return None;
                    }
                    let class_body = self.br.open_brace(prev);
                    if rec {
                        let fn_body = !class_body && last_head && prev == Prev::Punct(Punct::RParen);
                        let slot = match (fn_body, self.hints_out.as_mut()) {
                            (true, Some(found)) => {
                                found.push((pos as u32 + self.offset, HINT_OPEN));
                                found.len() as u32 - 1
                            }
                            _ => HINT_OPEN,
                        };
                        self.scan_fns.push((slot, self.br.parens.len() as u32));
                    }
                }
                Punct::RBrace => {
                    if self.br.braces.len() == base_braces {
                        self.pos = pos;
                        return (self.br.parens.len() == base_parens).then_some(());
                    }
                    self.br.close_brace();
                    if rec {
                        if let Some((slot, parens)) = self.scan_fns.pop() {
                            if slot != HINT_OPEN && parens as usize == self.br.parens.len() {
                                if let Some(found) = self.hints_out.as_mut() {
                                    let close = (pos as u32 + self.offset) << 1 | u32::from(*nl);
                                    found[slot as usize].1 = close;
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
            pos += p.len();
            token!(Prev::Punct(p));
            if p == Punct::Star && head == 1 {
                fn_head = 2;
            }
        }
    }

    /// Skip a template literal's body, the cursor just past its opening backtick. Each `${ }`
    /// hole is a lexing context of its own, as in [`Lexer::read_template_sub`].
    fn skip_template(&mut self) -> Option<()> {
        loop {
            let at = template_delimiter(self.bytes, self.pos)?;
            match self.bytes[at] {
                b'\\' => self.pos = at + 2,
                b'`' => {
                    self.pos = at + 1;
                    return Some(());
                }
                _ => {
                    if crate::stack::exhausted() {
                        return None;
                    }
                    self.pos = at + 2;
                    let outer = std::mem::replace(&mut self.br, Brackets::substitution());
                    let paused = std::mem::replace(&mut self.hints_paused, true);
                    let closed = self.skip_to_close(Prev::Start, &mut false);
                    self.hints_paused = paused;
                    self.br = outer;
                    closed?;
                    self.pos += 1;
                }
            }
        }
    }

    /// Whether the `(` about to be pushed opens the parameter list of a `function` (`function (`,
    /// `function name(`, `function* name(`), not a property named `function`.
    fn paren_opens_function_params(&self) -> bool {
        let is_function = |back: usize| {
            matches!(self.tok_back(back).map(|t| &t.kind), Some(Tok::Keyword(Keyword::Function)))
                && !matches!(
                    self.tok_back(back + 1).map(|t| &t.kind),
                    Some(Tok::Punct(Punct::Dot | Punct::OptChain))
                )
        };
        let is_star = |back: usize| {
            matches!(self.tok_back(back).map(|t| &t.kind), Some(Tok::Punct(Punct::Star)))
        };
        let is_ident = matches!(self.tok_back(0).map(|t| &t.kind), Some(Tok::Ident(_)));
        is_function(0)
            || (is_star(0) && is_function(1))
            || (is_ident && (is_function(1) || (is_star(1) && is_function(2))))
    }
    /// Flag the most recently pushed token as having contained a `\u` escape.
    fn mark_escaped(&mut self) {
        if let Some(t) = self.out.last_mut() {
            t.set_escaped(true);
        }
    }
    /// Flag the most recently pushed token as containing a lone surrogate.
    fn mark_lone_surrogate(&mut self) {
        if let Some(t) = self.out.last_mut() {
            t.set_lone_surrogate(true);
        }
    }
    /// Flag the most recently pushed token as a legacy-octal construct.
    fn mark_legacy_octal(&mut self) {
        if let Some(t) = self.out.last_mut() {
            t.set_legacy_octal(true);
        }
    }

    fn run(&mut self, pieces: &[&'a str]) -> Result<(), LexError> {
        for (k, piece) in pieces.iter().enumerate() {
            if k > 0 {
                self.offset += self.src.len() as u32;
                self.src = piece;
                self.bytes = piece.as_bytes();
                self.pos = 0;
                self.tries.next_piece();
            }
            // Hashbang comment: `#!...` only at the very start of the source.
            if k == 0 && self.peek() == Some('#') && self.peek2() == Some('!') {
                self.skip_line_comment();
            }
            while let Some(&b) = self.bytes.get(self.pos) {
                self.step(b)?;
                if self.bytes.get(self.pos) == Some(&b' ') {
                    self.pos += 1;
                }
            }
        }
        self.tok_start = self.pos;
        self.push(Tok::Eof);
        Ok(())
    }

    /// Dispatch on the first byte. Decode a character only for the remaining cases.
    #[inline(always)]
    fn step(&mut self, b: u8) -> Result<(), LexError> {
        self.tok_start = self.pos;
        let c = b as char;
        let class = ASCII_CLASS[b as usize];
        if class == CLASS_IDENT {
            return self.read_ident();
        }
        match class {
            CLASS_SPACE => {
                self.pos += 1;
                while matches!(self.bytes.get(self.pos), Some(b' ' | b'\t')) {
                    self.pos += 1;
                }
                return Ok(());
            }
            CLASS_NEWLINE => {
                self.nl_pending = true;
                self.pos += 1;
                self.line += 1;
                return Ok(());
            }
            CLASS_PUNCT => {
                if let Some(p) = SIMPLE[b as usize] {
                    if !self.data() {
                        self.pos += 1;
                        self.push(Tok::Punct(p));
                    }
                    return Ok(());
                }
                return self.read_punct();
            }
            CLASS_QUOTE => return self.read_string(c),
            CLASS_DIGIT => return self.read_number(),
            CLASS_DOT => {
                return match self.bytes.get(self.pos + 1) {
                    Some(b'0'..=b'9') => self.read_number(),
                    Some(b'.') => self.read_punct(),
                    _ => {
                        self.pos += 1;
                        self.push(Tok::Punct(Punct::Dot));
                        Ok(())
                    }
                };
            }
            CLASS_ANGLE => {
                let next = self.bytes.get(self.pos + 1).copied();
                let special = if c == '<' {
                    self.jsx || (self.html_comments && next == Some(b'!'))
                } else {
                    self.html_comments && next == Some(b'-')
                };
                if !special {
                    return self.read_punct();
                }
            }
            _ => {}
        }
        self.other_token()
    }

    fn other_token(&mut self) -> Result<(), LexError> {
        let c = self.peek().expect("at the start of a token");
        if is_line_terminator(c) {
            self.nl_pending = true;
            self.bump();
        } else if c.is_whitespace() || c == '\u{FEFF}' {
            // ZWNBSP (U+FEFF) is JS whitespace anywhere in the source, not just as a BOM.
            self.bump();
        } else if c == '/' && self.peek2() == Some('/') {
            self.skip_line_comment();
        } else if c == '/' && self.peek2() == Some('*') {
            self.skip_block_comment()?;
        } else if c == '<'
            && self.html_comments
            && self.peek_at(1) == Some('!')
            && self.peek_at(2) == Some('-')
            && self.peek_at(3) == Some('-')
        {
            // Annex B HTML-like comment: `<!--` opens a single-line comment.
            self.skip_line_comment();
        } else if c == '-'
            && self.html_comments
            && self.peek_at(1) == Some('-')
            && self.peek_at(2) == Some('>')
            && (self.nl_pending || self.out.is_empty())
        {
            // Annex B: `-->` at the start of a line (or of the source) is a comment to EOL.
            self.skip_line_comment();
        } else if c == '<'
            && self.jsx
            && (self.regex_allowed() || self.jsx_after_asi_declaration())
            && self.jsx_starts()
        {
            let (start, nl) = (self.tok_start, std::mem::take(&mut self.nl_pending));
            let element = self.read_jsx_element()?;
            self.tok_start = start;
            self.nl_pending = nl;
            self.push(Tok::Jsx(Packed::new(Rc::new(element))));
            if let Some(token) = self.out.last_mut() {
                if let Tok::Jsx(element) = &token.kind {
                    token.set_line(element.line);
                }
            }
        } else if c == '/' && self.regex_allowed() {
            if self.ts {
                // A guess the parser may overturn: when no regex ends on this line, it is a
                // division (the parser re-lexes if a regex was meant after all).
                let (pos, line) = (self.pos, self.line);
                if self.read_regex().is_err() {
                    self.pos = pos;
                    self.line = line;
                    self.read_punct()?;
                }
            } else {
                self.read_regex()?;
            }
        } else if c == '`' {
            self.read_template()?;
        } else if is_ident_start(c) || c == '#' || (c == '\\' && self.peek2() == Some('u')) {
            self.read_ident()?;
        } else {
            self.read_punct()?;
        }
        Ok(())
    }

    fn skip_line_comment(&mut self) {
        self.pos = line_comment_end(self.bytes, self.pos);
    }

    fn skip_block_comment(&mut self) -> Result<(), LexError> {
        let start = self.pos;
        let Some((end, has_nl, lines)) = block_comment_end(self.bytes, start) else {
            // Keep the EOF position and line for diagnostics.
            self.line += self.bytes[start..].iter().filter(|&&b| b == b'\n').count() as u32;
            self.pos = self.bytes.len();
            return Err(self.err("unterminated block comment"));
        };
        self.line += lines;
        self.nl_pending |= has_nl;
        self.pos = end;
        if let Some(docs) = &mut self.docs {
            // `/** ... */`, but not the empty `/**/`.
            if self.bytes.get(start + 2) == Some(&b'*') && end - start > 4 {
                docs.push((start as u32, end as u32));
            }
        }
        Ok(())
    }

    #[inline(always)]
    fn read_ident(&mut self) -> Result<(), LexError> {
        let start = self.pos;
        // A private name keeps its leading #, but the next character still has to start a name.
        if self.bytes.get(start) == Some(&b'#') {
            self.bump();
            if !self.peek().is_some_and(|c| is_ident_start(c) || c == '\\') {
                return Err(self.err("invalid or unexpected token '#'"));
            }
        }
        let from = self.pos;
        if self.bytes.get(from).is_some_and(|&b| IDENT_START_BYTE[b as usize]) {
            self.pos = ident_end(self.bytes, from + 1);
            if !self.bytes.get(self.pos).is_some_and(|&b| b == b'\\' || b >= 0x80) {
                let text = &self.src[start..self.pos];
                let kind = self.words.classify(&self.bytes[start..], text.len(), || {
                    Self::classify(&mut self.idents, text)
                });
                match kind {
                    Ok(name) => self.push(Tok::Ident(name)),
                    Err(kw) => self.push(Tok::Keyword(kw)),
                }
                return Ok(());
            }
        }
        self.extended_ident(start, from)
    }

    fn extended_ident(&mut self, start: usize, from: usize) -> Result<(), LexError> {
        // Keep the scanned prefix. An escape at the start still has to be IdentifierStart.
        let mut s = self.src[start..self.pos].to_owned();
        let mut first = self.pos == from;
        let mut had_escape = false;
        loop {
            match self.peek() {
                Some('\\') if self.peek2() == Some('u') => {
                    self.bump();
                    self.bump();
                    match self.read_unicode_escape_char() {
                        Some(ch) => {
                            let ok = if first {
                                is_ident_start(ch)
                            } else {
                                is_ident_part(ch)
                            };
                            if !ok {
                                return Err(self.err("invalid character in escaped identifier"));
                            }
                            had_escape = true;
                            s.push(ch);
                            first = false;
                        }
                        None => return Err(self.err("invalid unicode escape in identifier")),
                    }
                }
                Some(c) if (first && is_ident_start(c)) || (!first && is_ident_part(c)) => {
                    s.push(c);
                    self.bump();
                    first = false;
                }
                _ => break,
            }
        }
        // A reserved word is always a keyword — even spelled with a `\u` escape. An escaped reserved
        // word can't be an Identifier (the parser rejects a keyword there), but it still works as a
        // property name (keywords are accepted in those positions).
        if let Some(kw) = keyword(&s) {
            self.push(Tok::Keyword(kw));
            if had_escape {
                self.mark_escaped();
            }
            return Ok(());
        }
        let name = Self::intern(&mut self.idents, &s);
        self.push(Tok::Ident(name));
        if had_escape {
            self.mark_escaped();
        }
        Ok(())
    }

    #[inline(never)]
    fn classify(idents: &mut crate::fasthash::FastSet<Name>, text: &str) -> Result<Name, Keyword> {
        match keyword(text) {
            Some(kw) => Err(kw),
            None => Ok(Self::intern(idents, text)),
        }
    }

    fn intern(idents: &mut crate::fasthash::FastSet<Name>, name: &str) -> Name {
        if let Some(n) = idents.get(name) {
            return n.clone();
        }
        let n = Name::new(name);
        idents.insert(n.clone());
        n
    }

    /// An identifier escape must be a scalar value. Stop at the first
    /// malformed digit so diagnostics point to it, including in private names.
    fn read_unicode_escape_char(&mut self) -> Option<char> {
        let braced = self.bytes.get(self.pos) == Some(&b'{');
        self.pos += usize::from(braced);
        let start = self.pos;
        while (braced || self.pos - start < 4)
            && self.bytes.get(self.pos).is_some_and(u8::is_ascii_hexdigit)
        {
            self.pos += 1;
        }
        let hex = &self.src[start..self.pos];
        if braced {
            if self.bytes.get(self.pos) != Some(&b'}') {
                return None;
            }
            self.pos += 1;
        } else if hex.len() != 4 {
            return None;
        }
        u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
    }

    fn read_string(&mut self, quote: char) -> Result<(), LexError> {
        self.pending_legacy = false;
        self.pending_lone_surrogate = false;
        // Literal U+2028 and U+2029 are allowed. Only CR and LF end a line here.
        let start = self.pos + 1;
        self.pos = start + quoted_prefix(&self.bytes[start..], quote as u8, false);
        let text = &self.src[start..self.pos];
        match self.bump() {
            Some(c) if c == quote => {
                // Source slices contain real Unicode scalars, including
                // those reserved internally for unpaired UTF-16 units.
                let text = lumen_common::smuggle::utf16_text(text);
                let value = if text.len() <= 24 {
                    Self::intern(&mut self.idents, &text)
                } else {
                    Name::new(&text)
                };
                self.push(Tok::Str(value));
                Ok(())
            }
            Some('\\') => self.read_escaped_string(quote, text),
            _ => Err(self.err("unterminated string literal")),
        }
    }

    /// The first backslash has been consumed. Leave room for its decoded
    /// code point so a long plain prefix does not immediately need growing.
    fn read_escaped_string(&mut self, quote: char, prefix: &str) -> Result<(), LexError> {
        let mut s = String::with_capacity((prefix.len() + 4).max(8));
        lumen_common::scan::push_short(&mut s, &lumen_common::smuggle::utf16_text(prefix));
        loop {
            self.read_escape(&mut s)?;
            let from = self.pos;
            self.pos += quoted_prefix(&self.bytes[from..], quote as u8, false);
            let text = &self.src[from..self.pos];
            let next = self.bump();
            if next != Some(quote) && next != Some('\\') {
                return Err(self.err("unterminated string literal"));
            }
            lumen_common::scan::push_short(&mut s, &lumen_common::smuggle::utf16_text(text));
            if next == Some(quote) {
                break;
            }
        }
        self.push(Tok::Str(Name::new(&s)));
        // A directive prologue string that used escapes never matches "use strict".
        self.mark_escaped();
        if self.pending_legacy {
            self.mark_legacy_octal();
            self.pending_legacy = false;
        }
        if self.pending_lone_surrogate {
            self.mark_lone_surrogate();
            self.pending_lone_surrogate = false;
        }
        Ok(())
    }

    fn read_template(&mut self) -> Result<(), LexError> {
        let (start, nl) = (self.tok_start, std::mem::take(&mut self.nl_pending));
        let parts = self.read_template_parts()?;
        self.tok_start = start;
        self.nl_pending = nl;
        self.push(Tok::Template(Packed::new(Box::new(parts))));
        Ok(())
    }

    fn read_template_parts(&mut self) -> Result<Vec<TplPart>, LexError> {
        // Raw and cooked template text both normalize CRLF and lone CR to LF.
        // Only normalize source runs, never a CR produced by an escape.
        fn normalized(text: &str) -> Cow<'_, str> {
            if text.contains('\r') {
                Cow::Owned(lumen_common::smuggle::utf16_text_owned(text.replace("\r\n", "\n").replace('\r', "\n")))
            } else {
                lumen_common::smuggle::utf16_text(text)
            }
        }

        self.pos += 1; // opening backtick
        let mut parts = Vec::new();
        loop {
            let start = self.pos;
            let mut cooked = String::new();
            let mut invalid = false;
            loop {
                let from = self.pos;
                self.pos = template_delimiter(self.bytes, from).unwrap_or(self.bytes.len());
                let run = &self.src[from..self.pos];
                self.line += run.bytes().filter(|&b| b == b'\n').count() as u32;
                let Some(&next) = self.bytes.get(self.pos) else {
                    return Err(self.err("unterminated template literal"));
                };

                // Until the first escape, the raw value also gives the cooked value.
                if !invalid && (from != start || next == b'\\') {
                    lumen_common::scan::push_short(&mut cooked, &normalized(run));
                }
                if next == b'\\' {
                    // A tagged template accepts invalid escapes with an undefined cooked value.
                    if !self.template_escape_ok() {
                        invalid = true;
                        self.pos += 1;
                        self.bump();
                        continue;
                    }
                    self.pending_legacy = false;
                    self.pos += 1;
                    self.read_escape(&mut cooked)?;
                    invalid |= self.pending_legacy;
                    continue;
                }

                let raw = normalized(&self.src[start..self.pos]).into_owned();
                let cooked = (!invalid).then(|| if from == start { raw.clone() } else { cooked });
                let tail = next == b'`';
                lumen_common::scan::push_node(&mut parts, TplPart::Str { cooked, raw }, tail);
                if tail {
                    self.pos += 1;
                    return Ok(parts);
                }
                self.pos += 2; // opening dollar and brace
                parts.push(self.read_template_sub()?);
                break;
            }
        }
    }

    /// Lex the inside of a `${ ... }` hole in place, up to its closing `}`, into a token list of
    /// its own ending with an `Eof` there. Nested templates recurse.
    fn read_template_sub(&mut self) -> Result<TplPart, LexError> {
        if crate::stack::exhausted() {
            return Err(self.err("template literal nesting too deep"));
        }
        let saved = (
            std::mem::replace(&mut self.out, TokVec::with_capacity(16)),
            std::mem::replace(&mut self.br, Brackets::substitution()),
            std::mem::take(&mut self.start_div),
            std::mem::take(&mut self.fn_paren_stack),
            std::mem::take(&mut self.fn_brace_stack),
            std::mem::take(&mut self.fn_depth),
            self.skim_min_depth.take(),
            self.skim_open.take(),
            self.last_close_fn_head,
        );
        let r = loop {
            match self.bytes.get(self.pos) {
                None => break Err(self.err("unterminated template substitution")),
                Some(b'}') if self.br.braces.is_empty() => {
                    self.tok_start = self.pos;
                    self.push(Tok::Eof);
                    self.bump();
                    break Ok(());
                }
                Some(&b) => {
                    if let Err(e) = self.step(b) {
                        break Err(e);
                    }
                }
            }
        };
        let toks = std::mem::replace(&mut self.out, saved.0);
        self.br = saved.1;
        self.start_div = saved.2;
        self.fn_paren_stack = saved.3;
        self.fn_brace_stack = saved.4;
        self.fn_depth = saved.5;
        self.skim_min_depth = saved.6;
        self.skim_open = saved.7;
        self.last_close_fn_head = saved.8;
        r.map(|()| TplPart::Sub(SubToks(Rc::new(toks))))
    }

    /// Whether the escape starting at the current `\` is valid in a template's cooked string:
    /// no octal / `\8` / `\9`, `\x` needs two hex digits, `\u` four (or a braced code point).
    fn template_escape_ok(&self) -> bool {
        let at = |k: usize| self.byte_at(k);
        let hex = |c: Option<char>| c.is_some_and(|c| c.is_ascii_hexdigit());
        match at(1) {
            Some('0') => !matches!(at(2), Some(c) if c.is_ascii_digit()),
            Some(c @ '1'..='9') => {
                let _ = c;
                false
            }
            Some('x') => hex(at(2)) && hex(at(3)),
            Some('u') => {
                if at(2) == Some('{') {
                    let mut k = 3;
                    let mut digits = 0u32;
                    let mut v: u64 = 0;
                    loop {
                        match at(k) {
                            Some('}') => return digits > 0 && v <= 0x10FFFF,
                            Some(c) if c.is_ascii_hexdigit() => {
                                digits += 1;
                                v = (v.saturating_mul(16)) + c.to_digit(16).unwrap() as u64;
                                if digits > 8 {
                                    return false;
                                }
                            }
                            _ => return false,
                        }
                        k += 1;
                    }
                } else {
                    hex(at(2)) && hex(at(3)) && hex(at(4)) && hex(at(5))
                }
            }
            None => false,
            _ => true,
        }
    }

    fn read_escape(&mut self, out: &mut String) -> Result<(), LexError> {
        match self.bump() {
            None => Err(self.err("unterminated escape")),
            Some('n') => {
                out.push('\n');
                Ok(())
            }
            Some('t') => {
                out.push('\t');
                Ok(())
            }
            Some('r') => {
                out.push('\r');
                Ok(())
            }
            Some('b') => {
                out.push('\u{0008}');
                Ok(())
            }
            Some('f') => {
                out.push('\u{000C}');
                Ok(())
            }
            Some('v') => {
                out.push('\u{000B}');
                Ok(())
            }
            Some('0') if !self.peek().is_some_and(|c| c.is_ascii_digit()) => {
                out.push('\0');
                Ok(())
            }
            // Legacy octal escape: 1-3 octal digits (first three only if value <= 0o377).
            Some(c @ '0'..='7') => {
                let mut val = c.to_digit(8).unwrap();
                let max = if c <= '3' { 2 } else { 1 };
                let mut taken = 0;
                while taken < max && self.peek().is_some_and(|d| ('0'..='7').contains(&d)) {
                    val = val * 8 + self.bump().unwrap().to_digit(8).unwrap();
                    taken += 1;
                }
                out.push(char::from_u32(val).unwrap_or('\u{FFFD}'));
                self.pending_legacy = true;
                Ok(())
            }
            // `\8` / `\9` (NonOctalDecimalEscape): the digit itself, but still legacy.
            Some(c @ ('8' | '9')) => {
                out.push(c);
                self.pending_legacy = true;
                Ok(())
            }
            Some('x') => {
                let start = self.pos;
                self.bump().ok_or_else(|| self.err("bad \\x escape"))?;
                self.bump().ok_or_else(|| self.err("bad \\x escape"))?;
                let n = u32::from_str_radix(&self.src[start..self.pos], 16)
                    .map_err(|_| self.err("bad \\x escape"))?;
                out.push(char::from_u32(n).unwrap_or('\u{FFFD}'));
                Ok(())
            }
            Some('u') => self.read_unicode_escape(out),
            Some('\r') => {
                // A CRLF pair is a single LineTerminatorSequence for a line continuation.
                if self.peek() == Some('\n') {
                    self.bump();
                }
                Ok(())
            }
            Some(c) if is_line_terminator(c) => Ok(()), // line continuation
            Some(c) => {
                crate::jstr::push_char_utf16(out, c);
                Ok(())
            }
        }
    }

    /// Four hex digits at the cursor, consumed.
    fn take_hex4(&mut self) -> Option<u32> {
        let digits = self.bytes.get(self.pos..self.pos + 4)?;
        let mut n = 0;
        for &d in digits {
            n = n << 4 | (d as char).to_digit(16)?;
        }
        self.pos += 4;
        Some(n)
    }

    fn read_unicode_escape(&mut self, out: &mut String) -> Result<(), LexError> {
        let n = match self.take_hex4() {
            Some(n) => n,
            None => self.read_unicode_escape_digits()?,
        };
        self.finish_unicode_escape(n, out)
    }

    /// A string escape checks the digits after consuming the closing brace.
    /// Surrogate lookahead needs the same span without raising a diagnostic.
    fn braced_string_digits(&mut self) -> Option<&'a str> {
        self.pos += 1; // opening brace
        let start = self.pos;
        while let Some(c) = self.bump() {
            if c == '}' {
                return Some(&self.src[start..self.pos - 1]);
            }
        }
        None
    }

    fn read_unicode_escape_digits(&mut self) -> Result<u32, LexError> {
        let hex = if self.bytes.get(self.pos) == Some(&b'{') {
            self.braced_string_digits().ok_or_else(|| self.err("unterminated \\u{...} escape"))?
        } else {
            let start = self.pos;
            for _ in 0..4 {
                self.bump().ok_or_else(|| self.err("bad \\u escape"))?;
            }
            &self.src[start..self.pos]
        };
        let n = u32::from_str_radix(hex, 16).map_err(|_| self.err("bad \\u escape"))?;
        if n > 0x10FFFF {
            return Err(self.err("undefined Unicode code-point"));
        }
        Ok(n)
    }

    fn finish_unicode_escape(&mut self, n: u32, out: &mut String) -> Result<(), LexError> {
        if n >= crate::jstr::SMUGGLE_BASE {
            crate::jstr::push_char_utf16(out, char::from_u32(n).unwrap_or('\u{FFFD}'));
            return Ok(());
        }
        if let Some(c) = char::from_u32(n) {
            out.push(c);
            return Ok(());
        }
        // `n` is a surrogate code point. A high surrogate followed by a `\u` low surrogate combines
        // into a single astral code point; anything else is a lone surrogate (representable as a JS
        // string but flagged so it can be rejected as a ModuleExportName).
        if (0xD800..=0xDBFF).contains(&n) && self.peek() == Some('\\') && self.peek2() == Some('u')
        {
            let save = self.pos;
            self.bump(); // '\'
            self.bump(); // 'u'
            let low = if self.bytes.get(self.pos) == Some(&b'{') {
                self.braced_string_digits().and_then(|hex| u32::from_str_radix(hex, 16).ok())
            } else {
                self.take_hex4()
            };
            if let Some(low) = low.filter(|l| (0xDC00..=0xDFFF).contains(l)) {
                let cp = 0x10000 + ((n - 0xD800) << 10) + (low - 0xDC00);
                if cp < crate::jstr::SMUGGLE_BASE {
                    out.push(char::from_u32(cp).unwrap_or('\u{FFFD}'));
                } else {
                    // A smuggle-range character is canonically its smuggled pair.
                    out.push(crate::jstr::smuggle(n as u16));
                    out.push(crate::jstr::smuggle(low as u16));
                }
                return Ok(());
            }
            // Not a valid low surrogate: rewind and treat the high surrogate as lone.
            self.pos = save;
        }
        self.pending_lone_surrogate = true;
        out.push(crate::jstr::smuggle(n as u16));
        Ok(())
    }

    fn read_number(&mut self) -> Result<(), LexError> {
        let start = self.pos;
        let (len, small) = decimal_prefix(&self.bytes[start..]);
        self.pos += len;
        if let Some(value) = small {
            // A leading zero may mark legacy octal. A following identifier is an error.
            if (len == 1 || self.bytes[start] != b'0')
                && self.bytes.get(self.pos).is_none_or(|&b| {
                    b.is_ascii() && !matches!(b, b'.' | b'\\') && !ascii_identifier_part::<true>(b)
                })
            {
                self.push(Tok::Num(Num::new(value as f64)));
                return Ok(());
            }
        }
        self.read_number_inner(start)?;
        // The SourceCharacter following a NumericLiteral must not be an IdentifierStart or digit.
        if self
            .peek()
            .is_some_and(|c| is_ident_start(c) || c.is_ascii_digit() || c == '\\')
        {
            return Err(self.err("identifier starts immediately after numeric literal"));
        }
        Ok(())
    }

    fn number_text(&self, start: usize, radix: u32, separated: bool) -> Result<Cow<'a, str>, LexError> {
        let text = &self.src[start..self.pos];
        if !separated {
            return Ok(Cow::Borrowed(text));
        }
        without_separators(text, radix)
            .map(Cow::Owned)
            .ok_or_else(|| self.err("invalid use of numeric separator"))
    }

    /// BigInts of any base and explicitly prefixed integers share the suffix and conversion rules.
    fn read_integer(&mut self, digits: usize, radix: u32, separated: bool) -> Result<(), LexError> {
        let text = self.number_text(digits, radix, separated)?;
        if self.bytes.get(self.pos) == Some(&b'n') {
            self.pos += 1;
            let n = crate::bigint::JsBigInt::parse_radix(&text, radix)
                .ok_or_else(|| self.err("invalid BigInt literal"))?;
            self.push(Tok::BigInt(Packed::new(Box::new(n))));
        } else {
            let n = match u64::from_str_radix(&text, radix) {
                Ok(n) => n as f64,
                Err(_) => crate::bigint::JsBigInt::parse_radix(&text, radix)
                    .ok_or_else(|| self.err("invalid numeric literal"))?
                    .to_f64(),
            };
            self.push(Tok::Num(Num::new(n)));
        }
        Ok(())
    }

    /// Continue after the initial decimal run (empty for a leading dot).
    fn read_number_inner(&mut self, start: usize) -> Result<(), LexError> {
        let zero = self.bytes[start] == b'0';
        if zero {
            if let Some((radix, _)) = radix_prefixed(&self.src[start..]) {
                let digits = start + 2;
                self.pos = digits;
                let separated = numeric_digits(self.bytes, &mut self.pos, radix);
                return self.read_integer(digits, radix, separated);
            }
        }

        let mut separated = self.bytes.get(self.pos) == Some(&b'_');
        if separated {
            numeric_digits(self.bytes, &mut self.pos, 10);
        }
        let next = self.bytes.get(self.pos);
        if next == Some(&b'n') {
            if zero && self.pos - start > 1 {
                return Err(self.err("invalid BigInt literal (leading zero)"));
            }
            return self.read_integer(start, 10, separated);
        }

        // Only a leading-zero integer can be legacy octal. Digits 8 and 9
        // allow a following fraction or exponent to be part of the number.
        if zero && self.pos - start > 1 {
            let text = &self.src[start..self.pos];
            let octal = text.bytes().all(|b| matches!(b, b'0'..=b'7' | b'_'));
            if octal || !matches!(next, Some(b'.' | b'e' | b'E')) {
                if separated {
                    return Err(self.err("numeric separator not allowed in legacy literal"));
                }
                let n = if octal {
                    i64::from_str_radix(text, 8).unwrap_or(0) as f64
                } else {
                    text.parse().unwrap_or(0.0)
                };
                self.push(Tok::Num(Num::new(n)));
                self.mark_legacy_octal();
                return Ok(());
            }
        }

        if next == Some(&b'.') {
            self.pos += 1;
            separated |= numeric_digits(self.bytes, &mut self.pos, 10);
        }
        if matches!(self.bytes.get(self.pos), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.bytes.get(self.pos), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            separated |= numeric_digits(self.bytes, &mut self.pos, 10);
        }
        let text = self.number_text(start, 10, separated)?;
        let n = text.parse().map_err(|_| self.err("invalid numeric literal"))?;
        self.push(Tok::Num(Num::new(n)));
        if zero && self.bytes.get(start + 1).is_some_and(u8::is_ascii_digit) {
            self.mark_legacy_octal();
        }
        Ok(())
    }

    fn read_regex(&mut self) -> Result<(), LexError> {
        let start = self.pos;
        let close = match regex_close(self.bytes, start) {
            Ok(close) => close,
            Err(stop) => {
                self.pos = stop;
                self.bump(); // As for strings, report the error after the line terminator.
                return Err(self.err("unterminated regular expression"));
            }
        };
        // Flags are IdentifierParts, including Unicode. The parser checks their meaning.
        self.pos = ident_end(self.bytes, close + 1);
        while self.peek().is_some_and(is_ident_part) {
            self.bump();
        }
        let body = lumen_common::scan::own_short(&self.src[start + 1..close]);
        let flags = lumen_common::scan::own_short(&self.src[close + 1..self.pos]);
        self.push(Tok::Regex(Packed::new(Box::new(RegexTok { body, flags }))));
        Ok(())
    }

    #[inline(always)]
    fn read_punct(&mut self) -> Result<(), LexError> {
        if self.data() {
            return Ok(());
        }
        let Some(p) = Punct::scan(&self.bytes[self.pos..]) else {
            return Err(self.err(format!(
                "unexpected character {:?}",
                self.peek().unwrap_or('\0')
            )));
        };
        self.pos += p.len();
        self.push(Tok::Punct(p));
        Ok(())
    }
}

/// Whether `bytes[at]` and the two bytes after it are U+2028 or U+2029.
fn is_ls_ps(bytes: &[u8], at: usize) -> bool {
    bytes[at] == 0xE2 && bytes.get(at + 1) == Some(&0x80) && matches!(bytes.get(at + 2), Some(0xA8 | 0xA9))
}

/// Find the next byte that can change the skimmer's nesting, begin a literal,
/// comment or escape, or need a fallback. Only two words can change nesting
/// themselves. Let the usual scanner handle even a possible match (including
/// a match inside a longer identifier).
#[inline]
fn plain_end(bytes: &[u8], mut at: usize, html_comments: bool) -> usize {
    static PLAIN: lumen_common::scan::AsciiSet = {
        let mut ok = [false; 128];
        let mut i = 0;
        while i < ok.len() {
            ok[i] = matches!(SCAN_CLASS[i], SC_SPACE | SC_NEWLINE | SC_DIGIT | SC_IDENT | SC_PUNCT | SC_DOT)
                && !matches!(i as u8, b'(' | b')' | b'{' | b'}' | b'f' | b'c');
            i += 1;
        }
        lumen_common::scan::AsciiSet::new(ok)
    };
    loop {
        at += PLAIN.prefix(&bytes[at..]);
        let rest = &bytes[at..];
        match rest.first() {
            Some(b'f') if !rest.starts_with(b"function") => {}
            Some(b'c') if !rest.starts_with(b"class") => {}
            Some(b'<') if !html_comments || !rest.starts_with(b"<!--") => {}
            Some(b'-') if !html_comments || !rest.starts_with(b"-->") => {}
            _ => return at,
        }
        at += 1;
    }
}

/// Summarize a stretch between structural tokens. A closing delimiter or
/// a literal supersedes the whole run. An opening delimiter can depend on
/// the last token, so leave a possible keyword, `for await` or `=>` to
/// the regular path. It also handles all slash and comment context.
#[inline]
fn skip_plain(src: &str, from: usize, to: usize, next: u8, prev: &mut Prev, nl: &mut bool) -> bool {
    match next {
        b')' | b'\'' | b'"' | b'`' => return true,
        b'}' | b'{' | b'(' => {}
        _ => return false,
    }
    let bytes = src.as_bytes();
    let mut end = to;
    let mut line = false;
    while end > from {
        match SCAN_CLASS[bytes[end - 1] as usize] {
            SC_NEWLINE => line = true,
            SC_SPACE => {}
            _ => break,
        }
        end -= 1;
    }
    if end == from {
        *nl |= line;
        return true;
    }
    if next == b'}' {
        *nl = line;
        return true;
    }
    let last = bytes[end - 1];
    if next == b'{' && last == b'>' {
        return false;
    }
    if IDENT_START_BYTE[last as usize] {
        let mut at = end - 1;
        while at > from && ascii_identifier_part::<true>(bytes[at - 1]) {
            at -= 1;
        }
        let word = &src[at..end];
        if keyword(word).is_some() || word == "await" {
            return false;
        }
    }
    // Only open_paren or open_brace sees this value. Except for a semicolon
    // all remaining endings have the same effect as an operand.
    *prev = if last == b';' { Prev::Punct(Punct::Semi) } else { Prev::Operand };
    true
}

/// The end of the ASCII identifier run starting at `from`.
#[inline(always)]
fn ident_end(bytes: &[u8], from: usize) -> usize {
    from + ascii_identifier_prefix::<true>(&bytes[from..])
}

/// JS and TS both consume underscores in a digit run. Report their presence
/// and leave validation to the caller, at the end of the numeric literal.
#[inline]
pub(crate) fn numeric_digits(bytes: &[u8], pos: &mut usize, radix: u32) -> bool {
    let mut separated = false;
    for &b in &bytes[*pos..] {
        if b == b'_' {
            separated = true;
        } else if !(b as char).is_digit(radix) {
            break;
        }
        *pos += 1;
    }
    separated
}

/// The end of the number literal starting at `from`: a run of digits, letters (hex digits,
/// exponent, `n`), `_` and `.`. Not validated; the token-by-token lexer reports a malformed one.
fn number_end(bytes: &[u8], from: usize) -> usize {
    from + bytes[from..]
        .iter()
        .take_while(|&&c| c.is_ascii_alphanumeric() || c == b'_' || c == b'.')
        .count()
}

/// The next escape, closing backtick or substitution in a template chunk.
/// Bare dollar signs stay in the plain run, including a dollar just before EOF.
pub(crate) fn template_delimiter(bytes: &[u8], mut at: usize) -> Option<usize> {
    loop {
        at += lumen_common::search::memchr3(b'\\', b'`', b'$', bytes.get(at..)?)?;
        if bytes[at] != b'$' || bytes.get(at + 1) == Some(&b'{') {
            return Some(at);
        }
        at += 1;
    }
}

/// Just past the string literal starting at `at`; `None` if it hits a line break or the end.
fn string_end(bytes: &[u8], at: usize) -> Option<usize> {
    let quote = bytes[at];
    let mut i = at + 1;
    loop {
        i += quoted_prefix(bytes.get(i..)?, quote, false);
        match *bytes.get(i)? {
            b'\\' => i += if bytes[i + 1..].starts_with(b"\r\n") { 3 } else { 2 },
            b'\n' | b'\r' => return None,
            _ => return Some(i + 1),
        }
    }
}

/// The line terminator (or end) that ends the `//` comment starting at `at`.
pub(crate) fn line_comment_end(bytes: &[u8], at: usize) -> usize {
    let mut i = at;
    while let Some(n) = lumen_common::search::memchr3(b'\n', b'\r', 0xE2, &bytes[i..]) {
        i += n;
        if bytes[i] != 0xE2 || is_ls_ps(bytes, i) {
            return i;
        }
        i += 1;
    }
    bytes.len()
}

/// End of a block comment, whether it contains any line terminator and
/// the number of LF bytes (what the lexer counts for source locations).
pub(crate) fn block_comment_end(bytes: &[u8], at: usize) -> Option<(usize, bool, u32)> {
    let mut i = at + 2;
    let (mut nl, mut lines) = (false, 0);
    loop {
        i += lumen_common::scan::prefix_until(&bytes[i..], |b| {
            (b == b'*') | (b == b'\n') | (b == b'\r') | (b == 0xE2)
        });
        match *bytes.get(i)? {
            b'*' if bytes.get(i + 1) == Some(&b'/') => return Some((i + 2, nl, lines)),
            b'\n' => {
                nl = true;
                lines += 1;
            }
            b'\r' => nl = true,
            0xE2 => nl |= is_ls_ps(bytes, i),
            _ => {}
        }
        i += 1;
    }
}

/// Find the slash closing the regex at `at`, or the first line terminator or EOF.
/// Only ASCII syntax and the first byte of LS/PS need inspection. An escape
/// quotes the next character, but a line terminator there still ends the scan.
pub(crate) fn regex_close(bytes: &[u8], at: usize) -> Result<usize, usize> {
    let mut i = at + 1;
    let mut in_class = false;
    loop {
        i += lumen_common::scan::prefix_until(&bytes[i..], |b| {
            (b == b'/') | (b == b'\\') | (b == b'[') | (b == b']')
                | (b == b'\n') | (b == b'\r') | (b == 0xE2)
        });
        let escaped = bytes.get(i) == Some(&b'\\');
        i += usize::from(escaped);
        match bytes.get(i) {
            None | Some(b'\n' | b'\r') => return Err(i),
            Some(0xE2) if is_ls_ps(bytes, i) => return Err(i),
            _ if escaped => {}
            Some(b'[') => in_class = true,
            Some(b']') => in_class = false,
            Some(b'/') if !in_class => return Ok(i),
            _ => {}
        }
        i += 1;
    }
}

/// Just past the regex and its flags, if the skimmer can classify them.
fn regex_end(bytes: &[u8], at: usize) -> Option<usize> {
    let close = regex_close(bytes, at).ok()?;
    let end = ident_end(bytes, close + 1);
    (!bytes.get(end).is_some_and(|&c| c == b'\\' || c >= 0x80)).then_some(end)
}

/// ASCII IdentifierStart bytes (letters, `_`, `$`).
static IDENT_START_BYTE: [bool; 256] = {
    let mut t = [false; 256];
    let mut i = 0;
    while i < 128 {
        let b = i as u8;
        t[i] = b.is_ascii_alphabetic() || b == b'_' || b == b'$';
        i += 1;
    }
    t
};

const SC_BAIL: u8 = 0;
const SC_SPACE: u8 = 1;
const SC_NEWLINE: u8 = 2;
const SC_QUOTE: u8 = 3;
const SC_TEMPLATE: u8 = 4;
const SC_DIGIT: u8 = 5;
const SC_IDENT: u8 = 6;
const SC_HASH: u8 = 7;
const SC_DOT: u8 = 8;
const SC_SLASH: u8 = 9;
const SC_LT: u8 = 10;
const SC_MINUS: u8 = 11;
const SC_E2: u8 = 12;
const SC_PUNCT: u8 = 13;

/// What [`Lexer::skip_to_close`] does with each byte; `SC_BAIL` bytes (non-ASCII text,
/// backslashes, control characters) hand the body back to the token-by-token lexer.
static SCAN_CLASS: [u8; 256] = {
    let mut t = [SC_BAIL; 256];
    let mut i = 0;
    while i < 128 {
        let b = i as u8;
        t[i] = match b {
            b' ' | b'\t' | 0x0B | 0x0C => SC_SPACE,
            b'\n' | b'\r' => SC_NEWLINE,
            b'"' | b'\'' => SC_QUOTE,
            b'`' => SC_TEMPLATE,
            b'0'..=b'9' => SC_DIGIT,
            b'a'..=b'z' | b'A'..=b'Z' | b'_' | b'$' => SC_IDENT,
            b'#' => SC_HASH,
            b'.' => SC_DOT,
            b'/' => SC_SLASH,
            b'<' => SC_LT,
            b'-' => SC_MINUS,
            b'{' | b'}' | b'(' | b')' | b'[' | b']' | b';' | b',' | b':' | b'~' | b'@' | b'='
            | b'!' | b'*' | b'%' | b'^' | b'&' | b'|' | b'+' | b'>' | b'?' => SC_PUNCT,
            _ => SC_BAIL,
        };
        i += 1;
    }
    t[0xE2] = SC_E2;
    t
};

fn is_line_terminator(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}
/// Whether code point `c` is in the Unicode property `name` (an ASCII-free path; the bundled UCD
/// tables give the exact ID_Start/ID_Continue sets).
fn prop_has(name: &str, c: char) -> bool {
    let u = c as u32;
    crate::unicode_props::lookup(name, None)
        .map(|r| {
            r.binary_search_by(|&(lo, hi)| {
                if u < lo {
                    std::cmp::Ordering::Greater
                } else if u > hi {
                    std::cmp::Ordering::Less
                } else {
                    std::cmp::Ordering::Equal
                }
            })
            .is_ok()
        })
        .unwrap_or(false)
}
#[inline]
fn keyword(s: &str) -> Option<Keyword> {
    Keyword::from_word(s)
}

fn is_ident_start(c: char) -> bool {
    // IdentifierStart = ID_Start ∪ {$, _} (plus `\u` escapes, handled by the caller).
    if c.is_ascii() {
        return c == '_' || c == '$' || c.is_ascii_alphabetic();
    }
    prop_has("ID_Start", c)
}
fn is_ident_part(c: char) -> bool {
    // IdentifierPart = ID_Continue ∪ {$, _, ZWNJ, ZWJ}.
    if c.is_ascii() {
        return ascii_identifier_part::<true>(c as u8);
    }
    c == '\u{200C}' || c == '\u{200D}' || prop_has("ID_Continue", c)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spelling::{KEYWORDS, PUNCTUATORS};

    #[test]
    fn keyword_match_covers_the_table() {
        for k in KEYWORDS {
            assert_eq!(keyword(k).map(|w| w.as_str()), Some(*k));
        }
        assert_eq!(keyword("let"), None);
        assert_eq!(keyword("functions"), None);
    }

    #[test]
    fn plain_decimal_integers_keep_numeric_boundaries_and_legacy_flags() {
        let t = tokenize("123456789012345 010 1_000 20n 1.5e2").unwrap();
        assert!(matches!(t[0].kind, Tok::Num(n) if n.get() == 123456789012345.0));
        assert_eq!(t[0].end, 15);
        assert!(matches!(t[1].kind, Tok::Num(n) if n.get() == 8.0));
        assert!(t[1].legacy_octal());
        assert!(matches!(t[2].kind, Tok::Num(n) if n.get() == 1000.0));
        assert!(matches!(t[3].kind, Tok::BigInt(_)));
        assert!(matches!(t[4].kind, Tok::Num(n) if n.get() == 150.0));
        for bad in ["12x", "12$", r"12\u0061", "12λ", "12_"] {
            assert!(tokenize(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn numeric_runs_keep_radix_rounding_separators_and_bigint_suffixes() {
        let literals = [
            ("0Xca_FE", 51966.0, false),
            ("0o7_7", 63.0, false),
            ("0B10_01", 9.0, false),
            ("0x10000000000000001", 18446744073709551616.0, false),
            ("9_007_199_254_740_993", 9007199254740992.0, false),
            ("12345678901234567890.1e-8", 123456789012.34568, false),
            ("1_234.5_6E-0_1", 123.456, false),
            (".1_25", 0.125, false),
            ("1.e+2", 100.0, false),
            ("009", 9.0, true),
            ("010", 8.0, true),
            ("08.5", 8.5, true),
            ("09E-1", 0.9, true),
        ];
        for (text, value, legacy) in literals {
            let src = format!("π\n{text}\u{2028}/2");
            let t = tokenize(&src).unwrap();
            assert!(matches!(t[1].kind, Tok::Num(n) if n.get() == value), "{text}");
            assert_eq!(t[1].legacy_octal(), legacy, "{text}");
            assert_eq!((t[1].start, t[1].end), (3, 3 + text.len() as u32));
            assert!(t[1].nl_before() && t[2].nl_before());
            assert!(matches!(t[2].kind, Tok::Punct(Punct::Slash)));
        }
        for (text, value) in [
            ("0n", "0"), ("0b11n", "3"), ("0O1_7n", "15"), ("12_345n", "12345"),
            ("0x1_0000_0000_0000_0001n", "18446744073709551617"),
            ("18446744073709551617n", "18446744073709551617"),
        ] {
            let t = tokenize(text).unwrap();
            assert!(matches!(&t[0].kind, Tok::BigInt(n) if n.to_string_radix(10) == value), "{text}");
            assert_eq!(t[0].end as usize, text.len());
        }
    }

    #[test]
    fn numeric_failures_keep_the_first_error_and_relex_position() {
        let separator = "invalid use of numeric separator";
        let suffix = "identifier starts immediately after numeric literal";
        for (src, end, message) in [
            ("1__2.3e+4;", 9, separator), ("1e+_2", 5, separator),
            ("1._2", 4, separator), ("0x_1n", 4, separator), ("12_n", 3, separator),
            ("0_1", 3, "numeric separator not allowed in legacy literal"),
            ("08n", 2, "invalid BigInt literal (leading zero)"),
            ("0bn", 3, "invalid BigInt literal"), ("0o8", 2, "invalid numeric literal"),
            ("1e-", 3, "invalid numeric literal"), ("010e2", 3, suffix),
            ("1.2n", 3, suffix), ("0b10π", 4, suffix), ("12n$", 3, suffix),
            (r"1_0\u0061", 3, suffix), ("0b102", 4, suffix),
        ] {
            let opts = LexOpts { offset: 17, ts: true, ..LexOpts::default() };
            let lexed = tokenize_opts(src, true, 6, opts).unwrap();
            let err = lexed.soft_err.expect(src);
            assert_eq!(err.message, message, "{src}");
            assert_eq!((err.line, err.at_eof), (6, end == src.len()), "{src}");
            let at = 17 + end as u32;
            assert_eq!(crate::parser::last_error_span(), (at, at + u32::from(!err.at_eof)), "{src}");
            let eof = lexed.tokens.get(lexed.tokens.len() - 1).unwrap();
            assert!(matches!(eof.kind, Tok::Eof));
            assert_eq!((eof.start, eof.end), (at, at), "{src}");
        }
    }

    #[test]
    fn regex_scans_preserve_classes_escapes_unicode_flags_and_offsets() {
        for n in [0, 1, 7, 15, 16, 17, 31, 32, 63, 128] {
            let body = "x".repeat(n) + r"[\]/]\/\😀€π\\";
            let src = format!("/{body}/gi;");
            let close = 1 + body.len();
            assert_eq!(regex_close(src.as_bytes(), 0), Ok(close));
            assert_eq!(regex_end(src.as_bytes(), 0), Some(close + 3));
            let tokens = tokenize(&src).unwrap();
            assert!(matches!(&tokens[0].kind, Tok::Regex(r) if r.body == body && r.flags == "gi"));
            assert_eq!(tokens[0].end as usize, close + 3);
            assert_skips_like_full_lex(&format!("return {src}"));
        }
        let src = "/π/ig9_$λ\u{200c}w;";
        assert_eq!(regex_end(src.as_bytes(), 0), None);
        let tokens = tokenize(src).unwrap();
        assert!(matches!(&tokens[0].kind, Tok::Regex(r) if r.flags == "ig9_$λ\u{200c}w"));
        assert_eq!(tokens[0].end as usize, src.len() - 1);
    }

    #[test]
    fn unterminated_regex_keeps_line_and_cursor_for_diagnostics_and_relex() {
        for prefix in ["/π", "/[x/", "/x\\"] {
            for newline in ["\n", "\r", "\u{2028}", "\u{2029}", ""] {
                let src = if newline.is_empty() {
                    prefix.to_owned()
                } else {
                    format!("{prefix}{newline}tail")
                };
                assert_eq!(regex_close(src.as_bytes(), 0), Err(prefix.len()));
                assert_eq!(regex_end(src.as_bytes(), 0), None);
                let err = tokenize(&src).unwrap_err();
                assert_eq!(err.message, "unterminated regular expression");
                assert_eq!(err.line, 1 + u32::from(newline == "\n"));
                assert_eq!(err.at_eof, newline.is_empty());
                let at = (prefix.len() + newline.len()) as u32;
                assert_eq!(crate::parser::last_error_span(), (at, at + u32::from(!err.at_eof)));
            }
        }
        let opts = LexOpts { ts: true, ..LexOpts::default() };
        let lexed = tokenize_opts("/name\nnext", true, 4, opts).unwrap();
        assert!(lexed.soft_err.is_none());
        assert!(matches!(lexed.tokens.get(0).unwrap().kind, Tok::Punct(Punct::Slash)));
        let next = lexed.tokens.get(2).unwrap();
        assert_eq!((next.start, next.line(), next.nl_before()), (6, 5, true));
    }

    #[test]
    fn template_chunks_keep_raw_and_cooked_lines_and_substitution_offsets() {
        let src = concat!(
            "tag\n`π$$\r\nλ\r$${0x1_f}", r"\r\${x}\`", "\\\r\nκ\r\n",
            r"${/[/]/u}bad\xG0${x}end`", "\nafter",
        );
        let t = tokenize(src).unwrap();
        let Tok::Template(parts) = &t[1].kind else { panic!() };
        assert_eq!(parts.len(), 7);
        assert_eq!((t[1].line(), t[1].nl_before()), (5, true));
        assert_eq!((t[2].line(), t[2].nl_before()), (6, true));
        let chunk = |i: usize, raw: &str, cooked: Option<&str>| {
            let TplPart::Str { raw: r, cooked: c } = &parts[i] else { panic!() };
            assert_eq!((r.as_str(), c.as_deref()), (raw, cooked));
        };
        chunk(0, "π$$\nλ\n$", Some("π$$\nλ\n$"));
        chunk(2, concat!(r"\r\${x}\`", "\\\nκ\n"), Some("\r${x}`κ\n"));
        chunk(4, r"bad\xG0", None);
        chunk(6, "end", Some("end"));
        for (i, spelling, line) in [(1, "0x1_f", 3), (3, "/[/]/u", 5), (5, "x", 5)] {
            let TplPart::Sub(sub) = &parts[i] else { panic!() };
            let token = sub.0.get(0).unwrap();
            assert_eq!(&src[token.start as usize..token.end as usize], spelling);
            assert_eq!(token.line(), line);
        }
        assert_skips_like_full_lex(src);
    }

    #[test]
    fn template_runs_keep_bare_dollars_and_unterminated_tail_positions() {
        for n in [0, 1, 15, 16, 17, 128] {
            let text = "λ$\0\u{2028}".repeat(n) + "$$";
            let src = format!("`{text}`");
            let t = tokenize(&src).unwrap();
            let Tok::Template(parts) = &t[0].kind else { panic!() };
            let TplPart::Str { raw, cooked } = &parts[0] else { panic!() };
            assert_eq!(raw, &text);
            assert_eq!(cooked.as_deref(), Some(text.as_str()));
            let src = format!("`\n{text}\n$");
            let err = tokenize(&src).unwrap_err();
            assert_eq!(err.message, "unterminated template literal");
            assert!(err.at_eof);
            assert_eq!(err.line, 3);
            assert_eq!(crate::parser::last_error_span(), (src.len() as u32, src.len() as u32));
        }
    }

    #[test]
    fn reserved_scalars_are_distinct_from_lone_surrogates() {
        let c = '\u{10f800}';
        let t = tokenize(&format!(r"'{c}' '\u{{10f800}}' '{c}\n{c}' '\uD800' `{c}`")).unwrap();
        let string = |i: usize| match &t[i].kind {
            Tok::Str(s) => crate::jstr::well_formed(s).into_owned(),
            _ => panic!(),
        };
        assert_eq!(string(0), c.to_string());
        assert_eq!(string(1), string(0));
        assert_eq!(string(2), format!("{c}\n{c}"));
        assert_eq!(string(3), "\u{fffd}");
        let Tok::Template(parts) = &t[4].kind else { panic!() };
        let TplPart::Str { cooked, raw } = &parts[0] else { panic!() };
        assert_eq!(crate::jstr::well_formed(raw), string(0));
        assert_eq!(cooked.as_ref(), Some(raw));
    }

    #[test]
    fn escape_slices_preserve_surrogates_directive_flags_and_error_spans() {
        let t = tokenize(concat!(
            r"'\u{D83D}\uDE00' '\ud83d\u{de00}' '\uD800\u0061' '\8' ",
            r"'use\x20strict' 'plain' #\u{0000000000041}b",
        )).unwrap();
        for tok in &t[..2] {
            assert!(matches!(&tok.kind, Tok::Str(s) if s == "😀"));
            assert!(tok.escaped() && !tok.lone_surrogate());
        }
        assert!(t[2].lone_surrogate());
        assert!(t[3].legacy_octal() && !t[3].lone_surrogate());
        assert!(matches!(&t[4].kind, Tok::Str(s) if s == "use strict"));
        assert!(t[4].escaped() && !t[4].legacy_octal());
        assert!(!t[5].escaped() && !t[5].legacy_octal() && !t[5].lone_surrogate());
        assert!(matches!(&t[6].kind, Tok::Ident(s) if s == "#Ab"));
        assert!(t[6].escaped());
        for (src, at) in [
            (r"\u{12x}", 5), (r"#\u00π", 5), (r"'\xπ0'", 6),
            (r"'\u{12π}'", 9), (r"'\uD83D\u0Z00'", 13),
        ] {
            let err = tokenize(src).unwrap_err();
            assert!(!err.at_eof, "{src}");
            assert_eq!(crate::parser::last_error_span(), (at, at + 1), "{src}");
        }
    }

    #[test]
    fn byte_dispatch_preserves_lines_after_indentation_and_unicode() {
        let input = "name \n\t  . \t   a.\nπ\u{2028}  /*x*/\t #c\t;\r\n.5 + ...z";
        let t = tokenize(input).unwrap();
        let loc = |i: usize| (t[i].line(), t[i].nl_before(), &input[t[i].start as usize..t[i].end as usize]);
        assert_eq!(loc(0), (1, false, "name"));
        assert_eq!(loc(1), (2, true, "."));
        assert_eq!(loc(2), (2, false, "a"));
        assert_eq!(loc(4), (3, true, "π"));
        // ECMAScript line terminators affect ASI. Source positions count
        // newlines in the original file, so only the CRLF adds a line.
        assert_eq!(loc(5), (3, true, "#c"));
        assert_eq!(loc(7), (4, true, ".5"));
        assert_eq!(loc(9), (4, false, "..."));
    }

    #[test]
    fn recorded_braces_exclude_substitutions_and_discarded_tokens() {
        let block = "n = n + 1;".repeat(90);
        for skimming in [None, Some(1)] {
            let src = format!(
                "(function(){{const s = `x${{(() => {{{block}}})()}}`; function g(){{{block}}} {block}}})()"
            );
            let opts = LexOpts { record_bodies: true, skim_min_depth: skimming, ..Default::default() };
            let lexed = tokenize_opts(&src, true, 1, opts).unwrap();
            let toks = &lexed.tokens;
            assert_eq!(lexed.body_ends.len(), if skimming.is_some() { 1 } else { 2 });
            for (&open, &close) in &lexed.body_ends {
                assert!(matches!(toks[open].kind, Tok::Punct(Punct::LBrace)));
                assert!(matches!(toks[close].kind, Tok::Punct(Punct::RBrace)));
                assert_eq!(toks[open - 1].end, toks[open].start);
                if open == 4 { assert_eq!(close, toks.len() - 5); }
            }
        }
        let src = format!("}}{block}}}");
        let lexed = tokenize_opts(&src, true, 1, LexOpts { record_bodies: true, ..Default::default() }).unwrap();
        assert!(lexed.body_ends.is_empty());
    }

    #[test]
    fn identifier_interning_survives_piece_and_scratch_growth() {
        let mut scratch = LexScratch::default();
        let mut parse = |pieces: &[&str]| {
            tokenize_pieces_with(pieces, true, 1, LexOpts::default(), &mut scratch).unwrap().tokens
        };
        let first = parse(&["alpha"]);
        let Tok::Ident(name) = &first[0].kind else { panic!() };
        let text = Rc::<str>::from(name);
        let many = (0..4096).map(|i| format!("v{i} ")).collect::<String>();
        let later = parse(&[&many, r#"alpha a\u006cpha "alpha""#]);
        for token in later.iter_from(4096).take(3) {
            let (Tok::Ident(n) | Tok::Str(n)) = &token.kind else { panic!() };
            assert!(Rc::ptr_eq(&text, &Rc::<str>::from(n)));
        }
        assert!(later[4097].escaped());
    }

    #[test]
    fn identifier_runs_keep_escapes_private_names_and_offsets() {
        let src = r"#a123456789012345$λ\u0062.c$\u0030";
        let tokens = tokenize(src).unwrap();
        let dot = src.find('.').unwrap() as u32;
        assert!(matches!(&tokens[0].kind, Tok::Ident(n) if n.as_str() == "#a123456789012345$λb"));
        assert!(tokens[0].escaped());
        assert_eq!((tokens[0].start, tokens[0].end), (0, dot));
        assert!(matches!(tokens[1].kind, Tok::Punct(Punct::Dot)));
        assert!(matches!(&tokens[2].kind, Tok::Ident(n) if n.as_str() == "c$0"));
        assert!(tokens[2].escaped());
        assert_eq!((tokens[2].start, tokens[2].end), (dot + 1, src.len() as u32));
        assert!(tokenize("#1bad").is_err());
        assert!(tokenize(r"#\u0031bad").is_err());
    }

    #[test]
    fn braced_identifier_escape_needs_a_closing_brace_at_eof() {
        for prefix in ["", "name", "#", "#a", "λ"] {
            let input = format!(r"{prefix}\u{{61");
            let err = tokenize(&input).expect_err("unfinished escape");
            assert!(err.at_eof);
            let tokens = tokenize(&format!("{input}}}")).unwrap();
            let spelling = format!("{prefix}a");
            assert!(matches!(&tokens[0].kind, Tok::Ident(n) if n.as_str() == spelling));
            assert!(tokens[0].escaped());
        }
    }

    #[test]
    fn single_bytes_agree_with_operator_lookahead() {
        for first in 0..=u8::MAX {
            if let Some(p) = Punct::single(first) {
                assert_eq!(p.len(), 1);
                for second in 0..=u8::MAX {
                    assert_eq!(Punct::scan(&[first, second]), Some(p));
                }
            }
        }
        assert_eq!(Punct::single(b'.'), None);
        assert_eq!(Punct::single(b';'), Some(Punct::Semi));
    }

    #[test]
    fn punctuators_lex_by_maximal_munch() {
        for p in PUNCTUATORS {
            // A trailing space ends the token; `/` alone would start a regex in this position.
            let src = format!("x {p} ");
            let toks = tokenize(&src).unwrap();
            assert!(matches!(toks[1].kind, Tok::Punct(q) if q.as_str() == *p), "{p}");
        }
        let toks = tokenize("a>>>=b?.5:.3").unwrap();
        let puncts: Vec<&str> = toks
            .iter()
            .filter_map(|t| match t.kind {
                Tok::Punct(p) => Some(p.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(puncts, [">>>=", "?", ":"]);
    }

    fn skim_kinds(src: &str, min_depth: u32) -> Vec<String> {
        let opts = LexOpts {
            skim_min_depth: Some(min_depth),
            ..LexOpts::default()
        };
        let lexed = tokenize_opts(src, true, 1, opts).unwrap();
        lexed
            .tokens
            .iter_from(0)
            .map(|t| match &t.kind {
                Tok::Skim => format!("skim:{}..{}", t.start, t.end),
                Tok::Punct(p) => p.as_str().to_string(),
                Tok::Keyword(k) => k.as_str().to_string(),
                Tok::Ident(n) => n.to_string(),
                Tok::Eof => "eof".to_string(),
                other => format!("{other:?}"),
            })
            .collect()
    }

    #[test]
    fn skim_replaces_function_bodies_only() {
        let src = "function f(a) { if (a) { g(); } return /x/.test(a); } if (z) { y(); } o = { function() { 1 } };";
        let kinds = skim_kinds(src, 0);
        let skims = kinds.iter().filter(|k| k.starts_with("skim:")).count();
        assert_eq!(skims, 2, "{kinds:?}");
        assert_eq!(&kinds[..7], ["function", "f", "(", "a", ")", "{", "skim:14..53"], "{kinds:?}");
        assert!(kinds.windows(3).any(|w| w == ["if", "(", "z"]));
        assert!(kinds.contains(&"y".to_string()));
    }

    #[test]
    fn skim_keeps_the_outermost_body_at_depth_one() {
        let src = "function outer() { function inner() { return 1; } return inner; }";
        let kept = skim_kinds(src, 1);
        assert!(kept.contains(&"inner".to_string()));
        assert_eq!(kept.iter().filter(|k| k.starts_with("skim:")).count(), 1, "{kept:?}");
        let all = skim_kinds(src, 0);
        assert_eq!(all.iter().filter(|k| k.starts_with("skim:")).count(), 1, "{all:?}");
        assert!(!all.contains(&"inner".to_string()));
    }

    #[test]
    fn skim_ignores_property_named_function_and_regex_after_body() {
        let kinds = skim_kinds("a.function(1); if (b) { c(); }\nfunction f() {}\n/re/.test(d);", 0);
        assert_eq!(kinds.iter().filter(|k| k.starts_with("skim:")).count(), 1, "{kinds:?}");
        assert!(kinds.contains(&"c".to_string()));
    }

    fn describe(t: &Token) -> (String, u32, bool) {
        let text = match &t.kind {
            Tok::Punct(p) => p.as_str().to_string(),
            Tok::Keyword(k) => k.as_str().to_string(),
            Tok::Ident(n) => n.to_string(),
            Tok::Eof => "eof".to_string(),
            other => format!("{other:?}"),
        };
        (text, t.line(), t.nl_before())
    }

    /// The tokens from the first body's closing `}` on, lexed with and without skimming; asserts
    /// the byte scan (not the token-by-token fallback) skipped `skipped` bodies.
    fn tails_after_first_body(src: &str, skipped: usize) -> (Vec<(String, u32, bool)>, Vec<(String, u32, bool)>) {
        SKIPPED_BODIES.with(|n| n.set(0));
        let opts = LexOpts {
            skim_min_depth: Some(0),
            ..LexOpts::default()
        };
        let skimmed = tokenize_opts(src, true, 1, opts).unwrap().tokens;
        assert_eq!(SKIPPED_BODIES.with(|n| n.get()), skipped, "{src:?}");
        let skim = skimmed.iter_from(0).find(|t| matches!(t.kind, Tok::Skim)).expect("a skim");
        assert_eq!(skim.line(), 1);
        let from = skim.end - 1;
        let tail = |toks: &TokVec| -> Vec<_> {
            toks.iter_from(0).filter(|t| t.start >= from).map(describe).collect()
        };
        let full = tokenize_goal(src, true).unwrap();
        (tail(&skimmed), tail(&full))
    }

    fn assert_skips_like_full_lex(body: &str) {
        let src = format!("function f() {{{body}}}\nafter(1);\n/re/.test(2);\n");
        let (skimmed, full) = tails_after_first_body(&src, 1);
        assert_eq!(skimmed, full, "{body:?}");
        assert!(skimmed.len() > 8, "{skimmed:?}");
    }

    #[test]
    fn plain_runs_leave_control_heads_and_slashes_in_context() {
        for n in 0..=32 {
            let prefix = format!("var flag = obj.score + {};", "x".repeat(n + 1));
            for body in [
                "if (flag) /}/.test(s); obj.if(flag) / 2 / n;",
                "for await (x of xs) /}/.test(s); obj?.catch(x) / 2 / n;",
                "x = foo + bar + input; { run(); } /}/.test(s);",
                "x = value => { return /}/; }; y = {foo: flag} / 2;",
                "function* f() { yield /}/; } /}/.test(s);",
                "const factory = function () { return 1; } / 2 / n;",
                "class C { #field = '}'; } /}/.test(s);",
                "var classify = functionality + reclass; `x${ /}/.test(s) }`;\r\n",
            ] {
                assert_skips_like_full_lex(&format!("{prefix}{body}"));
            }
        }
    }

    #[test]
    fn plain_runs_keep_comment_ranges_body_hints_and_newlines() {
        let run = "sum += values[index] * scale + offset; ".repeat(20);
        for tail in ["\r", "\r\n\t", "\n  ", " /** end */ ", " /*\r*/\t", "/*\n*/ x;"] {
            let src = format!("function f() {{ function g() {{ {run}/** doc */{tail}}} }}");
            let opts = LexOpts {
                docs: true, record_hints: true, skim_min_depth: Some(0), ..LexOpts::default()
            };
            let skim = tokenize_opts(&src, true, 1, opts).unwrap();
            let full = tokenize_opts(&src, true, 1, LexOpts { skim_min_depth: None, ..opts }).unwrap();
            assert_eq!(skim.docs, full.docs);
            let close = src.find('}').unwrap() as u32;
            let token = full.tokens.iter_from(0).find(|t| t.start == close).unwrap();
            assert_eq!(skim.skim_hints.len(), 1);
            assert_eq!(skim.skim_hints[0].1, close << 1 | u32::from(token.nl_before()));
            assert_hints_replay(&src, 1);
        }
    }

    #[test]
    fn plain_runs_do_not_hide_lex_errors_after_a_long_prefix() {
        let prefix = "values[i] = input[i] * scale + offset;\r\n".repeat(64);
        for bad in ["var a = 'unterminated\n", "if (ok) /[\n", "x = `abc", "/*", "#1", r"x\q"] {
            let src = format!("function f() {{ {prefix}{bad} }}");
            let opts = LexOpts { skim_min_depth: Some(0), ..LexOpts::default() };
            let skim = tokenize_opts(&src, true, 1, opts).err().expect("error");
            let full = tokenize_goal(&src, true).expect_err("error");
            assert_eq!((skim.message, skim.line, skim.at_eof), (full.message, full.line, full.at_eof));
        }
    }

    #[test]
    fn skipper_handles_regexes_with_braces_and_slashes() {
        assert_skips_like_full_lex(" var r = /[/}]+\\}\\//g; var s = a / b / c; ");
        assert_skips_like_full_lex(" var r = /[\\]}]/; ");
        assert_skips_like_full_lex(" x = a ? /}/ : 1; ");
    }

    #[test]
    fn call_delimiters_keep_control_and_property_slashes_distinct() {
        for src in ["if (x) /x/.test(y)", "for await (x of xs) /x/.exec(x)"] {
            let tokens = tokenize(src).unwrap();
            assert!(tokens.iter().any(|t| matches!(t.kind, Tok::Regex(_))), "{src}");
        }
        for src in ["a(x) / 2", "a.if(x) / 2", "a?.for(x) / 2", "a.await(x) / 2"] {
            let tokens = tokenize(src).unwrap();
            assert!(tokens.iter().any(|t| matches!(t.kind, Tok::Punct(Punct::Slash))), "{src}");
        }
    }

    #[test]
    fn async_lookbehind_has_constant_stack_usage() {
        let src = format!("{}async function f() {{}} /x/.test(s)", "async\n".repeat(8192));
        let tokens = tokenize_goal(&src, true).unwrap();
        assert!(tokens.iter_from(0).any(|t| matches!(t.kind, Tok::Regex(_))));
        let expr = tokenize_goal("const f = async function() {} / 2", true).unwrap();
        assert!(expr.iter_from(0).any(|t| matches!(t.kind, Tok::Punct(Punct::Slash))));
    }

    #[test]
    fn template_expression_division_cannot_swallow_a_sibling_function() {
        for expr in ["{}", "/* before */ { n: 1 }", "function() {}", "async function() {}", "class {}"] {
            let first = format!("function f() {{ return `${{{expr} / 2}}`; }}");
            let src = format!("{first} function g() {{ return `${{x / 2}}`; }}");
            let kinds = skim_kinds(&src, 0);
            let span = format!("skim:{}..{}", first.find('{').unwrap(), first.len());
            assert!(kinds.contains(&span), "{src:?} {kinds:?}");
            assert!(kinds.windows(2).any(|w| w == ["function", "g"]), "{kinds:?}");
            let tokens = tokenize_goal(&src, true).unwrap();
            assert_eq!(tokens.iter_from(0).filter(|t| matches!(t.kind, Tok::Template(_))).count(), 2);
        }
    }

    #[test]
    fn postfix_division_keeps_the_next_function_outside_the_skim() {
        for expr in ["x++", "a[i]--", "x++ /* note */", "x--\n"] {
            let first = format!("function f() {{ return {expr} / 2; }}");
            let src = format!("{first} function g() {{ return 1 / 2; }}");
            let kinds = skim_kinds(&src, 0);
            let span = format!("skim:{}..{}", first.find('{').unwrap(), first.len());
            assert!(kinds.contains(&span), "{src:?} {kinds:?}");
            assert!(kinds.windows(2).any(|w| w == ["function", "g"]), "{kinds:?}");
        }
    }

    #[test]
    fn skipper_tells_division_from_regex() {
        assert_skips_like_full_lex(" var d = (a) / 2 / g; var e = x / y; ");
        assert_skips_like_full_lex(" if (a) /}/.test(b); while (c) /{/.exec(d); ");
        assert_skips_like_full_lex(" return /}/.test(a); ");
        assert_skips_like_full_lex(" var v = function () { return 1 } / 2 / 3; ");
        assert_skips_like_full_lex(" function g() {} /}/.test(1); ");
        assert_skips_like_full_lex(" var o = {} / 2; if (z) {} /}/.test(1); ");
        assert_skips_like_full_lex(" a = b[0] / 2 / c; x = typeof /}/; y = this / 2; ");
        assert_skips_like_full_lex(" for await (x of y) /}/.test(x); ");
    }

    #[test]
    fn skipper_handles_templates_with_nested_braces() {
        assert_skips_like_full_lex(" var t = `a${ {a: 1}.a + \"}\" }b${`${ '}' }`}`; ");
        assert_skips_like_full_lex(" var t = `\\${ } \\` ${ /}/.source } `; ");
        assert_skips_like_full_lex(" var t = `${ function () { return `}` }() }`; ");
    }

    #[test]
    fn comments_preserve_line_breaks_and_source_locations() {
        for (sep, line) in [("\n", 2), ("\r", 1), ("\r\n", 2), ("\u{2028}", 1), ("\u{2029}", 1)] {
            let src = format!("x/*{}→*{sep}**/y//→{sep}z", "a".repeat(29));
            let tokens = tokenize(&src).unwrap();
            assert!(tokens[1].nl_before() && tokens[2].nl_before());
            assert_eq!(tokens[1].line(), line);
            assert_eq!(tokens[2].line(), line + line - 1);
            assert_eq!(tokens[2].start as usize, src.len() - 1);
        }
        assert!(!tokenize("x/*→*/y").unwrap()[1].nl_before());
        let err = tokenize("/*\n*\r\n\u{2028}").unwrap_err();
        assert_eq!(err.line, 3);
        assert!(err.at_eof);
    }

    #[test]
    fn skipper_handles_comments_and_strings() {
        assert_skips_like_full_lex(" // }\n/* } { \n */ x(); // {\n");
        assert_skips_like_full_lex(" var q = \"\\\"}\" + '\\'{' + \"\\\\\"; ");
        assert_skips_like_full_lex(" var q = \"a\\\nb}\"; ");
        assert_skips_like_full_lex(" /** doc } */ x(); ");
    }

    #[test]
    fn skipper_counts_lines_like_the_lexer() {
        assert_skips_like_full_lex(" a();\r\nb();\r\n/* x\r\n y */ c(); ");
        assert_skips_like_full_lex(" a();\u{2028}b();\u{2029}// c\u{2028}d(); \"e\u{2028}f\"; ");
        assert_skips_like_full_lex(" a();\rb();\r");
        assert_skips_like_full_lex("\n a();\n\n`x\ny\n${\n1\n}`;\n");
        assert_skips_like_full_lex(" a();\n");
        assert_skips_like_full_lex(" a(); // c\n");
        assert_skips_like_full_lex(" a(); /* c */ ");
    }

    #[test]
    fn skipper_falls_back_on_what_it_cannot_vouch_for() {
        for body in [" var é = 1; ", " x = 1; <!-- c\n y(); ", " \u{a0} a(); "] {
            let src = format!("function f() {{{body}}}\nafter(1);\n");
            let (skimmed, full) = tails_after_first_body(&src, 0);
            assert_eq!(skimmed, full, "{body:?}");
        }
    }

    #[test]
    fn lex_error_in_a_skimmed_body_is_the_same() {
        for body in [" var s = \"abc;\n x(); ", " x = /abc\n/; ", " x = `abc ", " /* "] {
            let src = format!("function f() {{{body}}}\n");
            let opts = LexOpts {
                skim_min_depth: Some(0),
                ..LexOpts::default()
            };
            let skimmed = tokenize_opts(&src, true, 1, opts).err().expect("error");
            let full = tokenize_goal(&src, true).expect_err("error");
            assert_eq!((skimmed.message, skimmed.line, skimmed.at_eof), (full.message, full.line, full.at_eof), "{body:?}");
        }
    }

    #[test]
    fn skipper_regex_after_keywords_and_control_headers() {
        assert_skips_like_full_lex(" throw /}/; typeof /{/; void /}/; delete o[/}/]; x = a in /}/; ");
        assert_skips_like_full_lex(" if (a) x(); else /}/.test(1); do /{/.test(1); while (0); ");
        assert_skips_like_full_lex(" switch (a) { case /}/.source: break; default: /{/.test(a); } ");
        assert_skips_like_full_lex(" x = f(a) / 2; y = (a + b) / 2 / c; z = a ? b : /}/; ");
        assert_skips_like_full_lex(" for (;;) /}/.test(a); with (o) /{/.test(a); ");
        assert_skips_like_full_lex(" z = [1] / 2; w = a.b / 2 / c; ");
    }

    #[test]
    fn skipper_ignores_brackets_and_quotes_inside_comments() {
        assert_skips_like_full_lex(" /* ' \" ` { ( [ */ x(); // \" ' ` } ) ]\n y(); ");
        assert_skips_like_full_lex(" x = 1; /* } */ /* { */ y = 2; //}\n//{\nz = 3; ");
        assert_skips_like_full_lex(" /**/ x(); /***/ y(); /*/ } /*/ z(); ");
    }

    #[test]
    fn skipper_handles_script_end_tag_lookalikes() {
        assert_skips_like_full_lex(" var s = '</script>'; var t = `</script>${1}</script>`; var r = /<\\/script>/; ");
        assert_skips_like_full_lex(" x = a < b > c; y = a </ 2 /; ");
        assert_skips_like_full_lex(" x = '<!--'; y = `-->`; z = /-->/; ");
    }

    #[test]
    fn skipper_html_like_comments_follow_the_lexer() {
        assert_skips_like_full_lex(" x = a-->b; y = a --> b; ");
        let (skimmed, full) = tails_after_first_body("function f() { x();\n--> c }\n y(); }\nafter(1);\n", 0);
        assert_eq!(skimmed, full);
        let (skimmed, full) = tails_after_first_body("function f() { x = 1; <!-- }\n y(); }\nafter(1);\n", 0);
        assert_eq!(skimmed, full);
    }

    #[test]
    fn skipper_falls_back_on_escaped_identifiers() {
        for body in [" var \\u0061b = 1; ", " x = a\\u0062c; ", " x = \\u{62}c; ", " o.\\u0061 = 1; "] {
            let src = format!("function f() {{{body}}}\nafter(1);\n");
            let (skimmed, full) = tails_after_first_body(&src, 0);
            assert_eq!(skimmed, full, "{body:?}");
        }
        assert_skips_like_full_lex(" var s = '\\u0061'; var t = `\\u{62}`; var r = /\\u0063/; ");
    }

    #[test]
    fn skipper_handles_deeply_nested_templates() {
        assert_skips_like_full_lex(" `a${`b${`c${ {x: '}'}.x }${`d`}`}`}` + `${ [1, 2].map(function (v) { return `${v}`; }) }`; ");
        assert_skips_like_full_lex(" `${ a / 2 }` / 3; `${ /}/.test(1) }`; `$` + `$$`+ `\\${}`; ");
    }

    #[test]
    fn skipper_handles_classes_private_names_and_generators() {
        assert_skips_like_full_lex(" class A { #x = 1; m() { return this.#x / 2; } static { y(); } } /}/.test(1); ");
        assert_skips_like_full_lex(" var A = class { get x() { return 1; } }; var d = A / 2; ");
        assert_skips_like_full_lex(" function* g() { yield /}/; } /}/.test(g); ");
        assert_skips_like_full_lex(" x = async () => { await /}/; }; y = a => a / 2; ");
    }

    fn describe_full(t: &Token) -> (String, u32, bool, u32, u32) {
        let (text, line, nl) = describe(t);
        (text, line, nl, t.start, t.end)
    }

    /// Lex `src`'s outermost body with skim hints from a lex of the whole `src`, and without;
    /// the tokens must agree, and `hits` bodies must have been jumped over by a hint.
    fn assert_hints_replay(src: &str, hits: usize) {
        let open = src.find('{').unwrap();
        let body = &src[open..=src.rfind('}').unwrap()];
        let opts = LexOpts {
            skim_min_depth: Some(0),
            record_hints: true,
            ..LexOpts::default()
        };
        let hints = tokenize_opts(src, true, 1, opts).unwrap().skim_hints;
        assert!(hints.windows(2).all(|w| w[0].0 < w[1].0), "{hints:?}");
        let line = 1 + src[..open].matches('\n').count() as u32;
        let relex = |scratch: &mut LexScratch| {
            let opts = LexOpts {
                skim_min_depth: Some(0),
                offset: open as u32,
                ..LexOpts::default()
            };
            tokenize_pieces_with(&[body], true, line, opts, scratch).unwrap().tokens
        };
        HINTED_BODIES.with(|n| n.set(0));
        let plain = relex(&mut LexScratch::default());
        assert_eq!(HINTED_BODIES.with(|n| n.get()), 0);
        let hinted = relex(&mut LexScratch::with_hints(hints));
        assert_eq!(HINTED_BODIES.with(|n| n.get()), hits, "{src:?}");
        let tokens = |toks: &TokVec| -> Vec<_> { toks.iter_from(0).map(describe_full).collect() };
        assert_eq!(tokens(&hinted), tokens(&plain), "{src:?}");
    }

    fn pad() -> String {
        format!("/*{}*/", " ".repeat(HINT_MIN_BYTES as usize))
    }

    #[test]
    fn skim_hints_replay_nested_bodies() {
        let pad = pad();
        assert_hints_replay(
            &format!("function o() {{ function a(x) {{ {pad} return x / 2; }}\n function b() {{ {pad} }} a(1) }}"),
            2,
        );
        assert_hints_replay(
            &format!("function o() {{ var f = function* g() {{ {pad} yield /}}/; }}; var h = function () {{ {pad} \n}} }}"),
            2,
        );
        assert_hints_replay(
            &format!("function o() {{ if (a) {{ b(); }} for (;;) {{ c(); }} var x = function y(a, b) {{ {pad} if (a) {{ return `${{ function () {{ {pad} }} }}`; }} }} }}"),
            1,
        );
        assert_hints_replay(
            &format!("function o() {{ var k = {{ get a() {{ {pad} }}, b() {{ {pad} }}, function() {{ {pad} }} }}; var l = (m) => {{ {pad} }}; }}"),
            1,
        );
        assert_hints_replay(
            &format!("function o() {{ x = function () {{ {pad} }}\n/ 2 / 3; y = function () {{ {pad} }} / 2; }}"),
            2,
        );
    }

    #[test]
    fn skim_hints_skip_small_and_unbalanced_bodies() {
        let opts = LexOpts {
            skim_min_depth: Some(0),
            record_hints: true,
            ..LexOpts::default()
        };
        let src = "function o() { function small() { return 1; } var t = function () { ( }; ) }";
        let hints = tokenize_opts(src, true, 1, opts).unwrap().skim_hints;
        assert!(hints.is_empty(), "{hints:?}");
        let src = format!("function o() {{ function big() {{ {} (; }} ; )}} }}", pad());
        let hints = tokenize_opts(&src, true, 1, opts).map(|l| l.skim_hints).unwrap_or_default();
        assert!(hints.is_empty(), "{hints:?}");
    }

    #[test]
    fn skim_hints_record_body_end_and_line_break() {
        let opts = LexOpts {
            skim_min_depth: Some(0),
            record_hints: true,
            ..LexOpts::default()
        };
        let src = format!("function o() {{ function a() {{ {}\n}} function b() {{ {} }} }}", pad(), pad());
        let hints = tokenize_opts(&src, true, 1, opts).unwrap().skim_hints;
        assert_eq!(hints.len(), 2);
        let close_a = src.find("\n}").unwrap() + 1;
        assert_eq!(hints[0], ((src.find("{ /*").unwrap() as u32), (close_a as u32) << 1 | 1));
        let close_b = src.rfind("} }").unwrap();
        assert_eq!(hints[1].1, (close_b as u32) << 1);
    }

    fn num_values(src: &str) -> Vec<f64> {
        tokenize(src)
            .unwrap()
            .iter()
            .filter_map(|t| match t.kind {
                Tok::Num(n) => Some(n.get()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn plain_integer_literals_take_the_fast_path_and_agree_with_the_slow_one() {
        assert_eq!(num_values("0 1 42 999999999999999 1000000000000000"), [0.0, 1.0, 42.0, 999999999999999.0, 1e15]);
        assert_eq!(num_values("9007199254740993 12345678901234567890"), [9007199254740992.0, 12345678901234567890.0]);
        assert_eq!(num_values("1.5 .5 1e3 1E-2 0x1F 0b11 0o17 1_000 010 08 1.e2"), [1.5, 0.5, 1000.0, 0.01, 31.0, 3.0, 15.0, 1000.0, 8.0, 8.0, 100.0]);
        assert_eq!(num_values("a[1]+2;3,4)5"), [1.0, 2.0, 3.0, 4.0, 5.0]);
        for bad in ["12abc", "1$", "0_1", "1\\u0061", "3in x", "5é"] {
            assert!(tokenize(bad).is_err(), "{bad:?}");
        }
        assert!(tokenize("1n 0n 12345678901234567890n").is_ok());
        assert!(tokenize("1 in x").is_ok());
    }

    fn str_values(src: &str) -> Vec<String> {
        tokenize(src)
            .unwrap()
            .iter()
            .filter_map(|t| match &t.kind {
                Tok::Str(s) => Some(s.to_string()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn quoted_runs_agree_with_the_body_skipper() {
        for (src, expected, escaped) in [
            ("'λ\0\u{2028}x'", "λ\0\u{2028}x", false),
            ("\"a\\\r\nb\\\"c\u{2029}\"", "ab\"c\u{2029}", true),
            ("'\\\n'", "", true),
        ] {
            assert_eq!(string_end(src.as_bytes(), 0), Some(src.len()));
            let tokens = tokenize(src).unwrap();
            assert!(matches!(&tokens[0].kind, Tok::Str(s) if s.as_str() == expected));
            assert_eq!(tokens[0].escaped(), escaped);
            assert_eq!(tokens[0].end as usize, src.len());
        }
        for src in ["'unfinished", "'a\rx'", "'a\nx'", "'trailing\\"] {
            assert_eq!(string_end(src.as_bytes(), 0), None);
            assert!(tokenize(src).is_err());
        }
    }

    #[test]
    fn strings_with_escapes_copy_plain_runs_between_them() {
        assert_eq!(
            str_values(r#" "ab\ncd" 'x\'y' "\u0041\u{1F600}z" "é\tü" "a\
b" "\ud83d\ude00!" "\x41\101" "tail\\" "#),
            ["ab\ncd", "x'y", "A\u{1F600}z", "é\tü", "ab", "\u{1F600}!", "AA", "tail\\"]
        );
        assert_eq!(str_values("'\u{2028}a\\nb\u{2029}'"), ["\u{2028}a\nb\u{2029}"]);
        let long = "x".repeat(200);
        assert_eq!(str_values(&format!("\"{long}\\n{long}\"")), [format!("{long}\n{long}")]);
        for bad in ["\"abc\\u12\"", "\"abc\\u12zz\"", "'a\nb'", "'abc\\", "\"\\u{110000}\""] {
            assert!(tokenize(bad).is_err(), "{bad:?}");
        }
        let toks = tokenize("'a\\\nb'\nx").unwrap();
        assert_eq!(toks[1].line(), 3);
    }

    #[test]
    fn keyword_table_matches_the_word_list() {
        for k in KEYWORDS {
            for near in [format!("{k}x"), k[..k.len() - 1].to_string(), k.to_uppercase(), format!("_{k}")] {
                assert!(keyword(&near).is_none() || KEYWORDS.contains(&near.as_str()), "{near}");
            }
        }
        for word in ["a", "z", "of", "async", "let", "static", "yield", "await", "get", "set"] {
            assert_eq!(keyword(word), None, "{word}");
        }
    }

    #[test]
    fn punct_len_is_the_spelling_length() {
        for p in PUNCTUATORS {
            let toks = tokenize(&format!("x {p} ")).unwrap();
            let Tok::Punct(q) = toks[1].kind else { panic!("{p}") };
            assert_eq!(q.len(), q.as_str().len(), "{p}");
        }
    }

    #[test]
    fn dot_minus_and_angle_tokens_dispatch_like_the_general_path() {
        let kinds = |src: &str, html: bool| -> Vec<String> {
            tokenize_goal(src, html)
                .unwrap()
                .iter_from(0)
                .map(|t| describe(t).0)
                .collect()
        };
        assert_eq!(kinds("a.b ...c .5 a--b a-b a<b a<=b", true), ["a", ".", "b", "...", "c", "Num(0.5)", "a", "--", "b", "a", "-", "b", "a", "<", "b", "a", "<=", "b", "eof"]);
        assert_eq!(kinds("a<!--b\nc", true), ["a", "c", "eof"]);
        assert_eq!(kinds("a\n--> b\nc", true), ["a", "c", "eof"]);
        assert_eq!(kinds("a<!--b", false), ["a", "<", "!", "--", "b", "eof"]);
        assert_eq!(kinds("a\n--> b", false), ["a", "--", ">", "b", "eof"]);
    }
}
