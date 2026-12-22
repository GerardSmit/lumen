//! What a class reports to a host's collector.

use std::any::Any;

use lumen_bind::{class, Class, Trace, Visit};

struct Held(u32);

impl Trace for Held {
    fn trace(&self, v: &mut dyn Visit) {
        v.edge(&self.0);
    }
    fn clear(&mut self) {
        self.0 = 0;
    }
}

#[class]
struct Holder {
    held: Vec<Held>,
    label: String,
}

#[class(extends = Holder)]
struct Special {
    base: Holder,
    own: Held,
}

#[derive(Default)]
struct Found(Vec<u32>);

impl Visit for Found {
    fn edge(&mut self, target: &dyn Any) {
        self.0.extend(target.downcast_ref::<u32>());
    }
}

#[test]
fn a_subclass_reports_what_its_base_holds() {
    let mut x = Special { base: Holder { held: vec![Held(1), Held(2)], label: "kept".into() }, own: Held(3) };
    let mut found = Found::default();
    x.gc_trace(&mut found);
    assert_eq!(found.0, [1, 2, 3]);
    x.gc_clear();
    assert_eq!((x.base.held.len(), x.own.0, x.base.label.as_str()), (0, 0, "kept"));
}
