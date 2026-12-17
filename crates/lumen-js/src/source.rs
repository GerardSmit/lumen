//! JavaScript source generation shared by host loaders, the CLI and the AOT bundler.

use lumen_common::json::{quote, Quote};

#[cfg(feature = "compiler")]
mod commonjs;
#[cfg(feature = "compiler")]
pub use commonjs::{cjs_export_names, cjs_facade, scan_cjs_exports, CjsExports};

/// Quote plain UTF-8 text for use as a JavaScript string literal.
pub fn string_literal(text: &str) -> String {
    quote(text, &Quote::JS_SOURCE)
}

/// Detect module-only syntax in an ambiguous JS or TypeScript source.
/// Skip the extra parse for ordinary scripts. The CommonJS parser decides
/// whether a candidate is a declaration, a dynamic import, or just text.
#[cfg(feature = "compiler")]
pub fn has_module_syntax(src: &str, typescript: bool) -> bool {
    let candidate = ["import", "export", "await"].iter().any(|keyword| {
        src.match_indices(*keyword).any(|(start, _)| {
            let end = start + keyword.len();
            let continues = |b: &u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$');
            !src.as_bytes()[..start].last().is_some_and(continues)
                && !src.as_bytes().get(end).is_some_and(continues)
        })
    });
    candidate && crate::parser::parse_cjs_function(src, &crate::typescript::CJS_PARAMS, typescript).is_err()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "compiler")]
    #[test]
    fn ambiguous_module_detection_uses_the_source_language() {
        assert!(has_module_syntax("/* entry */ export const answer = 42;", false));
        assert!(has_module_syntax("const id = import.meta.url;", false));
        assert!(has_module_syntax("export const answer: number = 42;", true));
        assert!(!has_module_syntax("const x: string = 'export';", true));
        assert!(!has_module_syntax("module.exports = () => import('./dep.mjs');", false));
        assert!(!has_module_syntax("/* export let n */ return 'import';", false));
    }

    #[test]
    fn generated_literals_round_trip_controls_and_line_separators() {
        let text = "\0\x01\u{8}\t\n\x0c\r\"\\\u{2028}\u{2029}📦";
        let literal = string_literal(text);
        assert!(literal.contains("\\u2028\\u2029"));
        assert!(!literal.chars().any(|c| c < ' '));
        assert_eq!(lumen_common::json::parse(&literal).unwrap().as_str(), Some(text));
        assert_eq!(string_literal(r#"a"b\c"#), r#""a\"b\\c""#);
    }
}
