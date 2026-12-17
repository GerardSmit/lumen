//! Static CommonJS interop. Use the script lexer so comments, regexes, string
//! contents and nested object keys cannot become accidental export names.
//! This is lexical discovery, not execution or scope analysis. Only the loader
//! knows how to resolve a specifier in its filesystem or module graph.

use std::collections::{HashSet, VecDeque};
use std::fmt::Write;
use std::path::{Path, PathBuf};

use super::string_literal;
use crate::token::{Punct, Tok, Token, TplPart};

/// Unique static names and whole-module require targets, in discovery order.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct CjsExports {
    pub names: Vec<String>,
    pub reexports: Vec<String>,
}

fn word(t: &Token) -> Option<&str> {
    match &t.kind {
        Tok::Ident(s) => Some(s.as_str()),
        Tok::Keyword(k) => Some(k.as_str()),
        _ => None,
    }
}

fn literal(t: &Token) -> Option<&str> {
    if t.lone_surrogate() {
        return None;
    }
    match &t.kind {
        Tok::Str(s) => Some(s.as_str()),
        Tok::Template(parts) => match parts.as_slice() {
            [TplPart::Str { cooked: Some(s), .. }] => Some(s),
            _ => None,
        },
        _ => None,
    }
}

fn punct(t: &[Token], i: usize, p: Punct) -> bool {
    matches!(t.get(i).map(|t| &t.kind), Some(Tok::Punct(got)) if *got == p)
}

/// Split a call or object literal after its opening delimiter, stopping at
/// the matching close. A function, array or nested object is one value.
fn fields(mut rest: &[Token]) -> impl Iterator<Item = &[Token]> {
    std::iter::from_fn(move || {
        let mut depth = 0;
        let input = rest;
        for (i, token) in input.iter().enumerate() {
            let last = match token.kind {
                Tok::Punct(Punct::LParen | Punct::LBracket | Punct::LBrace) => {
                    depth += 1;
                    continue;
                }
                Tok::Punct(Punct::RParen | Punct::RBracket | Punct::RBrace) if depth > 0 => {
                    depth -= 1;
                    continue;
                }
                Tok::Punct(Punct::RParen | Punct::RBracket | Punct::RBrace) => true,
                Tok::Punct(Punct::Comma) if depth == 0 => false,
                _ => continue,
            };
            let (field, tail) = input.split_at(i);
            rest = if last { &[] } else { &tail[1..] };
            return (!last || !field.is_empty()).then_some(field);
        }
        None
    })
}

/// A static property access, returning its name and the number of tokens used.
fn property(t: &[Token]) -> Option<(&str, usize)> {
    if punct(t, 0, Punct::Dot) {
        Some((word(t.get(1)?)?, 2))
    } else if punct(t, 0, Punct::LBracket) && punct(t, 2, Punct::RBracket) {
        Some((literal(&t[1])?, 3))
    } else {
        None
    }
}

/// Number of tokens occupied by the exports receiver.
fn receiver(t: &[Token]) -> Option<usize> {
    match word(t.first()?)? {
        "exports" => Some(1),
        "module" => {
            let (key, n) = property(&t[1..])?;
            (key == "exports").then_some(1 + n)
        }
        _ => None,
    }
}

fn require(t: &[Token]) -> Option<&str> {
    if word(t.first()?)? != "require" || !punct(t, 1, Punct::LParen) || !punct(t, 3, Punct::RParen) {
        return None;
    }
    // A selected property or a factory result is not a wholesale re-export.
    if let Some(after) = t.get(4) {
        let end = matches!(
            after.kind,
            Tok::Eof | Tok::Punct(Punct::Semi | Punct::Comma | Punct::RParen | Punct::RBrace)
        );
        let continuation = matches!(
            after.kind,
            Tok::Punct(Punct::Dot | Punct::OptChain | Punct::LBracket | Punct::LParen)
        );
        if !end && (!after.nl_before() || continuation) {
            return None;
        }
    }
    literal(&t[2])
}

fn key(t: &[Token]) -> Option<&str> {
    if punct(t, 0, Punct::LBracket) {
        return property(t).map(|(name, _)| name);
    }
    let first = t.first()?;
    let name = word(first).or_else(|| literal(first))?;
    if t.len() == 1 || punct(t, 1, Punct::LParen) {
        return Some(name);
    }
    // In a literal this spelling sets the prototype instead of an own key.
    (name != "__proto__" && punct(t, 1, Punct::Colon)).then_some(name)
}

#[derive(Default)]
struct Scanner<'a> {
    result: CjsExports,
    names: HashSet<&'a str>,
    specs: HashSet<&'a str>,
}

impl<'a> Scanner<'a> {
    fn add(&mut self, name: &'a str) {
        if !matches!(name, "default" | "__esModule") && self.names.insert(name) {
            self.result.names.push(name.to_owned());
        }
    }

    fn forward(&mut self, t: &'a [Token]) {
        if let Some(spec) = require(t) {
            if self.specs.insert(spec) {
                self.result.reexports.push(spec.to_owned());
            }
        }
    }

    fn object(&mut self, t: &'a [Token]) {
        if !punct(t, 0, Punct::LBrace) {
            return;
        }
        for field in fields(&t[1..]) {
            if punct(field, 0, Punct::Ellipsis) {
                self.forward(&field[1..]);
                continue;
            }
            // Accessors, methods and generators, including the ordinary keys
            // named get, set and async (which take precedence over modifiers).
            let mut k = key(field);
            if k.is_none() {
                let modifier = matches!(field.first().and_then(word), Some("get" | "set" | "async"));
                let start = usize::from(modifier);
                let generator = punct(field, start, Punct::Star);
                if modifier || generator {
                    k = key(&field[start + usize::from(generator)..]);
                }
            }
            if let Some(name) = k {
                self.add(name);
            }
        }
    }

    fn assignment(&mut self, t: &'a [Token]) {
        let Some(end) = receiver(t) else { return };
        let rest = &t[end..];
        if let Some((name, n)) = property(rest) {
            if punct(rest, n, Punct::Assign) {
                self.add(name);
            }
        } else if end > 1 && punct(rest, 0, Punct::Assign) {
            // module.exports = {...}, including the dead-code hints that
            // bundlers emit expressly for ESM consumers.
            let mut rhs = &rest[1..];
            if rhs.first().and_then(word) == Some("exports") && punct(rhs, 1, Punct::Assign) {
                rhs = &rhs[2..];
            }
            while punct(rhs, 0, Punct::LParen) {
                rhs = &rhs[1..];
            }
            if rhs.first().and_then(word) == Some("Object")
                && punct(rhs, 1, Punct::Dot)
                && rhs.get(2).and_then(word) == Some("assign")
                && punct(rhs, 3, Punct::LParen)
            {
                // The result includes the target's own keys as well.
                for arg in fields(&rhs[4..]) {
                    self.source(arg);
                }
            } else {
                self.source(rhs);
            }
        }
    }

    fn source(&mut self, t: &'a [Token]) {
        self.object(t);
        self.forward(t);
    }

    fn call(&mut self, name: &str, args: &'a [Token]) {
        let mut args = fields(args);
        let Some(first) = args.next() else { return };
        if matches!(name, "__export" | "__exportStar") {
            self.forward(first);
            if name == "__export" {
                if let Some(table) = args.next() {
                    self.object(table);
                }
            }
            return;
        }
        if receiver(first) != Some(first.len()) {
            return;
        }
        match name {
            "defineProperty" => {
                if let Some([token]) = args.next() {
                    if let Some(key) = literal(token) {
                        self.add(key);
                    }
                }
            }
            "defineProperties" => {
                if let Some(table) = args.next() {
                    self.object(table);
                }
            }
            "assign" => {
                for arg in args {
                    self.source(arg);
                }
            }
            _ => {}
        }
    }

    fn scan(mut self, tokens: &'a [Token]) -> CjsExports {
        for (i, token) in tokens.iter().enumerate() {
            let Some(name) = word(token) else { continue };
            let member = i != 0
                && (punct(tokens, i - 1, Punct::Dot) || punct(tokens, i - 1, Punct::OptChain));
            match name {
                "module" | "exports" if !member => self.assignment(&tokens[i..]),
                "__export" | "__exportStar" | "defineProperty" | "defineProperties" | "assign"
                    if punct(tokens, i + 1, Punct::LParen) =>
                {
                    if matches!(name, "assign" | "defineProperty" | "defineProperties") {
                        // Allow the common bare defineProperty alias, too.
                        if member {
                            if i < 2 || !matches!(word(&tokens[i - 2]), Some("Object" | "Reflect")) {
                                continue;
                            }
                        } else if name == "assign" {
                            continue;
                        }
                    }
                    self.call(name, &tokens[i + 2..]);
                }
                _ => {}
            }
        }
        self.result
    }
}

/// Extract direct assignments, property definitions, object exports and
/// transpiler hints. A malformed source will surface when the loader parses
/// the actual module. Discovery itself never evaluates JavaScript.
pub fn scan_cjs_exports(source: &str) -> CjsExports {
    if !source.contains("exports") && !source.contains("__export") && !source.contains("\\u") {
        return CjsExports::default();
    }
    let Ok(tokens) = crate::lexer::tokenize(source.trim_start_matches('\u{feff}')) else {
        return CjsExports::default();
    };
    Scanner::default().scan(&tokens)
}

/// Discover a file's named exports, following relative re-exports up to four
/// edges as the hosted loader does. Each host supplies its own resolution and
/// read policy. Breadth-first traversal sees the shortest path to each file.
pub fn cjs_export_names(
    source: &str,
    file: &Path,
    mut load: impl FnMut(&Path, &str) -> Option<(PathBuf, String)>,
) -> Vec<String> {
    let mut names = Vec::new();
    let mut seen = HashSet::new();
    let mut visited = HashSet::from([file.to_owned()]);
    let mut queue = VecDeque::from([(file.to_owned(), scan_cjs_exports(source), 0)]);
    while let Some((path, exports, depth)) = queue.pop_front() {
        for name in exports.names {
            if seen.insert(name.clone()) {
                names.push(name);
            }
        }
        if depth == 4 {
            continue;
        }
        for spec in exports.reexports {
            if !matches!(spec.as_str(), "." | "..") && !spec.starts_with("./") && !spec.starts_with("../") {
                continue;
            }
            if let Some((target, text)) = load(&path, &spec) {
                if visited.insert(target.clone()) {
                    queue.push_back((target, scan_cjs_exports(&text), depth + 1));
                }
            }
        }
    }
    names
}

/// Synthesize an ES module for the named exports and the entire CommonJS
/// value as default. A bundled facade uses its own import.meta.url. A hosted
/// facade uses the loader's absolute path. Neither is interpolated as code.
pub fn cjs_facade(names: &[String], file: Option<&str>) -> String {
    let target = file.map(string_literal).unwrap_or_else(|| "import.meta.url".into());
    let mut out = format!("const __m = globalThis.require({target});\nexport default __m;\n");
    for (i, name) in names.iter().enumerate() {
        // String module export names also work for keywords and names that
        // cannot be local binding identifiers. Locals are never user input.
        let key = string_literal(name);
        writeln!(out, "const __e{i} = __m == null ? undefined : __m[{key}];\nexport {{ __e{i} as {key} }};").unwrap();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assignments_and_definitions_are_tokens_not_text_matches() {
        let scan = scan_cjs_exports(r#"
            // exports.comment = 1
            const text = "module.exports.fake = 2", re = /exports.regex =/;
            other.exports.field = 1;
            myexports.fake = 2;
            module.exports.test == 3;
            exports.real = exports.real = 4;
            module /* comment */ . exports ["\x6eame"] = 5;
            Object.defineProperty( module.exports , "class", { get() { return 6; } });
            Object.defineProperties(exports, { a: { value: "exports.s = " }, b: {} });
            Object.defineProperty(other.exports, 'no', {});
            exports.default = 7; exports.__esModule = true;
            exports[computed] = 8;
        "#);
        assert_eq!(scan.names, ["real", "name", "class", "a", "b"]);
        assert!(scan.reexports.is_empty());
    }

    #[test]
    fn object_exports_only_publish_static_top_level_names() {
        let scan = scan_cjs_exports(r#"
            module.exports = {
                shorthand, "user-id": { nested: true }, ['escaped\u002dkey']: 3,
                get count() { return 4 }, set count(n) {}, async run() {}, *items() {},
                get: 5, [a + b]: 6, ...dynamic, __proto__: null, ...require("./base")
            };
            Object.assign(module.exports, { x: fn(1, 2), y: [3, 4] }, require('./other'));
            module.exports = (Object.assign({ first: 1 }, require('./next'), { last: 2 }));
            0 && (module.exports = { hint });
            __export(package_exports, { alias: () => value });
        "#);
        assert_eq!(scan.names, [
            "shorthand", "user-id", "escaped-key", "count", "run", "items", "get",
            "x", "y", "first", "last", "hint", "alias",
        ]);
        assert_eq!(scan.reexports, ["./base", "./other", "./next"]);
    }

    #[test]
    fn relative_reexports_are_deduplicated_and_bounded() {
        let source = r#"
            exports.direct = 1;
            module.exports = require("./a");
            __exportStar(require("pkg"), exports);
            tslib.__exportStar(require('./b'), exports);
            module.exports = require('./ignored').property;
            const x = require('./unused');
        "#;
        let mut reads = Vec::new();
        let names = cjs_export_names(source, Path::new("root"), |_, spec| {
            reads.push(spec.to_owned());
            let body = match spec {
                "./a" => "exports.a = 2; __export(require('./root'));",
                "./root" => source,
                "./b" => "exports.a = exports.b = 3; module.exports = require('./c');",
                "./c" => "module.exports = require('./d');",
                "./d" => "module.exports = require('./e');",
                "./e" => "exports.e = 5; module.exports = require('./f');",
                _ => panic!("unexpected lookup {spec}"),
            };
            Some((PathBuf::from(&spec[2..]), body.to_owned()))
        });
        assert_eq!(names, ["direct", "a", "b", "e"]);
        assert_eq!(reads, ["./a", "./b", "./root", "./c", "./d", "./e"]);
    }

    #[test]
    fn facade_uses_literal_export_names_and_never_interpolates_source() {
        let names = vec!["__m".into(), "class".into(), "bad\"}; throw 1; //".into(), "x\u{2028}y".into()];
        for path in [None, Some("c:\\a\"b\u{2029}.cjs")] {
            let text = cjs_facade(&names, path);
            assert!(crate::module_requests(&text).unwrap().is_empty());
            assert!(!text.contains(['\u{2028}', '\u{2029}']));
        }
    }
}
