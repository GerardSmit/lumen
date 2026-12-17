//! Assembly qualifications inside metadata strings must be bound before
//! managed code can run. Explicit Assembly.Load calls get these components
//! from CoreLib's AssemblyName and use the same image identity comparison.

use super::{AsmId, Universe};
use super::assembly::Result;

#[derive(Default)]
struct Request {
    name: String,
    version: Vec<u16>,
    culture: Option<String>,
    token: Option<Vec<u8>>,
    key: Option<Vec<u8>>,
}

// AssemblyNameParser uses only these four separators. Other Unicode
// whitespace is part of the assembly identity, even outside quotes.
fn separator(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\r' | '\n')
}

/// Read a possibly quoted component and leave the comma or equals sign for
/// the caller. Commas in escaped or quoted assembly names are literal.
fn component(input: &mut &str) -> Option<String> {
    let source = (*input).trim_start_matches(separator);
    let mut chars = source.char_indices().peekable();
    let quote = match chars.peek()?.1 {
        c @ ('\'' | '"') => {
            chars.next();
            Some(c)
        }
        ',' | '=' => return None,
        _ => None,
    };
    let mut result = String::new();
    while let Some((at, c)) = chars.next() {
        if quote == Some(c) {
            *input = source[at + 1..].trim_start_matches(separator);
            return Some(result);
        }
        if quote.is_none() {
            if matches!(c, ',' | '=') {
                *input = &source[at..];
                result.truncate(result.trim_end_matches(separator).len());
                return Some(result);
            }
            if matches!(c, '\'' | '"') {
                return None;
            }
        }
        result.push(if c == '\\' {
            match chars.next()?.1 {
                c @ ('\\' | ',' | '=' | '\'' | '"') => c,
                't' => '\t',
                'n' => '\n',
                'r' => '\r',
                _ => return None,
            }
        } else {
            c
        });
    }
    *input = "";
    result.truncate(result.trim_end_matches(separator).len());
    quote.is_none().then_some(result)
}

fn key_bytes(value: &str, token: bool) -> Option<Vec<u8>> {
    if value.is_empty() || value.eq_ignore_ascii_case("null") {
        return Some(Vec::new());
    }
    if (token && value.len() != 16) || value.len() % 2 != 0 {
        return None;
    }
    let hex = |b: u8| char::from(b).to_digit(16).map(|n| n as u8);
    value.as_bytes().chunks_exact(2).map(|pair| Some((hex(pair[0])? << 4) | hex(pair[1])?)).collect()
}

fn parse(mut text: &str) -> Option<Request> {
    if text.contains('\0') {
        return None;
    }
    let name = component(&mut text)?;
    if name.contains(['/', '\\', ':']) || matches!(name.as_str(), "" | "." | "..") {
        return None;
    }
    let mut request = Request { name, ..Request::default() };
    let mut architecture = false;
    let mut retargetable = false;
    let mut content = false;
    while !text.is_empty() {
        text = text.strip_prefix(',')?;
        let key = component(&mut text)?.to_ascii_lowercase();
        text = text.strip_prefix('=')?;
        let value = component(&mut text)?;
        match key.as_str() {
            "" => return None,
            "version" => {
                if !request.version.is_empty() {
                    return None;
                }
                for part in value.split('.') {
                    if request.version.len() == 4 || !part.bytes().all(|b| b.is_ascii_digit()) {
                        return None;
                    }
                    request.version.push(part.parse().ok()?);
                }
                if let Some(end) = request.version.iter().position(|&part| part == u16::MAX) {
                    request.version.truncate(end);
                }
                if request.version.len() < 2 {
                    return None;
                }
            }
            "culture" => {
                if request.culture.is_some() {
                    return None;
                }
                request.culture = Some(if value.eq_ignore_ascii_case("neutral") { String::new() } else { value });
            }
            "publickeytoken" | "publickey" => {
                if request.token.is_some() || request.key.is_some() {
                    return None;
                }
                if key == "publickeytoken" {
                    request.token = Some(key_bytes(&value, true)?);
                } else {
                    request.key = Some(key_bytes(&value, false)?);
                }
            }
            "processorarchitecture" => {
                if architecture || !matches!(value.to_ascii_lowercase().as_str(), "msil" | "x86" | "ia64" | "amd64" | "arm") {
                    return None;
                }
                architecture = true;
            }
            "retargetable" => {
                if retargetable || !matches!(value.to_ascii_lowercase().as_str(), "yes" | "no") {
                    return None;
                }
                retargetable = true;
            }
            "contenttype" => {
                if content || !value.eq_ignore_ascii_case("WindowsRuntime") {
                    return None;
                }
                content = true;
            }
            // AssemblyName ignores unrecognized name/value pairs.
            _ => {}
        }
    }
    Some(request)
}

impl Universe {
    pub(crate) fn qualified_assembly(&mut self, from: AsmId, text: &str) -> Result<AsmId> {
        let request = parse(text).ok_or("System.IO.FileLoadException: Invalid assembly name.")?;
        let name = &request.name;
        let id = self.assembly_from(from, name)
            // A missing framework facade may resolve to CoreLib for a
            // metadata token, but explicit assembly names identify an image.
            .filter(|&id| self.get(id).name.eq_ignore_ascii_case(name))
            .or_else(|| self.loaded_in(0, name))
            .ok_or_else(|| format!("System.IO.FileNotFoundException: Could not load assembly '{name}'."))?;
        let asm = self.get(id);
        if !asm.matches_identity(request.culture.as_deref(), &request.version, request.token.as_deref(), request.key.as_deref()) {
            return Err(format!("System.IO.FileLoadException: Assembly identity does not match '{text}'."));
        }
        Ok(id)
    }
}

#[cfg(test)]
mod tests {
    use super::parse;

    #[test]
    fn qualified_names_distinguish_omitted_and_empty_identity_components() {
        let r = parse(r#""A,B", Version=1.2.65535.4, Culture=Neutral, PublicKeyToken=null"#).unwrap();
        assert_eq!(r.name, "A,B");
        assert_eq!(r.version, [1, 2]);
        assert_eq!(r.culture.as_deref(), Some(""));
        assert_eq!(r.token, Some(vec![]));
        let r = parse(r"A\,B, PublicKeyToken=001122334455AAbb").unwrap();
        assert_eq!(r.name, "A,B");
        assert!(r.culture.is_none());
        assert_eq!(r.token, Some(vec![0, 17, 34, 51, 68, 85, 170, 187]));
        assert_eq!(parse(" A\u{a0}\t, Culture=neutral").unwrap().name, "A\u{a0}");
        assert_eq!(parse(" ' A '\r\n, Version=1.2").unwrap().name, " A ");
        for invalid in ["", "../A", "A, Version=1", "A, Culture=a, culture=b", "A, PublicKeyToken=abcd",
            "A, PublicKey=zz", "A, PublicKey=null, PublicKeyToken=null", "A, Version=65535.1", "'A,B"] {
            assert!(parse(invalid).is_none(), "{invalid}");
        }
    }
}
