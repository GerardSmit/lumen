//! `TObject`, `TStrings` and `TStringList`. Files go through the runtime's `Options::access`.

use std::cmp::Ordering;

use lumen_bind::{Class, FromArg, IntoRet, Out, Slot, Trace, Ty, Visit};
use lumen_common::delimited_text::{delimited, parse_delimited, split_lines};
use lumen_common::smuggle::cmp_utf16;
use lumen_os::access::Files;
use lumen_os::fs::flags::{O_CREAT, O_TRUNC, O_WRONLY};
use lumen_vm::heap::Gc;

use crate::bind::{Cx, Pas};
use crate::ops::{self, R};
use crate::runtime::Runtime;
use crate::system::kind;
use crate::system::streams::{file_error, fns::Stream};
use crate::value::Value;

const LINE_BREAK: &str = "\r\n";

fn order(a: &str, b: &str, case_sensitive: bool) -> Ordering {
    if case_sensitive {
        cmp_utf16(a, b)
    } else {
        cmp_utf16(&a.to_uppercase(), &b.to_uppercase())
    }
}

fn bad_index(i: i32) -> Value {
    ops::throw(kind::EXCEPTION, &format!("List index out of bounds ({i})"))
}

/// An object of any class, or `nil`: `TObject` in a signature.
#[derive(Clone, Default)]
pub struct Instance(Value);

impl Instance {
    fn is(&self, other: &Instance) -> bool {
        match (self.0.as_obj(), other.0.as_obj()) {
            (Some(a), Some(b)) => Gc::ptr_eq(a, b),
            (a, b) => a.is_none() && b.is_none(),
        }
    }
}

impl lumen_bind::Elem for Instance {}

impl lumen_bind::Typed for Instance {
    const TY: Ty = Ty::Class(<fns::Object as Class>::DESC);
}

impl<'a> FromArg<'a, Pas> for Instance {
    fn from_arg(cx: &'a Cx<'_>, v: &'a Value, at: Slot) -> Result<Self, Value> {
        match v {
            Value::Host(_) | Value::Nil => Ok(Instance(v.clone())),
            _ => Err(cx.type_error(at, "TObject")),
        }
    }
}

impl IntoRet<Pas> for Instance {
    const MAY_RUN: bool = false;
    fn into_ret(self, _: &mut Runtime) -> Result<Value, Value> {
        Ok(self.0)
    }
}

/// A string of a list, with the object that belongs to it.
#[derive(Clone)]
struct Item {
    text: String,
    object: Instance,
}

impl From<String> for Item {
    fn from(text: String) -> Item {
        Item { text, object: Instance::default() }
    }
}

impl AsRef<str> for Item {
    fn as_ref(&self) -> &str {
        &self.text
    }
}

impl Trace for Item {
    fn trace(&self, v: &mut dyn Visit) {
        self.object.0.trace(v);
    }
    fn clear(&mut self) {
        self.object.0.clear();
    }
}

/// What a state keeps of a list of strings: each line with its object.
pub(crate) struct StringsParts {
    pub items: Vec<(String, Value)>,
    pub sorted: bool,
    pub case_sensitive: bool,
    pub delimiter: char,
    pub quote: char,
    pub strict: bool,
}

#[lumen_bind::module(name = "classes")]
pub mod fns {
    use super::*;

    /// The class every class extends (see `Env::extends`).
    #[class(rename(pascal = "TObject"))]
    pub struct Object;

    #[methods]
    impl Object {
        #[constructor]
        pub fn create() -> Self {
            Object
        }

        /// An object lives as long as something refers to it.
        pub fn free(&self) {}
    }

    #[class(rename(pascal = "TStrings"))]
    pub struct Strings {
        items: Vec<Item>,
        sorted: bool,
        case_sensitive: bool,
        delimiter: char,
        quote: char,
        strict: bool,
    }

    impl Strings {
        pub(crate) fn parts(&self) -> StringsParts {
            StringsParts {
                items: self.items.iter().map(|x| (x.text.clone(), x.object.0.clone())).collect(),
                sorted: self.sorted,
                case_sensitive: self.case_sensitive,
                delimiter: self.delimiter,
                quote: self.quote,
                strict: self.strict,
            }
        }

        /// The lines in the order they are given, also in a sorted list.
        pub(crate) fn from_parts(p: StringsParts) -> Strings {
            let items = p.items.into_iter().map(|(text, object)| Item { text, object: Instance(object) }).collect();
            let StringsParts { sorted, case_sensitive, delimiter, quote, strict, .. } = p;
            Strings { items, sorted, case_sensitive, delimiter, quote, strict }
        }

        fn new() -> Strings {
            Strings { items: Vec::new(), sorted: false, case_sensitive: false, delimiter: ',', quote: '"', strict: false }
        }

        fn slot(&self, i: i32) -> R<usize> {
            usize::try_from(i).ok().filter(|i| *i < self.items.len()).ok_or_else(|| bad_index(i))
        }

        fn sort_items(&mut self) {
            let cs = self.case_sensitive;
            self.items.sort_by(|a, b| order(&a.text, &b.text, cs));
        }

        fn add_item(&mut self, item: impl Into<Item>) -> usize {
            let item = item.into();
            let at = if self.sorted {
                let cs = self.case_sensitive;
                self.items.partition_point(|x| order(&x.text, &item.text, cs) != Ordering::Greater)
            } else {
                self.items.len()
            };
            self.items.insert(at, item);
            at
        }

        fn insert_item(&mut self, index: i32, item: Item) -> R<()> {
            let at = usize::try_from(index).ok().filter(|i| *i <= self.items.len()).ok_or_else(|| bad_index(index))?;
            self.items.insert(at, item);
            Ok(())
        }

        fn find_name(&self, name: &str) -> Option<usize> {
            self.items.iter().position(|x| {
                x.text.split_once('=').is_some_and(|(key, _)| order(key, name, self.case_sensitive) == Ordering::Equal)
            })
        }

        fn replace_all(&mut self, items: Vec<Item>) {
            self.items = items;
            if self.sorted {
                self.sort_items();
            }
        }

        fn replace_text(&mut self, items: Vec<String>) {
            self.replace_all(items.into_iter().map(Item::from).collect());
        }
    }

    #[methods]
    impl Strings {
        pub fn add(&mut self, s: String) -> i32 {
            self.add_item(s) as i32
        }

        pub fn append(&mut self, s: String) {
            self.add_item(s);
        }

        pub fn add_object(&mut self, s: String, a_object: Instance) -> i32 {
            self.add_item(Item { text: s, object: a_object }) as i32
        }

        pub fn add_strings(&mut self, strings: &Strings) {
            for item in &strings.items {
                self.add_item(item.clone());
            }
        }

        pub fn assign(&mut self, source: &Strings) {
            self.replace_all(source.items.clone());
        }

        pub fn equals(&self, strings: &Strings) -> bool {
            self.items.iter().map(|x| &x.text).eq(strings.items.iter().map(|x| &x.text))
        }

        #[method(rename(pascal = "Move"))]
        pub fn move_item(&mut self, cur_index: i32, new_index: i32) -> R<()> {
            let (from, to) = (self.slot(cur_index)?, self.slot(new_index)?);
            let item = self.items.remove(from);
            self.items.insert(to, item);
            Ok(())
        }

        /// Lists have no display to hold back.
        pub fn begin_update(&self) {}

        pub fn end_update(&self) {}

        /// Whether `s` is in a sorted list; `index` is its place, or where it would go.
        pub fn find(&self, s: &str, index: &mut Out<i32>) -> bool {
            let cs = self.case_sensitive;
            let at = self.items.partition_point(|x| order(&x.text, s, cs) == Ordering::Less);
            index.0 = at as i32;
            self.items.get(at).is_some_and(|x| order(&x.text, s, cs) == Ordering::Equal)
        }

        pub fn insert(&mut self, index: i32, s: String) -> R<()> {
            self.insert_item(index, s.into())
        }

        pub fn insert_object(&mut self, index: i32, s: String, a_object: Instance) -> R<()> {
            self.insert_item(index, Item { text: s, object: a_object })
        }

        pub fn delete(&mut self, index: i32) -> R<()> {
            let i = self.slot(index)?;
            self.items.remove(i);
            Ok(())
        }

        pub fn clear(&mut self) {
            self.items.clear();
        }

        pub fn index_of(&self, s: &str) -> i32 {
            let cs = self.case_sensitive;
            self.items.iter().position(|x| order(&x.text, s, cs) == Ordering::Equal).map_or(-1, |i| i as i32)
        }

        pub fn index_of_object(&self, a_object: Instance) -> i32 {
            self.items.iter().position(|x| x.object.is(&a_object)).map_or(-1, |i| i as i32)
        }

        pub fn index_of_name(&self, name: &str) -> i32 {
            self.find_name(name).map_or(-1, |i| i as i32)
        }

        pub fn sort(&mut self) {
            self.sort_items();
        }

        pub fn exchange(&mut self, a: i32, b: i32) -> R<()> {
            let (a, b) = (self.slot(a)?, self.slot(b)?);
            self.items.swap(a, b);
            Ok(())
        }

        pub fn free(&self) {}

        /// The lines of a file: UTF-8, or Windows-1252 when it is not valid UTF-8.
        pub fn load_from_file(&mut self, files: Files, file_name: String) -> R<()> {
            let bytes = files.read_file(&file_name, 0).map_err(|e| file_error("open", &file_name, e))?;
            self.set_text(crate::cli::decode_source(&bytes));
            Ok(())
        }

        /// The lines from the position of `stream` to its end, as `load_from_file` reads them.
        pub fn load_from_stream(&mut self, stream: &mut Stream) -> R<()> {
            self.set_text(crate::cli::decode_source(&stream.rest()?));
            Ok(())
        }

        pub fn save_to_stream(&self, stream: &mut Stream) -> R<()> {
            stream.put(self.text().as_bytes())
        }

        /// The lines as UTF-8, in a new file or in place of the old one.
        pub fn save_to_file(&self, files: Files, file_name: String) -> R<()> {
            files
                .write_file(&file_name, self.text().as_bytes(), O_WRONLY | O_CREAT | O_TRUNC, 0o666)
                .map_err(|e| file_error("create", &file_name, e))
        }

        #[getter]
        pub fn count(&self) -> i32 {
            self.items.len() as i32
        }

        #[getter]
        pub fn text(&self) -> String {
            self.items.iter().flat_map(|x| [x.text.as_str(), LINE_BREAK]).collect()
        }

        #[method(rename(pascal = "GetText"))]
        pub fn all_text(&self) -> String {
            self.text()
        }

        #[method(rename(pascal = "SetText"))]
        pub fn assign_text(&mut self, text: String) {
            self.set_text(text);
        }

        #[setter(name = "Text")]
        pub fn set_text(&mut self, text: String) {
            self.replace_text(split_lines(&text));
        }

        #[getter]
        pub fn comma_text(&self) -> String {
            delimited(&self.items, ',', '"', false)
        }

        #[setter(name = "CommaText")]
        pub fn set_comma_text(&mut self, text: String) {
            self.replace_text(parse_delimited(&text, ',', '"', false));
        }

        #[getter]
        pub fn delimiter(&self) -> char {
            self.delimiter
        }

        #[setter(name = "Delimiter")]
        pub fn set_delimiter(&mut self, c: char) {
            self.delimiter = c;
        }

        #[getter]
        pub fn quote_char(&self) -> char {
            self.quote
        }

        #[setter(name = "QuoteChar")]
        pub fn set_quote_char(&mut self, c: char) {
            self.quote = c;
        }

        #[getter]
        pub fn strict_delimiter(&self) -> bool {
            self.strict
        }

        #[setter(name = "StrictDelimiter")]
        pub fn set_strict_delimiter(&mut self, on: bool) {
            self.strict = on;
        }

        #[getter]
        pub fn delimited_text(&self) -> String {
            delimited(&self.items, self.delimiter, self.quote, self.strict)
        }

        #[setter(name = "DelimitedText")]
        pub fn set_delimited_text(&mut self, text: String) {
            let items = parse_delimited(&text, self.delimiter, self.quote, self.strict);
            self.replace_text(items);
        }

        #[getter]
        pub fn sorted(&self) -> bool {
            self.sorted
        }

        #[setter(name = "Sorted")]
        pub fn set_sorted(&mut self, on: bool) {
            self.sorted = on;
            if on {
                self.sort_items();
            }
        }

        #[getter]
        pub fn case_sensitive(&self) -> bool {
            self.case_sensitive
        }

        #[setter(name = "CaseSensitive")]
        pub fn set_case_sensitive(&mut self, on: bool) {
            self.case_sensitive = on;
            if self.sorted {
                self.sort_items();
            }
        }

        #[index_getter(default)]
        pub fn strings(&self, i: i32) -> R<String> {
            Ok(self.items[self.slot(i)?].text.clone())
        }

        #[index_setter]
        pub fn set_strings(&mut self, i: i32, s: String) -> R<()> {
            let i = self.slot(i)?;
            self.items[i].text = s;
            Ok(())
        }

        #[index_getter]
        pub fn objects(&self, i: i32) -> R<Instance> {
            Ok(self.items[self.slot(i)?].object.clone())
        }

        #[index_setter]
        pub fn set_objects(&mut self, i: i32, a_object: Instance) -> R<()> {
            let i = self.slot(i)?;
            self.items[i].object = a_object;
            Ok(())
        }

        #[index_getter]
        pub fn names(&self, i: i32) -> R<String> {
            let s = &self.items[self.slot(i)?].text;
            Ok(s.split_once('=').map_or(String::new(), |(k, _)| k.to_string()))
        }

        #[index_getter]
        pub fn values(&self, name: &str) -> String {
            self.find_name(name).and_then(|i| self.items[i].text.split_once('=').map(|(_, v)| v.to_string())).unwrap_or_default()
        }

        #[index_setter]
        pub fn set_values(&mut self, name: &str, value: String) {
            let found = self.find_name(name);
            if value.is_empty() {
                if let Some(i) = found {
                    self.items.remove(i);
                }
                return;
            }
            let line = format!("{name}={value}");
            match found {
                Some(i) => self.items[i].text = line,
                None => {
                    self.add_item(line);
                }
            }
        }

        #[index_getter]
        pub fn value_from_index(&self, i: i32) -> R<String> {
            let s = &self.items[self.slot(i)?].text;
            Ok(s.split_once('=').map_or(String::new(), |(_, v)| v.to_string()))
        }

        #[index_setter]
        pub fn set_value_from_index(&mut self, i: i32, value: String) -> R<()> {
            let i = self.slot(i)?;
            let name = self.items[i].text.split_once('=').map_or(String::new(), |(k, _)| k.to_string());
            self.items[i].text = format!("{name}={value}");
            Ok(())
        }
    }

    #[class(rename(pascal = "TStringList"), extends = Strings)]
    pub struct StringList {
        base: Strings,
    }

    impl StringList {
        pub(crate) fn over(base: Strings) -> StringList {
            StringList { base }
        }

        pub(crate) fn strings(&self) -> &Strings {
            &self.base
        }
    }

    #[methods]
    impl StringList {
        #[constructor]
        pub fn create() -> Self {
            StringList { base: Strings::new() }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines() {
        assert_eq!(split_lines("a\r\nb\nc\r\r\n"), ["a", "b", "c", ""]);
        assert_eq!(split_lines("a\n"), ["a"]);
        assert!(split_lines("").is_empty());
    }

    #[test]
    fn delimited_round_trip() {
        let items = vec!["a b".to_string(), "c".to_string(), "d\"e".to_string(), String::new()];
        let text = delimited(&items, ',', '"', false);
        assert_eq!(text, "\"a b\",c,\"d\"\"e\",\"\"");
        assert_eq!(parse_delimited(&text, ',', '"', false), items);
    }

    #[test]
    fn loose_separators() {
        assert_eq!(parse_delimited("a, b  c,d", ',', '"', false), ["a", "b", "c", "d"]);
        assert_eq!(parse_delimited("a, b ,c", ',', '"', true), ["a", " b ", "c"]);
        assert_eq!(parse_delimited("", ',', '"', false), Vec::<String>::new());
    }

    #[test]
    fn ordering() {
        assert_eq!(order("abc", "ABC", false), Ordering::Equal);
        assert_eq!(order("abc", "ABC", true), Ordering::Greater);
    }
}
