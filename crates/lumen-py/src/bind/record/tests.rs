use crate::bind::{module_object, Interp};

#[lumen_bind::module(name = "vectors")]
mod vectors {
    use crate::bind::Value;
    use crate::object::Kind;

    #[record]
    pub struct Vector {
        x: f64,
        y: f64,
        z: f64,
    }

    #[record]
    pub struct Reordered {
        z: f64,
        x: f64,
        y: f64,
    }

    #[record]
    pub struct Pair {
        x: f64,
        y: f64,
    }

    #[op]
    pub fn first(p: Vector) -> f64 {
        p.x
    }

    #[op]
    pub fn permuted(p: Reordered) -> f64 {
        p.z
    }

    #[op]
    pub fn echo(p: Vector) -> Vector {
        p
    }

    #[op]
    pub fn pair(p: Pair) -> Pair {
        p
    }

    #[op]
    pub fn compact(p: &Value) -> bool {
        let Value::Obj(o) = p else { return false };
        let Kind::Dict(d) = &o.kind else { return false };
        d.borrow().row().is_some()
    }
}

fn python(src: &str) {
    let mut it = Interp::new();
    assert!(module_object::<vectors::Module>(&mut it).is_ok());
    let code = it.run_source(src, "<records>");
    assert_eq!(code, 0, "{}", String::from_utf8_lossy(&it.out));
}

#[test]
fn promotion_keeps_keys_aliases_types_and_order() {
    python(
        r#"
from vectors import *
key = ''.join(['', 'x'])
d = {key: 9007199254740993, 'y': -0.0, 'z': -7}
alias = d
it = iter(d)
r = echo(d)
assert compact(d) and compact(r)
assert type(r) is dict and type(r['x']) is float
assert alias is d and alias['x'] == 9007199254740993
assert type(d['x']) is int and str(d['y']) == '-0.0'
assert next(it) is key and list(it) == ['y', 'z']
assert list(d) == ['x', 'y', 'z']
assert not compact(d)
assert d == {key: 9007199254740993, 'y': 0, 'z': -7}
assert echo(d) == r
alias['x'] = 1.5
alias['y'] = 999999999999999999
assert compact(d) and d['x'] == 1.5 and d['y'] == 999999999999999999
alias['w'] = 4
assert compact(d) and d['w'] == 4
alias['extra'] = 1
assert not compact(d) and list(d) == ['x', 'y', 'z', 'w', 'extra']
del d[key]
assert key not in d
d = {'x': 2, 'y': 4}
assert compact(d)
d['z'] = 5
assert compact(d) and echo(d) == {'x': 2, 'y': 4, 'z': 5}
d['y'] = None
assert not compact(d) and 'y' in d and d['y'] is None
del d['y']
assert 'y' not in d
d['y'] = d
assert d['y'] is d
d.clear()
assert not d
"#,
    );
}

#[test]
fn no_speculative_user_code_or_missing_value_coercion() {
    python(
        r#"
from vectors import *
calls = []
class D(dict):
    def __getitem__(self, k):
        calls.append(k)
        return super().__getitem__(k) + 10
p = D(x=1, y=2, z=3)
assert echo(p) == {'x': 11, 'y': 12, 'z': 13}
assert calls == ['x', 'y', 'z']
class N:
    def __float__(self):
        calls.append('float')
        p['y'] = 9
        return 2.5
p = {'x': N(), 'y': 1, 'z': 3}
assert echo(p)['y'] == 9
assert calls == ['x', 'y', 'z', 'float']
assert not compact(p)
for d in ({'x': 1, 'y': 2}, {'x': None, 'y': 2, 'z': 3}):
    try:
        echo(d)
    except TypeError:
        pass
    else:
        raise AssertionError('missing or None field was accepted')
p = {'x': 1, 'y': 2, 'z': 3}
assert first(p) == 1
class K:
    def __hash__(self):
        return hash('x')
    def __eq__(self, k):
        calls.append('eq')
        return k == 'x'
assert p[K()] == 1
assert calls.count('eq') == 1
class Attr:
    @property
    def x(self):
        calls.append('x')
        self.y = 88
        return 7
    z = 5
assert echo(Attr()) == {'x': 7, 'y': 88, 'z': 5}
assert calls.count('x') == 2
class Broken:
    def __getattribute__(self, name):
        raise RuntimeError(name)
try:
    echo(Broken())
except RuntimeError as e:
    assert str(e) == 'x'
else:
    raise AssertionError('hook did not run')
"#,
    );
}

#[test]
fn hot_subscript_and_attribute_sites_recheck_storage_and_callee() {
    python(
        r#"
from vectors import *
class P:
    pass
p = P()
p.z = 3
p.x = 1
p.y = 2
assert echo(p)['x'] == 1 and compact(p.__dict__)
d = echo(p)
def field(p, v):
    p.x = v
    return p.x
def index(d, k, v):
    d[k] = v
    return d[k]
def via(f, obj):
    return f(obj)
def hot(p, d):
    for i in range(3000):
        v = float(i) if i & 1 else i
        assert field(p, v) == v
        assert index(d, 'x', v) == v
        assert via(first, d) == v
        assert via(permuted, d) == 3
hot(p, d)
assert compact(p.__dict__) and compact(d)
def conditional(q, choose_x, v):
    q['x' if choose_x else 'y'] = v
    return q['y' if choose_x else 'x']
q = echo(d)
q['x'], q['y'] = 0, 0
for i in range(1, 3001):
    assert conditional(q, i & 1, i) == i - 1
assert compact(q) and q['x'] == 2999 and q['y'] == 3000
for v in (9007199254740993, 1.5, -0.0, -9223372036854775807):
    assert field(p, v) == v and type(p.x) is type(v)
    assert index(d, 'z', v) == v and type(d['z']) is type(v)
# Revisit the hot sites with longer keys at different addresses and a
# non-ASCII key. A failed identity check must still run regular equality.
for key in ('long_name', 'é'):
    q = echo(d)
    other = ''.join([key, ''])
    q[key] = 45
    assert compact(q)
    assert index(q, other, 64) == 64
    assert len(q) == 4 and q[key] == 64 and list(q)[3] is key
    assert not compact(q)
    assert index(q, 'x', 81) == 81 and q['x'] == 81
assert index(d, 'y', None) is None and not compact(d)
assert field(p, []) == [] and not compact(p.__dict__)
p.x = 12
assert echo(p)['x'] == 12
P.x = property(lambda s: 14)
assert echo(p)['x'] == 14
try:
    field(p, 22)
except AttributeError:
    pass
else:
    raise AssertionError('descriptor bypassed')
del P.x
assert field(p, 23) == 23
d = {'z': 3, 'x': 1, 'y': 2}
assert first(d) == 1 and compact(d)
del d['x']
assert index(d, 'x', 77) == 77
assert list(d) == ['z', 'y', 'x']
"#,
    );
}

#[test]
fn hot_stores_honor_live_versions_watchers_and_key_classes() {
    python(
        r#"
from vectors import *
import _testcapi as capi
import gc
def store(d, k, v):
    d[k] = v
    return d[k]
d = echo({'x': 1, 'y': 2, 'z': 3})
for i in range(3000):
    assert store(d, 'x', i) == i
assert compact(d)
ver = capi.dict_get_version(d)
store(d, 'x', 2999)
assert capi.dict_get_version(d) == ver
store(d, 'x', 2999.)
assert capi.dict_get_version(d) != ver
store(d, 'x', 0.)
ver = capi.dict_get_version(d)
store(d, 'x', -0.)
assert capi.dict_get_version(d) != ver
assert compact(d) and str(d['x']) == '-0.0'
gc.collect()
assert compact(d) and d['z'] == 3
watcher = capi.add_dict_watcher(0)
try:
    capi.watch_dict(watcher, d)
    store(d, 'x', 2)
    store(d, 'w', 4)
    del d['z']
    assert capi.get_dict_watcher_events() == ['mod:x:2', 'new:w:4', 'del:z']
    capi.unwatch_dict(watcher, d)
finally:
    capi.clear_dict_watcher(watcher)
class Special(str):
    def __hash__(self):
        return hash('x')
    def __eq__(self, other):
        return False
d = echo({'x': 1, 'y': 2, 'z': 3})
k = Special('x')
assert store(d, k, 19) == 19
assert d['x'] == 1 and len(d) == 4 and d[k] == 19
"#,
    );
}

#[test]
fn changing_feedback_leaves_existing_records_and_copies_independent() {
    let mut it = Interp::new();
    assert!(module_object::<vectors::Module>(&mut it).is_ok());
    for (enabled, src) in [
        (
            true,
            r#"
import vectors as v
v.original = v.echo({'x': 1, 'y': 2, 'z': 3})
assert v.compact(v.original)
"#,
        ),
        (
            false,
            r#"
import vectors as v
a = v.original
assert v.compact(a)
b = v.echo(a)
assert not v.compact(b)
a['z'] = 22
assert b['z'] == 3
v.copy = a.copy()
a.update({'z': 33})
assert v.copy['z'] == 22
assert a.popitem() == ('z', 33)
assert list(a) == ['x', 'y']
"#,
        ),
        (
            true,
            r#"
import vectors as v
assert v.echo(v.copy)['z'] == 22 and v.compact(v.copy)
assert v.original.setdefault('z', 5) == 5
assert v.echo(v.original)['z'] == 5
assert list(v.copy.items()) == [('x', 1), ('y', 2), ('z', 22)]
"#,
        ),
    ] {
        it.set_record_specialization(enabled);
        let code = it.run_source(src, "<record-toggle>");
        assert_eq!(code, 0, "{}", String::from_utf8_lossy(&it.out));
    }
}
