//! Delphi `TStrings` text forms: lines (`Text`) and delimited items (`CommaText`,
//! `DelimitedText`) with optional quoting.

use alloc::{format, string::{String, ToString}, vec::Vec};


pub fn split_lines(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push(core::mem::take(&mut cur));
            }
            '\n' => out.push(core::mem::take(&mut cur)),
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

pub fn is_space(c: char) -> bool {
    c > '\0' && c <= ' '
}

/// `SetDelimitedText`: items separated by `delim`, optionally quoted with `quote` (a doubled
/// quote inside stands for one); unless `strict`, blanks also separate items.
pub fn parse_delimited(text: &str, delim: char, quote: char, strict: bool) -> Vec<String> {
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

pub fn delimited(items: &[impl AsRef<str>], delim: char, quote: char, strict: bool) -> String {
    let needs_quote = |s: &str| s.is_empty() || s.chars().any(|c| c == delim || c == quote || if strict { c == '\0' } else { c <= ' ' });
    items
        .iter()
        .map(|s| {
            let s = s.as_ref();
            if needs_quote(s) {
                let doubled = s.replace(quote, &format!("{quote}{quote}"));
                format!("{quote}{doubled}{quote}")
            } else {
                s.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(&delim.to_string())
}
