//! Plain-text helpers shared by the string types.

/// `str.expandtabs`: every tab becomes the spaces up to the next multiple of `tabsize` columns
/// (it is dropped when `tabsize <= 0`); `\n` and `\r` restart the column count, and every other
/// character takes one column. `reserve` sees the result's length (saturated at `usize::MAX`)
/// before anything is allocated and can refuse it.
pub fn expand_tabs<E>(s: &str, tabsize: i64, reserve: impl FnOnce(usize) -> Result<(), E>) -> Result<String, E> {
    let out = expand(s.as_bytes(), tabsize, true, reserve)?;
    // SAFETY: only ASCII tabs are replaced, by ASCII spaces; every other byte is copied in order.
    Ok(unsafe { String::from_utf8_unchecked(out) })
}

/// `bytes.expandtabs`: [`expand_tabs`] where every byte takes one column.
pub fn expand_tabs_bytes<E>(s: &[u8], tabsize: i64, reserve: impl FnOnce(usize) -> Result<(), E>) -> Result<Vec<u8>, E> {
    expand(s, tabsize, false, reserve)
}

/// Measures the result first, so a huge expansion is refused before any of it is written. With
/// `utf8`, continuation bytes do not advance the column (tabs and line breaks are ASCII, so a
/// byte-level pass over UTF-8 is exact).
fn expand<E>(s: &[u8], tabsize: i64, utf8: bool, reserve: impl FnOnce(usize) -> Result<(), E>) -> Result<Vec<u8>, E> {
    let advances = |b: u8| !utf8 || b & 0xC0 != 0x80;
    let pad = |col: i64| (tabsize - col % tabsize) as usize;
    let (mut len, mut col) = (0usize, 0i64);
    for &b in s {
        match b {
            b'\t' if tabsize > 0 => {
                let n = pad(col);
                len = len.saturating_add(n);
                col = col.saturating_add(n as i64);
            }
            b'\t' => {}
            b'\n' | b'\r' => {
                len = len.saturating_add(1);
                col = 0;
            }
            b => {
                len = len.saturating_add(1);
                col += i64::from(advances(b));
            }
        }
    }
    reserve(len)?;
    let mut out = Vec::with_capacity(len);
    col = 0;
    for &b in s {
        match b {
            b'\t' if tabsize > 0 => {
                let n = pad(col);
                out.resize(out.len() + n, b' ');
                col += n as i64;
            }
            b'\t' => {}
            b'\n' | b'\r' => {
                out.push(b);
                col = 0;
            }
            b => {
                out.push(b);
                col += i64::from(advances(b));
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_to_tab_stops() {
        let r: Result<String, ()> = expand_tabs("a\tbc\td\n\tx", 4, |_| Ok(()));
        assert_eq!(r.unwrap(), "a   bc  d\n    x");
        let r: Result<String, ()> = expand_tabs("a\tb", 0, |_| Ok(()));
        assert_eq!(r.unwrap(), "ab");
    }

    #[test]
    fn a_character_is_one_column_and_a_byte_is_one_column() {
        let r: Result<String, ()> = expand_tabs("é\tx", 4, |_| Ok(()));
        assert_eq!(r.unwrap(), "é   x");
        let r: Result<Vec<u8>, ()> = expand_tabs_bytes("é\tx".as_bytes(), 4, |_| Ok(()));
        assert_eq!(r.unwrap(), "é  x".as_bytes());
    }

    #[test]
    fn the_whole_length_is_checked_before_writing() {
        let mut seen = Vec::new();
        let r: Result<String, ()> = expand_tabs("\t\t\t\t", 1 << 30, |n| {
            seen.push(n);
            Err(())
        });
        assert!(r.is_err());
        assert_eq!(seen, [4usize << 30]);
    }
}
