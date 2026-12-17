//! Lexical conversions between local paths and file URLs.

/// A URL path with its percent escapes decoded, or `None` for an invalid escape or non-UTF-8 bytes.
pub fn percent_decoded_path(path: &str) -> Option<String> {
    alloc::string::String::from_utf8(crate::codec::percent_decode_strict(path.as_bytes())?).ok()
}

/// The local path a `file:` URL's decoded path names. With `windows`, a drive path (`/C:/a/b`)
/// drops its leading slash and uses backslashes, as Node's `fileURLToPath` does on Windows.
pub fn file_url_local_path(decoded: &str, windows: bool) -> String {
    if !windows {
        return decoded.to_string();
    }
    let bytes = decoded.as_bytes();
    let drive = bytes.len() >= 3 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b':';
    let path = if drive { &decoded[1..] } else { decoded };
    path.replace('/', "\\")
}

/// The `file:` URL naming a local path (`C:\a\b` -> `file:///C:/a/b`, `/a/b` -> `file:///a/b`),
/// without percent-encoding; a Windows verbatim prefix (`\\?\`) is dropped.
pub fn file_url_of_local_path(path: &str) -> String {
    let path = path.strip_prefix(r"\\?\").unwrap_or(path).replace('\\', "/");
    if path.starts_with('/') {
        alloc::format!("file://{path}")
    } else {
        alloc::format!("file:///{path}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_url_local_paths() {
        assert_eq!(file_url_local_path("/C:/a b/w.js", true), "C:\\a b\\w.js");
        assert_eq!(file_url_local_path("/C:/a b/w.js", false), "/C:/a b/w.js");
        assert_eq!(file_url_local_path("/tmp/w.js", false), "/tmp/w.js");
    }

    #[test]
    fn file_urls_for_assembly_locations() {
        assert_eq!(file_url_of_local_path(r"\\?\D:\lib\Game.dll"), "file:///D:/lib/Game.dll");
        assert_eq!(file_url_of_local_path("/tmp/Scene.dll"), "file:///tmp/Scene.dll");
    }
}
