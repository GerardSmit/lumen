//! String literal concatenation and f-string (PEP 701) parsing.

use std::rc::Rc;

use super::{mk, PResult, Parser, SyntaxError};
use crate::ast::*;
use crate::lexer::string::{decode_str, scan_field_expr, skip_debug_ws, FieldEnd, ScanErr};
use crate::lexer::{self, CharacterSource, Tok};

enum Part {
    Lit(String, Pos),
    Value(Expr),
}

struct Body<'a> {
    s: &'a [char],
    raw: bool,
    template: bool,
    line: u32,
    col: u32,
    newlines: Vec<usize>,
    tok_pos: Pos,
}

impl Body<'_> {
    fn pos_of(&self, i: usize) -> (u32, u32) {
        let n = self.newlines.partition_point(|&nl| nl < i);
        if n == 0 {
            (self.line, self.col + i as u32)
        } else {
            (self.line + n as u32, (i - self.newlines[n - 1] - 1) as u32)
        }
    }

    fn err<T>(&self, msg: impl Into<String>) -> PResult<T> {
        Err(SyntaxError {
            msg: lexer::tstring_msg(msg.into(), self.template),
            line: self.tok_pos.line,
            col: self.tok_pos.col,
        })
    }

    fn scan_err<T>(&self, e: ScanErr) -> PResult<T> {
        match e {
            ScanErr::Unterminated => self.err("f-string: expecting '}'"),
            ScanErr::Msg(m) => self.err(m),
        }
    }
}

fn join_parts(parts: Vec<Part>) -> Vec<Expr> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut cur_pos = Pos::default();
    let flush = |cur: &mut String, pos: Pos, out: &mut Vec<Expr>| {
        if !cur.is_empty() {
            let s: Rc<str> = Rc::from(cur.as_str());
            out.push(mk(pos, ExprKind::Constant(Constant::Str(s))));
            cur.clear();
        }
    };
    for part in parts {
        match part {
            Part::Lit(s, pos) => {
                if cur.is_empty() {
                    cur_pos = pos;
                }
                cur.push_str(&s);
            }
            Part::Value(e) => {
                flush(&mut cur, cur_pos, &mut out);
                out.push(e);
            }
        }
    }
    flush(&mut cur, cur_pos, &mut out);
    out
}

impl Parser {
    /// Parses one or more adjacent string literals into a single expression.
    pub(super) fn strings(&mut self) -> PResult<Expr> {
        let pos = self.pos();
        // Keep the lexer's allocation when there is nothing to concatenate.
        if !matches!(self.peek(1), Tok::Str(_) | Tok::Bytes(_) | Tok::FStr { .. }) {
            let value = match self.tok() {
                Tok::Str(s) => Some(Constant::Str(s.clone())),
                Tok::Bytes(b) => Some(Constant::Bytes(b.clone())),
                _ => None,
            };
            if let Some(value) = value {
                self.advance();
                return Ok(mk(pos, ExprKind::Constant(value)));
            }
        }
        let (mut seen_bytes, mut seen_str, mut has_f) = (false, false, false);
        let (mut seen_t, mut seen_plain) = (false, false);
        let mut parts: Vec<Part> = Vec::new();
        let mut bytes: Vec<u8> = Vec::new();
        loop {
            let tok_pos = self.pos();
            match self.tok() {
                Tok::Str(s) => {
                    seen_str = true;
                    seen_plain = true;
                    parts.push(Part::Lit(s.to_string(), tok_pos));
                }
                Tok::Bytes(b) => {
                    seen_bytes = true;
                    seen_plain = true;
                    bytes.extend_from_slice(b);
                }
                Tok::FStr {
                    body,
                    raw,
                    template,
                    line,
                    col,
                } => {
                    seen_str = true;
                    has_f = true;
                    if *template {
                        seen_t = true;
                    } else {
                        seen_plain = true;
                    }
                    let (body, raw, template, line, col) =
                        (body.clone(), *raw, *template, *line, *col);
                    let b = Body {
                        s: &body,
                        raw,
                        template,
                        line,
                        col,
                        newlines: body
                            .iter()
                            .enumerate()
                            .filter(|(_, &c)| c == '\n')
                            .map(|(i, _)| i)
                            .collect(),
                        tok_pos,
                    };
                    let (_, p) = self.fstring_walk(&b, 0, false)?;
                    parts.extend(p);
                }
                _ => break,
            }
            if seen_t && seen_plain {
                return self.error_at(
                    pos,
                    "cannot mix t-string literals with string or bytes literals",
                );
            }
            if seen_bytes && seen_str {
                return self.error_at(pos, "cannot mix bytes and nonbytes literals");
            }
            self.advance();
        }
        if seen_bytes {
            return Ok(mk(
                pos,
                ExprKind::Constant(Constant::Bytes(Rc::from(bytes))),
            ));
        }
        if seen_t {
            return Ok(mk(pos, ExprKind::TemplateStr(join_parts(parts))));
        }
        if has_f {
            return Ok(mk(pos, ExprKind::JoinedStr(join_parts(parts))));
        }
        let mut s = String::new();
        for part in parts {
            if let Part::Lit(l, _) = part {
                s.push_str(&l);
            }
        }
        Ok(mk(
            pos,
            ExprKind::Constant(Constant::Str(Rc::from(s.as_str()))),
        ))
    }

    fn fstring_walk(
        &mut self,
        b: &Body,
        mut i: usize,
        in_spec: bool,
    ) -> PResult<(usize, Vec<Part>)> {
        let s = b.s;
        let mut parts = Vec::new();
        let mut seg: Vec<char> = Vec::new();
        let mut seg_start = 0;
        let flush = |seg: &mut Vec<char>, start: usize, parts: &mut Vec<Part>| -> PResult<()> {
            if seg.is_empty() {
                return Ok(());
            }
            let (line, col) = b.pos_of(start);
            match decode_str(CharacterSource::Chars(seg), b.raw) {
                Ok(text) => parts.push(Part::Lit(text, Pos { line, col })),
                Err(m) => return b.err(m),
            }
            seg.clear();
            Ok(())
        };
        loop {
            let Some(&c) = s.get(i) else {
                if in_spec {
                    return b.err("f-string: expecting '}'");
                }
                break;
            };
            if seg.is_empty() {
                seg_start = i;
            }
            match c {
                '\\' => match s.get(i + 1) {
                    Some(&n) if n == '{' || n == '}' => {
                        seg.push('\\');
                        i += 1;
                    }
                    Some('N') if !b.raw && s.get(i + 2) == Some(&'{') => {
                        let end = s[i..]
                            .iter()
                            .position(|&c| c == '}')
                            .map_or(s.len(), |p| i + p + 1);
                        seg.extend(&s[i..end]);
                        i = end;
                    }
                    Some(&n) => {
                        seg.push('\\');
                        seg.push(n);
                        i += 2;
                    }
                    None => {
                        seg.push('\\');
                        i += 1;
                    }
                },
                '{' if !in_spec && s.get(i + 1) == Some(&'{') => {
                    seg.push('{');
                    i += 2;
                }
                '{' => {
                    flush(&mut seg, seg_start, &mut parts)?;
                    let (next, field) = self.fstring_field(b, i + 1, in_spec)?;
                    parts.extend(field);
                    i = next;
                }
                '}' if in_spec => break,
                '}' if s.get(i + 1) == Some(&'}') => {
                    seg.push('}');
                    i += 2;
                }
                '}' => return b.err("f-string: single '}' is not allowed"),
                _ => {
                    seg.push(c);
                    i += 1;
                }
            }
        }
        flush(&mut seg, seg_start, &mut parts)?;
        Ok((i, parts))
    }

    /// Parses a replacement field starting just after its `{`; returns the index after `}`.
    fn fstring_field(&mut self, b: &Body, start: usize, in_spec: bool) -> PResult<(usize, Vec<Part>)> {
        let s = b.s;
        let mut comments = Vec::new();
        let src = CharacterSource::Chars(s);
        let (end, kind) = match scan_field_expr(src, start, self.depth, |r| comments.push(r)) {
            Ok(r) => r,
            Err(e) => return b.scan_err(e),
        };
        let text = &s[start..end];
        if text.iter().all(|c| c.is_whitespace()) {
            return b.err("f-string: valid expression required before '}'");
        }
        let (line, col) = b.pos_of(start);
        let brace = b.pos_of(start - 1);
        let brace = Pos {
            line: brace.0,
            col: brace.1,
        };
        let value = self.fstring_expr(text, line, col, b)?;
        let mut parts = Vec::new();
        let debug = kind == FieldEnd::Debug;
        let mut j = if debug { skip_debug_ws(src, end, |r| comments.push(r)) } else { end };
        // Both t-string expressions and debug literals preserve their
        // spelling, including whitespace, with actual comments omitted.
        let spelling = |until| {
            let mut out = String::new();
            let mut at = start;
            for r in &comments {
                if r.start >= until {
                    break;
                }
                out.extend(&s[at..r.start]);
                at = r.end;
            }
            out.extend(&s[at..until]);
            out
        };
        if debug {
            parts.push(Part::Lit(spelling(j), Pos { line, col }));
        }
        let mut conversion = None;
        if s.get(j) == Some(&'!') {
            j += 1;
            match s.get(j) {
                Some(&c @ ('s' | 'r' | 'a')) => conversion = Some(c),
                Some(&c) if c != '}' && c != ':' && !c.is_whitespace() => {
                    return b.err(format!(
                        "f-string: invalid conversion character '{c}': expected 's', 'r', or 'a'"
                    ))
                }
                _ => return b.err("f-string: missing conversion character"),
            }
            j += 1;
            while s.get(j).is_some_and(|c| c.is_whitespace()) {
                j += 1;
            }
        }
        let mut format_spec = None;
        if s.get(j) == Some(&':') {
            let (k, spec) = self.fstring_walk(b, j + 1, true)?;
            let (cl, cc) = b.pos_of(j);
            let colon = Pos { line: cl, col: cc };
            format_spec = Some(Box::new(mk(colon, ExprKind::JoinedStr(join_parts(spec)))));
            j = k;
        }
        if s.get(j) != Some(&'}') {
            return b.err("f-string: expecting '}'");
        }
        if debug && conversion.is_none() && format_spec.is_none() {
            conversion = Some('r');
        }
        let kind = if b.template && !in_spec {
            let text = spelling(end);
            ExprKind::Interpolation {
                value: Box::new(value),
                str: Rc::from(text.as_str()),
                conversion,
                format_spec,
            }
        } else {
            ExprKind::FormattedValue {
                value: Box::new(value),
                conversion,
                format_spec,
            }
        };
        parts.push(Part::Value(mk(brace, kind)));
        Ok((j + 1, parts))
    }

    fn fstring_expr(&mut self, text: &[char], line: u32, col: u32, b: &Body) -> PResult<Expr> {
        let toks = lexer::tokenize_fragment(text, line, col)?;
        let mut sub = Parser::new(toks, self.depth);
        let e = if sub.at_kw("yield") {
            sub.yield_expr()?
        } else {
            sub.star_expressions()?
        };
        if !matches!(sub.tok(), Tok::EndMarker) {
            return b.err("f-string: invalid syntax");
        }
        Ok(e)
    }
}
