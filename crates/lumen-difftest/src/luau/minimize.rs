//! Making a failing whole program small: lines and blocks first, then tokens, then the unused
//! helpers of the prelude. Every step is kept only if the program still fails the same way.

use std::time::{Duration, Instant};

use super::check::Failure;
use super::child::{check_in_child, Setup, HANG_AFTER};
use super::gen;
use super::tokens::{tokens, TokenKind};
use crate::common::minimize_lines;

const MINIMIZE_FOR: Duration = Duration::from_secs(20);
/// What a candidate may take when the failure is not a hang.
const CANDIDATE_HANG: Duration = Duration::from_secs(3);
pub const MOST_THREADS: usize = 4;
const MARKERS: [&str; 2] = ["--[[<]]", "--[[>]]"];

/// The tokens of `src`, each with the space and comments behind it.
fn units(src: &str) -> Vec<String> {
    let mut units: Vec<String> = Vec::new();
    for (kind, text) in tokens(src) {
        match (kind, units.last_mut()) {
            (TokenKind::Space | TokenKind::Comment, Some(last)) => last.push_str(text),
            _ => units.push(text.to_string()),
        }
    }
    units
}

struct Search<'a> {
    setup: &'a Setup,
    failure: &'a Failure,
    deadline: Instant,
    threads: usize,
}

impl Search<'_> {
    fn over(&self) -> bool {
        Instant::now() >= self.deadline
    }

    fn still(&self, src: &str) -> bool {
        let hang_after = match self.failure.kind == "HANG" {
            true => HANG_AFTER,
            false => CANDIDATE_HANG,
        };
        let mut setup = self.setup.clone();
        if let Some(r) = &mut setup.reference {
            r.timeout = r.timeout.min(hang_after);
        }
        !self.over() && check_in_child(&setup, src, hang_after).iter().any(|f| self.failure.reproduced_by(f))
    }

    /// The index of the first of `candidates` that fails as before, tried side by side.
    fn first_that_fails(&self, candidates: &[String]) -> Option<usize> {
        std::thread::scope(|scope| {
            let runs: Vec<_> = candidates.iter().map(|c| scope.spawn(move || self.still(c))).collect();
            let results: Vec<bool> = runs.into_iter().map(|r| r.join().unwrap_or(false)).collect();
            results.iter().position(|&ok| ok)
        })
    }

    fn lines(&self, src: &str) -> String {
        let mut still = |lines: &[String]| self.still(&(lines.join("\n") + "\n"));
        let head = gen::head_lines(self.setup.flavor);
        let mut lines: Vec<String> = src.lines().map(String::from).collect();
        loop {
            let before = lines.len();
            let mut i = head;
            while i < lines.len() && !self.over() {
                if let Some(end) = block_end(&lines, i) {
                    let mut candidate = lines.clone();
                    candidate.drain(i..=end);
                    if still(&candidate) {
                        lines = candidate;
                        continue;
                    }
                }
                i += 1;
            }
            lines = minimize_lines(lines, head, 0, &mut still);
            if lines.len() == before || self.over() {
                break;
            }
        }
        lines.join("\n") + "\n"
    }

    /// Remove runs of tokens of halving size behind the prelude.
    fn tokens(&self, src: &str) -> String {
        let head = gen::head_lines(self.setup.flavor);
        let split = src.match_indices('\n').nth(head.saturating_sub(1)).map_or(src.len(), |(at, _)| at + 1);
        let (prelude, body) = src.split_at(split);
        let mut units = units(body);
        let mut chunk = (units.len() / 2).max(1);
        while !self.over() {
            let mut removed = false;
            let mut i = 0;
            while i < units.len() && !self.over() {
                let starts: Vec<usize> = (0..self.threads).map(|t| i + t * chunk).filter(|&s| s < units.len()).collect();
                let candidates: Vec<String> = starts
                    .iter()
                    .map(|&s| {
                        let end = (s + chunk).min(units.len());
                        format!("{prelude}{}{}", units[..s].concat(), units[end..].concat())
                    })
                    .collect();
                match self.first_that_fails(&candidates) {
                    Some(n) => {
                        i = starts[n];
                        units.drain(i..(i + chunk).min(units.len()));
                        removed = true;
                    }
                    None => i += starts.len() * chunk,
                }
            }
            match chunk {
                1 if removed => {}
                1 => break,
                _ => chunk /= 2,
            }
        }
        format!("{prelude}{}", units.concat())
    }

    /// Drop the helpers of the prelude that nothing names.
    fn prelude(&self, src: &str) -> String {
        let mut lines: Vec<String> = src.lines().map(String::from).collect();
        let mut i = 1;
        while i < lines.len().min(gen::head_lines(self.setup.flavor)) && !self.over() {
            let line = &lines[i];
            let name = line
                .strip_prefix("local function ")
                .or_else(|| line.strip_prefix("local "))
                .or_else(|| line.strip_prefix("function "))
                .map(|r| r.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect::<String>());
            let Some(name) = name.filter(|n| !n.is_empty()) else {
                i += 1;
                continue;
            };
            let one_line = line.trim_end().ends_with("end") || !line.contains("function");
            let end = match one_line {
                true => i,
                false => block_end(&lines, i).unwrap_or(i),
            };
            let used = lines.iter().enumerate().any(|(n, l)| {
                (n < i || n > end) && tokens(l).iter().any(|&(k, t)| k == TokenKind::Name && t == name)
            });
            let mut candidate = lines.clone();
            candidate.drain(i..=end);
            if !used && self.still(&(candidate.join("\n") + "\n")) {
                lines = candidate;
            } else {
                i = end + 1;
            }
        }
        lines.join("\n") + "\n"
    }
}

/// The last line of the block that the line `from` opens: the `end` or `until` at its indentation.
fn block_end(lines: &[String], from: usize) -> Option<usize> {
    let indent = |l: &str| l.len() - l.trim_start().len();
    let level = indent(&lines[from]);
    let at = from
        + 1
        + lines[from + 1..]
            .iter()
            .position(|l| indent(l) <= level && !l.trim_start().starts_with("else"))?;
    let last = lines[at].trim_start();
    (indent(&lines[at]) == level && (last.starts_with("end") || last.starts_with("until"))).then_some(at)
}

/// A smaller program with the same failure, trying `threads` candidates at a time and nothing new
/// after `until`.
pub fn minimize(setup: &Setup, src: &str, failure: &Failure, threads: usize, until: Instant) -> String {
    let search = Search {
        setup,
        failure,
        deadline: until.min(Instant::now() + MINIMIZE_FOR),
        threads: threads.clamp(1, MOST_THREADS),
    };
    let mut small = src.to_string();
    if !failure.kind.ends_with("opaque") {
        let unmarked = MARKERS.iter().fold(small.clone(), |s, m| s.replace(m, ""));
        if unmarked != small && search.still(&unmarked) {
            small = unmarked;
        }
    }
    small = search.lines(&small);
    small = search.tokens(&small);
    search.prelude(&small)
}
