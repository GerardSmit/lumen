# PEP 750 template strings: values, fields, conversions, format specs and concatenation.
from string.templatelib import Template, Interpolation, convert

name = "Python"
t = t"Hello, {name}"
print(type(t), type(t).__module__, type(t).__qualname__)
print(repr(t))
print(t.strings, t.interpolations, t.values)
print(list(t))

value = 42
for x in (
    t"Value: {value=}",
    t"Value: {value=:.2f}",
    t"Value: {value=!s}",
    t"Value: { value = }",
    t"{ value !r}",
    t"{value:{value}>{3}}",
    t"{value!a:>{2 + 3}}",
):
    print(x.strings, [(i.value, i.expression, i.conversion, i.format_spec) for i in x.interpolations])

print(repr(t"Hello"))
print(repr(t""))
print(t"a" t"{name}" t"b{value}")
print(t"{name}{value}")
print(t"x" + t"{name}y")
print(t"{name}" + t"{value}")

try:
    t"x" + "y"
except TypeError as e:
    print(e)
try:
    "y" + t"x"
except TypeError as e:
    print(e)

print(rt"{name}\n".strings, tr"\d".strings)


def f():
    return t"""
  {name}
"""


print(f().strings)
print(list(t"{name}{value}"), list(t""), list(t"a{name}"))

# The format spec is evaluated eagerly; nested fields render like an f-string's.
width = 6
print(t"{3.14159:{width}.{2}f}".interpolations[0].format_spec)


def render(tmpl):
    out = []
    for p in tmpl:
        if isinstance(p, str):
            out.append(p)
        else:
            out.append(format(convert(p.value, p.conversion), p.format_spec))
    return "".join(out)


print(render(t"a{value:04}b{name!r}c{name!s:>8}"))
print(convert(1, None), convert("x", "r"), convert("\xe9", "a"), convert(2, "s"))
try:
    convert(1, "z")
except ValueError as e:
    print(e)

# Evaluation order and side effects happen when the literal is evaluated.
log = []


def g(v):
    log.append(v)
    return v


tt = t"{g(1)}-{g(2)}"
print(log, tt.values)

# Identity-based equality and hashing.
a = t"x"
print(a == a, a == t"x", hash(a) == hash(a))
