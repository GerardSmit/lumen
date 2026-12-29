//! A from-scratch backtracking regular-expression engine shared by the JavaScript engine and
//! `lumen-py`, with no dependencies.
//!
//! A front end builds a [`Node`] tree — [`js`] parses ECMAScript patterns, and other languages
//! construct the tree directly with the `Node` constructors — and [`Regex::build`] compiles it,
//! under the language's [`Options`], to a flat program. [`Regex::exec`] runs the program over any
//! [`ReInput`] (a code-unit or code-point view of the subject) with an explicit heap backtrack
//! stack, a step budget, and the polled interrupt, deadline and heap limits of [`limits`].
//!
//! Beyond the ECMAScript core (literals, classes, anchors, greedy and lazy quantifiers, groups,
//! back references, lookaround, inline modifiers) the IR carries what Python's `re` needs: atomic
//! groups and possessive quantifiers, conditional groups, absolute `\A`/`\Z` anchors, Python's
//! `$`, back references that fail when their group is unset, Python's case folding and
//! `\d \w \s \b` definitions, and `match` / `fullmatch` / `search` modes with an end bound.

mod captures;
mod charclass;
mod compile;
mod fold;
pub mod form;
#[rustfmt::skip]
mod fold_table;
pub mod js;
pub mod limits;
mod matcher;
#[cfg(any(feature = "hosted", target_pointer_width = "64"))]
pub mod native;
mod program;
mod runner;
pub mod sre;

use alloc::{borrow::Cow, string::String};

pub use crate::abort::Abort;
pub use captures::Captures;
pub use charclass::{Builtin, BuiltinSet, CharClass, Flavor, PreMap};
pub(crate) use compile::NEST_ERROR;
pub use fold::{
    canonicalize_legacy, fold_canon, fold_eq, fold_orbit, js_whitespace, py_fold, py_is_decimal,
    py_is_space, py_is_word, py_lower, py_upper, CaseFold,
};
pub use ir::Node;
#[cfg(feature = "hosted")]
pub use limits::set_host_poll;
pub use limits::{take_abort, BacktrackLimit, BACKTRACK_LIMIT_MSG};
pub use matcher::{ExecOptions, Mode, ReInput};
pub use program::{Dialect, Options, Regex};
pub use runner::{Places, Runner};

mod ir;

/// The source of an expression as it stands between two slashes: a slash that would end it and
/// line ends are escaped, and an empty one is an empty group.
pub fn literal_source(source: &str) -> Cow<'_, str> {
    if source.is_empty() { return Cow::Borrowed("(?:)"); }
    if !source.contains(['/', '\n', '\r', '\u{2028}', '\u{2029}']) { return Cow::Borrowed(source); }
    let mut out = String::with_capacity(source.len() + 8);
    let (mut escaped, mut in_class) = (false, false);
    for c in source.chars() {
        let line_end = match c { '\n' => "n", '\r' => "r", '\u{2028}' => "u2028", '\u{2029}' => "u2029", _ => "" };
        // One that follows a backslash uses that one: both spellings match the line end.
        if !escaped && (!line_end.is_empty() || c == '/' && !in_class) { out.push('\\'); }
        if line_end.is_empty() { out.push(c); } else { out.push_str(line_end); }
        if escaped { escaped = false; continue; }
        match c {
            '\\' => escaped = true,
            '[' => in_class = true,
            ']' => in_class = false,
            _ => {}
        }
    }
    Cow::Owned(out)
}

#[cfg(test)]
mod tests;
