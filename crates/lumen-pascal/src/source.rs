//! Compiler directives: conditional compilation and include files, and the files source
//! positions refer to.

use std::collections::HashSet;

use crate::ast::Pos;
use crate::error::CompileError;

/// Reads a text by name; `None` when there is none.
pub type Loader = Box<dyn FnMut(&str) -> Option<String>>;

const MAX_DEPTH: usize = 32;

struct File {
    /// `unit 'Name'` or `'name.inc'`.
    label: String,
    /// The `uses` item or directive that named it.
    at: Pos,
}

/// The files of one compilation besides the main one; `Pos::file` is an index from 1.
#[derive(Default)]
pub struct Files(Vec<File>);

impl Files {
    pub fn add(&mut self, label: String, at: Pos) -> Result<u16, CompileError> {
        self.0.push(File { label, at });
        u16::try_from(self.0.len()).map_err(|_| CompileError::new(at, "too many source files"))
    }

    fn depth(&self, mut file: u16) -> usize {
        let mut n = 0;
        while let Some(f) = self.get(file) {
            n += 1;
            file = f.at.file;
        }
        n
    }

    fn get(&self, file: u16) -> Option<&File> {
        self.0.get(usize::from(file).checked_sub(1)?)
    }

    /// `e` at the place in the main file that led to it, naming the files in between.
    pub fn locate(&self, mut e: CompileError) -> CompileError {
        while let Some(f) = self.get(e.pos.file) {
            e = CompileError::new(f.at, format!("{} {e}", f.label));
        }
        e
    }
}

/// What directives read and change while one file is split into tokens.
pub struct Preprocessor<'a> {
    pub files: &'a mut Files,
    pub include: Option<&'a mut Loader>,
    /// The defined symbols, upper-case.
    pub defines: HashSet<String>,
}

impl Preprocessor<'_> {
    /// The text and file number of an include file.
    pub fn include(&mut self, name: &str, at: Pos) -> Result<(String, u16), CompileError> {
        let name = name.trim_matches('\'');
        if self.files.depth(at.file) >= MAX_DEPTH {
            return Err(CompileError::new(at, "include files are nested too deeply"));
        }
        match self.include.as_mut().and_then(|f| f(name)) {
            Some(text) => Ok((text, self.files.add(format!("'{name}'"), at)?)),
            None => Err(CompileError::new(at, format!("include file '{name}' not found"))),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Directive {
    Define(String),
    Undef(String),
    /// `IFDEF` (`true`) or `IFNDEF`.
    If(String, bool),
    Else,
    EndIf,
    Include(String),
    /// A condition the engine has no meaning for.
    Unsupported(String),
    /// A compiler switch; it has no effect.
    Other,
}

impl Directive {
    /// `text` is what follows the `$`.
    pub fn parse(text: &str) -> Directive {
        let end = text.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(text.len());
        let word = text[..end].to_ascii_uppercase();
        let arg = text[end..].trim();
        let symbol = || arg.split_whitespace().next().unwrap_or("").to_ascii_uppercase();
        match word.as_str() {
            "DEFINE" => Directive::Define(symbol()),
            "UNDEF" => Directive::Undef(symbol()),
            "IFDEF" => Directive::If(symbol(), true),
            "IFNDEF" => Directive::If(symbol(), false),
            "ELSE" => Directive::Else,
            "ENDIF" | "IFEND" => Directive::EndIf,
            "I" | "INCLUDE" if !arg.is_empty() && !arg.starts_with(['+', '-']) => Directive::Include(arg.to_string()),
            "IF" | "IFOPT" | "ELSEIF" => Directive::Unsupported(word),
            _ => Directive::Other,
        }
    }
}
