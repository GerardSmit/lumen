//! The values of a document as one list, which no engine is needed for: one thread can read a large
//! document while another one does something else, and then only has to make the values.

use super::{Constant, Error, ErrorKind, Number, Options, Parser, Sink, Str};
use crate::fasthash::FastMap;
use alloc::{boxed::Box, string::String, sync::Arc, vec::Vec};
use core::{fmt, ops::Deref};

/// How long texts are at most that are looked for among the ones before.
const SHARED: usize = 64;

/// A value of a [`Tape`]. A list and an object come after what they hold.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Item {
    Null,
    Bool(bool),
    Number(f64),
    /// See [`Tape::text`].
    Text(u32),
    /// Holds so many of the last values.
    List(u32),
    /// Holds the last values, one for each of its [`Tape::keys`].
    Object(u32),
}

/// See the module.
#[derive(Default)]
pub struct Tape {
    items: Vec<Item>,
    keys: Vec<Box<[u32]>>,
    text: String,
    /// Where each text ends.
    ends: Vec<usize>,
}

impl Tape {
    /// The values of `text`, which has no lone surrogates and no constants that JSON lacks.
    pub fn read(text: &str, options: Options) -> Result<Tape, Error> {
        let mut writer = Writer { tape: Tape::default(), texts: FastMap::default(), alike: FastMap::default(), names: Vec::new() };
        Parser::new(text, options).document(&mut writer)?;
        Ok(writer.tape)
    }

    pub fn items(&self) -> &[Item] {
        &self.items
    }

    /// The names of the values of an object, each by the number of its text.
    pub fn keys(&self, at: u32) -> &[u32] {
        &self.keys[at as usize]
    }

    /// How many different lists of keys there are.
    pub fn kinds(&self) -> usize {
        self.keys.len()
    }

    /// How many texts there are. Short ones that are the same are one.
    pub fn texts(&self) -> usize {
        self.ends.len()
    }

    pub fn text(&self, at: u32) -> &str {
        let at = at as usize;
        let start = if at == 0 { 0 } else { self.ends[at - 1] };
        &self.text[start..self.ends[at]]
    }
}

struct Writer<'a> {
    tape: Tape,
    texts: FastMap<alloc::borrow::Cow<'a, str>, u32>,
    alike: FastMap<Box<[u32]>, u32>,
    /// The keys of the objects that are being read, those of the innermost one last.
    names: Vec<u32>,
}

impl<'a> Writer<'a> {
    fn text(&mut self, s: Str<'a>) -> Result<u32, Error> {
        if s.lone_surrogate {
            return Err(Error { kind: ErrorKind::BadUnicodeEscape, pos: s.start });
        }
        let short = s.text.len() <= SHARED;
        if let Some(&at) = self.texts.get(&s.text).filter(|_| short) {
            return Ok(at);
        }
        let at = self.tape.ends.len() as u32;
        self.tape.text.push_str(&s.text);
        self.tape.ends.push(self.tape.text.len());
        if short {
            self.texts.insert(s.text, at);
        }
        Ok(at)
    }

    fn put(&mut self, item: Item) -> Result<(), Error> {
        self.tape.items.push(item);
        Ok(())
    }
}

impl<'a> Sink<'a> for Writer<'a> {
    type Value = ();
    type Key = u32;
    /// Where its keys start.
    type Object = usize;
    /// How many values it holds.
    type Array = u32;
    type Error = Error;

    fn error(&mut self, e: Error) -> Error {
        e
    }
    fn null(&mut self) -> Result<(), Error> {
        self.put(Item::Null)
    }
    fn bool(&mut self, b: bool) -> Result<(), Error> {
        self.put(Item::Bool(b))
    }
    fn number(&mut self, n: Number<'a>) -> Result<(), Error> {
        self.put(Item::Number(n.to_f64()))
    }
    fn string(&mut self, s: Str<'a>) -> Result<(), Error> {
        let at = self.text(s)?;
        self.put(Item::Text(at))
    }
    fn constant(&mut self, _: Constant) -> Result<(), Error> {
        Err(Error { kind: ErrorKind::ExpectingValue, pos: 0 })
    }
    fn object(&mut self) -> Result<usize, Error> {
        Ok(self.names.len())
    }
    fn key(&mut self, s: Str<'a>) -> Result<u32, Error> {
        self.text(s)
    }
    fn member(&mut self, _: &mut usize, key: u32, _: ()) -> Result<(), Error> {
        self.names.push(key);
        Ok(())
    }
    fn end_object(&mut self, from: usize) -> Result<(), Error> {
        let names = &self.names[from..];
        let at = match self.alike.get(names) {
            Some(&at) => at,
            None => {
                let at = self.tape.keys.len() as u32;
                self.tape.keys.push(names.into());
                self.alike.insert(names.into(), at);
                at
            }
        };
        self.names.truncate(from);
        self.put(Item::Object(at))
    }
    fn array(&mut self) -> Result<u32, Error> {
        Ok(0)
    }
    fn element(&mut self, count: &mut u32, _: ()) -> Result<(), Error> {
        *count += 1;
        Ok(())
    }
    fn end_array(&mut self, count: u32) -> Result<(), Error> {
        self.put(Item::List(count))
    }
}

/// The text of a literal of constants (see [`Options::LITERAL`]).
pub struct Spelled {
    text: Arc<String>,
    ahead: Option<Box<dyn Fn() -> Option<Tape> + Send + Sync>>,
}

impl Spelled {
    pub fn new(text: impl Into<String>) -> Spelled {
        Spelled { text: Arc::new(text.into()), ahead: None }
    }

    /// One whose values something reads meanwhile: `ahead` gives them, once.
    pub fn ahead<F: Fn() -> Option<Tape> + Send + Sync + 'static>(text: impl Into<String>, ahead: impl FnOnce(Arc<String>) -> F) -> Spelled {
        let text = Arc::new(text.into());
        Spelled { ahead: Some(Box::new(ahead(text.clone()))), text }
    }

    pub fn values(&self) -> Result<Tape, Error> {
        match self.ahead.as_ref().and_then(|ahead| ahead()) {
            Some(tape) => Ok(tape),
            None => Tape::read(&self.text, Options::LITERAL),
        }
    }
}

impl Deref for Spelled {
    type Target = str;
    fn deref(&self) -> &str {
        &self.text
    }
}

impl From<&str> for Spelled {
    fn from(text: &str) -> Spelled {
        Spelled::new(text)
    }
}

impl PartialEq for Spelled {
    fn eq(&self, other: &Spelled) -> bool {
        self.text == other.text
    }
}

impl fmt::Debug for Spelled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&**self, f)
    }
}

impl fmt::Display for Spelled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self)
    }
}
