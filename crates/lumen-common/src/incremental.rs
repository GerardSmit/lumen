//! Editor documents whose independently parsed units can survive text edits.
//!
//! The language chooses safe units using its own grammar and lexer. All
//! offsets are UTF-8 bytes. A tree retains its original local coordinates.
//! Use the unit's current span for its location in the document.

use alloc::{rc::Rc, string::String, vec::Vec};
use core::{fmt, ops::Range};

/// An editor adapter for an existing parser.
pub trait Language {
    /// Immutable syntax and any entry/exit context needed to check an edit.
    type Tree;
    type Error;

    /// Validate the complete file. Return reusable units in source order,
    /// with nonempty, nonoverlapping spans. Gaps need not be reusable.
    fn parse(&self, source: &str) -> Result<Vec<Unit<Self::Tree>>, Self::Error>;

    /// Parse the replacement for one unit. The text outside `span` is
    /// unchanged. Return a tree only if the new unit has the same name,
    /// spans exactly that range and cannot affect any surrounding syntax.
    /// On errors or uncertain boundaries return `None` to parse the file.
    fn reparse(&self, source: &str, span: Range<usize>, previous: &Self::Tree) -> Option<Self::Tree>;

    /// Can an edit touch the end of this unit, including an insertion at
    /// its last byte boundary? Opt in only when the grammar also checks
    /// the following text in `reparse`. The start is always protected.
    fn can_edit_end(&self, _tree: &Self::Tree) -> bool {
        false
    }

    /// Settings outside the text which can change the accepted grammar.
    /// A change invalidates all saved units, even for an empty edit.
    fn context(&self) -> u64 {
        0
    }
}

/// An independently parsed region. Cloning a unit takes a snapshot of its
/// range and shares its syntax, even if a later edit moves the live unit.
pub struct Unit<T> {
    span: Range<usize>,
    name: Rc<str>,
    tree: Rc<T>,
}

impl<T> Unit<T> {
    pub fn new(span: Range<usize>, name: impl Into<String>, tree: T) -> Self {
        Self { span, name: Rc::from(name.into()), tree: Rc::new(tree) }
    }

    pub fn span(&self) -> Range<usize> {
        self.span.clone()
    }
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn tree(&self) -> &T {
        &self.tree
    }
    /// True exactly when both handles refer to the same parsed tree.
    pub fn same_tree(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.tree, &other.tree)
    }
}

impl<T> Clone for Unit<T> {
    fn clone(&self) -> Self {
        Self { span: self.span.clone(), name: self.name.clone(), tree: self.tree.clone() }
    }
}

/// How much syntax was selected by an edit. A local parse may also inspect
/// neighboring tokens to verify the boundary. Byte counts describe the
/// selected grammar input, excluding lookahead and failed speculation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Change {
    pub scope: Scope,
    pub reparsed_bytes: usize,
    /// Number of units that retained their parsed trees.
    pub reused: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Unchanged,
    /// Replaced the unit at this index in [`Document::units`].
    Unit(usize),
    File,
}

/// A reversed or out-of-bounds range, or an endpoint inside a UTF-8 scalar.
/// Unlike a syntax error this leaves the entire document unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidEdit;

impl fmt::Display for InvalidEdit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("edit must be a valid UTF-8 byte range in the document")
    }
}

impl core::error::Error for InvalidEdit {}

/// Narrow a coarse replacement before looking for a containing declaration.
/// Compare bytes in blocks but keep complete Unicode scalars on both edges.
/// The prefix takes precedence when repeated text makes a diff ambiguous.
fn changed_edges(old: &str, new: &str) -> (usize, usize) {
    let mut prefix = crate::scan::common_prefix(old.as_bytes(), new.as_bytes());
    while !old.is_char_boundary(prefix) {
        prefix -= 1;
    }
    let a = &old.as_bytes()[prefix..];
    let b = &new.as_bytes()[prefix..];
    let mut suffix = 0;
    for (x, y) in a.as_rchunks::<32>().1.iter().rev().zip(b.as_rchunks::<32>().1.iter().rev()) {
        if x != y {
            break;
        }
        suffix += 32;
    }
    let left = a[..a.len() - suffix].iter().rev();
    let right = b[..b.len() - suffix].iter().rev();
    suffix += left.zip(right).take_while(|(x, y)| x == y).count();
    while !old.is_char_boundary(old.len() - suffix) {
        suffix -= 1;
    }
    (prefix, suffix)
}

/// One open source file. Each replacement uses offsets in the current text.
pub struct Document<L: Language> {
    language: L,
    text: String,
    units: Vec<Unit<L::Tree>>,
    error: Option<L::Error>,
    // While typing, a unit may temporarily be invalid. Keep its last
    // valid context privately so a correction can still reuse its siblings.
    dirty: Option<usize>,
    context: u64,
}

impl<L: Language> Document<L> {
    pub fn new(language: L, text: impl Into<String>) -> Self {
        let text = text.into();
        let context = language.context();
        let (units, error) = match language.parse(&text) {
            Ok(units) => (units, None),
            Err(error) => (Vec::new(), Some(error)),
        };
        Self { language, text, units, error, dirty: None, context }
    }

    pub fn text(&self) -> &str {
        &self.text
    }
    pub fn error(&self) -> Option<&L::Error> {
        self.error.as_ref()
    }

    /// The current revision's reusable units. Never exposes stale syntax
    /// when the editor contains an incomplete program.
    pub fn units(&self) -> &[Unit<L::Tree>] {
        if self.error.is_some() {
            &[]
        } else {
            &self.units
        }
    }

    fn containing(&self, range: &Range<usize>) -> Option<usize> {
        let i = self.units.partition_point(|unit| unit.span.start < range.start).checked_sub(1)?;
        let unit = &self.units[i];
        // An insertion between declarations can belong to either one.
        if range.end > unit.span.end
            || (range.end == unit.span.end && !self.language.can_edit_end(unit.tree()))
            || self.dirty.is_some_and(|j| i != j)
        {
            return None;
        }
        Some(i)
    }

    /// Apply a complete text snapshot. If only one function changed,
    /// the editor can reuse the rest even without explicit edit offsets.
    pub fn update(&mut self, text: &str) -> Change {
        self.edit(0..self.text.len(), text).expect("the full document is a valid range")
    }

    /// Replace a byte range. Valid text edits always take effect, including
    /// ones that introduce syntax errors. Read [`Self::error`] afterwards.
    pub fn edit(&mut self, range: Range<usize>, replacement: &str) -> Result<Change, InvalidEdit> {
        let old = self.text.get(range.clone()).ok_or(InvalidEdit)?;
        let context = self.language.context();
        let stable = self.context == context;
        self.context = context;
        let mut local = if stable { self.containing(&range) } else { None };
        // Most incremental notifications are already small. Only scan
        // both sides if the editor supplied a larger region than needed.
        let (range, replacement) = if stable
            && local.is_none()
            && !self.units.is_empty()
            && !old.is_empty()
            && !replacement.is_empty()
        {
            let (prefix, suffix) = changed_edges(old, replacement);
            let range = range.start + prefix..range.end - suffix;
            local = self.containing(&range);
            // The common prefix can consume the unit's closing character. For
            // example, appending an indented line also matches its preceding
            // newline. If both texts end the change with that same character,
            // assigning it to the common suffix is an equivalent edit. Only
            // use the alternate cut to prove containment, never to alter text.
            if local.is_none() {
                if let Some(last) = old[..prefix].chars().next_back() {
                    if old[..old.len() - suffix].ends_with(last)
                        && replacement[..replacement.len() - suffix].ends_with(last)
                    {
                        let n = last.len_utf8();
                        local = self.containing(&(range.start - n..range.end - n));
                    }
                }
            }
            (range, &replacement[prefix..replacement.len() - suffix])
        } else {
            (range, replacement)
        };
        // Check for a no-op after narrowing the edit. A same-length
        // snapshot would otherwise scan the common prefix twice.
        if stable && &self.text[range.clone()] == replacement {
            return Ok(Change { scope: Scope::Unchanged, reparsed_bytes: 0, reused: self.units().len() });
        }
        let removed = range.len();
        self.text.replace_range(range, replacement);
        if let Some(i) = local {
            if removed != replacement.len() {
                // All shifted offsets are beyond the replaced range and
                // still within the updated string, even when it shrinks.
                let shift = |at: usize| at - removed + replacement.len();
                self.units[i].span.end = shift(self.units[i].span.end);
                for unit in &mut self.units[i + 1..] {
                    unit.span = shift(unit.span.start)..shift(unit.span.end);
                }
            }
            let unit = &mut self.units[i];
            if let Some(tree) = self.language.reparse(&self.text, unit.span(), unit.tree()) {
                unit.tree = Rc::new(tree);
                self.dirty = None;
                self.error = None;
                return Ok(Change {
                    scope: Scope::Unit(i),
                    reparsed_bytes: unit.span.len(),
                    reused: self.units.len() - 1,
                });
            }
        }
        // A changed boundary, directive, enclosing context or syntax
        // error needs the ordinary parser and its file-wide diagnostics.
        match self.language.parse(&self.text) {
            Ok(units) => {
                self.units = units;
                self.error = None;
                self.dirty = None;
            }
            Err(error) => {
                self.error = Some(error);
                self.dirty = local;
                if local.is_none() {
                    self.units.clear();
                }
            }
        }
        Ok(Change { scope: Scope::File, reparsed_bytes: self.text.len(), reused: 0 })
    }
}

/// Physical line starts for parsers that report character coordinates.
/// CRLF counts as one break. Lone CR and LF also start a line.
pub struct Lines<'a> {
    text: &'a str,
    starts: Vec<usize>,
    lf_only: bool,
}

impl<'a> Lines<'a> {
    pub fn new(text: &'a str) -> Self {
        let mut starts = alloc::vec![0];
        let bytes = text.as_bytes();
        for (i, &b) in bytes.iter().enumerate() {
            if b == b'\n' || (b == b'\r' && bytes.get(i + 1) != Some(&b'\n')) {
                starts.push(i + 1);
            }
        }
        Self { text, starts, lf_only: false }
    }

    /// For lexers where only LF changes line number and CR is a
    /// separate character (including before LF).
    pub fn lf(text: &'a str) -> Self {
        let mut starts = alloc::vec![0];
        starts.extend(text.match_indices('\n').map(|(i, _)| i + 1));
        Self { text, starts, lf_only: true }
    }

    /// Convert a one-based line and zero-based Unicode scalar column to a
    /// byte offset. The position just after the last character is valid.
    pub fn offset(&self, line: usize, column: usize) -> Option<usize> {
        let &start = self.starts.get(line.checked_sub(1)?)?;
        if column == 0 {
            return Some(start);
        }
        let end = self.starts.get(line).copied().unwrap_or(self.text.len());
        let line = &self.text[start..end];
        let line =
            if self.lf_only { line.trim_end_matches('\n') } else { line.trim_end_matches(['\r', '\n']) };
        let (at, ch) = line.char_indices().nth(column - 1)?;
        Some(start + at + ch.len_utf8())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::cell::Cell;

    // Each line is a separate, nonempty unit. No line can contain '!'.
    struct Fields<'a>(&'a Cell<u64>);

    impl Language for Fields<'_> {
        type Tree = String;
        type Error = usize;

        fn parse(&self, source: &str) -> Result<Vec<Unit<String>>, usize> {
            if let Some(i) = source.find('!') {
                return Err(i);
            }
            let mut start = 0;
            let mut units = Vec::new();
            for line in source.split('\n') {
                let end = start + line.len();
                if start < end {
                    units.push(Unit::new(start..end, "field", String::from(line)));
                }
                start = end + 1;
            }
            Ok(units)
        }

        fn reparse(&self, source: &str, span: Range<usize>, _: &String) -> Option<String> {
            let field = &source[span];
            (!field.contains(['!', '\n'])).then(|| field.into())
        }

        fn context(&self) -> u64 {
            self.0.get()
        }
    }

    #[test]
    fn shifted_snapshots_and_recovery() {
        let version = Cell::new(1);
        let mut d = Document::new(Fields(&version), "abc\ndλf\nghi");
        let before = d.units().to_vec();
        let change = d.edit(5..7, "👋").unwrap();
        assert_eq!(change, Change { scope: Scope::Unit(1), reparsed_bytes: 6, reused: 2 });
        assert!(d.units()[0].same_tree(&before[0]));
        assert!(!d.units()[1].same_tree(&before[1]));
        assert!(d.units()[2].same_tree(&before[2]));
        assert_eq!(d.units()[2].span(), 11..14);
        assert_eq!(before[2].span(), 9..12);
        assert_eq!(d.edit(5..9, "!").unwrap().scope, Scope::File);
        assert_eq!(d.error(), Some(&5));
        assert!(d.units().is_empty());
        assert_eq!(d.edit(6..6, "!").unwrap().scope, Scope::File);
        assert_eq!(d.edit(5..7, "").unwrap().scope, Scope::Unit(1));
        assert!(d.error().is_none());
        assert!(d.units()[2].same_tree(&before[2]));
        for unit in d.units() {
            assert_eq!(unit.tree(), &d.text()[unit.span()]);
        }
        let current = d.units()[1].clone();
        assert_eq!(d.edit(4..6, "df").unwrap().scope, Scope::Unchanged);
        assert!(d.units()[1].same_tree(&current));
        version.set(2);
        assert_eq!(d.edit(4..6, "df").unwrap().scope, Scope::File);
        assert!(!d.units()[1].same_tree(&current));
    }

    #[test]
    fn complete_snapshots_trim_shared_bytes_at_scalar_boundaries() {
        let version = Cell::new(0);
        let text = |value: &str| alloc::format!("{}\nx{value}z\n{}", "a".repeat(75), "b".repeat(97));
        let mut d = Document::new(Fields(&version), text("😀"));
        let old = d.units().to_vec();
        // One change shares a lead byte, one the last continuation byte.
        for value in ["😇", "ç", "ħ", "1 + 2", "", "é"] {
            let updated = text(value);
            let change = d.update(&updated);
            assert_eq!(change.scope, Scope::Unit(1));
            assert_eq!(change.reused, 2);
            assert_eq!(d.text(), updated);
            assert_eq!(*d.units()[1].tree(), alloc::format!("x{value}z"));
            for i in [0, 2] {
                assert!(d.units()[i].same_tree(&old[i]));
                assert_eq!(d.text()[d.units()[i].span()], *old[i].tree());
            }
        }
        assert_eq!(d.update(&text("é")).scope, Scope::Unchanged);
        assert_eq!(d.update(&text("!")).scope, Scope::File);
        assert!(d.error().is_some());
        assert_eq!(d.update(&text("👋")).scope, Scope::Unit(1));
        assert!(d.units()[2].same_tree(&old[2]));
        let span = d.units()[1].span();
        assert_eq!(d.edit(span, "x42z").unwrap().scope, Scope::Unit(1));
        assert_eq!(d.update("first\nsecond\nthird").scope, Scope::File);
        let mut empty = Document::new(Fields(&version), "");
        assert_eq!(empty.update("abc").scope, Scope::File);
        assert_eq!(empty.update("").scope, Scope::File);
    }

    #[test]
    fn same_length_snapshots_reuse_trees_across_block_boundaries() {
        let version = Cell::new(0);
        for n in [15, 16, 17, 31, 32, 33, 63, 64, 65, 4096] {
            let text = |c: char| alloc::format!("{}\nx{c}z\n{}", "a".repeat(n - 3), "b".repeat(n - 3));
            let mut d = Document::new(Fields(&version), text('😇'));
            let initial = d.units().to_vec();
            let next = text('😀');
            assert_eq!(d.update(&next).scope, Scope::Unit(1));
            assert_eq!(d.text(), next);
            assert_eq!(d.units()[1].tree(), "x😀z");
            assert!(d.units()[0].same_tree(&initial[0]));
            assert!(d.units()[2].same_tree(&initial[2]));
            let current = d.units()[1].clone();
            assert_eq!(d.update(&next).scope, Scope::Unchanged);
            assert!(d.units()[1].same_tree(&current));
            assert_eq!(d.update(&text('!')).scope, Scope::File);
            let unchanged = d.update(&text('!'));
            assert_eq!(unchanged, Change { scope: Scope::Unchanged, reparsed_bytes: 0, reused: 0 });
            assert!(d.error().is_some());
        }
    }

    #[test]
    fn snapshots_keep_a_shared_closing_character_inside_the_unit() {
        let version = Cell::new(0);
        let mut d = Document::new(Fields(&version), "abcλ\nnext");
        let next = d.units()[1].clone();
        for text in ["abcλ ++ λ\nnext", "abcλ\nnext"] {
            assert_eq!(d.update(text).scope, Scope::Unit(0));
            assert_eq!(d.text(), text);
            assert_eq!(d.units()[0].tree(), &text[..text.find('\n').unwrap()]);
            assert!(d.units()[1].same_tree(&next));
        }
        // Similar trailing bytes in different characters cannot justify a cut.
        assert_eq!(d.update("abcλ ++ һ\nnext").scope, Scope::File);
    }

    #[test]
    fn invalid_ranges_and_boundary_edits() {
        let version = Cell::new(0);
        let mut d = Document::new(Fields(&version), "aλc\nbcd");
        let first = d.units()[0].clone();
        for (start, end) in [(2, 2), (1, 2), (2, 3), (3, 0), (0, 9), (usize::MAX, usize::MAX)] {
            assert_eq!(d.edit(start..end, "?"), Err(InvalidEdit));
            assert_eq!(d.text(), "aλc\nbcd");
            assert!(d.units()[0].same_tree(&first));
        }
        assert_eq!(d.edit(3..3, "\n").unwrap().scope, Scope::File);
        assert_eq!(d.units().len(), 3);
        assert_eq!(d.edit(0..0, "x").unwrap().scope, Scope::File);
        assert_eq!(d.edit(2..7, "y").unwrap().scope, Scope::File);
        assert_eq!(d.units().len(), 1);
    }

    #[test]
    fn invalid_second_unit_prevents_reuse_until_the_file_is_valid() {
        let version = Cell::new(0);
        let mut d = Document::new(Fields(&version), "abc\ndef");
        let first = d.units()[0].clone();
        d.edit(1..2, "!").unwrap();
        d.edit(5..6, "!").unwrap();
        assert_eq!(d.edit(1..2, "b").unwrap().scope, Scope::File);
        assert_eq!(d.error(), Some(&5));
        assert_eq!(d.edit(5..6, "e").unwrap().scope, Scope::File);
        assert!(!d.units()[0].same_tree(&first));
        d.edit(0..7, "").unwrap();
        assert!(d.units().is_empty());
        assert_eq!(d.edit(0..0, "d").unwrap().scope, Scope::File);
    }

    #[test]
    fn physical_lines_count_scalars_and_line_breaks_once() {
        let lines = Lines::new("xλ\r\n\r👋\ny\n");
        assert_eq!(lines.offset(0, 0), None);
        assert_eq!(lines.offset(1, 2), Some(3));
        assert_eq!(lines.offset(1, 3), None);
        assert_eq!(lines.offset(2, 0), Some(5));
        assert_eq!(lines.offset(2, 1), None);
        assert_eq!(lines.offset(3, 1), Some(10));
        assert_eq!(lines.offset(4, 0), Some(11));
        assert_eq!(lines.offset(5, 0), Some(13));
        assert_eq!(lines.offset(6, 0), None);
        assert_eq!(Lines::new("").offset(1, 0), Some(0));
        assert_eq!(Lines::lf("a\rb\nc").offset(1, 2), Some(2));
        assert_eq!(Lines::lf("a\rb\nc").offset(2, 0), Some(4));
        let lf = Lines::lf("λ\r\nb\r");
        assert_eq!(lf.offset(1, 2), Some(3));
        assert_eq!(lf.offset(1, 3), None);
        assert_eq!(lf.offset(2, 2), Some(6));
        assert_eq!(lf.offset(2, 3), None);
    }
}
