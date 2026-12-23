//! RegExp objects: the constructor, the getters of their flags and what else is on `RegExp.prototype`. How they match is
//! in [`usual`] and [`steps`].

use super::*;

pub(crate) mod realm;
mod steps;
pub(super) mod strings;
pub(super) mod usual;

use realm::Patterns;
pub(super) use steps::{exec_on, re_test, regexp_exec};
use steps::{re_sym_match, re_sym_matchall, re_sym_search, re_sym_split};
pub(super) use steps::re_sym_replace;
pub(super) use usual::usual;

pub(super) fn backtrack_error(i: &mut Interp, _: crate::regex::BacktrackLimit) -> Value {
    let abort = crate::regex::take_abort();
    if abort != crate::regex::Abort::None {
        return i.regex_abort_error(abort);
    }
    i.make_error("RangeError", crate::regex::BACKTRACK_LIMIT_MSG)
}

/// A RegExp prototype getter: a flag boolean (`Some(char)`), or the special source/flags string.
fn re_flag_get(i: &Interp, this: &Value, flag: Option<char>) -> Result<Value, Value> {
    if let Some(ptr) = map_ptr(this) {
        if let Some(re) = pattern_of(this) {
            return Ok(match flag {
                Some(c) => Value::Bool(re.flags.contains(c)),
                None => Value::from_string(re.flags.clone()),
            });
        }
        // The %RegExp.prototype% object itself has default values rather than throwing.
        if i.extra_protos.get("RegExp").map(|p| Gc::as_ptr(p) as usize) == Some(ptr) {
            return Ok(match flag {
                Some(_) => Value::Undefined,
                None => Value::str(""),
            });
        }
    }
    Err(i.make_error(
        "TypeError",
        "RegExp.prototype getter called on a non-RegExp",
    ))
}
pub(super) fn re_source_get(i: &mut Interp, this: Value, _a: &[Value]) -> Result<Value, Value> {
    if let Some(ptr) = map_ptr(&this) {
        if let Some(re) = pattern_of(&this) {
            if re.source.is_empty() {
                return Ok(Value::str("(?:)"));
            }
            // EscapeRegExpPattern: "/" and line terminators are escaped so "/"+S+"/"+F re-parses.
            let mut out = String::new();
            let mut escaped = false;
            let mut in_class = false;
            for c in re.source.chars() {
                // A line terminator renders as its escape sequence; directly after a backslash the
                // pair `\<LF>` collapses to `\n` (both match the terminator), reusing that slash.
                let terminator = match c {
                    '\n' => Some("n"),
                    '\r' => Some("r"),
                    '\u{2028}' => Some("u2028"),
                    '\u{2029}' => Some("u2029"),
                    _ => None,
                };
                if let Some(esc) = terminator {
                    if !escaped {
                        out.push('\\');
                    }
                    out.push_str(esc);
                    escaped = false;
                    continue;
                }
                if escaped {
                    out.push(c);
                    escaped = false;
                    continue;
                }
                match c {
                    '\\' => {
                        out.push(c);
                        escaped = true;
                    }
                    '[' => {
                        in_class = true;
                        out.push(c);
                    }
                    ']' => {
                        in_class = false;
                        out.push(c);
                    }
                    // Inside a character class a solidus can't terminate the literal.
                    '/' if !in_class => out.push_str("\\/"),
                    c => out.push(c),
                }
            }
            return Ok(Value::from_string(out));
        }
        if i.extra_protos.get("RegExp").map(|p| Gc::as_ptr(p) as usize) == Some(ptr) {
            return Ok(Value::str("(?:)"));
        }
    }
    Err(i.make_error(
        "TypeError",
        "RegExp.prototype.source called on a non-RegExp",
    ))
}

fn re_flags_get(i: &mut Interp, this: Value, _a: &[Value]) -> Result<Value, Value> {
    if !matches!(this, Value::Obj(_)) {
        return Err(i.make_error(
            "TypeError",
            "RegExp.prototype.flags getter called on non-object",
        ));
    }
    let mut out = String::new();
    for (prop, ch) in [
        ("hasIndices", 'd'),
        ("global", 'g'),
        ("ignoreCase", 'i'),
        ("multiline", 'm'),
        ("dotAll", 's'),
        ("unicode", 'u'),
        ("unicodeSets", 'v'),
        ("sticky", 'y'),
    ] {
        let v = ab(i.get_member(&this, prop))?;
        if i.to_boolean(&v) {
            out.push(ch);
        }
    }
    Ok(Value::from_string(out))
}

macro_rules! regexp_flag_getter {
    ($name:ident, $flag:literal) => {
        pub(super) fn $name(i: &mut Interp, this: Value, _a: &[Value]) -> Result<Value, Value> {
            re_flag_get(i, &this, Some($flag))
        }
    };
}
regexp_flag_getter!(re_has_indices_get, 'd');
regexp_flag_getter!(re_global_get, 'g');
regexp_flag_getter!(re_ignore_case_get, 'i');
regexp_flag_getter!(re_multiline_get, 'm');
regexp_flag_getter!(re_dot_all_get, 's');
regexp_flag_getter!(re_unicode_get, 'u');
regexp_flag_getter!(re_unicode_sets_get, 'v');
regexp_flag_getter!(re_sticky_get, 'y');

/// The second (flags) argument to RegExp / RegExp.prototype.compile: undefined → "", else ToString.
fn regexp_flags_arg(i: &mut Interp, a: &[Value]) -> Result<String, Value> {
    match arg(a, 1) {
        Value::Undefined => Ok(String::new()),
        v => Ok(ab(i.to_string(&v))?.to_string()),
    }
}

pub(super) fn install_regexp(it: &mut Interp) {
    let proto = Object::new(Some(it.object_proto.clone()));
    it.extra_protos.insert("RegExp", proto.clone());
    // source/flags/global/... accessor getters (computed from the matcher).
    let add_getter = |it: &mut Interp, proto: &Gc, name: &str, f: NativeFn| {
        let g = it.make_native(&format!("get {name}"), 0, f);
        proto.borrow_mut().props.insert(
            name,
            Property::accessor_prop(Some(Value::Obj(g)), None, false, true),
        );
    };
    add_getter(it, &proto, "source", re_source_get);
    // `get flags` is generic: it reads each component flag accessor via [[Get]] on the receiver.
    add_getter(it, &proto, "flags", re_flags_get);
    add_getter(it, &proto, "global", re_global_get);
    add_getter(it, &proto, "ignoreCase", re_ignore_case_get);
    add_getter(it, &proto, "multiline", re_multiline_get);
    add_getter(it, &proto, "dotAll", re_dot_all_get);
    add_getter(it, &proto, "sticky", re_sticky_get);
    add_getter(it, &proto, "unicode", re_unicode_get);
    add_getter(it, &proto, "hasIndices", re_has_indices_get);
    add_getter(it, &proto, "unicodeSets", re_unicode_sets_get);
    // Annex B B.2.5 RegExp.prototype.compile(pattern, flags): recompile this regex in place.
    it.def_method(&proto, "compile", 2, |i, this, a| {
        if pattern_of(&this).is_none() {
            return Err(i.make_error("TypeError", "compile called on non-RegExp"));
        }
        // The legacy-regexp proposal: compile requires a DIRECT same-realm RegExp instance (a
        // subclass or cross-realm instance is a TypeError).
        if let (Value::Obj(o), Some(rp)) = (&this, i.extra_protos.get("RegExp")) {
            let direct = o
                .borrow()
                .proto
                .as_ref()
                .map(|p| Gc::ptr_eq(p, rp))
                .unwrap_or(false);
            if !direct {
                return Err(i.make_error(
                    "TypeError",
                    "RegExp.prototype.compile requires a direct RegExp instance",
                ));
            }
        }
        let (source, flags) = match arg(a, 0) {
            v if pattern_of(&v).is_some() => {
                // A RegExp pattern copies its source/flags; a second flags argument is then an error.
                if !matches!(arg(a, 1), Value::Undefined) {
                    return Err(
                        i.make_error("TypeError", "cannot supply flags when compiling a RegExp")
                    );
                }
                let re = pattern_of(&v).expect("a RegExp");
                (re.source.clone(), re.flags.clone())
            }
            Value::Undefined => (String::new(), regexp_flags_arg(i, a)?),
            v => {
                let src = ab(i.to_string(&v))?.to_string();
                (src, regexp_flags_arg(i, a)?)
            }
        };
        let re = ab(i.compiled_regexp(&source, &flags))?;
        if let Value::Obj(o) = &this {
            o.borrow_mut().call = Callable::Pattern(re);
        }
        set_throw(i, &this, "lastIndex", Value::Num(0.0))?;
        Ok(this)
    });
    it.def_method(&proto, "exec", 1, regexp_exec);
    it.def_method(&proto, "test", 1, re_test);
    it.def_method(&proto, "toString", 0, |i, this, _| {
        if !matches!(this, Value::Obj(_)) {
            return Err(i.make_error("TypeError", "RegExp.prototype.toString requires an object"));
        }
        let src_v = ab(i.get_member(&this, "source"))?;
        let src = ab(i.to_string(&src_v))?;
        let flags_v = ab(i.get_member(&this, "flags"))?;
        let flags = ab(i.to_string(&flags_v))?;
        Ok(Value::from_string(format!("/{src}/{flags}")))
    });
    let ctor = it.make_native("RegExp", 2, |i, _t, a| {
        let pattern = arg(a, 0);
        let flags_arg = arg(a, 1);
        // IsRegExp: an Object whose truthy @@match (when defined) or [[RegExpMatcher]] slot.
        let has_slots = pattern_of(&pattern).is_some();
        let pattern_is_regexp = if matches!(pattern, Value::Obj(_)) {
            let m = match well_known_key(i, "match") {
                Some(key) => ab(i.get_member(&pattern, &key))?,
                None => Value::Undefined,
            };
            if !matches!(m, Value::Undefined) {
                i.to_boolean(&m)
            } else {
                has_slots
            }
        } else {
            false
        };
        // Called as a function on a regexp(-like) whose .constructor is this same
        // constructor: return the argument unchanged.
        if !i.constructing && pattern_is_regexp && matches!(flags_arg, Value::Undefined) {
            let c = ab(i.get_member(&pattern, "constructor"))?;
            if i.patterns.as_deref().is_some_and(|all| all.is_class(&c)) {
                return Ok(pattern);
            }
        }
        // Observable step order: the pattern's internal slots (or `source`/`flags` Gets) are
        // read first, then RegExpAlloc fetches newTarget's `prototype`, and only then does
        // RegExpInitialize run the ToString coercions.
        let (src_v, fl_v) = if has_slots {
            let re = pattern_of(&pattern).expect("a RegExp");
            let fl = match flags_arg {
                Value::Undefined => Value::from_string(re.flags.clone()),
                v => v,
            };
            (Value::from_string(re.source.clone()), fl)
        } else if pattern_is_regexp {
            // A regexp-like object: read its `source` and `flags` properties.
            let src = ab(i.get_member(&pattern, "source"))?;
            let fl = match flags_arg {
                Value::Undefined => ab(i.get_member(&pattern, "flags"))?,
                v => v,
            };
            (src, fl)
        } else {
            (pattern, flags_arg)
        };
        let alloc_proto = ab(i.regexp_alloc_proto())?;
        let source = match src_v {
            Value::Undefined => String::new(),
            v => ab(i.to_string(&v))?.to_string(),
        };
        let flags = match fl_v {
            Value::Undefined => String::new(),
            v => ab(i.to_string(&v))?.to_string(),
        };
        ab(i.make_regexp_with_proto(&source, &flags, alloc_proto))
    });
    it.extra_protos.insert("%RegExpCtor%", ctor.clone());
    it.patterns = Some(Rc::new(Patterns::new(&proto, &ctor)));
    realm::install_seen(it, &ctor);
    ctor.borrow_mut().props.insert(
        "prototype",
        Property::data(Value::Obj(proto.clone()), false, false, false),
    );
    proto
        .borrow_mut()
        .props
        .insert("constructor", Property::builtin(Value::Obj(ctor.clone())));
    install_species(it, &ctor);

    // The @@match/@@replace/@@search/@@split/@@matchAll methods on RegExp.prototype (what
    // String.prototype.{match,replace,...} dispatch to).
    let methods: [(&str, usize, NativeFn); 5] = [
        ("match", 1, re_sym_match),
        ("replace", 2, re_sym_replace),
        ("search", 1, re_sym_search),
        ("split", 2, re_sym_split),
        ("matchAll", 1, re_sym_matchall),
    ];
    for (sym, len, f) in methods {
        if let Some(key) = well_known_key(it, sym) {
            let m = it.make_native(&format!("[Symbol.{sym}]"), len, f);
            proto
                .borrow_mut()
                .props
                .insert(key, Property::builtin(Value::Obj(m)));
        }
    }
    it.def_method(&ctor, "escape", 1, |i, _t, a| {
        let s = match arg(a, 0) {
            Value::Str(s) => s,
            _ => return Err(i.make_error("TypeError", "RegExp.escape requires a string")),
        };
        let mut out = String::new();
        for (idx, cp) in crate::jstr::code_points(&s).into_iter().enumerate() {
            out.push_str(&regexp_escape_cp(cp, idx == 0));
        }
        Ok(Value::from_string(out))
    });
    set_builtin(&it.global, "RegExp", Value::Obj(ctor));
}

/// EncodeForRegExpEscape: escape one code point for `RegExp.escape` (`cp` may be a lone
/// surrogate, which always hex-escapes).
fn regexp_escape_cp(cp: u32, first: bool) -> String {
    if (0xD800..0xE000).contains(&cp) {
        return format!("\\u{cp:04x}");
    }
    let c = char::from_u32(cp).unwrap_or('\u{FFFD}');
    // The first character, if alphanumeric, is hex-escaped so the result can't start an identifier.
    if first && c.is_ascii_alphanumeric() {
        return format!("\\x{cp:02x}");
    }
    if "^$\\.*+?()[]{}|/".contains(c) {
        return format!("\\{c}");
    }
    match c {
        '\t' => "\\t".into(),
        '\n' => "\\n".into(),
        '\u{0b}' => "\\v".into(),
        '\u{0c}' => "\\f".into(),
        '\r' => "\\r".into(),
        _ if ",-=<>#&!%:;@~'`\"".contains(c)
            || c.is_whitespace()
            || c == '\u{FEFF}'
            || c.is_control() =>
        {
            if cp <= 0xff {
                format!("\\x{cp:02x}")
            } else if cp <= 0xffff {
                format!("\\u{cp:04x}")
            } else {
                format!("\\u{{{cp:x}}}")
            }
        }
        _ => c.to_string(),
    }
}

