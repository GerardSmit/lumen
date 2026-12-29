use super::Props;
use super::shapes::OWNED_THRESHOLD;
use lumen_vm::table::shapes::INDEX_THRESHOLD;
use crate::value::{Property, Value};

fn num(n: f64) -> Property {
    Property::plain(Value::Num(n))
}

fn value_of(props: &Props, key: &str) -> f64 {
    match props.get(key).expect("present").value() {
        Value::Num(n) => n,
        _ => panic!("not a number"),
    }
}

fn keys(props: &Props) -> Vec<String> {
    props.keys().iter().map(|k| k.to_string()).collect()
}

/// A map of `names` with a shape of its own: it once had too many keys for a shared one.
fn own_shape(names: &[&str]) -> Props {
    let mut p = Props::new();
    for i in 0..=OWNED_THRESHOLD {
        p.insert(format!("gone{i}"), num(0.0));
    }
    for k in names {
        p.insert(*k, num(1.0));
    }
    for i in 0..=OWNED_THRESHOLD {
        assert!(p.remove(&format!("gone{i}")));
    }
    assert!(!p.shape_is_shared());
    p
}

#[test]
fn shared_shapes_are_memoized_per_key_sequence() {
    let mut a = Props::new();
    let mut b = Props::new();
    for p in [&mut a, &mut b] {
        p.insert("x", num(1.0));
        p.insert("y", num(2.0));
    }
    assert_eq!(a.shape(), b.shape());
    assert!(a.shape_is_shared());
    assert_eq!(a.slot_of("y"), Some(1));
    assert_eq!(b.slot_of("y"), Some(1));
    let mut c = Props::new();
    c.insert("y", num(2.0));
    c.insert("x", num(1.0));
    assert_ne!(a.shape(), c.shape());
    assert_eq!(c.slot_of("y"), Some(0));
}

#[test]
fn the_shape_of_an_object_tells_its_prototype() {
    use super::shapes::{base_at, NO_BASE};
    use crate::value::{Gc, Object};
    let told = |o: &Gc| o.borrow().props.shape_rc.as_ref().map(|shape| shape.base());
    let proto = |o: &Gc| Some(base_at(&o.borrow().proto));
    let (a, b) = (Object::new(None), Object::new(None));
    let of = |p: &Gc, names: &[&str]| {
        let o = Object::new(Some(p.clone()));
        for k in names {
            o.borrow_mut().props.insert(*k, num(1.0));
        }
        o
    };
    let (x, y, z) = (of(&a, &["p", "q"]), of(&a, &["p", "q"]), of(&b, &["p", "q"]));
    assert_eq!(x.borrow().props.shape(), y.borrow().props.shape());
    assert_ne!(x.borrow().props.shape(), z.borrow().props.shape());
    for o in [&x, &z] {
        assert_eq!(told(o), proto(o));
    }
    // One without keys has a shape of its prototype as well.
    assert_ne!(of(&a, &[]).borrow().props.shape(), of(&b, &[]).borrow().props.shape());

    x.borrow_mut().set_proto(Some(b.clone()));
    assert_eq!(x.borrow().props.shape(), z.borrow().props.shape());
    x.borrow_mut().set_proto(None);
    assert_eq!(told(&x), proto(&x));
    assert_ne!(told(&x), Some(NO_BASE));
    x.borrow_mut().props.insert("r", num(2.0));
    assert!(x.borrow_mut().props.remove("p"));
    assert_eq!(told(&x), proto(&x));
    x.borrow_mut().set_proto(Some(a.clone()));
    assert_eq!(told(&x), proto(&x));
    assert_eq!(keys(&x.borrow().props), ["q", "r"]);

    // One with a shape of its own keeps it.
    let own = of(&a, &[]);
    own.borrow_mut().set_props(own_shape(&["p", "q"]));
    assert_eq!(told(&own), proto(&own));
    assert!(!own.borrow().props.shape_is_shared());
    let was = own.borrow().props.shape();
    own.borrow_mut().set_proto(Some(b.clone()));
    assert_eq!(told(&own), proto(&own));
    assert_ne!(own.borrow().props.shape(), was);

    // The shapes of a prototype that is gone tell nobody else's.
    let gone = Object::new(None);
    let at = Gc::as_ptr(&gone) as usize;
    let last = of(&gone, &["p"]);
    assert_eq!(told(&last), Some(at));
    let was = last.borrow().props.shape();
    drop((last, gone));
    let next: Vec<Gc> = (0..64).map(|_| Object::new(None)).collect();
    for p in &next {
        assert_ne!(of(p, &["p"]).borrow().props.shape(), was);
    }
}

#[test]
fn a_delete_moves_to_the_shape_of_the_keys_left() {
    let mut a = Props::new();
    for k in ["x", "y", "z"] {
        a.insert(k, num(1.0));
    }
    let shared = a.shape();
    assert!(a.remove("y"));
    let left = a.shape();
    assert_ne!(left, shared);
    assert!(a.shape_is_shared());
    assert_eq!(keys(&a), ["x", "z"]);
    assert_eq!(a.slot_of("z"), Some(1));
    // A stale (shared-shape, slot 2) cache entry can never validate against this map again.
    a.insert("w", num(4.0));
    assert_ne!(a.shape(), left);
    assert_eq!(keys(&a), ["x", "z", "w"]);
    assert_eq!(a.slot_of("w"), Some(2));
    assert!(!a.remove("nope"));
    // A second map with the same history shares it.
    let mut b = Props::new();
    for k in ["x", "y", "z"] {
        b.insert(k, num(1.0));
    }
    b.remove("y");
    assert_eq!(b.shape(), left);
}

#[test]
fn an_owned_shape_gets_a_new_id_with_every_mutation() {
    let mut a = own_shape(&["x", "y", "z"]);
    let mut seen = vec![a.shape()];
    assert!(a.remove("y"));
    seen.push(a.shape());
    a.insert("w", num(4.0));
    seen.push(a.shape());
    assert!(!a.shape_is_shared());
    assert!(seen[0] != seen[1] && seen[1] != seen[2] && seen[0] != seen[2]);
    assert_eq!(keys(&a), ["x", "z", "w"]);
    assert_eq!(a.slot_of("w"), Some(2));
    assert_ne!(a.shape(), own_shape(&["x", "z", "w"]).shape());
}

#[test]
fn deletes_that_keep_making_shapes_detach() {
    let mut p = Props::new();
    for i in 0..8 {
        p.insert(format!("churn{i}"), num(0.0));
    }
    let mut round = 0;
    while p.shape_is_shared() {
        assert!(p.remove(&format!("churn{round}")));
        p.insert(format!("churn{}", round + 8), num(0.0));
        round += 1;
        assert!(round <= lumen_vm::table::shapes::MAX_CHURN, "stays in the tree");
    }
    assert_eq!(keys(&p).len(), 8);
}

#[test]
fn dictionary_growth_leaves_the_transition_tree_past_the_threshold() {
    let mut p = Props::new();
    let mut ids = Vec::new();
    for i in 0..(OWNED_THRESHOLD + 8) {
        p.insert(format!("k{i}"), num(i as f64));
        ids.push(p.shape());
        assert_eq!(p.shape_is_shared(), i < OWNED_THRESHOLD);
    }
    assert_eq!(p.census().owned_shape_keys, OWNED_THRESHOLD + 8);
    let mut sorted = ids.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sorted.len(), ids.len(), "every insert changes the shape id");
    for i in 0..(OWNED_THRESHOLD + 8) {
        assert_eq!(value_of(&p, &format!("k{i}")), i as f64);
        assert_eq!(p.slot_of(&format!("k{i}")), Some(i));
    }
    assert_eq!(p.slot_of("k999"), None);
    assert_eq!(
        keys(&p),
        (0..(OWNED_THRESHOLD + 8))
            .map(|i| format!("k{i}"))
            .collect::<Vec<_>>()
    );
}

#[test]
fn large_shared_shapes_answer_through_the_hash_index() {
    let mut p = Props::new();
    for i in 0..(INDEX_THRESHOLD * 2) {
        p.insert(format!("p{i}"), num(i as f64));
    }
    assert!(p.shape_is_shared());
    for i in 0..(INDEX_THRESHOLD * 2) {
        assert_eq!(p.slot_of(&format!("p{i}")), Some(i));
    }
    assert_eq!(p.slot_of("p"), None);
    assert_eq!(p.slot_of(&format!("p{}", INDEX_THRESHOLD * 2)), None);
}

#[test]
fn array_named_insert_displaces_the_element_at_its_slot() {
    let mut p = Props::new();
    p.mark_array();
    p.insert("length", num(0.0));
    let shape = p.shape();
    for n in 0..3 {
        p.insert(n.to_string(), num(n as f64));
    }
    p.unpack_elements();
    assert_eq!(p.shape(), shape, "elements never transition an array shape");
    assert_eq!(p.slot_of("length"), Some(0));
    p.insert("tag", num(9.0));
    assert_ne!(p.shape(), shape);
    assert_eq!(p.slot_of("tag"), Some(1));
    for n in 0..3 {
        assert_eq!(value_of(&p, &n.to_string()), n as f64);
        assert!(p.slot_of(&n.to_string()).unwrap() >= 2);
    }
    assert_eq!(keys(&p), ["0", "1", "2", "length", "tag"]);
    let entries: Vec<(String, f64)> = p
        .iter()
        .map(|(k, v)| {
            (
                k.to_string(),
                match v.value() {
                    Value::Num(n) => n,
                    _ => unreachable!(),
                },
            )
        })
        .collect();
    assert_eq!(
        entries,
        [
            ("length".to_string(), 0.0),
            ("tag".to_string(), 9.0),
            ("0".to_string(), 0.0),
            ("1".to_string(), 1.0),
            ("2".to_string(), 2.0)
        ]
    );
    // Removing an element leaves the shape alone; removing a named key detaches.
    let named = p.shape();
    assert!(p.remove("1"));
    assert_eq!(p.shape(), named);
    assert_eq!(keys(&p), ["0", "2", "length", "tag"]);
    assert!(p.remove("tag"));
    assert_ne!(p.shape(), named);
    assert_eq!(keys(&p), ["0", "2", "length"]);
    assert_eq!(value_of(&p, "2"), 2.0);
}

#[test]
fn far_indices_become_named_keys_on_arrays() {
    let mut p = Props::new();
    p.mark_array();
    p.insert("length", num(0.0));
    let shape = p.shape();
    p.insert("100000", num(5.0));
    assert_ne!(p.shape(), shape);
    assert_eq!(value_of(&p, "100000"), 5.0);
    assert_eq!(
        keys(&p),
        ["length", "100000"],
        "named keys stay in insertion order"
    );
    assert_eq!(
        p.ordered_keys()
            .iter()
            .map(|k| k.to_string())
            .collect::<Vec<_>>(),
        ["100000", "length"]
    );
}

#[test]
fn truncation_removes_named_and_element_indices_in_one_pass() {
    let mut p = Props::new();
    p.mark_array();
    p.insert("length", num(0.0));
    for n in 0..5 {
        p.insert(n.to_string(), num(n as f64));
    }
    p.insert("name", num(7.0));
    p.insert("500", num(8.0));
    let shape = p.shape();
    p.remove_indices_from(2);
    assert_ne!(p.shape(), shape, "a named index key was removed");
    assert_eq!(keys(&p), ["0", "1", "length", "name"]);
    assert_eq!(value_of(&p, "1"), 1.0);
    assert_eq!(value_of(&p, "name"), 7.0);
    assert!(p.get("500").is_none());
    assert!(p.get("3").is_none());
    p.insert("3", num(3.0));
    assert_eq!(keys(&p), ["0", "1", "3", "length", "name"]);
}

#[test]
fn an_array_filled_in_any_order_keeps_one_word_per_element() {
    for order in [vec![4, 3, 2, 1, 0], vec![0, 2, 4, 1, 3], vec![200, 7, 0]] {
        let mut p = Props::new();
        p.mark_array();
        p.insert("length", num(0.0));
        let shape = p.shape();
        for &n in &order {
            assert!(p.get(&n.to_string()).is_none());
            p.insert(n.to_string(), num(n as f64));
        }
        assert_eq!(p.shape(), shape);
        assert!(p.elems.packed_is_some());
        let mut sorted = order.clone();
        sorted.sort_unstable();
        let mut want: Vec<String> = sorted.iter().map(ToString::to_string).collect();
        want.push("length".into());
        assert_eq!(keys(&p), want);
        for n in order {
            assert_eq!(p.slot_of(&n.to_string()), None);
            assert_eq!(value_of(&p, &n.to_string()), n as f64);
        }
    }
}

#[test]
fn an_element_far_out_is_placed_when_the_length_says_that_it_comes() {
    let fill = |length: f64, first: u32| {
        let mut p = Props::new();
        p.mark_array();
        p.insert("length", num(length));
        p.insert(first.to_string(), num(1.0));
        assert_eq!(value_of(&p, &first.to_string()), 1.0);
        assert!(p.get("5").is_none());
        p.insert("5", num(2.0));
        assert_eq!(value_of(&p, "5"), 2.0);
        assert_eq!(value_of(&p, &first.to_string()), 1.0);
        p.elems.packed_ref().map(<[_]>::len)
    };
    assert_eq!(fill(1000.0, 999), Some(1000));
    assert_ne!(fill(0.0, 999), Some(1000));
    assert_ne!(fill(4e9, 3_000_000_000), Some(3_000_000_001));
}

#[test]
fn a_truncation_keeps_index_names_below_it() {
    let mut p = Props::new();
    p.mark_array();
    p.insert("length", num(0.0));
    p.insert("0", num(0.0));
    p.insert("500", num(5.0));
    p.insert("3", num(3.0));
    p.insert("900", num(9.0));
    p.remove_indices_from(600);
    assert_eq!(value_of(&p, "3"), 3.0);
    assert_eq!(value_of(&p, "500"), 5.0);
    assert!(p.get("900").is_none());
    p.remove_indices_from(4);
    assert_eq!(value_of(&p, "3"), 3.0);
    assert!(p.get("500").is_none());
    p.unpack_elements();
    assert_eq!(value_of(&p, "0"), 0.0);
    assert_eq!(value_of(&p, "3"), 3.0);
}

#[test]
fn cloning_an_owned_shape_gives_each_map_its_own_key_list() {
    let a = own_shape(&["x", "z"]);
    let mut b = a.clone();
    assert_ne!(a.shape(), b.shape());
    assert_eq!(keys(&b), ["x", "z"]);
    b.insert("q", num(2.0));
    assert_eq!(keys(&a), ["x", "z"]);
    assert_eq!(keys(&b), ["x", "z", "q"]);
    assert_eq!(a.slot_of("q"), None);
    // Shared shapes clone by reference.
    let mut c = Props::new();
    c.insert("x", num(1.0));
    let d = c.clone();
    assert_eq!(c.shape(), d.shape());
    assert!(d.shape_is_shared());
}

#[test]
fn instantiate_plain_keeps_the_template_shape() {
    let mut template = Props::new();
    template.insert("a", num(0.0));
    template.insert("b", num(0.0));
    let inst = template.instantiate_plain([Value::Num(1.0), Value::Num(2.0)].into_iter());
    assert_eq!(inst.shape(), template.shape());
    assert_eq!(value_of(&inst, "a"), 1.0);
    assert_eq!(value_of(&inst, "b"), 2.0);
    assert_eq!(keys(&inst), ["a", "b"]);
}

#[test]
fn shared_shapes_store_one_key_each_and_materialise_lists_on_demand() {
    // A shape allocation must not grow back toward a flat key list per shape.
    assert!(std::mem::size_of::<super::Shape>() <= 80);
    // Checked on this map's own shape chain rather than by diffing whole-table censuses, so
    // nothing else touching the shape table can disturb it.
    fn flat_lists(p: &Props) -> Vec<usize> {
        let leaf = p.shape_rc.as_ref().expect("a shared shape");
        leaf.chain()
            .filter(|(s, _)| s.flat_built())
            .map(|(s, _)| s.len())
            .collect()
    }
    let mut p = Props::new();
    let names: Vec<String> = (0..OWNED_THRESHOLD)
        .map(|i| format!("chain{i}_{}", std::process::id()))
        .collect();
    for (i, k) in names.iter().enumerate() {
        p.insert(k.clone(), num(i as f64));
        // Lookups (hits and misses) build no list for a shape still answered by a chain scan.
        assert_eq!(p.slot_of(k), Some(i));
        assert_eq!(p.slot_of(&names[0]), Some(0));
        assert_eq!(p.slot_of("absent"), None);
    }
    {
        // One shared shape per insert, each storing only its own key.
        let leaf = p.shape_rc.as_ref().expect("a shared shape");
        assert!(!leaf.owned());
        let chain: Vec<_> = leaf.chain().collect();
        assert_eq!(chain.len(), OWNED_THRESHOLD);
        for (depth, (s, key)) in chain.iter().enumerate() {
            assert_eq!(s.len(), OWNED_THRESHOLD - depth);
            assert_eq!(&***key, names[OWNED_THRESHOLD - 1 - depth].as_str());
        }
    }
    // The existence check before each insert spends no index budget, so the intermediates an
    // object grows through never get a key list (nor an index).
    assert_eq!(
        flat_lists(&p),
        Vec::<usize>::new(),
        "growing a chain materialises no key list"
    );
    assert_eq!(keys(&p), names);
    assert_eq!(
        flat_lists(&p),
        vec![OWNED_THRESHOLD],
        "iterating materialises the leaf's list only"
    );
    // The materialised list answers the same lookups.
    for (i, k) in names.iter().enumerate() {
        assert_eq!(p.slot_of(k), Some(i));
    }
    assert_eq!(p.slot_of("absent"), None);
}

#[test]
fn chain_shapes_answer_key_at_and_special_slots_without_a_list() {
    let mut p = Props::new();
    p.insert("a", num(1.0));
    p.insert("length", num(2.0));
    p.insert("b", num(3.0));
    p.insert("prototype", num(4.0));
    let s = p.shape_rc.as_ref().unwrap();
    assert_eq!(s.len(), 4);
    assert_eq!(&**s.key_at(0), "a");
    assert_eq!(&**s.key_at(1), "length");
    assert_eq!(&**s.key_at(3), "prototype");
    assert_eq!(s.last_key().map(|k| &**k), Some("prototype"));
    assert_eq!(p.slot_of("length"), Some(1));
    assert_eq!(p.prototype_slot(), Some(3));
    // The shape after a delete carries the memos and the full ordered list, as an owned one does.
    assert!(p.remove("a"));
    let owned = own_shape(&["length", "b", "prototype"]);
    assert_eq!(keys(&owned), keys(&p));
    assert_eq!((owned.slot_of("length"), owned.prototype_slot()), (Some(0), Some(2)));
    assert_eq!(keys(&p), ["length", "b", "prototype"]);
    assert_eq!(p.slot_of("length"), Some(0));
    assert_eq!(p.prototype_slot(), Some(2));
    // Cloning a map on a shared chain shape shares the shape; iterating the clone builds the
    // list once for both.
    let mut q = Props::new();
    q.insert("a", num(1.0));
    q.insert("length", num(2.0));
    let r = q.clone();
    assert_eq!(q.shape(), r.shape());
    assert_eq!(keys(&r), ["a", "length"]);
    assert_eq!(r.slot_of("length"), Some(1));
    assert_eq!(r.slot_of("a"), Some(0));
}

#[test]
fn dictionary_sized_objects_index_every_key_through_growth_and_deletes() {
    let n = 5000;
    let mut p = Props::new();
    for i in 0..n {
        p.insert(format!("k{i}").as_str(), num(i as f64));
    }
    for i in 0..n {
        assert_eq!(p.slot_of(&format!("k{i}")), Some(i));
    }
    assert_eq!(p.slot_of("k5000"), None);
    for i in (0..n).step_by(3) {
        assert!(p.remove(&format!("k{i}")));
    }
    for i in 0..n {
        let key = format!("k{i}");
        if i % 3 == 0 {
            assert!(p.get(&key).is_none());
        } else {
            assert_eq!(value_of(&p, &key), i as f64);
        }
    }
    p.insert("k0", num(-1.0));
    assert_eq!(value_of(&p, "k0"), -1.0);
    assert_eq!(keys(&p).last().map(String::as_str), Some("k0"));
}

#[test]
fn keys_colliding_under_the_old_hash_keep_order_and_insert_in_linear_time() {
    use crate::fasthash::tests::{OldFx, old_colliding_keys};
    use std::time::{Duration, Instant};
    let hostile = old_colliding_keys(&OldFx::default(), 20_000);
    let benign: Vec<String> = (0..hostile.len())
        .map(|i| format!("benign-{i:05}"))
        .collect();
    let time = |ks: &[String]| {
        let start = Instant::now();
        let mut props = Props::default();
        for (i, k) in ks.iter().enumerate() {
            props.insert(k.as_str(), num(i as f64));
        }
        for (i, k) in ks.iter().enumerate() {
            assert_eq!(value_of(&props, k), i as f64);
        }
        assert_eq!(keys(&props), ks);
        start.elapsed()
    };
    let (hostile, benign) = (time(&hostile), time(&benign));
    assert!(
        hostile < benign * 20 + Duration::from_millis(50),
        "hostile {hostile:?} vs benign {benign:?}"
    );
}

fn names(n: usize, tag: &str) -> Vec<String> {
    (0..n).map(|i| format!("{tag}{i}")).collect()
}

#[test]
fn shapes_far_past_the_index_threshold_keep_order_and_slots_while_growing() {
    let mut p = Props::new();
    let names = names(600, "grow_");
    for (i, k) in names.iter().enumerate() {
        p.insert(k.clone(), num(i as f64));
        if i % 7 == 0 {
            for (j, earlier) in names[..=i].iter().enumerate().step_by(5) {
                assert_eq!(p.slot_of(earlier), Some(j), "{earlier} after {i} inserts");
            }
            assert_eq!(p.slot_of("grow_missing"), None);
        }
    }
    assert_eq!(keys(&p), names);
    for (i, k) in names.iter().enumerate() {
        assert_eq!(value_of(&p, k), i as f64);
    }
}

#[test]
fn delete_then_readd_reorders_keys_and_slots_on_a_large_shape() {
    let mut p = Props::new();
    let mut names = names(40, "del_");
    for (i, k) in names.iter().enumerate() {
        p.insert(k.clone(), num(i as f64));
    }
    for k in ["del_3", "del_20", "del_39"] {
        assert!(p.remove(k));
        names.retain(|n| n != k);
        assert_eq!(p.slot_of(k), None);
        for (slot, n) in names.iter().enumerate() {
            assert_eq!(p.slot_of(n), Some(slot));
        }
    }
    p.insert("del_3", num(-1.0));
    names.push("del_3".into());
    assert_eq!(keys(&p), names);
    assert_eq!(p.slot_of("del_3"), Some(names.len() - 1));
    assert_eq!(value_of(&p, "del_3"), -1.0);
    for (slot, n) in names.iter().enumerate() {
        assert_eq!(p.slot_of(n), Some(slot));
    }
}

#[test]
fn owned_shape_index_survives_interleaved_appends_and_removals() {
    let mut p = Props::new();
    let mut live: Vec<String> = Vec::new();
    for i in 0..(OWNED_THRESHOLD * 4) {
        let k = format!("own_{i}");
        p.insert(k.clone(), num(i as f64));
        live.push(k);
        if i % 9 == 4 {
            let victim = live.remove(i % live.len());
            assert!(p.remove(&victim));
            assert_eq!(p.slot_of(&victim), None);
        }
        let probe = &live[i % live.len()];
        assert_eq!(format!("own_{}", value_of(&p, probe)), *probe);
    }
    assert_eq!(keys(&p), live);
    assert!(live.windows(2).all(|n| p.slot_of(&n[0]) < p.slot_of(&n[1])));
}

#[test]
fn names_of_indices_are_told_from_others() {
    for (name, n) in [("0", 0), ("7", 7), ("10", 10), ("999999999", 999_999_999), ("4294967294", u32::MAX - 1)] {
        assert_eq!(crate::value::canonical_index(name), Some(n));
        assert_eq!(super::shapes::index_key(n as usize).as_ref(), name);
        assert_eq!(super::shapes::index_text(n as usize).as_str(), name);
    }
    for name in ["", "00", "01", "1a", "-1", "4294967295", "4294967296", "9999999999", "10000000000", "1.5", "\u{661}"] {
        assert_eq!(crate::value::canonical_index(name), None, "{name}");
    }
}

#[test]
fn deletes_from_a_dictionary_leave_the_others_where_they_are() {
    const N: usize = OWNED_THRESHOLD * 4;
    for number in [false, true] {
        let name = |i: usize| if number { format!("{}", 100_000 + i * 7) } else { format!("gap_{i}") };
        let mut p = Props::new();
        for i in 0..N {
            p.insert(name(i), num(i as f64));
        }
        let (last, len) = (p.slot_of(&name(N - 1)), p.named_len());
        for i in 0..N / 4 {
            let shape = p.shape();
            assert!(p.remove(&name(i)) && !p.remove(&name(i)));
            assert_ne!(p.shape(), shape);
        }
        assert_eq!((p.slot_of(&name(N - 1)), p.named_len()), (last, len));
        p.insert(name(0), num(-1.0));
        let left: Vec<String> = (N / 4..N).map(name).collect();
        let (own, listed) = (p.clone(), p.keys());
        assert_eq!(own.keys(), listed);
        assert_eq!(listed.iter().take(left.len()).map(|k| k.to_string()).collect::<Vec<_>>(), left);
        assert_eq!(p.iter().count(), left.len() + 1);
        assert_eq!(p.ordered_keys().first().map(|k| k.to_string()), Some(name(if number { 0 } else { N / 4 })));
        for i in N / 4..N {
            assert!(p.remove(&name(i)));
        }
        assert_eq!((p.named_len(), value_of(&p, &name(0))), (1, -1.0));
        assert_eq!(value_of(&own, &name(N / 2)), (N / 2) as f64);
    }
}

#[test]
fn cloning_an_owned_shape_object_keeps_lookups_independent() {
    let mut p = Props::new();
    for i in 0..(OWNED_THRESHOLD + 4) {
        p.insert(format!("c{i}"), num(i as f64));
    }
    let mut q = p.clone();
    q.insert("only_q", num(1.0));
    q.remove("c0");
    assert_eq!(p.slot_of("c0"), Some(0));
    assert_eq!(p.slot_of("only_q"), None);
    assert_eq!(q.slot_of("c0"), None);
    assert_eq!(value_of(&q, "c1"), 1.0);
    assert_eq!(value_of(&q, "only_q"), 1.0);
}

#[test]
fn inserting_an_existing_key_on_a_large_shared_shape_overwrites() {
    let mut p = Props::new();
    for i in 0..(INDEX_THRESHOLD * 3) {
        p.insert(format!("e{i}"), num(i as f64));
    }
    let shape = p.shape();
    for round in 0..6 {
        p.insert("e10", num(100.0 + round as f64));
    }
    assert_eq!(p.shape(), shape);
    assert_eq!(value_of(&p, "e10"), 105.0);
    assert_eq!(p.slot_of("e10"), Some(10));
}

// 64-bit malloc-class budget; 32-bit layouts are smaller (`Props` is 28 bytes there).
#[cfg(target_pointer_width = "64")]
#[test]
fn object_header_fits_the_96_byte_malloc_class() {
    use std::mem::size_of;
    assert_eq!(size_of::<super::EntryVec>(), 16);
    assert_eq!(size_of::<crate::value::Props>(), 40);
    assert_eq!(size_of::<crate::value::Exotic>(), 1);
    assert_eq!(size_of::<crate::value::Callable>(), 16);
    assert!(size_of::<crate::value::Object>() <= 72);
}
