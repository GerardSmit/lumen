//! What the JavaScript and the Luau fuzzers share: the random numbers, the delta minimizer and
//! the files of a regression corpus.

use std::path::{Path, PathBuf};

/// xorshift64*: deterministic, dependency-free.
pub struct Rng(u64);
impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed.max(1))
    }
    pub fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545F4914F6CDD1D)
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    pub fn chance(&mut self, pct: u32) -> bool {
        self.next() % 100 < pct as u64
    }
}

/// Statement-line delta debugging: drop line chunks, keeping the first `head` and the last `tail`
/// lines, for as long as `still_fails` accepts what is left.
pub fn minimize_lines(
    mut lines: Vec<String>,
    head: usize,
    tail: usize,
    mut still_fails: impl FnMut(&[String]) -> bool,
) -> Vec<String> {
    let mut chunk = (lines.len() / 2).max(1);
    while chunk >= 1 {
        let mut i = head;
        while i < lines.len().saturating_sub(tail) {
            let mut candidate = lines.clone();
            let end = (i + chunk).min(candidate.len().saturating_sub(tail));
            candidate.drain(i..end);
            if still_fails(&candidate) {
                lines = candidate;
            } else {
                i = end;
            }
        }
        if chunk == 1 {
            break;
        }
        chunk /= 2;
    }
    lines
}

/// The files with the extension `ext` in the corpus directory `dir`, in order. None if there is no such directory.
pub fn corpus_files(dir: &Path, ext: &str) -> Vec<PathBuf> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => panic!("cannot read {}: {e}", dir.display()),
    };
    let mut files: Vec<_> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == ext))
        .collect();
    files.sort();
    files
}
