//! `TObject`, `TStrings` and `TStringList`.

use std::cmp::Ordering;

use lumen_common::smuggle::cmp_utf16;

use crate::ops::{self, R};
use crate::system::kind;
use crate::value::Value;

const LINE_BREAK: &str = "\r\n";

fn order(a: &str, b: &str, case_sensitive: bool) -> Ordering {
    if case_sensitive {
        cmp_utf16(a, b)
    } else {
        cmp_utf16(&a.to_uppercase(), &b.to_uppercase())
    }
}

fn split_lines(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push(std::mem::take(&mut cur));
            }
            '\n' => out.push(std::mem::take(&mut cur)),
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn is_space(c: char) -> bool {
    c > '\0' && c <= ' '
}

/// `SetDelimitedText`: items separated by `delim`, optionally quoted with `quote` (a doubled
/// quote inside stands for one); unless `strict`, blanks also separate items.
fn parse_delimited(text: &str, delim: char, quote: char, strict: bool) -> Vec<String> {
    let c: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    loop {
        while !strict && i < c.len() && is_space(c[i]) {
            i += 1;
        }
        if i >= c.len() {
            break;
        }
        let mut item = String::new();
        if c[i] == quote {
            i += 1;
            while i < c.len() {
                if c[i] == quote {
                    if c.get(i + 1) == Some(&quote) {
                        item.push(quote);
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                item.push(c[i]);
                i += 1;
            }
        } else {
            while i < c.len() && c[i] != delim && (strict || !is_space(c[i])) {
                item.push(c[i]);
                i += 1;
            }
        }
        out.push(item);
        while !strict && i < c.len() && is_space(c[i]) {
            i += 1;
        }
        if i < c.len() && c[i] == delim {
            i += 1;
            if i >= c.len() {
                out.push(String::new());
            }
        }
    }
    out
}

fn delimited(items: &[String], delim: char, quote: char, strict: bool) -> String {
    let needs_quote = |s: &str| s.is_empty() || s.chars().any(|c| c == delim || c == quote || if strict { c == '\0' } else { c <= ' ' });
    items
        .iter()
        .map(|s| {
            if needs_quote(s) {
                let doubled = s.replace(quote, &format!("{quote}{quote}"));
                format!("{quote}{doubled}{quote}")
            } else {
                s.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(&delim.to_string())
}

fn bad_index(i: i32) -> Value {
    ops::throw(kind::EXCEPTION, &format!("List index out of bounds ({i})"))
}

#[lumen_bind::module(name = "classes")]
pub mod fns {
    use super::*;

    /// The class every class extends (see `Env::extends`).
    #[class(rename(pascal = "TObject"))]
    pub struct Object;

    #[methods]
    impl Object {
        #[constructor]
        pub fn create() -> Self {
            Object
        }
    }

    #[class(rename(pascal = "TStrings"))]
    pub struct Strings {
        items: Vec<String>,
        sorted: bool,
        case_sensitive: bool,
        delimiter: char,
        quote: char,
        strict: bool,
    }

    impl Strings {
        fn new() -> Strings {
            Strings { items: Vec::new(), sorted: false, case_sensitive: false, delimiter: ',', quote: '"', strict: false }
        }

        fn slot(&self, i: i32) -> R<usize> {
            usize::try_from(i).ok().filter(|i| *i < self.items.len()).ok_or_else(|| bad_index(i))
        }

        fn sort_items(&mut self) {
            let cs = self.case_sensitive;
            self.items.sort_by(|a, b| order(a, b, cs));
        }

        fn add_item(&mut self, s: String) -> usize {
            let at = if self.sorted {
                let cs = self.case_sensitive;
                self.items.partition_point(|x| order(x, &s, cs) != Ordering::Greater)
            } else {
                self.items.len()
            };
            self.items.insert(at, s);
            at
        }

        fn find_name(&self, name: &str) -> Option<usize> {
            self.items.iter().position(|s| {
                let key = s.split_once('=').map_or("", |(k, _)| k);
                s.contains('=') && order(key, name, self.case_sensitive) == Ordering::Equal
            })
        }

        fn replace_all(&mut self, items: Vec<String>) {
            self.items = items;
            if self.sorted {
                self.sort_items();
            }
        }
    }

    #[methods]
    impl Strings {
        pub fn add(&mut self, s: String) -> i32 {
            self.add_item(s) as i32
        }

        pub fn insert(&mut self, index: i32, s: String) -> R<()> {
            match usize::try_from(index).ok().filter(|i| *i <= self.items.len()) {
                Some(i) => {
                    self.items.insert(i, s);
                    Ok(())
                }
                None => Err(bad_index(index)),
            }
        }

        pub fn delete(&mut self, index: i32) -> R<()> {
            let i = self.slot(index)?;
            self.items.remove(i);
            Ok(())
        }

        pub fn clear(&mut self) {
            self.items.clear();
        }

        pub fn index_of(&self, s: &str) -> i32 {
            let cs = self.case_sensitive;
            self.items.iter().position(|x| order(x, s, cs) == Ordering::Equal).map_or(-1, |i| i as i32)
        }

        pub fn index_of_name(&self, name: &str) -> i32 {
            self.find_name(name).map_or(-1, |i| i as i32)
        }

        pub fn sort(&mut self) {
            self.sort_items();
        }

        pub fn exchange(&mut self, a: i32, b: i32) -> R<()> {
            let (a, b) = (self.slot(a)?, self.slot(b)?);
            self.items.swap(a, b);
            Ok(())
        }

        pub fn free(&self) {}

        #[getter]
        pub fn count(&self) -> i32 {
            self.items.len() as i32
        }

        #[getter]
        pub fn text(&self) -> String {
            self.items.iter().map(|s| format!("{s}{LINE_BREAK}")).collect()
        }

        #[setter(name = "Text")]
        pub fn set_text(&mut self, text: String) {
            self.replace_all(split_lines(&text));
        }

        #[getter]
        pub fn comma_text(&self) -> String {
            delimited(&self.items, ',', '"', false)
        }

        #[setter(name = "CommaText")]
        pub fn set_comma_text(&mut self, text: String) {
            self.replace_all(parse_delimited(&text, ',', '"', false));
        }

        #[getter]
        pub fn delimiter(&self) -> char {
            self.delimiter
        }

        #[setter(name = "Delimiter")]
        pub fn set_delimiter(&mut self, c: char) {
            self.delimiter = c;
        }

        #[getter]
        pub fn quote_char(&self) -> char {
            self.quote
        }

        #[setter(name = "QuoteChar")]
        pub fn set_quote_char(&mut self, c: char) {
            self.quote = c;
        }

        #[getter]
        pub fn strict_delimiter(&self) -> bool {
            self.strict
        }

        #[setter(name = "StrictDelimiter")]
        pub fn set_strict_delimiter(&mut self, on: bool) {
            self.strict = on;
        }

        #[getter]
        pub fn delimited_text(&self) -> String {
            delimited(&self.items, self.delimiter, self.quote, self.strict)
        }

        #[setter(name = "DelimitedText")]
        pub fn set_delimited_text(&mut self, text: String) {
            let items = parse_delimited(&text, self.delimiter, self.quote, self.strict);
            self.replace_all(items);
        }

        #[getter]
        pub fn sorted(&self) -> bool {
            self.sorted
        }

        #[setter(name = "Sorted")]
        pub fn set_sorted(&mut self, on: bool) {
            self.sorted = on;
            if on {
                self.sort_items();
            }
        }

        #[getter]
        pub fn case_sensitive(&self) -> bool {
            self.case_sensitive
        }

        #[setter(name = "CaseSensitive")]
        pub fn set_case_sensitive(&mut self, on: bool) {
            self.case_sensitive = on;
            if self.sorted {
                self.sort_items();
            }
        }

        #[index_getter(default)]
        pub fn strings(&self, i: i32) -> R<String> {
            Ok(self.items[self.slot(i)?].clone())
        }

        #[index_setter]
        pub fn set_strings(&mut self, i: i32, s: String) -> R<()> {
            let i = self.slot(i)?;
            self.items[i] = s;
            Ok(())
        }

        #[index_getter]
        pub fn names(&self, i: i32) -> R<String> {
            let s = &self.items[self.slot(i)?];
            Ok(s.split_once('=').map_or(String::new(), |(k, _)| k.to_string()))
        }

        #[index_getter]
        pub fn values(&self, name: &str) -> String {
            self.find_name(name).and_then(|i| self.items[i].split_once('=').map(|(_, v)| v.to_string())).unwrap_or_default()
        }

        #[index_setter]
        pub fn set_values(&mut self, name: &str, value: String) {
            let found = self.find_name(name);
            if value.is_empty() {
                if let Some(i) = found {
                    self.items.remove(i);
                }
                return;
            }
            let line = format!("{name}={value}");
            match found {
                Some(i) => self.items[i] = line,
                None => {
                    self.add_item(line);
                }
            }
        }

        #[index_getter]
        pub fn value_from_index(&self, i: i32) -> R<String> {
            let s = &self.items[self.slot(i)?];
            Ok(s.split_once('=').map_or(String::new(), |(_, v)| v.to_string()))
        }

        #[index_setter]
        pub fn set_value_from_index(&mut self, i: i32, value: String) -> R<()> {
            let i = self.slot(i)?;
            let name = self.items[i].split_once('=').map_or(String::new(), |(k, _)| k.to_string());
            self.items[i] = format!("{name}={value}");
            Ok(())
        }
    }

    #[class(rename(pascal = "TStringList"), extends = Strings)]
    pub struct StringList {
        base: Strings,
    }

    #[methods]
    impl StringList {
        #[constructor]
        pub fn create() -> Self {
            StringList { base: Strings::new() }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines() {
        assert_eq!(split_lines("a\r\nb\nc\r\r\n"), ["a", "b", "c", ""]);
        assert_eq!(split_lines("a\n"), ["a"]);
        assert!(split_lines("").is_empty());
    }

    #[test]
    fn delimited_round_trip() {
        let items = vec!["a b".to_string(), "c".to_string(), "d\"e".to_string(), String::new()];
        let text = delimited(&items, ',', '"', false);
        assert_eq!(text, "\"a b\",c,\"d\"\"e\",\"\"");
        assert_eq!(parse_delimited(&text, ',', '"', false), items);
    }

    #[test]
    fn loose_separators() {
        assert_eq!(parse_delimited("a, b  c,d", ',', '"', false), ["a", "b", "c", "d"]);
        assert_eq!(parse_delimited("a, b ,c", ',', '"', true), ["a", " b ", "c"]);
        assert_eq!(parse_delimited("", ',', '"', false), Vec::<String>::new());
    }

    #[test]
    fn ordering() {
        assert_eq!(order("abc", "ABC", false), Ordering::Equal);
        assert_eq!(order("abc", "ABC", true), Ordering::Greater);
    }
}
