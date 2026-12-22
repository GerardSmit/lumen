//! Attribute sites that native code runs, when what they read changes: the attributes of a module and
//! callables that an instance keeps itself.

fn run(src: &str) {
    assert_eq!(lumen_py::vm::Interp::new().run_source(src, "<sites>"), 0);
}

#[test]
fn a_module_attribute_is_read_as_it_is_now() {
    run(r#"
import types
m = types.ModuleType("m")
m.step = lambda x: x + 1
m.size = 1

def calls(times):
    n = 0
    for i in range(times):
        n = m.step(n)
    return n
def reads(times):
    n = 0
    for i in range(times):
        n += m.size
    return n
def calls_until(at, times):
    n = 0
    for i in range(times):
        if i == at:
            m.step = lambda x: x + 100
        n = m.step(n)
    return n

assert calls(100000) == 100000 and reads(100000) == 100000
assert calls_until(99990, 100000) == 99990 + 1000
m.size = 2.5
assert reads(100000) == 250000.0
# Other entries before it move the attribute.
for k in range(40):
    setattr(m, f"a{k}", k)
del m.a0, m.step
m.step = lambda x: x + 2
assert calls(100000) == 200000
del m.size
try:
    reads(3)
except AttributeError as e:
    assert str(e) == "module 'm' has no attribute 'size'", str(e)
else:
    assert False
m.__getattr__ = lambda name: 7 if name == "size" else None
assert reads(100000) == 700000
m.size = 1
assert reads(100000) == 100000

class Watched(types.ModuleType):
    size = 5
    def __getattribute__(self, name):
        return 3 if name == "size" else super().__getattribute__(name)
plain, m = m, Watched("w")
assert reads(100000) == 300000
m = plain
assert reads(100000) == 100000
"#);
}

#[test]
fn a_callable_of_an_instance_is_called_without_it() {
    run(r#"
class Box:
    def grow(self, x):
        return x + self.by

def calls(b, times):
    n = 0
    for i in range(times):
        n = b.grow(n)
    return n
def own(b, times):
    n = 0
    for i in range(times):
        n = b.act(n)
    return n

a, b = Box(), Box()
a.by = 1
b.by = 2
b.grow = lambda x: x + 10
assert calls(a, 100000) == 100000
assert calls(b, 100000) == 1000000
assert calls(a, 100000) == 100000
del b.grow
assert calls(b, 100000) == 200000

a.act = lambda x: x + 3
assert own(a, 100000) == 300000
Box.act = lambda self, x: x + self.by
assert own(a, 100000) == 300000
assert own(b, 100000) == 200000
del a.act
assert own(a, 100000) == 100000
Box.act = property(lambda self: lambda x: x + 4)
a.__dict__["act"] = None
assert own(a, 100000) == 400000
"#);
}
