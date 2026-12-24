//! Large literals of constants. One stays the text that it is until something evaluates it: tokens,
//! a tree and code for each of its values would cost far more than reading it then.

use super::*;
use lumen_common::json;

/// How many constants a literal has to hold.
const MANY: usize = 32;

/// How long a literal is at least that another thread starts to read right away.
const LONG: usize = 1 << 15;

/// How often on average a byte is read for nothing before no more literals are tried.
const TRIES: usize = 8;

/// Where to look for such literals.
pub(super) struct Tries {
    /// There is none before this byte.
    from: usize,
    /// Bytes that may still be read for nothing.
    left: usize,
}

impl Tries {
    pub(super) fn new(len: usize) -> Tries {
        Tries { from: 0, left: len.saturating_mul(TRIES) }
    }

    pub(super) fn next_piece(&mut self) {
        self.from = 0;
    }
}

impl Lexer<'_> {
    /// Read the literal that starts at the cursor as one token, if it is large and of constants only.
    #[inline]
    pub(super) fn data(&mut self) -> bool {
        let object = match self.bytes[self.pos] {
            b'[' => false,
            b'{' => true,
            _ => return false,
        };
        self.pos >= self.tries.from && self.docs.is_none() && self.data_at(object)
    }

    fn data_at(&mut self, object: bool) -> bool {
        if !self.regex_allowed() || object && !self.br.literal_follows(self.prev(0)) {
            return false;
        }
        let rest = &self.src[self.pos..];
        let mut reader = json::Parser::new(rest, json::Options::LITERAL);
        let mut count = Count { constants: 0, depth: 0 };
        let read = reader.value(&mut count);
        let len = reader.pos.min(rest.len());
        if read.is_err() {
            // A literal inside of it may do.
            self.tries.left = self.tries.left.saturating_sub(len);
            if self.tries.left == 0 {
                self.tries.from = usize::MAX;
            }
            return false;
        }
        if count.constants < MANY {
            self.tries.from = self.pos + len;
            return false;
        }
        let text = &rest[..len];
        let lines = text.bytes().filter(|&b| b == b'\n').count() as u32;
        self.pos += len;
        self.push(Tok::Data(Packed::new(std::sync::Arc::new(spelled(text)))));
        self.line += lines;
        true
    }
}

fn spelled(text: &str) -> json::Spelled {
    use lumen_os::parallel::Ahead;
    type Read = Ahead<std::sync::Arc<String>, Option<json::Tape>>;
    if text.len() < LONG || !Read::helps() {
        return json::Spelled::new(text);
    }
    json::Spelled::ahead(text, |text| {
        let read = Read::new(|text| json::Tape::read(&text, json::Options::LITERAL).ok());
        let at = read.add(text);
        move || read.take(at).flatten()
    })
}

/// Counts the constants of a literal, and fails at what evaluation would have to treat specially.
struct Count {
    constants: usize,
    depth: usize,
}

/// How deep such literals are nested at most.
const DEPTH: usize = 200;

impl<'a> json::Sink<'a> for Count {
    type Value = ();
    type Key = ();
    type Object = ();
    type Array = ();
    type Error = ();

    fn error(&mut self, _: json::Error) {}
    fn enter(&mut self, _array: bool) -> Result<(), ()> {
        self.depth += 1;
        if self.depth > DEPTH { Err(()) } else { Ok(()) }
    }
    fn leave(&mut self) {
        self.depth -= 1;
    }
    fn null(&mut self) -> Result<(), ()> {
        self.constants += 1;
        Ok(())
    }
    fn bool(&mut self, _: bool) -> Result<(), ()> {
        self.null()
    }
    fn number(&mut self, _: json::Number<'a>) -> Result<(), ()> {
        self.null()
    }
    fn string(&mut self, s: json::Str<'a>) -> Result<(), ()> {
        if s.lone_surrogate { Err(()) } else { self.null() }
    }
    fn constant(&mut self, _: json::Constant) -> Result<(), ()> {
        Err(())
    }
    fn object(&mut self) -> Result<(), ()> {
        Ok(())
    }
    fn key(&mut self, s: json::Str<'a>) -> Result<(), ()> {
        if s.lone_surrogate || s.text == "__proto__" || s.text.starts_with(['\0', '#']) { Err(()) } else { Ok(()) }
    }
    fn member(&mut self, _: &mut (), _: (), _: ()) -> Result<(), ()> {
        Ok(())
    }
    fn end_object(&mut self, _: ()) -> Result<(), ()> {
        Ok(())
    }
    fn array(&mut self) -> Result<(), ()> {
        Ok(())
    }
    fn element(&mut self, _: &mut (), _: ()) -> Result<(), ()> {
        Ok(())
    }
    fn end_array(&mut self, _: ()) -> Result<(), ()> {
        Ok(())
    }
}
