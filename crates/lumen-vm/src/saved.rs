//! What the saved states of all languages have in common: numbers for the things of a program, so that each
//! is written once however many others refer to it.
//!
//! A state is written without recursion. What a value refers to only gets a number ([`Graph::id`]), and is
//! written when its turn comes ([`Graph::next`]). The reader makes an empty object for a number that it did
//! not see before ([`Places`]) and fills it when it gets there, so that cycles need no special care.

use lumen_common::fasthash::FastMap;
use lumen_common::image::wire::{Reader, Writer};

/// What refers to the first things, which nothing else does.
const ROOT: u32 = u32::MAX;

/// The things of a program that is written, by number.
pub struct Graph<T> {
    ids: FastMap<usize, u32>,
    all: Vec<T>,
    /// Which one referred to each first.
    by: Vec<u32>,
    now: u32,
}

impl<T> Default for Graph<T> {
    fn default() -> Self {
        Graph { ids: FastMap::default(), all: Vec::new(), by: Vec::new(), now: ROOT }
    }
}

impl<T> Graph<T> {
    /// The number of the thing at the address `at`, which `thing` keeps there.
    pub fn id(&mut self, at: usize, thing: impl FnOnce() -> T) -> u32 {
        let new = self.all.len() as u32;
        let id = *self.ids.entry(at).or_insert(new);
        if id == new {
            assert!(id != ROOT, "too many things");
            self.all.push(thing());
            self.by.push(self.now);
        }
        id
    }

    /// The number that the thing at `at` has already.
    pub fn known(&self, at: usize) -> Option<u32> {
        self.ids.get(&at).copied()
    }

    /// The next one to write, which refers to what gets a number from now on.
    pub fn next(&mut self) -> Option<T>
    where
        T: Clone,
    {
        self.now = self.now.wrapping_add(1);
        self.all.get(self.now as usize).cloned()
    }

    /// The number of the one that is written now, if it is one.
    pub fn now(&self) -> Option<u32> {
        (self.now != ROOT).then_some(self.now)
    }

    pub fn get(&self, id: u32) -> &T {
        &self.all[id as usize]
    }

    pub fn len(&self) -> usize {
        self.all.len()
    }

    pub fn is_empty(&self) -> bool {
        self.all.is_empty()
    }

    /// The way from the first things to the one with the number `id`, for messages.
    pub fn path(&self, id: u32) -> Vec<&T> {
        let mut path = Vec::new();
        let mut at = id;
        while at != ROOT {
            path.push(self.get(at));
            at = self.by[at as usize];
        }
        path.reverse();
        path
    }
}

/// The things of a program that is read, by number.
pub struct Places<T>(Vec<T>);

impl<T> Default for Places<T> {
    fn default() -> Self {
        Places(Vec::new())
    }
}

impl<T> Places<T> {
    /// The one with the number `id`, which `new` makes if it is the first time that this is seen.
    pub fn at(&mut self, id: u32, new: impl FnOnce() -> T) -> Result<&T, String> {
        let id = id as usize;
        if id == self.0.len() {
            self.0.push(new());
        }
        self.0.get(id).ok_or_else(|| "a reference to nothing".to_owned())
    }

    pub fn get(&self, id: u32) -> Option<&T> {
        self.0.get(id as usize)
    }

    pub fn all(&self) -> &[T] {
        &self.0
    }
}

/// Things that are written in full where they are met first, and by number after that.
#[derive(Default)]
pub struct Once(FastMap<usize, u32>);

impl Once {
    /// Write a reference to the thing at the address `at`. `false`: it was not written yet, so what it is
    /// has to follow, and then [`Once::add`]. The thing has to stay where it is.
    pub fn refer(&self, w: &mut Writer, at: usize) -> bool {
        let id = self.0.get(&at);
        w.uv(id.map_or(0, |id| *id as u64 + 1));
        id.is_some()
    }

    pub fn add(&mut self, at: usize) {
        let id = self.0.len() as u32;
        self.0.insert(at, id);
    }

    pub fn known(&self, at: usize) -> Option<u32> {
        self.0.get(&at).copied()
    }
}

/// The reader of what [`Once`] wrote.
pub struct Seen<T>(Vec<T>);

impl<T> Default for Seen<T> {
    fn default() -> Self {
        Seen(Vec::new())
    }
}

impl<T: Clone> Seen<T> {
    /// The thing that a reference stands for. `None`: what it is follows, for [`Seen::add`].
    pub fn refer(&self, r: &mut Reader<'_>) -> Result<Option<T>, String> {
        match r.usize()? {
            0 => Ok(None),
            id => self.0.get(id - 1).cloned().map(Some).ok_or_else(|| "a reference to nothing".to_owned()),
        }
    }

    pub fn add(&mut self, thing: T) -> T {
        self.0.push(thing.clone());
        thing
    }

    pub fn get(&self, id: u32) -> Option<&T> {
        self.0.get(id as usize)
    }
}

/// What a host gave a name, for things that no state can hold: a state only has the names of these.
pub struct Permanent<T> {
    all: Vec<(String, T)>,
    places: FastMap<String, usize>,
}

impl<T> Default for Permanent<T> {
    fn default() -> Self {
        Permanent { all: Vec::new(), places: FastMap::default() }
    }
}

impl<T> std::ops::Deref for Permanent<T> {
    type Target = [(String, T)];

    fn deref(&self) -> &Self::Target {
        &self.all
    }
}

impl<T> Permanent<T> {
    /// Give `thing` this name, which it takes from another that has it.
    pub fn set(&mut self, name: &str, thing: T) {
        match self.places.get(name) {
            Some(place) => self.all[*place].1 = thing,
            None => {
                self.places.insert(name.to_owned(), self.all.len());
                self.all.push((name.to_owned(), thing));
            }
        }
    }

    /// The thing that a state refers to by `name`.
    pub fn needed(&self, name: &str) -> Result<&T, String> {
        let place = self.places.get(name);
        place.map(|place| &self.all[*place].1).ok_or_else(|| format!("the state needs the permanent value '{name}', which this runtime does not have"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_of_one_thing() {
        let mut permanent = Permanent::default();
        permanent.set("a", 1);
        permanent.set("b", 2);
        permanent.set("a", 3);
        assert_eq!(permanent[..], [("a".to_owned(), 3), ("b".to_owned(), 2)]);
        assert_eq!(permanent.needed("b"), Ok(&2));
        assert!(permanent.needed("c").is_err());
    }

    #[test]
    fn things_get_numbers_in_the_order_they_are_met() {
        let mut graph = Graph::default();
        assert_eq!((graph.id(10, || "a"), graph.id(20, || "b"), graph.id(10, || "a")), (0, 1, 0));
        assert_eq!(graph.now(), None);
        assert_eq!(graph.next(), Some("a"));
        assert_eq!(graph.id(30, || "c"), 2);
        assert_eq!(graph.next(), Some("b"));
        assert_eq!(graph.next(), Some("c"));
        assert_eq!(graph.id(40, || "d"), 3);
        assert_eq!(graph.path(3), [&"a", &"c", &"d"]);
        assert_eq!((graph.next(), graph.next(), graph.known(50)), (Some("d"), None, None));

        let mut places = Places::default();
        assert_eq!(places.at(0, || 'x'), Ok(&'x'));
        assert_eq!(places.at(1, || 'y'), Ok(&'y'));
        assert_eq!(places.at(0, || 'z'), Ok(&'x'));
        assert!(places.at(3, || 'z').is_err());
    }

    #[test]
    fn a_thing_is_written_once() {
        let (mut w, mut once) = (Writer::new(), Once::default());
        for (at, text) in [(1, "one"), (2, "two"), (1, "one"), (2, "two")] {
            if !once.refer(&mut w, at) {
                w.str(text);
                once.add(at);
            }
        }
        let bytes = w.finish();
        assert_eq!(bytes.len(), 2 * (1 + 4) + 2);
        let (mut r, mut seen) = (Reader::new(&bytes), Seen::default());
        let mut read = || match seen.refer(&mut r).unwrap() {
            Some(text) => text,
            None => seen.add(r.str().unwrap().to_owned()),
        };
        assert_eq!([read(), read(), read(), read()], ["one", "two", "one", "two"]);
        assert!(Seen::<()>::default().refer(&mut Reader::new(&[1])).is_err());
    }
}
