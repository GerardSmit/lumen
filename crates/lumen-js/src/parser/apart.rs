//! Function bodies that other threads parse while this one goes on behind them.
//!
//! The lexer keeps no tokens of the bodies ([`Tok::Skim`]). Each is lexed and parsed from its text in
//! the context it was written in, as one that is parsed when something calls it. Where a thread finds
//! anything to say about a body, the parser on one thread has the last word.

use super::*;
use crate::ast::body_flags;
use lumen_os::parallel::Ahead;

/// A shorter source is parsed sooner than other threads are there.
const WORTH: usize = 32 << 10;

/// A body of this size has its own functions parsed apart, and not itself.
const LARGE: usize = 32 << 10;

/// The size of the bodies that a thread takes at once.
const PIECE: usize = 8 << 10;

/// Whether other threads are to parse the functions of `src`, a program that is compiled as a whole.
pub(super) fn worth(src: &str) -> bool {
    KEPT_BODIES.get() && src.len() >= WORTH && Ahead::<Piece, Parsed>::helps() && crate::snapshot::current_body_cache().is_none()
}

struct Left {
    body: LazyBody,
    /// [`Parser::depth`] where it was written.
    depth: u32,
}

struct Piece(Vec<Left>);

// SAFETY: threads share the source text and the private scopes of a body, whose counts are atomic. A
// body that is left has none of the parts with another count ([`Parser::leave_body`]).
unsafe impl Send for Piece {}

struct Parsed {
    /// By where they start, each with its [`body_flags`]. None for one that this thread could not parse.
    bodies: Vec<(u32, Option<(Vec<Stmt>, u8)>)>,
    functions: Vec<Rc<Function>>,
}

// SAFETY: the thread that parsed them has let go of its tokens and names, so what the trees have a
// count of is theirs alone, or shared as above.
unsafe impl Send for Parsed {}

pub(super) struct Apart {
    /// The bodies of the next piece.
    left: Vec<Left>,
    size: usize,
    pieces: Ahead<Piece, Parsed>,
    sent: usize,
    bodies: usize,
    /// The functions whose bodies are elsewhere.
    functions: Vec<Rc<Function>>,
}

impl Apart {
    pub fn new() -> Box<Apart> {
        let pieces = Ahead::with_stack(lumen_common::stack::THREAD_STACK_SIZE, parse);
        Box::new(Apart { left: Vec::new(), size: 0, pieces, sent: 0, bodies: 0, functions: Vec::new() })
    }

    pub fn wants_body(&mut self, f: &Rc<Function>) {
        self.functions.push(f.clone());
    }

    fn leave(&mut self, left: Left) {
        self.size += (left.body.end - left.body.start) as usize;
        self.bodies += 1;
        self.left.push(left);
        if self.size >= PIECE {
            self.send();
        }
    }

    fn send(&mut self) {
        self.size = 0;
        self.pieces.add(Piece(std::mem::take(&mut self.left)));
        self.sent += 1;
    }

    /// Give every function its body. None when one of them has an early error.
    fn finish(mut self) -> Option<()> {
        self.send();
        let mut bodies = crate::fasthash::FastMap::default();
        for at in 0..self.sent {
            let parsed = self.pieces.take(at)?;
            bodies.extend(parsed.bodies);
            parsed.functions.iter().for_each(crate::value::register_lazy_function);
        }
        if self.functions.len() != self.bodies {
            return None;
        }
        for f in &self.functions {
            let lazy = f.lazy.borrow();
            let lazy = lazy.as_ref()?;
            let (body, flags) = match bodies.remove(&lazy.start)? {
                Some(parsed) => parsed,
                None => body(lazy, 0, &mut LexScratch::default(), None)?,
            };
            f.body.replace(Some(Rc::new(body)));
            f.set_scanned(flags);
            let body = f.parsed_body()?;
            if params_body_lexical_clash(&f.params, &body).is_some() {
                return None;
            }
            if !f.is_arrow && !lazy.ctx.super_call_ok && early_errors::method_super_call_error_full(f).is_some() {
                return None;
            }
        }
        Some(())
    }
}

fn parse(piece: Piece) -> Parsed {
    let mut scratch = LexScratch::default();
    let mut functions = Vec::new();
    let mut parsed = |left: &Left| (left.body.start, body(&left.body, left.depth, &mut scratch, Some(&mut functions)));
    Parsed { bodies: piece.0.iter().map(&mut parsed).collect(), functions }
}

/// The statements of a body and their [`body_flags`]. `made` gets the functions in it on a thread that is not the interpreter's.
fn body(lazy: &LazyBody, depth: u32, scratch: &mut LexScratch, made: Option<&mut Vec<Rc<Function>>>) -> Option<(Vec<Stmt>, u8)> {
    let text = lazy.src.pieces(lazy.start as usize, lazy.end as usize)?;
    let lexed = tokenize_pieces_with(&text, lazy.html_comments, lazy.line, LexOpts::default(), scratch).ok()?;
    let mut p = Parser {
        keeps: true,
        check_skipped: true,
        depth,
        made: made.is_some().then(Vec::new),
        ..Parser::of_body(lazy, lexed.tokens, LexScratch::default())
    };
    let body = p.whole_body(false).ok()?;
    if !p.pending_private.is_empty() {
        return None;
    }
    if let (Some(all), Some(new)) = (made, p.made.take()) {
        for f in &new {
            f.scan_flags();
        }
        all.extend(new);
    }
    if let Ok(tokens) = Rc::try_unwrap(p.toks) {
        scratch.recycle(tokens);
    }
    let flags = body_flags(&body);
    Some((body, flags))
}

impl Parser {
    /// Leave the body in a range of the source to another thread, if one can parse it.
    pub(super) fn leave_body(&mut self, (start, end, line): (u32, u32, u32), is_arrow: bool) -> Option<(Body, bool)> {
        self.apart.as_ref()?;
        if self.checking || self.in_static_block || self.in_field_init || self.no_arguments_refs {
            return None;
        }
        let (start, end) = self.src.byte_range(start, end)?;
        if (end - start) as usize >= LARGE || !plain_start(self.src.src.get(start as usize + 1, end as usize)?) {
            return None;
        }
        let ctx = self.lazy_context(is_arrow);
        let lazy = LazyBody {
            src: self.src.src.clone(),
            start,
            end,
            line,
            html_comments: !self.module,
            ctx,
            private_scope: self.private_scope.clone(),
            aot: None,
            body_cache: None,
        };
        let left = Left { body: lazy.clone(), depth: self.depth };
        self.apart.as_mut()?.leave(left);
        Some((Body::Elsewhere(lazy), ctx.strict))
    }

    /// Wait for the bodies that were left.
    pub(super) fn finish_apart(&mut self) -> Result<(), ParseError> {
        match self.apart.take().map(|apart| apart.finish()) {
            Some(None) => Err(ParseError::unavailable("a function body with an error")),
            _ => Ok(()),
        }
    }
}

/// Whether what follows the `{` of a body is no directive, which would change what comes before it.
fn plain_start(rest: &str) -> bool {
    let first = rest.bytes().find(|b| !matches!(b, b' ' | b'\t' | b'\r' | b'\n'));
    first.is_some_and(|b| b.is_ascii() && !matches!(b, b'\'' | b'"' | b'/'))
}
