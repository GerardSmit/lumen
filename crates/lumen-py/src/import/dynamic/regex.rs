//! Regular expressions with literal patterns: the hosted `re` front end compiles each literal
//! pattern the program passes to `re` at build time, and the program carries the matcher
//! programs for the shared engine (`RegexBuild`).
use std::collections::BTreeSet;
use std::fmt::Write;

use crate::object::Value;
use crate::vm::Interp;

/// Functions of `re` whose first argument is a pattern.
pub(super) const FUNCTIONS: &[&str] = &["compile", "match", "search", "fullmatch", "findall", "finditer", "sub", "subn", "split"];

pub(super) fn flag_value(name: &str) -> Option<i64> {
    Some(match name {
        "A" | "ASCII" => 256,
        "DEBUG" => 128,
        "I" | "IGNORECASE" => 2,
        "L" | "LOCALE" => 4,
        "M" | "MULTILINE" => 8,
        "S" | "DOTALL" => 16,
        "U" | "UNICODE" => 32,
        "X" | "VERBOSE" => 64,
        _ => return None,
    })
}

fn python_text(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                let _ = write!(out, "\\x{:02x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Every combination of the flags the program names, with none.
fn combinations(flags: &BTreeSet<i64>) -> Vec<i64> {
    let all: Vec<i64> = flags.iter().copied().filter(|f| *f != 0).collect();
    (0..1u32 << all.len().min(6))
        .map(|mask| all.iter().enumerate().filter(|(i, _)| mask >> i & 1 == 1).fold(0, |acc, (_, f)| acc | f))
        .collect()
}

/// Python source filling `_re_table` with the matcher program of each pattern and flag combination.
pub(super) fn table_source(it: &mut Interp, patterns: &BTreeSet<String>, flags: &BTreeSet<i64>) -> String {
    let mut out = String::new();
    let Ok(re) = it.import_module("re") else { return out };
    let re = Value::Obj(re);
    for pattern in patterns {
        for bits in combinations(flags) {
            let key = format!("({}, {bits})", python_text(pattern));
            match compiled(it, &re, pattern, bits) {
                Ok((code, groups, names)) => {
                    let code: Vec<String> = code.iter().map(u32::to_string).collect();
                    let names: Vec<String> = names.iter().map(|(n, i)| format!("({}, {i})", python_text(n))).collect();
                    let _ = writeln!(out, "_re_table[{key}] = ([{}], {groups}, ({}))", code.join(","), names.join(", ") + if names.len() == 1 { "," } else { "" });
                }
                Err(why) => {
                    let _ = writeln!(out, "_re_table[{key}] = {}", python_text(&why));
                }
            }
        }
    }
    out
}

type Program = (Vec<u32>, usize, Vec<(String, i64)>);

fn compiled(it: &mut Interp, re: &Value, pattern: &str, flags: i64) -> Result<Program, String> {
    let object = it
        .call_method(re, "compile", vec![Value::str(pattern), Value::Int(flags)])
        .map_err(|e| it.format_exception(&e))?;
    let (code, groups, _) = crate::builtins::sre::pattern_program(&object).ok_or("the pattern has no program")?;
    let index = it.get_attr_str(&object, "groupindex").map_err(|e| it.format_exception(&e))?;
    let items = it.call_method(&index, "items", vec![]).map_err(|e| it.format_exception(&e))?;
    let pairs = it.iterate_to_vec(&items).map_err(|e| it.format_exception(&e))?;
    let names = pairs
        .iter()
        .filter_map(|p| {
            let t = p.tuple_items()?;
            match (t.first()?.as_str(), t.get(1)?) {
                (Some(n), Value::Int(i)) => Some((n.to_owned(), *i)),
                _ => None,
            }
        })
        .collect();
    Ok((code, groups, names))
}
