# string.templatelib.Template / Interpolation constructors, pickling and pattern matching.
from string.templatelib import Template, Interpolation
import pickle

print(Template("a", "b", Interpolation(1, "x"), Interpolation(2)))
print(Template())
print(Template(Interpolation(1)))
i = Interpolation(1, "x", "r", "spec")
print(i, i.value, i.expression, i.conversion, i.format_spec)
print(Interpolation(value=5, expression="e", conversion="s", format_spec=">3"))
print(Interpolation.__match_args__)
match i:
    case Interpolation(v, e, c, f):
        print("match", v, e, c, f)
print(i.__reduce__())
for bad in (dict(conversion="z"), dict(conversion=1), dict(conversion="rr")):
    try:
        Interpolation(1, **bad)
    except (ValueError, TypeError) as e:
        print(type(e).__name__, e)
try:
    Template(1)
except TypeError as e:
    print(e)
try:
    Template(x="a")
except TypeError as e:
    print(e)

name, value = "n", 3
t = t"a{name}b{value!r:>4}c"
r = pickle.loads(pickle.dumps(t))
print(type(r).__name__, r.strings, r.interpolations)
ri = pickle.loads(pickle.dumps(t.interpolations[1]))
print(ri)
print(Template[int], Interpolation[str])
for cls in (Template, Interpolation):
    try:
        class Sub(cls):
            pass
    except TypeError as e:
        print("no subclass:", cls.__name__)
it = iter(t)
print(iter(it) is it, type(it).__name__, list(it))
