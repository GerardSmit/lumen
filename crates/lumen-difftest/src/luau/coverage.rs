//! What the generators never produce: library functions, instructions, metamethods and keywords.

use std::collections::{BTreeMap, BTreeSet};

use lumen_vm::bytecode::{Op, EXT_BASE};

use super::check::{self, Kind};
use super::tokens::{tokens, TokenKind};
use super::reference::{Ran, Reference, Scratch};
use super::{calls, Flavor, Options};

const WALK: &str = r#"local names = {}
for k, v in pairs(_G) do
  if type(k) == "string" then
    if type(v) == "function" then
      names[#names + 1] = k
    elseif type(v) == "table" and k ~= "_G" then
      for k2, v2 in pairs(v) do
        if type(k2) == "string" and type(v2) == "function" then names[#names + 1] = k .. "." .. k2 end
      end
    end
  end
end
table.sort(names)
for _, name in ipairs(names) do print(name) end
"#;

const METAMETHODS: [&str; 26] = [
    "__index", "__newindex", "__call", "__concat", "__unm", "__add", "__sub", "__mul", "__div", "__mod", "__pow",
    "__idiv", "__eq", "__lt", "__le", "__len", "__tostring", "__metatable", "__mode", "__iter", "__gc", "__pairs",
    "__ipairs", "__name", "__type", "__namecall",
];

const KEYWORDS: [&str; 25] = [
    "and", "break", "do", "else", "elseif", "end", "false", "for", "function", "goto", "if", "in", "local", "nil",
    "not", "or", "repeat", "return", "then", "true", "until", "while", "continue", "type", "export",
];

fn library(flavor: Flavor, reference: &Reference) -> Result<Vec<String>, String> {
    let scratch = Scratch::new(flavor).map_err(|e| e.to_string())?;
    match reference.run(&scratch, WALK) {
        Ok(Ran::Done(c)) if c.success => Ok(c.stdout.lines().map(String::from).collect()),
        Ok(other) => Err(format!("{other:?}")),
        Err(e) => Err(e.to_string()),
    }
}

#[derive(Default)]
struct Seen {
    /// Names, also as `a.b`, and `:method`.
    names: BTreeSet<String>,
    opcodes: BTreeSet<String>,
    words: BTreeMap<String, u64>,
}

impl Seen {
    fn source(&mut self, src: &str) {
        let tokens: Vec<_> = tokens(src)
            .into_iter()
            .filter(|(k, _)| !matches!(k, TokenKind::Space | TokenKind::Comment))
            .collect();
        for (i, &(kind, text)) in tokens.iter().enumerate() {
            match kind {
                TokenKind::Name => {
                    self.names.insert(text.to_string());
                    *self.words.entry(text.to_string()).or_default() += 1;
                    let before = i.checked_sub(1).map(|p| tokens[p].1);
                    if before == Some(".") && i >= 2 {
                        self.names.insert(format!("{}.{text}", tokens[i - 2].1));
                    }
                    if before == Some(":") {
                        self.names.insert(format!(":{text}"));
                    }
                }
                TokenKind::Str => {
                    for name in METAMETHODS.into_iter().filter(|m| text.trim_matches(['"', '\'']) == *m) {
                        *self.words.entry(name.to_string()).or_default() += 1;
                    }
                }
                _ => {}
            }
        }
    }

    fn bytecode(&mut self, flavor: Flavor, src: &str) -> bool {
        let mut rt = check::runtime(flavor);
        rt.compile_opts.lua_syntax = flavor == Flavor::Lua52;
        let Ok(main) = rt.compile_proto(src.as_bytes(), "=test") else {
            return false;
        };
        let mut left = vec![main];
        while let Some(proto) = left.pop() {
            for line in proto.disassemble().lines() {
                let Some(word) = line.split_whitespace().nth(1) else { continue };
                let name = word
                    .strip_prefix("EXT")
                    .and_then(|n| n.parse().ok())
                    .and_then(lumen_luau::extops::name)
                    .unwrap_or(word);
                self.opcodes.insert(name.to_string());
            }
            left.extend(proto.protos.iter().cloned());
        }
        true
    }
}

fn list(title: &str, missing: &[String], of: usize) {
    println!("\n{title}: {} of {of} never occur", missing.len());
    for row in missing.chunks(6) {
        println!("  {}", row.join("  "));
    }
}

pub fn run(o: &Options) {
    let flavor = o.flavor;
    let deadline = o.deadline();
    let mut seen = Seen::default();
    let (mut programs, mut broken) = (0u64, 0u64);
    for at in 0..o.count {
        if deadline.is_some_and(|d| std::time::Instant::now() >= d) {
            break;
        }
        let seed = o.seed.wrapping_add(at);
        let src = o.kind_of(seed).generate(flavor, seed);
        seen.source(&src);
        programs += 1;
        broken += u64::from(!seen.bytecode(flavor, &src));
    }
    println!("{programs} programs generated, {broken} do not compile in Lumen");

    match o.reference.as_ref().map(|r| library(flavor, r)) {
        Some(Ok(functions)) => {
            let covered = match o.kind {
                Some(Kind::Programs | Kind::Syntax) => &[][..],
                _ => calls::covered(flavor),
            };
            let left_out = calls::left_out(flavor);
            let missing: Vec<String> = functions
                .iter()
                .filter(|f| {
                    let method = f.strip_prefix("string.").map(|m| format!(":{m}"));
                    !covered.contains(&f.as_str())
                        && !left_out.contains(&f.as_str())
                        && !seen.names.contains(f.as_str())
                        && !method.is_some_and(|m| seen.names.contains(&m))
                })
                .cloned()
                .collect();
            println!("\nnot in Lumen: {}", left_out.join("  "));
            list("library functions of the reference", &missing, functions.len());
        }
        Some(Err(e)) => println!("\nlibrary functions: the reference cannot list them: {e}"),
        None => println!("\nlibrary functions: no reference to list them"),
    }

    let extensions = (EXT_BASE..=u8::MAX).filter_map(lumen_luau::extops::name);
    let known: Vec<&str> = Op::ALL.iter().map(|op| op.info().name).chain(extensions).collect();
    let missing: Vec<String> = known
        .iter()
        .filter(|name| !seen.opcodes.contains(**name))
        .map(|name| name.to_string())
        .collect();
    list("instructions", &missing, known.len());

    for (title, words) in [("metamethods", &METAMETHODS[..]), ("keywords", &KEYWORDS[..])] {
        println!("\n{title}, by occurrences:");
        let counts: Vec<String> = words
            .iter()
            .map(|w| format!("{w} {}", seen.words.get(*w).copied().unwrap_or(0)))
            .collect();
        for row in counts.chunks(6) {
            println!("  {}", row.join("  "));
        }
    }
}
