//! The Luau `lumen_bind` host: positional keywords, defaults, tuples as multiple returns,
//! 1-based `Index`, classes with `:` receivers, argument errors.

mod common;
use common::*;
use lumen_bind::{Index, NativeError, NativeResult};
use lumen_luau::bind::install_module;
use lumen_luau::obj::table;
use lumen_luau::{ops, Value};

#[lumen_bind::module(name = "demo")]
pub mod demo {
    use super::*;

    #[op]
    pub fn clamp(x: f64, #[kw] #[default(0.0)] lo: f64, #[kwonly] hi: f64) -> NativeResult<f64> {
        if lo > hi {
            return Err(NativeError::value_error("lo > hi"));
        }
        Ok(x.max(lo).min(hi))
    }

    #[op]
    pub fn divmod(a: i64, b: i64) -> (i64, i64, String) {
        (a.div_euclid(b), a.rem_euclid(b), "done".into())
    }

    #[op]
    pub fn nothing() {}

    #[op]
    pub fn pick(items: Vec<f64>, at: Index) -> Option<f64> {
        let i = at.resolve(items.len());
        (0..items.len() as i64).contains(&i).then(|| items[i as usize])
    }

    #[op]
    pub fn position(items: Vec<f64>, x: f64) -> Option<Index> {
        items.iter().position(|&y| y == x).map(|i| Index(i as i64))
    }

    #[op]
    pub fn nested() -> Vec<(i64, i64)> {
        vec![(1, 2), (3, 4)]
    }

    #[op]
    pub fn flag(b: bool, name: Option<String>) -> String {
        format!("{b}:{}", name.unwrap_or_else(|| "-".into()))
    }

    #[class]
    pub struct Counter {
        n: f64,
    }

    #[methods]
    impl Counter {
        #[constructor]
        fn new(#[default(0.0)] start: f64) -> Counter {
            Counter { n: start }
        }
        #[getter]
        fn value(&self) -> f64 {
            self.n
        }
        fn add(&mut self, k: f64) -> f64 {
            self.n += k;
            self.n
        }
        fn merge(&mut self, other: &Counter) {
            self.n += other.n;
        }
        #[proto(repr)]
        fn repr(&self) -> String {
            format!("Counter({})", self.n)
        }
        fn zero() -> Counter {
            Counter { n: 0.0 }
        }
    }
}

fn setup() -> lumen_luau::Runtime {
    let mut rt = rt();
    install_module::<demo::Module>(&mut rt, Some("demo")).unwrap();
    rt
}

#[test]
fn positional_keywords_and_defaults() {
    let rt = &mut setup();
    check(&ok(rt, "demo.clamp", &[n(5.0), n(1.0), n(3.0)]), &[n(3.0)]);
    check(&ok(rt, "demo.clamp", &[n(-5.0), Value::Nil, n(3.0)]), &[n(0.0)]);
    assert_eq!(err(rt, "demo.clamp", &[n(1.0), n(5.0), n(3.0)]), "lo > hi");
    assert_eq!(err(rt, "demo.clamp", &[n(1.0)]), "missing argument #3 to 'clamp' (number expected)");
    assert_eq!(
        err(rt, "demo.clamp", &[s("x"), n(1.0), n(2.0)]),
        "invalid argument #1 to 'clamp' (number expected, got string)"
    );
    // extra arguments are ignored, numeric strings convert
    check(&ok(rt, "demo.clamp", &[s("2"), n(1.0), n(3.0), n(99.0)]), &[n(2.0)]);
    check(&ok(rt, "demo.flag", &[Value::Nil]), &[s("false:-")]);
    check(&ok(rt, "demo.flag", &[n(0.0), s("x")]), &[s("true:x")]);
}

#[test]
fn tuples_are_multiple_returns() {
    let rt = &mut setup();
    check(&ok(rt, "demo.divmod", &[n(-7.0), n(2.0)]), &[n(-4.0), n(1.0), s("done")]);
    check(&ok(rt, "demo.nothing", &[]), &[]);
    let v = ok(rt, "demo.nested", &[]);
    assert_eq!(v.len(), 1);
    let outer = table(v[0].as_table().unwrap());
    assert_eq!(outer.len(), 2);
    let second = outer.get_int(2);
    let inner = table(second.as_table().unwrap());
    check(&[inner.get_int(1), inner.get_int(2)], &[n(3.0), n(4.0)]);
}

#[test]
fn one_based_index() {
    let rt = &mut setup();
    let items = lumen_luau::obj::new_table(lumen_luau::table::Table::from_array(vec![n(10.0), n(20.0), n(30.0)]));
    check(&ok(rt, "demo.pick", &[items.clone(), n(1.0)]), &[n(10.0)]);
    check(&ok(rt, "demo.pick", &[items.clone(), n(3.0)]), &[n(30.0)]);
    check(&ok(rt, "demo.pick", &[items.clone(), n(-1.0)]), &[n(30.0)]);
    check(&ok(rt, "demo.pick", &[items.clone(), n(0.0)]), &[Value::Nil]);
    check(&ok(rt, "demo.pick", &[items.clone(), n(4.0)]), &[Value::Nil]);
    check(&ok(rt, "demo.position", &[items.clone(), n(20.0)]), &[n(2.0)]);
    check(&ok(rt, "demo.position", &[items, n(99.0)]), &[Value::Nil]);
}

#[test]
fn classes_with_receivers() {
    let rt = &mut setup();
    let c = ok1(rt, "demo.Counter.new", &[n(5.0)]);
    check(&ok(rt, "typeof", std::slice::from_ref(&c)), &[s("Counter")]);
    check(&ok(rt, "type", std::slice::from_ref(&c)), &[s("userdata")]);
    let add = ops::index(rt, &c, &s("add")).unwrap();
    check(&rt.call(&add, &[c.clone(), n(2.0)]).unwrap(), &[n(7.0)]);
    let value = ops::index(rt, &c, &s("value")).unwrap();
    check(&rt.call(&value, std::slice::from_ref(&c)).unwrap(), &[n(7.0)]);
    check(&ok(rt, "tostring", std::slice::from_ref(&c)), &[s("Counter(7)")]);
    let d = ok1(rt, "demo.Counter.new", &[]);
    check(&rt.call(&value, std::slice::from_ref(&d)).unwrap(), &[n(0.0)]);
    let merge = ops::index(rt, &c, &s("merge")).unwrap();
    rt.call(&merge, &[d.clone(), c.clone()]).unwrap();
    check(&rt.call(&value, std::slice::from_ref(&d)).unwrap(), &[n(7.0)]);
    let z = ok1(rt, "demo.Counter.zero", &[]);
    check(&rt.call(&value, &[z]).unwrap(), &[n(0.0)]);

    // the receiver is argument #1, so a method's own arguments count from #2
    assert_eq!(
        rt.call(&add, &[c.clone(), s("x")]).unwrap_err().message(),
        "invalid argument #2 to 'add' (number expected, got string)"
    );
    assert_eq!(
        rt.call(&add, &[n(1.0), n(1.0)]).unwrap_err().message(),
        "invalid argument #1 to 'add' (Counter expected, got number)"
    );
    // merging a counter into itself needs two borrows of the same object
    assert_eq!(
        rt.call(&merge, &[c.clone(), c]).unwrap_err().message(),
        "invalid argument #1 to 'merge' (object is already in use)"
    );
}
