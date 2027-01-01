//! Static word and operator spellings used by the lexer and snapshot reader.

// Keep spellings available to the snapshot reader without the compiler. Both
// the enum and the literal tests come from the same list. Inlining a test for
// a constant spelling lets the compiler compare just the token discriminant.
macro_rules! spellings {
    ($token:ident, $words:ident, $($kind:ident => $text:literal),+ $(,)?) => {
        pub(crate) const $words: &[&str] = &[$($text),+];

        #[cfg(feature = "compiler")]
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        #[repr(u8)]
        pub enum $token { $($kind),+ }

        #[cfg(feature = "compiler")]
        impl $token {
            pub const fn as_str(self) -> &'static str {
                $words[self as usize]
            }

            #[inline(always)]
            pub(crate) fn is(self, text: &str) -> bool {
                match text {
                    $($text => self == Self::$kind,)+
                    _ => false,
                }
            }
        }
    };
}

// The *always-reserved* words. The lexer hands these back as `Keyword` tokens so `var`/`function`/
// etc. can never be plain identifiers and reserved-word misuse surfaces as a SyntaxError.
//
// Contextual keywords (`let`, `const` is reserved but `of`/`async`/`get`/`set`/`static`/`yield`/
// `await`/`as`/`from`) are deliberately NOT here — they are valid identifiers in many positions,
// so they stay `Ident` and the parser recognises them by text where the grammar calls for them.
macro_rules! reserved_words {
    ($($kind:ident => $word:literal),+ $(,)?) => {
        spellings!(Keyword, KEYWORDS, $($kind => $word),+);

        #[cfg(feature = "compiler")]
        impl Keyword {
            #[inline]
            pub(crate) fn from_word(s: &str) -> Option<Self> {
                lumen_common::keyword!(s, $($word => Self::$kind),+)
            }
        }
    };
}

reserved_words! {
    Break => "break", Case => "case", Catch => "catch", Class => "class",
    Const => "const", Continue => "continue", Debugger => "debugger", Default => "default",
    Delete => "delete", Do => "do", Else => "else", Enum => "enum",
    Export => "export", Extends => "extends", False => "false", Finally => "finally",
    For => "for", Function => "function", If => "if", Import => "import",
    In => "in", Instanceof => "instanceof", New => "new", Null => "null",
    Return => "return", Super => "super", Switch => "switch", This => "this",
    Throw => "throw", True => "true", Try => "try", Typeof => "typeof",
    Var => "var", Void => "void", While => "while", With => "with",
}

// Longer operators precede their prefixes.
macro_rules! punctuators {
    ($($kind:ident => $text:literal),+ $(,)?) => {
        spellings!(Punct, PUNCTUATORS, $($kind => $text),+);

        #[cfg(feature = "compiler")]
        impl Punct {
            #[inline]
            pub const fn len(self) -> usize {
                match self { $(Self::$kind => $text.len()),+ }
            }

            const KINDS: &[Punct] = &[$(Punct::$kind),+];
            const TABLE: lumen_common::scan::AsciiTokens<{ PUNCTUATORS.len() }> =
                lumen_common::scan::AsciiTokens::new(PUNCTUATORS);

            pub(crate) const fn single(byte: u8) -> Option<Self> {
                match Self::TABLE.single(byte) {
                    Some(i) => Some(Self::KINDS[i]),
                    None => None,
                }
            }

            #[inline(always)]
            pub(crate) fn scan(bytes: &[u8]) -> Option<Self> {
                let kind = Self::KINDS[Self::TABLE.find(bytes)?];
                // A conditional like `a?.5:b` has a numeric literal after the question mark.
                if kind == Self::OptChain && bytes.get(2).is_some_and(u8::is_ascii_digit) {
                    return Some(Self::Question);
                }
                Some(kind)
            }
        }
    };
}

punctuators! {
    UShrAssign => ">>>=", Ellipsis => "...", StrictEq => "===", StrictNe => "!==",
    PowAssign => "**=", ShlAssign => "<<=", ShrAssign => ">>=", UShr => ">>>",
    AndAssign => "&&=", OrAssign => "||=", NullishAssign => "??=", Arrow => "=>",
    EqEq => "==", NotEq => "!=", LtEq => "<=", GtEq => ">=",
    AndAnd => "&&", OrOr => "||", Nullish => "??", OptChain => "?.",
    Inc => "++", Dec => "--", AddAssign => "+=", SubAssign => "-=",
    MulAssign => "*=", DivAssign => "/=", RemAssign => "%=", BitAndAssign => "&=",
    BitOrAssign => "|=", BitXorAssign => "^=", Pow => "**", Shl => "<<",
    Shr => ">>", LBrace => "{", RBrace => "}", LParen => "(",
    RParen => ")", LBracket => "[", RBracket => "]", Dot => ".",
    Semi => ";", Comma => ",", Lt => "<", Gt => ">",
    Plus => "+", Minus => "-", Star => "*", Slash => "/",
    Percent => "%", Amp => "&", Pipe => "|", Caret => "^",
    Bang => "!", Tilde => "~", Question => "?", Colon => ":",
    Assign => "=", At => "@",
}

/// Byte dispatch common to the JavaScript and TypeScript lexers.
#[cfg(feature = "compiler")]
pub(crate) mod dispatch {
    use super::Punct;

    pub(crate) const CLASS_OTHER: u8 = 0;
    pub(crate) const CLASS_IDENT: u8 = 1;
    pub(crate) const CLASS_SPACE: u8 = 2;
    pub(crate) const CLASS_NEWLINE: u8 = 3;
    /// A punctuator that can never start a comment, regex, number, string, template or JSX element.
    pub(crate) const CLASS_PUNCT: u8 = 4;
    pub(crate) const CLASS_QUOTE: u8 = 5;
    pub(crate) const CLASS_DIGIT: u8 = 6;
    pub(crate) const CLASS_DOT: u8 = 7;
    /// `-` and `<`, which can start an HTML-like comment (or `<` a JSX element).
    pub(crate) const CLASS_ANGLE: u8 = 8;

    /// Punctuators that need no lookahead.
    pub(crate) const SIMPLE: [Option<Punct>; 128] = {
        let mut t = [None; 128];
        let mut i = 0;
        while i < 128 {
            t[i] = Punct::single(i as u8);
            i += 1;
        }
        t
    };

    /// The initial byte class. Non-ASCII lead bytes and grammar-sensitive
    /// cases go through the language's full decoder.
    pub(crate) const ASCII_CLASS: [u8; 256] = {
        let mut t = [CLASS_OTHER; 256];
        let mut i = 0;
        while i < 128 {
            let b = i as u8;
            t[i] = match b {
                b'a'..=b'z' | b'A'..=b'Z' | b'_' | b'$' | b'#' => CLASS_IDENT,
                b'"' | b'\'' => CLASS_QUOTE,
                b'0'..=b'9' => CLASS_DIGIT,
                b'.' => CLASS_DOT,
                b'-' | b'<' => CLASS_ANGLE,
                b' ' | b'\t' => CLASS_SPACE,
                b'\n' => CLASS_NEWLINE,
                b'{' | b'}' | b'(' | b')' | b'[' | b']' | b';' | b',' | b':' | b'~' | b'?' | b'='
                | b'!' | b'*' | b'%' | b'^' | b'&' | b'|' | b'+' | b'>' | b'@' => CLASS_PUNCT,
                _ => CLASS_OTHER,
            };
            i += 1;
        }
        t
    };
}
