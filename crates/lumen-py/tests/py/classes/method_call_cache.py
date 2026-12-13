# Method calls (LOAD_METHOD / CALL_METHOD) and the attribute caches: shadowing, class changes,
# __class__ assignment, attribute hooks and type-cache clearing.
import math
class A:
    def __init__(self): self.x = 1
    def m(self, y): return self.x + y
    @staticmethod
    def s(y): return y * 2
    @classmethod
    def c(cls, y): return (cls.__name__, y)
a = A()
print(a.m(2), a.s(3), a.c(4), A.s(5), A.c(6), A.m(a, 7))
a.f = lambda z: z + 100
print(a.f(1))
l = []
l.append(1); l.extend([2, 3]); print(l, "a,b".split(","), math.sqrt(16.0))
class B(A):
    def m(self, y): return super().m(y) * 10
print(B().m(1))
try:
    a.nope()
except AttributeError as e:
    print(e)
try:
    a.x()
except TypeError as e:
    print(e)
try:
    a.m()
except TypeError as e:
    print(e)
class G:
    def __getattr__(self, n): return lambda *a: (n, a)
print(G().foo(1, 2))
A.m = lambda self, y: -y
print(a.m(3))
print((1).bit_length(), (1.5).is_integer(), "x".upper())
d = {"a": 1}
print(d.get("a"), d.get("b", 2))
class B:
    def m(self): return "B.m"
class S(B):
    pass
s = S()
def call(o):
    return o.m()
def get(o):
    return o.x
r = []
for i in range(6):
    if i == 2:
        B.m = lambda self: "new B.m"
    if i == 3:
        S.m = lambda self: "S.m"
    if i == 4:
        s.m = lambda: "inst m"
    if i == 5:
        del s.m
        del S.m
    r.append(call(s))
print(r)
class P:
    def __init__(self): self.x = 1
p = P()
r = []
for i in range(6):
    if i == 2:
        p.x = 2
    if i == 3:
        P.x = property(lambda self: "prop")
    if i == 4:
        del P.x
    if i == 5:
        p.__class__ = type("Q", (), {"x": 9})
        del p.x
    r.append(get(p))
print(r)
class D:
    pass
d = D()
r = []
for i in range(4):
    try:
        r.append(get(d))
    except AttributeError as e:
        r.append("AE")
    if i == 1:
        d.x = 5
    if i == 2:
        D.__getattribute__ = lambda self, n: "hook"
print(r)
import sys
for i in range(3):
    if i == 1:
        sys._clear_type_cache()
        B.m = lambda self: "after clear"
    print(call(s))
l = [3, 1, 2]
for i in range(3): l.append(i)
print(l, [x.upper() for x in "ab"])
