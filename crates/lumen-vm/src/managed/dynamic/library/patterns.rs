//! Text methods whose pattern is a regular expression or a text, over the regular expression
//! intrinsics (ids 473..=479).
use super::*;
use alloc::string::String;
use lumen_common::arithmetic::trunc_i32_wrapping;

fn is_regex(v: &Value) -> bool {
    receiver_kind(v) == Some(abi::ON_REGEX)
}

fn subject(ctx: &Context, v: &Value) -> Res<Value> {
    if v.is_text() { return Ok(v.clone()); }
    match ctx.argument_text(v)? { Some(text) => Ok(text), None => ctx.display_text(v, false) }
}

/// The expression for a pattern: a regular expression stays, a text matches itself.
fn regex_of(ctx: &Context, pattern: &Value, literal: bool) -> Res<Value> {
    if is_regex(pattern) { return Ok(pattern.clone()); }
    let text = ctx.display(pattern, false)?;
    let source = if literal {
        let mut out = String::new();
        for c in text.chars() {
            if "\\^$.*+?()[]{}|/".contains(c) { out.push('\\'); }
            out.push(c);
        }
        out
    } else {
        text
    };
    ctx.intrinsic(Intrinsic::RegexCompile, vec![ctx.new_text(&source)?, Value::NIL])
}

/// A pattern object that answers the operation under its well-known symbol takes the call over.
fn delegate(ctx: &Context, id: Intrinsic, text: &Value, pattern: &Value, args: &[Value]) -> Res<Option<Value>> {
    use Intrinsic as I;
    if pattern.table_kind().is_none() || is_regex(pattern) { return Ok(None); }
    let name = match id {
        I::PatternReplace | I::PatternReplaceAll => "Symbol.replace",
        I::PatternSplit => "Symbol.split",
        I::PatternMatch => "Symbol.match",
        I::PatternMatchAll => "Symbol.matchAll",
        I::PatternSearch => "Symbol.search",
        _ => return Ok(None),
    };
    let Some(method) = ctx.lookup(pattern, &ctx.new_text(name)?)? else { return Ok(None) };
    if !ctx.is_callable(&method) { return Ok(None); }
    let mut call = vec![pattern.clone(), text.clone()];
    call.extend(args.iter().skip(2).cloned());
    ctx.call_value(&method, call).map(Some)
}

#[inline(never)]
pub(super) fn call(ctx: &Context, id: Intrinsic, args: &[Value]) -> Res<Value> {
    use Intrinsic as I;
    if matches!(id, I::PatternExec | I::PatternTest) {
        let text = subject(ctx, &arg(args, 1))?;
        return regex::next_match(ctx, &arg(args, 0), &text, id == I::PatternTest);
    }
    if id == Intrinsic::RegexLastIndex {
        let at = regex::position(&arg(args, 0)).map_or(0, |p| p.1);
        return Ok(int_out(ctx, at as i64));
    }
    let text = subject(ctx, &arg(args, 0))?;
    let pattern = arg(args, 1);
    if let Some(done) = delegate(ctx, id, &text, &pattern, args)? { return Ok(done); }
    match id {
        I::PatternReplace | I::PatternReplaceAll => {
            let all = id == I::PatternReplaceAll || ctx.truthy(&arg(args, 3))?;
            if let Some(to) = args.get(2) {
                if let Some(done) = super::super::text::replace_plain(ctx, &text, &pattern, to, all) { return done; }
            }
            let regex = regex_of(ctx, &pattern, true)?;
            let every = all || regex::global(&regex);
            let flags = abi::REGEX_TEMPLATE | if every { abi::REGEX_ALL } else { 0 };
            let call = vec![regex, text, arg(args, 2), Value::int(i64::from(flags)), Value::NIL];
            ctx.intrinsic(I::RegexReplace, call)
        }
        I::PatternSplit => {
            // The limit counts modulo 2^32 and converts before the separator.
            let limit = match opt(args, 2) {
                Some(n) => int_out(ctx, i64::from(trunc_i32_wrapping(ctx.to_num(n)?) as u32)),
                None => Value::NIL,
            };
            if pattern.is_nil() {
                return sequence(ctx, if limit.as_num() == Some(0.0) { Vec::new() } else { vec![text] });
            }
            let most = limit.as_num().map_or(usize::MAX, |n| n as usize);
            if let Some(pieces) = super::super::text::split_plain(ctx, &text, &pattern, most) { return sequence(ctx, pieces?); }
            let regex = regex_of(ctx, &pattern, true)?;
            ctx.intrinsic(I::RegexSplit, vec![regex, text, limit, Value::int(0)])
        }
        I::PatternMatch => {
            let regex = regex_of(ctx, &pattern, false)?;
            if regex::global(&regex) { return regex::whole_matches(ctx, &regex, &text); }
            regex::next_match(ctx, &regex, &text, false)
        }
        I::PatternMatchAll => {
            if is_regex(&pattern) && !regex::global(&pattern) { return ctx.raise(TYPE); }
            let regex = regex_of(ctx, &pattern, false)?;
            regex::matches(ctx, &regex, &text)
        }
        I::PatternSearch => {
            let regex = regex_of(ctx, &pattern, false)?;
            regex::search_index(ctx, &regex, &text)
        }
        _ => ctx.raise(UNSUPPORTED),
    }
}
