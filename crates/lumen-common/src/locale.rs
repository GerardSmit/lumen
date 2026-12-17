//! Shared, CLDR-derived numeric symbols for explicitly named locales.

/// The (decimal, group) separators for a locale's `latn` number symbols, and the grouping sizes
/// (primary, secondary) — e.g. Indian `en-IN` groups as 3;2.
pub fn number_symbols(lang: &str, region: &str) -> (&'static str, &'static str, (usize, usize)) {
    // (decimal, group, (primary_group, secondary_group))
    match (lang, region) {
        ("en", "IN") | ("hi", _) | ("bn", "IN") | ("ta", "IN") => (".", ",", (3, 2)),
        ("de", _) | ("es", "ES") | ("it", _) | ("nl", _) | ("da", _) | ("id", _) | ("tr", _) => {
            (",", ".", (3, 3))
        }
        // European Portuguese groups with a no-break space; Brazilian uses ".".
        ("pt", "PT") => (",", "\u{00a0}", (3, 3)),
        // Polish groups with a plain no-break space (U+00A0) and applies minimumGroupingDigits=2.
        ("pl", _) => (",", "\u{00a0}", (3, 3)),
        ("fr", _) | ("ru", _) | ("cs", _) | ("hu", _) | ("fi", _) | ("sv", _) => {
            (",", "\u{202f}", (3, 3))
        }
        ("es", _) => (",", ".", (3, 3)),
        ("pt", _) => (",", ".", (3, 3)),
        // English, Japanese, Chinese, Korean, and the default: "." decimal, "," group, 3;3.
        _ => (".", ",", (3, 3)),
    }
}
