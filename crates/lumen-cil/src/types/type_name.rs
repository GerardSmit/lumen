//! Serialized type names in custom attributes. These must be resolved
//! during translation, without executing managed Type.GetType or invoking
//! user callbacks from the compiler. An unqualified name is looked up in
//! the declaring assembly and then CoreLib. Each generic argument has its
//! own qualification, independent of the assembly of the generic definition.

use super::{TypeKind, TypeSystem, TypeId};
use crate::generics::GenericArgs;
use crate::metadata::{AsmId, MethodSignature, assembly::Result};
use cildec::signature::ArrayShape;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Pattern {
    Named(TypeId),
    Var(bool, u32),
    Generic(TypeId, Vec<Self>),
    Vector(Box<Self>),
    Array(Box<Self>, ArrayShape),
    ByRef(Box<Self>),
    Pointer(Box<Self>),
    Function(Box<MethodSignature<Self>>),
}

impl Pattern {
    pub(crate) fn close(&self, ts: &mut TypeSystem, args: &GenericArgs) -> Result<TypeId> {
        Ok(match self {
            Self::Named(t) => *t,
            Self::Var(method, n) => {
                let vars = if *method { &args.method } else { &args.class };
                *vars.get(*n as usize).ok_or("System.BadImageFormatException: Generic parameter out of range.")?
            }
            Self::Generic(def, params) => {
                let types = params.iter().map(|p| p.close(ts, args)).collect::<Result<Vec<_>>>()?;
                ts.instantiate_type(*def, &types)?
            }
            Self::Function(m) => {
                let sig = m.try_map_types(|t| t.close(ts, args))?;
                ts.function_pointer_type(sig)
            }
            other => {
                let (element, kind) = match other {
                    Self::Vector(e) => (e, TypeKind::SzArray),
                    Self::Array(e, shape) => (e, TypeKind::Array { rank: shape.rank }),
                    Self::ByRef(e) => (e, TypeKind::ByRef),
                    Self::Pointer(e) => (e, TypeKind::Pointer),
                    _ => unreachable!(),
                };
                let elem = element.close(ts, args)?;
                ts.derived_type(kind, elem)?
            }
        })
    }
}

const DEPTH: usize = 64;

fn missing(text: &str) -> String {
    format!("System.TypeLoadException: Could not load type '{text}'.")
}

fn malformed(text: &str) -> String {
    format!("System.ArgumentException: Invalid type name '{text}'.")
}

/// Split before a delimiter outside generic brackets. A backslash escapes
/// precisely one character. The remaining slice starts at the delimiter.
fn split<'a>(s: &'a str, delimiters: &[char]) -> (&'a str, &'a str) {
    let mut depth = 0usize;
    let mut items = s.char_indices();
    while let Some((at, c)) = items.next() {
        if c == '\\' {
            items.next();
        } else if depth == 0 && delimiters.contains(&c) {
            return s.split_at(at);
        } else if c == '[' {
            depth += 1;
        } else if c == ']' {
            depth = depth.saturating_sub(1);
        }
    }
    (s, "")
}

fn brackets(s: &str) -> Option<(&str, &str)> {
    let (inner, tail) = split(s.strip_prefix('[')?, &[']']);
    Some((inner, tail.strip_prefix(']')?))
}

fn unescape(s: &str) -> Option<String> {
    let mut value = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            let escaped = chars.next()?;
            if !matches!(escaped, '\\' | ',' | '+' | '&' | '*' | '[' | ']') {
                return None;
            }
            value.push(escaped);
        } else {
            value.push(c);
        }
    }
    (!value.is_empty()).then_some(value)
}

fn variable(s: &str, args: &GenericArgs) -> Option<Pattern> {
    let number = s.strip_prefix('!')?;
    let method = number.starts_with('!');
    let digits = number.strip_prefix('!').unwrap_or(number);
    if digits.is_empty() || !digits.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let n: u32 = digits.parse().ok()?;
    let slots = if method { &args.method } else { &args.class };
    slots.get(n as usize).map(|_| Pattern::Var(method, n))
}

fn named(ts: &mut TypeSystem, from: AsmId, head: &str, qualification: &str) -> Result<Pattern> {
    let (top, mut nested) = split(head, &['+']);
    let top = unescape(top).ok_or_else(|| malformed(head))?;
    // Namespace.FindSep treats the second dot of "N..T" as part of the
    // type name. A single leading dot on a global type is ignored.
    let (ns, name) = match top.rfind('.') {
        Some(i) if top[..i].ends_with('.') => (&top[..i - 1], &top[i..]),
        Some(i) => (&top[..i], &top[i + 1..]),
        None => ("", top.as_str()),
    };
    let mut def = if qualification.is_empty() {
        ts.universe.find_in(from, ns, name)
    } else {
        // TypeNameParser strips whitespace after the comma before the
        // assembly parser applies its own narrower tokenization rules.
        let assembly = qualification[1..].trim_start();
        if assembly.is_empty() {
            return Err(malformed(head));
        }
        let id = ts.universe.qualified_assembly(from, assembly)?;
        ts.universe.find_exact(id, ns, name)
    }.ok_or_else(|| missing(head))?;
    while let Some(next) = nested.strip_prefix('+') {
        let (part, tail) = split(next, &['+']);
        let part = unescape(part).ok_or_else(|| malformed(head))?;
        def.rid = ts.universe.get(def.asm).nested_type(def.rid, &part).ok_or_else(|| missing(head))?;
        nested = tail;
    }
    Ok(Pattern::Named(ts.type_from_def(def)?))
}

/// TypeNameParserHelpers.TryParseNextDecorator consumes whitespace after
/// each delimiter. Interior whitespace never contributes to array rank.
/// A zero rank denotes a vector, distinct from the rank-one MD array [*].
fn array_rank(inside: &str) -> Option<usize> {
    let mut tokens = inside.chars().filter(|c| !c.is_whitespace());
    match tokens.next() {
        None => Some(0),
        Some('*') if tokens.next().is_none() => Some(1),
        Some(',') => tokens.try_fold(2, |rank, c| (c == ',').then_some(rank + 1)),
        _ => None,
    }
}

fn parse(ts: &mut TypeSystem, from: AsmId, args: Option<&GenericArgs>, text: &str, depth: usize) -> Result<Pattern> {
    let invalid = || malformed(text);
    if depth >= DEPTH || text.is_empty() {
        return Err(invalid());
    }
    // Whitespace at the start of an argument is insignificant. Trailing
    // whitespace on a name, including a !n index, is part of that name.
    let (unqualified, qualification) = split(text.trim_start(), &[',']);
    let (head, mut suffix) = split(unqualified, &['*', '&', '[', ']']);
    let mut ty = if let Some(context) = args.filter(|_| qualification.is_empty() && head.starts_with('!')) {
        variable(head, context).ok_or_else(|| missing(head))?
    } else {
        named(ts, from, head, qualification)?
    };
    let mut nesting = depth;
    while !suffix.is_empty() {
        nesting += 1;
        if nesting >= DEPTH {
            return Err(invalid());
        }
        if matches!(ty, Pattern::ByRef(_)) {
            return Err(missing(text));
        }
        if let Some(rest) = suffix.strip_prefix('&') {
            ty = Pattern::ByRef(Box::new(ty));
            suffix = rest.trim_start();
            continue;
        }
        if let Some(rest) = suffix.strip_prefix('*') {
            ty = Pattern::Pointer(Box::new(ty));
            suffix = rest.trim_start();
            continue;
        }
        let (inside, tail) = brackets(suffix).ok_or_else(invalid)?;
        suffix = tail.trim_start();
        if let Some(rank) = array_rank(inside) {
            if rank == 0 {
                ty = Pattern::Vector(Box::new(ty));
                continue;
            }
            if rank > 32 {
                return Err(missing(text));
            }
            // Roslyn writes one zero lower bound for each MD dimension.
            let shape = ArrayShape { rank: rank as u32, sizes: vec![], lo_bounds: vec![0; rank] };
            ty = Pattern::Array(Box::new(ty), shape);
        } else {
            let Pattern::Named(def) = ty else { return Err(invalid()) };
            let mut list = Vec::new();
            let mut input = inside;
            loop {
                let (item, tail) = split(input, &[',']);
                let mut item = item.trim_start();
                if item.starts_with('[') {
                    let (arg, extra) = brackets(item).ok_or_else(invalid)?;
                    if !extra.trim_start().is_empty() {
                        return Err(invalid());
                    }
                    item = arg;
                }
                list.push(parse(ts, from, args, item, nesting)?);
                if tail.is_empty() {
                    break;
                }
                input = &tail[1..];
            }
            // TypeNameResolver constructs each type through MakeGenericType.
            // Preserve its distinction between an invalid construction and
            // an unresolvable parameter name (TypeLoadException above).
            if ts.ty(def).generic_params == 0 {
                return Err(format!("System.InvalidOperationException: '{}' is not a generic type definition.", ts.ty(def).name));
            }
            if ts.ty(def).generic_params as usize != list.len() {
                return Err(format!("System.ArgumentException: Wrong number of type arguments for '{}'.", ts.ty(def).name));
            }
            let empty = GenericArgs::default();
            let context = args.unwrap_or(&empty);
            let closed = list.iter().map(|arg| arg.close(ts, context)).collect::<Result<Vec<_>>>()?;
            ts.check_constraints(def, &closed).map_err(|e| format!("System.ArgumentException: {e}"))?;
            ty = Pattern::Generic(def, list);
        }
    }
    Ok(ty)
}

pub(crate) fn resolve(ts: &mut TypeSystem, from: AsmId, args: &GenericArgs, text: &str) -> Result<Pattern> {
    if text.is_empty() {
        return Err(missing(text));
    }
    parse(ts, from, Some(args), text, 0)
}

/// A System.Type or enum name in an ordinary attribute has no generic
/// parameter context. Unbound generic definitions themselves are valid.
pub(crate) fn serialized(ts: &mut TypeSystem, from: AsmId, text: &str) -> Result<TypeId> {
    parse(ts, from, None, text, 0)?.close(ts, &GenericArgs::default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escaped_names_and_nested_qualifications() {
        assert_eq!(split(r"A\,B[[T, Assembly],[!0[,,]]], Outer", &[',']), (r"A\,B[[T, Assembly],[!0[,,]]]", ", Outer"));
        assert_eq!(brackets("[[A,B],[!!0[]]]&"), Some(("[A,B],[!!0[]]", "&")));
        assert_eq!(unescape(r"A\+B").as_deref(), Some("A+B"));
        assert_eq!(brackets("[[A,B]"), None);
    }

    #[test]
    fn array_decorators_count_commas_and_skip_whitespace() {
        assert_eq!(array_rank(" "), Some(0));
        assert_eq!(array_rank(" * "), Some(1));
        assert_eq!(array_rank(" , \t , "), Some(3));
        assert_eq!(array_rank(" , *"), None);
        assert_eq!(array_rank(" [!!0] "), None);
    }

    #[test]
    fn parameter_numbers_use_unsigned_decimal_digits_only() {
        let args = GenericArgs { class: vec![TypeId(4)], method: vec![TypeId(2), TypeId(6)] };
        assert_eq!(variable("!0", &args), Some(Pattern::Var(false, 0)));
        assert_eq!(variable("!!1", &args), Some(Pattern::Var(true, 1)));
        for s in ["!", "!!", "!1", "!!2", "!!!0", "!+0", "!-0", "! 0", "!0 ", "!!4294967296"] {
            assert_eq!(variable(s, &args), None, "{s}");
        }
    }
}
