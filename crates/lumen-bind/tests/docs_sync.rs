//! Every Rust, JS, Python and Luau code block of `docs/bind.md`, `docs/embedding.md` and
//! `docs/security.md` names the file it comes from in a `<!-- from: path -->` comment on the line before the fence, and each of
//! its lines must appear in that file, in order. This keeps the guides tied to code that compiles.

use std::path::{Path, PathBuf};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn normalized(line: &str) -> &str {
    line.trim()
}

fn check(doc: &str) {
    let root = repo_root();
    let text = std::fs::read_to_string(root.join(doc)).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    let mut checked = 0;
    let mut i = 0;
    while i < lines.len() {
        let Some(path) = lines[i]
            .strip_prefix("<!-- from: ")
            .and_then(|rest| rest.strip_suffix(" -->"))
        else {
            i += 1;
            continue;
        };
        let fence = lines[i + 1];
        assert!(
            ["```rust", "```js", "```python", "```lua"].contains(&fence),
            "{doc}:{}: expected a code fence after the source comment",
            i + 2
        );
        let end = (i + 2..lines.len())
            .find(|&k| lines[k] == "```")
            .unwrap_or_else(|| panic!("{doc}:{}: unterminated code block", i + 2));
        let source = std::fs::read_to_string(root.join(path))
            .unwrap_or_else(|e| panic!("{doc}:{}: cannot read {path}: {e}", i + 1));
        let source_lines: Vec<&str> = source.lines().map(normalized).collect();
        let mut at = 0;
        for (offset, block_line) in lines[i + 2..end].iter().enumerate() {
            let wanted = normalized(block_line);
            if wanted.is_empty() {
                continue;
            }
            match source_lines[at..].iter().position(|l| *l == wanted) {
                Some(found) => at += found + 1,
                None => panic!(
                    "{doc}:{}: `{wanted}` is not in {path} after the previous line of the block",
                    i + 3 + offset
                ),
            }
        }
        checked += 1;
        i = end + 1;
    }
    assert!(checked > 0, "{doc} has no checked code blocks");
}

#[test]
fn bind_guide_matches_its_tests() {
    check("docs/bind.md");
}

#[test]
fn embedding_guide_matches_its_tests() {
    check("docs/embedding.md");
}

#[test]
fn security_guide_matches_its_tests() {
    check("docs/security.md");
}

#[test]
fn every_code_block_names_its_source() {
    for doc in ["docs/bind.md", "docs/embedding.md", "docs/security.md"] {
        let text = std::fs::read_to_string(repo_root().join(doc)).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        for (n, line) in lines.iter().enumerate() {
            if ["```rust", "```js", "```python", "```lua"].contains(line) {
                assert!(
                    n > 0 && lines[n - 1].starts_with("<!-- from: "),
                    "{doc}:{}: code block without a source comment",
                    n + 1
                );
            }
        }
    }
}
