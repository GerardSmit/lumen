//! Hexadecimal color codes: `#rgb`, `#rgba`, `#rrggbb` and `#rrggbbaa`, the `#` optional.

/// The red, green, blue and alpha bytes of a color code.
pub fn parse_hex_rgba(text: &str) -> Option<[u8; 4]> {
    let digits = text.strip_prefix('#').unwrap_or(text);
    if !digits.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let value = |i: usize| digits.as_bytes().get(i).and_then(|&c| (c as char).to_digit(16)).map(|d| d as u8);
    let pair = |i: usize| Some(value(2 * i)? * 16 + value(2 * i + 1)?);
    let single = |i: usize| Some(value(i)? * 17);
    match digits.len() {
        3 => Some([single(0)?, single(1)?, single(2)?, 255]),
        4 => Some([single(0)?, single(1)?, single(2)?, single(3)?]),
        6 => Some([pair(0)?, pair(1)?, pair(2)?, 255]),
        8 => Some([pair(0)?, pair(1)?, pair(2)?, pair(3)?]),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::parse_hex_rgba;

    #[test]
    fn code_lengths() {
        assert_eq!(parse_hex_rgba("#f00"), Some([255, 0, 0, 255]));
        assert_eq!(parse_hex_rgba("00ffff"), Some([0, 255, 255, 255]));
        assert_eq!(parse_hex_rgba("11223344"), Some([17, 34, 51, 68]));
        assert_eq!(parse_hex_rgba("12345"), None);
        assert_eq!(parse_hex_rgba("zz"), None);
    }
}
