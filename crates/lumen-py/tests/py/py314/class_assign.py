# __class__ assignment and types.FunctionType().
import types


class A:
    def who(self):
        return "A"


class B:
    def who(self):
        return "B"


a = A()
a.x = 1
a.__class__ = B
print(type(a).__name__, a.who(), a.x, isinstance(a, B))


class S1:
    __slots__ = ("p", "q")


class S2:
    __slots__ = ("p", "q")


class S3:
    __slots__ = ("r",)


s = S1()
s.p = 5
s.__class__ = S2
print(type(s).__name__, s.p)
for bad in (S3, int, 5):
    try:
        s.__class__ = bad
    except TypeError as e:
        print("TypeError", e)


def add(a, b=10, *, c=100):
    return a + b + c


f = types.FunctionType(add.__code__, {"__builtins__": __builtins__}, "plus", (1,), None, {"c": 1000})
print(f.__name__, f(5), f(5, 6), f(5, 6, c=7))


def make():
    k = 3

    def inner():
        return k

    return inner


inner = make()
cell = types.CellType(42)
g = types.FunctionType(inner.__code__, globals(), closure=(cell,))
print(g())
try:
    types.FunctionType(inner.__code__, globals())
except TypeError as e:
    print("TypeError", e)
try:
    types.FunctionType(1, {})
except TypeError as e:
    print("TypeError", e)
