//! Lists that are made of others. The elements are counted one by one where they are few or own nothing. A long list of
//! elements that have owners borrows them instead, see [`table::Items::borrowing`].
use super::table::Items;
use super::*;
use crate::table::lent::{worth, KEPT};
#[cfg(test)]
use crate::table::lent::OWNERS;

/// Something that a new list gets elements from.
#[derive(Clone, Copy)]
pub(in super::super) enum Source<'a> {
    One(&'a Value),
    /// The elements of a list or tuple in this range.
    Part(&'a Value, usize, usize),
}

impl<'a> Source<'a> {
    /// All elements of a list or tuple.
    pub fn all(list: &'a Value) -> Self { Self::Part(list, 0, usize::MAX) }

    /// The elements of a list or tuple, or `v` itself.
    pub fn of(v: &'a Value) -> Self { if read_items(v, |_| ()).is_some() { Self::all(v) } else { Self::One(v) } }

    fn read<T>(self, f: impl FnOnce(&[Value]) -> T) -> T {
        match self {
            Self::One(v) => f(core::slice::from_ref(v)),
            Self::Part(list, from, to) => {
                let mut f = Some(f);
                let done = read_items(list, |items| f.take().map(|f| f(&items[from.min(items.len())..to.min(items.len())])));
                done.flatten().unwrap_or_else(|| f.take().expect("not used for something else")(&[]))
            }
        }
    }

    fn dense(self) -> bool {
        match self {
            Self::One(_) => true,
            Self::Part(list, ..) if list.read_table(|t| t.items.borrows()) == Some(true) => true,
            Self::Part(..) => self.read(|run| run.iter().fold(true, |all, v| all & (v.tag() != abi::HOLE))),
        }
    }

    /// How many elements there are, and whether they can be borrowed, or could after [`lend`]. Looks at no more than two
    /// of them.
    fn measure(self) -> (usize, bool) {
        let Self::Part(list, from, to) = self else { return (1, false) };
        let n = read_items(list, <[Value]>::len).unwrap_or(0);
        let part = to.min(n).saturating_sub(from);
        (part, worth(part, n) && list.read_table(|t| t.items.borrows() || t.weak == 0 && !t.items.lie_in_place()
            && (abi::counted(t.items[0].tag()) || abi::counted(t.items[n - 1].tag()))) == Some(true))
    }
}

/// The elements that `each` gives, the same ones every time, as a list or tuple. A hole becomes NIL.
pub(in super::super) fn joined(ctx: &Context, kind: u32, each: impl Fn(&mut dyn FnMut(Source<'_>))) -> Res<Value> {
    combined(ctx, kind, true, each)
}

/// [`joined`] for a method, which leaves the holes of a language that has them where they are.
pub(in super::super) fn moved(ctx: &Context, kind: u32, each: impl Fn(&mut dyn FnMut(Source<'_>))) -> Res<Value> {
    combined(ctx, kind, !ctx.rules().has(Rules::SPARSE_LISTS), each)
}

fn combined(ctx: &Context, kind: u32, fill_holes: bool, each: impl Fn(&mut dyn FnMut(Source<'_>))) -> Res<Value> {
    let (mut count, mut lends, mut runs) = (0usize, false, 0);
    each(&mut |source| {
        let (n, some) = source.measure();
        count = count.saturating_add(n);
        lends |= some;
        runs += 1;
    });
    // What is borrowed has no holes.
    if lends && !fill_holes { each(&mut |source| lends &= source.dense()); }
    if lends {
        if let Some(items) = borrowed(ctx, count, runs, &each)? { return ctx.new_list_from(kind, items); }
    }
    ctx.new_list_by(kind, count, |out| each(&mut |source| source.read(|run| copy_in(out, run, fill_holes))))
}

/// Have the elements from `from` on of the list or tuple `source` in the list `to` that is empty, where it can borrow
/// them. False, with nothing done, when not.
pub(super) fn fill(ctx: &Context, to: &Value, source: &Value, from: usize) -> Res<bool> {
    let source = Source::Part(source, from, usize::MAX);
    let empty = |t: &Table| t.kind == abi::LIST && !t.frozen() && t.weak == 0 && t.items.is_empty();
    let (count, lends) = source.measure();
    if !lends || to.read_table(empty) != Some(true) { return Ok(false); }
    let Some(items) = borrowed(ctx, count, 1, &|f| f(source))? else { return Ok(false) };
    let done = to.edit_table(|t| {
        t.items = items;
        t.expose();
        t.note_write();
    });
    Ok(done.is_some())
}

/// The elements from `from` up to `to`, as a program counts them, of a list or tuple as another one. None for anything
/// else.
pub(super) fn part(ctx: &Context, list: &Value, from: Option<i64>, to: Option<i64>) -> Option<Res<Value>> {
    let (kind, count) = list.read_stored(|kind, items| matches!(kind, abi::LIST | abi::TUPLE).then(|| (kind, items.len())))??;
    let (from, to) = span(ctx, count, from, to);
    if !worth(to - from, count) {
        let fill_holes = !ctx.rules().has(Rules::SPARSE_LISTS);
        return Some(ctx.new_list_by(kind, to - from, |out| { read_items(list, |items| copy_in(out, &items[from..to], fill_holes)); }));
    }
    Some(moved(ctx, kind, |f| f(Source::Part(list, from, to))))
}

/// A list of what going over `v` gives, for a list or tuple and for the keys and values of a map or set. None for
/// anything else, and where that may run code.
pub(in super::super) fn copied(ctx: &Context, v: &Value) -> Option<Res<Value>> {
    if !matches!(v.table_kind(), Some(abi::LIST | abi::TUPLE)) { return ctx.t_listed_entries(v); }
    let rules = ctx.rules();
    let sparse = rules.has(Rules::SPARSE_LISTS);
    let whole = v.read_table(|t| !sparse || t.items.dense())?;
    if !whole || rules.has(Rules::ITERATES_PAIRS) || !ctx.steps_plainly(v) { return None; }
    Some(joined(ctx, abi::LIST, |f| f(Source::all(v))))
}

/// The same with owners of the elements. None where they have to be counted.
fn borrowed(ctx: &Context, count: usize, runs: usize, each: &dyn Fn(&mut dyn FnMut(Source<'_>))) -> Res<Option<Items>> {
    if runs == 1 {
        let mut items = Ok(None);
        each(&mut |source| if let Source::Part(list, from, to) = source {
            items = lend(ctx, list, true).map(|_| list.read_table(|t| t.items.part(from..to.min(t.items.len()))).flatten());
        });
        if let Some(items) = items? { return Ok(Some(items)); }
    }
    let Some(mut out) = Items::borrowing(count) else { return Ok(None) };
    let (mut done, mut whole) = (Ok(true), false);
    each(&mut |source| {
        if done != Ok(true) { return; }
        done = add(ctx, &mut out, source);
        whole = matches!(source, Source::Part(list, ..) if list.read_table(|t| t.items.whole() && t.items.len() == count) == Some(true));
    });
    if !done? { return Ok(None); }
    let kept = out.owners().iter().map(|v| v.read_table(|t| t.items.len()).unwrap_or(0)).fold(0, usize::saturating_add);
    if kept / KEPT > count { return Ok(None); }
    if runs == 1 && whole { out.set_whole(); }
    Ok(Some(out))
}

/// Add the elements of `source`, with what owns them. False when there are too many owners.
fn add(ctx: &Context, out: &mut Items, source: Source<'_>) -> Res<bool> {
    if let Source::Part(list, ..) = source {
        if source.measure().1 && lend(ctx, list, false)? {
            let known = list.read_table(|t| out.borrow_like(&t.items));
            if known == Some(true) { source.read(|run| out.borrow(run)); }
            return Ok(known == Some(true));
        }
    }
    let free = source.read(|run| run.iter().fold(true, |all, v| all & (!abi::counted(v.tag()) & (v.tag() != abi::HOLE))));
    if free || matches!(source, Source::One(v) if v.tag() != abi::HOLE && out.borrow_from(v)) {
        source.read(|run| out.borrow(run));
        return Ok(true);
    }
    // A list of their own has the counts of a few.
    let owner = ctx.new_list_by(abi::LIST, source.read(<[Value]>::len), |own| source.read(|run| copy_in(own, run, true)))?;
    let room = out.borrow_from(&owner);
    if room { Source::all(&owner).read(|run| out.borrow(run)); }
    Ok(room)
}

/// Have the elements of `list` be borrowed ones, from a list that nothing but such lists knows. Of many elements that are
/// borrowed already the `memory` can be lent, too. False when it has holes.
fn lend(ctx: &Context, list: &Value, memory: bool) -> Res<bool> {
    /// A new list costs as much as a copy of so many elements.
    const FEW: usize = 256;
    let Some((ready, dense)) = list.read_table(|t| {
        (t.items.borrows() && !(memory && t.items.len() >= FEW && t.items.movable()), t.items.dense())
    }) else { return Ok(false) };
    if ready || !dense { return Ok(dense); }
    let owner = ctx.new_list_by(abi::LIST, 0, |_| ())?;
    let done = list.edit_table(|t| owner.edit_table(|o| {
        let Some(mut items) = Items::of_owner(&owner, &t.items) else { return false };
        items.set_whole();
        o.items = core::mem::replace(&mut t.items, items);
        o.expose();
        t.expose();
        true
    }));
    Ok(done == Some(Some(true)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::managed::dynamic::image::tests::{with_budget, with_names};

    fn numbers(v: &Value) -> Vec<Option<i64>> { read_items(v, |items| items.iter().map(Value::as_index).collect()).unwrap() }

    #[test]
    fn lists_made_of_parts_of_others_count_what_they_hold() {
        with_names(Rules::default().with(Rules::SPARSE_LISTS), &[], |ctx| {
            let held = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let owners = || held.payload().unwrap().strong();
            let before = owners();
            for count in [3, 16, 17, 60, 200] {
                let list = ctx.new_list_of(abi::LIST, (0..count).map(|i| if i == 1 { Value::HOLE } else { held.clone() })).unwrap();
                let own = count as u32 - 1;
                let copy = part(ctx, &list, Some(1), None).unwrap().unwrap();
                assert_eq!(owners(), before + 2 * own - 1);
                assert_eq!(read_items(&copy, |v| (v.len(), v[0].tag(), v[1].same(&held))), Some((count - 1, abi::HOLE, true)));
                assert_eq!(copy.read_table(|t| t.items.capacity() <= 16), Some(count <= 17));
                let both = moved(ctx, abi::LIST, |f| for v in [&list, &held, &copy] { f(Source::of(v)) }).unwrap();
                assert_eq!(read_items(&both, |v| (v.len(), v[1].tag(), v[count].same(&held))), Some((2 * count, abi::HOLE, true)));
                let full = joined(ctx, abi::LIST, |f| f(Source::all(&copy))).unwrap();
                let filled = joined(ctx, abi::LIST, |f| for v in [&list, &held, &copy] { f(Source::of(v)) }).unwrap();
                assert_eq!(read_items(&filled, |v| (v.len(), v[1].tag(), v[count].same(&held))), Some((2 * count, abi::NIL, true)));
                assert!(copied(ctx, &list).is_none());
                let again = copied(ctx, &full).unwrap().unwrap();
                assert!(!again.same(&full) && read_items(&again, <[Value]>::len) == Some(count - 1));
                assert!(again.permute(|v| v.reverse()).is_some());
                assert_eq!(read_items(&again, |v| v[count - 2].tag()), Some(abi::NIL));
                drop((list, copy, both, full, filled, again));
                assert_eq!(owners(), before);
            }
            assert!(part(ctx, &held, None, None).is_none() && copied(ctx, &held).is_none() && held.permute(|_| ()).is_none());
        });
    }

    /// A list of `count` objects, the first `count - 1` of which are `held`.
    fn long(ctx: &Context, held: &Value, count: usize) -> Value {
        ctx.new_list_of(abi::LIST, (0..count).map(|i| if i + 1 == count { Value::int(7) } else { held.clone() })).unwrap()
    }

    #[test]
    fn copies_of_a_long_list_borrow_until_one_changes() {
        with_names(Rules::default(), &[], |ctx| {
            let [held, other] = [(); 2].map(|()| ctx.new_table(Table::new(abi::OBJECT)).unwrap());
            let owners = || held.payload().unwrap().strong();
            let before = owners();
            let list = long(ctx, &held, 100);
            let counted = before + 99;
            let copies: Vec<_> = (0..3).map(|_| copied(ctx, &list).unwrap().unwrap()).collect();
            assert_eq!(owners(), counted);
            for v in copies.iter().chain([&list]) {
                assert_eq!((v.read_table(|t| (t.items.borrows(), t.items.whole())), v.exposed_bounds()), (Some((true, true)), Some((100, 0, false))));
            }
            // A few changes only bring owners of what is new.
            let was = other.payload().unwrap().strong();
            drop(copies[0].with_table(|t| t.items.replace(3, other.clone())));
            copies[0].with_table(|t| t.items.push(other.clone())).unwrap();
            assert_eq!((owners(), other.payload().unwrap().strong()), (counted, was + 1));
            assert_eq!(copies[0].read_table(|t| (t.items.borrows(), t.items.whole(), t.items.len(), t.items[3].same(&other), t.items[100].same(&other))), Some((true, false, 101, true, true)));
            assert_eq!(list.read_table(|t| t.items[3].same(&held)), Some(true));
            // The others have no count of their own either, until one is changed as a vector.
            assert!(copies[1].with_elements(|_, _| true, |items| items.remove(0)).is_some());
            assert_eq!((owners(), copies[1].read_table(|t| t.items.borrows()), copies[1].exposed_bounds()), (counted + 98, Some(false), Some((99, 99, true))));
            drop(copies);
            assert_eq!((owners(), other.payload().unwrap().strong()), (counted, was));
            // Nothing else borrows from the owner any more, whose counts the list gets back.
            list.with_table(|t| t.items[0] = Value::int(1)).unwrap();
            assert_eq!((owners(), list.read_table(|t| t.items.borrows()), list.exposed_bounds()), (counted - 1, Some(false), Some((100, 100, true))));
            drop(list);
            assert_eq!(owners(), before);
        });
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn a_copy_lies_in_the_memory_of_the_list_until_one_of_them_changes() {
        with_names(Rules::default(), &[], |ctx| {
            let held = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let owners = || held.payload().unwrap().strong();
            let before = owners();
            let list = long(ctx, &held, 200);
            let place = |v: &Value| {
                let at = v.read_table(|t| t.items.as_ptr() as usize).unwrap();
                assert_eq!(v.exposed_items().map(|seen| seen.0 as usize), Some(at));
                at
            };
            let first = place(&list);
            let part = |from, to| part(ctx, &list, Some(from), Some(to)).unwrap().unwrap();
            let (copy, end, few) = (copied(ctx, &list).unwrap().unwrap(), part(100, 200), part(100, 140));
            assert_eq!([&list, &copy, &end].map(place), [first, first, first + 100 * size_of::<Value>()]);
            assert_eq!(few.read_table(|t| t.items.borrows()), Some(false));
            let of_part = super::part(ctx, &end, Some(1), None).unwrap().unwrap();
            assert_eq!(place(&of_part), first + 101 * size_of::<Value>());
            drop(few);
            assert_eq!(owners(), before + 199);

            // Whichever changes moves, by a store, an exchange, another order or one more element.
            drop(copy.with_table(|t| t.items.replace(0, Value::int(1))));
            let taken = end.with_borrowed(|items| items.exchange(1..3, &[held.clone()])).unwrap();
            assert!(taken.len() == 2 && taken.iter().all(|v| v.same(&held)));
            drop(taken);
            of_part.permute(<[Value]>::reverse).unwrap();
            for v in [&copy, &end, &of_part] { assert!(!(first..first + 200 * size_of::<Value>()).contains(&place(v))); }
            assert_eq!(numbers(&list), [vec![None; 199], vec![Some(7)]].concat());
            assert_eq!(numbers(&end), [vec![None; 98], vec![Some(7)]].concat());
            assert_eq!(numbers(&of_part), [vec![Some(7)], vec![None; 98]].concat());
            assert_eq!(numbers(&copy), [vec![Some(1)], vec![None; 198], vec![Some(7)]].concat());
            assert_eq!(owners(), before + 199 + 1);
            assert_eq!(place(&list), first);

            // The last one that has them gets them as they are.
            drop((copy, end, of_part));
            list.with_table(|t| t.items.push(Value::int(3))).unwrap();
            assert_eq!((owners(), list.read_table(|t| (t.items.borrows(), t.items.len()))), (before + 199, Some((false, 201))));
            let copy = copied(ctx, &list).unwrap().unwrap();
            let at = place(&copy);
            drop(list);
            copy.with_table(|t| t.items.replace(4, Value::int(2))).unwrap();
            assert_eq!((place(&copy), owners()), (at, before + 198));
            drop(copy);
            assert_eq!(owners(), before);
        });
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn a_changed_copy_lends_its_memory_again() {
        with_names(Rules::default(), &[], |ctx| {
            let [held, other] = [(); 2].map(|()| ctx.new_table(Table::new(abi::OBJECT)).unwrap());
            let owners = || (held.payload().unwrap().strong(), other.payload().unwrap().strong());
            let before = owners();
            let list = long(ctx, &held, 300);
            let place = |v: &Value| v.read_table(|t| t.items.as_ptr() as usize).unwrap();
            let lenders = |v: &Value| v.read_table(|t| t.items.owners().iter().filter(|v| !v.is_nil()).count()).unwrap();
            let changed = copied(ctx, &list).unwrap().unwrap();
            drop(changed.with_table(|t| t.items.replace(3, other.clone())));
            assert_eq!((lenders(&changed), owners()), (2, (before.0 + 299, before.1 + 1)));
            let again = copied(ctx, &changed).unwrap().unwrap();
            assert_eq!((place(&again), lenders(&again), lenders(&changed)), (place(&changed), 1, 1));
            assert_ne!(place(&again), place(&list));

            // What is made of a view keeps no list that borrows itself.
            let both = joined(ctx, abi::LIST, |f| { f(Source::all(&again)); f(Source::all(&list)); }).unwrap();
            assert_eq!(lenders(&both), 2);
            again.permute(<[Value]>::reverse).unwrap();
            assert_eq!((lenders(&again), again.read_table(|t| t.items.whole())), (2, Some(false)));
            drop(list);
            again.with_table(|t| t.set_weak(WEAK_VALUES)).unwrap();
            assert_eq!(owners(), (before.0 + 299 + 298, before.1 + 3));
            assert!(read_items(&again, |v| v[296].same(&other) && v[0].as_index() == Some(7) && v[299].same(&held)).unwrap());
            drop((both, again));
            let at = place(&changed);
            changed.with_table(|t| t.items.push(Value::int(1))).unwrap();
            assert_eq!((place(&changed), lenders(&changed)), (at, 2));
            drop(changed);
            assert_eq!(owners(), before);

            // The counts come back through a list that did nothing but turn around.
            let list = long(ctx, &held, 300);
            let turned = copied(ctx, &list).unwrap().unwrap();
            turned.permute(<[Value]>::reverse).unwrap();
            let last = copied(ctx, &turned).unwrap().unwrap();
            drop(list);
            last.permute(<[Value]>::reverse).unwrap();
            drop(turned);
            assert_eq!(last.read_table(|t| t.items.whole()), Some(true));
            last.with_table(|t| { t.items[299] = Value::int(2); }).unwrap();
            assert_eq!((owners().0, last.read_table(|t| t.items.borrows())), (before.0 + 299, Some(false)));
            drop(last);
            assert_eq!(owners(), before);
        });
    }

    #[test]
    fn a_borrowing_list_changes_in_the_middle_and_at_the_end() {
        with_names(Rules::default(), &[], |ctx| {
            let held = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let owners = || held.payload().unwrap().strong();
            let before = owners();
            let list = long(ctx, &held, 100);
            let copy = part(ctx, &list, Some(20), None).unwrap().unwrap();
            let old = copy.with_borrowed(|items| items.exchange(78..80, &[Value::int(4), held.clone(), Value::int(5)])).unwrap();
            assert!(old.len() == 2 && old[0].same(&held) && old[1].as_index() == Some(7));
            drop(old);
            assert_eq!(owners(), before + 99 + 1);
            assert_eq!((numbers(&copy)[77..].to_vec(), numbers(&list)[98..].to_vec()), (vec![None, Some(4), None, Some(5)], vec![None, Some(7)]));
            let last = copy.with_table(|t| (t.items.pop(), t.items.pop())).unwrap();
            assert!(last.0.unwrap().as_index() == Some(5) && last.1.unwrap().same(&held));
            // A hole, more than there is room for, and more owners than there is room for.
            for more in [vec![Value::HOLE], vec![Value::int(1); 200], (0..OWNERS).map(|_| ctx.new_table(Table::new(abi::OBJECT)).unwrap()).collect()] {
                assert!(copy.with_borrowed(|items| items.exchange(0..1, &more)).is_none());
            }
            assert_eq!(copy.read_table(|t| (t.items.borrows(), t.items.len())), Some((true, 79)));
            drop(list);
            assert_eq!(owners(), before + 99 + 1);
            copy.with_table(|t| t.items.truncate(2)).unwrap();
            assert_eq!((owners(), numbers(&copy)), (before + 2, vec![None, None]));
            drop(copy);
            assert_eq!(owners(), before);
        });
    }

    #[test]
    fn a_borrowing_list_that_changes_often_gets_owners_of_its_own() {
        with_names(Rules::default(), &[], |ctx| {
            let held = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let owners = || held.payload().unwrap().strong();
            let before = owners();
            let list = long(ctx, &held, 100);
            let changes: [fn(&mut Table, &Value); 4] = [
                |t, _| { t.items.pop(); },
                |t, _| t.items.push(Value::int(1)),
                |t, _| { t.items.replace(5, Value::int(1)); },
                |t, held| { t.items.replace(5, held.clone()); },
            ];
            for change in changes {
                let copy = copied(ctx, &list).unwrap().unwrap();
                for _ in 0..7 { copy.with_table(|t| change(t, &held)).unwrap(); }
                assert_eq!(copy.read_table(|t| t.items.borrows()), Some(true));
                copy.with_table(|t| change(t, &held)).unwrap();
                assert_eq!((copy.read_table(|t| t.items.borrows()), copy.exposed_bounds().map(|b| b.2)), (Some(false), Some(true)));
                let own = read_items(&copy, |v| v.iter().filter(|v| v.same(&held)).count()).unwrap() as u32;
                assert_eq!(owners(), before + 99 + own);
                drop(copy);
                assert_eq!(owners(), before + 99);
            }
            // An owner that is not visible would not keep the elements of a weak list.
            let copy = copied(ctx, &list).unwrap().unwrap();
            assert_eq!(copy.with_table(|t| (t.set_weak(WEAK_VALUES), t.items.borrows())), Some((true, false)));
            assert_eq!(owners(), before + 2 * 99);
        });
    }

    #[test]
    fn a_list_grows_by_copies_with_a_count_now_and_then() {
        with_budget(64, 4, |ctx| {
            let held = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let before = held.payload().unwrap().strong();
            let mut list = long(ctx, &held, 80);
            let mut borrowed = 0;
            for i in 0..20 {
                let more = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
                let next = joined(ctx, abi::LIST, |f| { f(Source::all(&list)); f(Source::One(&more)); }).unwrap();
                borrowed += usize::from(next.read_table(|t| t.items.borrows()).unwrap());
                assert!(next.read_table(|t| t.items.len() == 81 + i && t.items[80 + i].same(&more)).unwrap());
                list = next;
            }
            assert_eq!(borrowed, 18);
            assert_eq!(held.payload().unwrap().strong(), before + 79);
            // Few of a long list are counted, so that it does not stay for them.
            let few = part(ctx, &list, Some(0), Some(10)).unwrap().unwrap();
            assert_eq!(few.read_table(|t| t.items.borrows()), Some(false));
        });
    }

    #[test]
    fn a_collection_finds_cycles_through_what_is_borrowed() {
        with_names(Rules::default(), &[], |ctx| {
            let list = ctx.new_list_of(abi::LIST, (0..100).map(|_| Value::int(1))).unwrap();
            let node = ctx.new_table(Table::from_items(abi::LIST, vec![list.clone()])).unwrap();
            list.with_table(|t| t.items[0] = node.clone()).unwrap();
            let copy = copied(ctx, &list).unwrap().unwrap();
            node.with_table(|t| t.items.push(copy.clone())).unwrap();
            assert_eq!(copy.read_table(|t| t.items.borrows()), Some(true));
            let live = || ctx.heap.live_objects();
            let before = live();
            ctx.collect_for_allocation(false);
            assert_eq!(live(), before);
            drop((list, node, copy));
            ctx.collect_for_allocation(false);
            assert_eq!(live(), before - 4);
        });
    }
}
