//! The tokenizers of brace format strings (`"{0.name[1]!r:>8}"`): the pieces of a format string and the parts
//! of a field name. Language adapters turn the pieces into their own values.
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// A literal text followed by a replacement field, or a trailing literal.
#[derive(Debug, PartialEq, Eq)]
pub struct Piece {
    pub literal: String,
    pub field: Option<Field>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Field {
    pub name: String,
    pub spec: String,
    pub conversion: Option<char>,
}

/// An index when the text is all ASCII digits and fits, else the text.
#[derive(Debug, PartialEq, Eq)]
pub enum Key {
    Index(i64),
    Name(String),
}

fn key_of(text: &str) -> Key {
    if !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()) {
        if let Ok(n) = text.parse::<i64>() {
            return Key::Index(n);
        }
    }
    Key::Name(text.to_string())
}

/// Doubled braces become literal ones and end the piece, as CPython's tokenizer does.
pub fn parse_pieces(src: &str) -> Result<Vec<Piece>, &'static str> {
    let chars: Vec<char> = src.chars().collect();
    let mut out = Vec::new();
    let mut lit = String::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c != '{' && c != '}' {
            lit.push(c);
            i += 1;
            continue;
        }
        if i + 1 < chars.len() && chars[i + 1] == c {
            lit.push(c);
            out.push(Piece { literal: core::mem::take(&mut lit), field: None });
            i += 2;
            continue;
        }
        if c == '}' {
            return Err("Single '}' encountered in format string");
        }
        let mut j = i + 1;
        let mut level = 1;
        while j < chars.len() {
            match chars[j] {
                '{' => level += 1,
                '}' => {
                    level -= 1;
                    if level == 0 {
                        break;
                    }
                }
                _ => {}
            }
            j += 1;
        }
        if j >= chars.len() {
            return Err(if i + 1 == chars.len() {
                "Single '{' encountered in format string"
            } else {
                "expected '}' before end of string"
            });
        }
        let field = &chars[i + 1..j];
        let mut k = 0;
        let mut bracket = 0;
        while k < field.len() {
            match field[k] {
                '[' => bracket += 1,
                ']' => bracket -= 1,
                '!' | ':' if bracket <= 0 => break,
                _ => {}
            }
            k += 1;
        }
        let name: String = field[..k].iter().collect();
        let mut conversion = None;
        let mut spec = String::new();
        if k < field.len() && field[k] == '!' {
            if k + 1 >= field.len() {
                return Err("end of string while looking for conversion specifier");
            }
            conversion = Some(field[k + 1]);
            k += 2;
            if k < field.len() && field[k] != ':' {
                return Err("expected ':' after conversion specifier");
            }
        }
        if k < field.len() && field[k] == ':' {
            spec = field[k + 1..].iter().collect();
        }
        out.push(Piece { literal: core::mem::take(&mut lit), field: Some(Field { name, spec, conversion }) });
        i = j + 1;
    }
    if !lit.is_empty() {
        out.push(Piece { literal: lit, field: None });
    }
    Ok(out)
}

/// The first part of a field name and the attribute (`true`) or item (`false`) accesses after it.
pub fn split_field_name(name: &str) -> Result<(Key, Vec<(bool, Key)>), &'static str> {
    let chars: Vec<char> = name.chars().collect();
    let first_end = chars.iter().position(|c| *c == '.' || *c == '[').unwrap_or(chars.len());
    let first: String = chars[..first_end].iter().collect();
    let mut rest = Vec::new();
    let mut k = first_end;
    while k < chars.len() {
        if chars[k] == '.' {
            let mut e = k + 1;
            while e < chars.len() && chars[e] != '.' && chars[e] != '[' {
                e += 1;
            }
            if e == k + 1 {
                return Err("Empty attribute in format string");
            }
            rest.push((true, Key::Name(chars[k + 1..e].iter().collect())));
            k = e;
        } else if chars[k] == '[' {
            let mut e = k + 1;
            while e < chars.len() && chars[e] != ']' {
                e += 1;
            }
            if e >= chars.len() {
                return Err("Missing ']' in format string");
            }
            let key: String = chars[k + 1..e].iter().collect();
            if key.is_empty() {
                return Err("Empty attribute in format string");
            }
            rest.push((false, key_of(&key)));
            k = e + 1;
        } else {
            return Err("Only '.' or '[' may follow ']' in format field specifier");
        }
    }
    Ok((key_of(&first), rest))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pieces_split_literals_and_fields() {
        let p = parse_pieces("a{0!r:>4}}}").unwrap();
        assert_eq!(p[0].literal, "a");
        let f = p[0].field.as_ref().unwrap();
        assert_eq!((f.name.as_str(), f.spec.as_str(), f.conversion), ("0", ">4", Some('r')));
        assert_eq!(p[1].literal, "}");
        assert!(parse_pieces("}").is_err());
    }

    #[test]
    fn field_names_split_into_accesses() {
        let (first, rest) = split_field_name("0.x[2]").unwrap();
        assert_eq!(first, Key::Index(0));
        assert_eq!(rest, vec![(true, Key::Name("x".into())), (false, Key::Index(2))]);
    }
}
