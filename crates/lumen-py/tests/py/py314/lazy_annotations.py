# PEP 649 / 749: annotations are evaluated lazily through __annotate__.
import annotationlib
import sys
from annotationlib import Format


def f(x: Undefined, y: int = 3) -> str:
    pass


print(callable(f.__annotate__), f.__annotate__.__name__)
try:
    f.__annotations__
except NameError as e:
    print("NameError", e)
Undefined = list
print(f.__annotations__)
print(f.__annotate__(Format.VALUE) == f.__annotations__)
try:
    f.__annotate__(Format.STRING)
except NotImplementedError:
    print("STRING not implemented by the compiler")


class C:
    a: int
    b: "str" = "x"
    if False:
        c: Missing
    else:
        d: float

    def m(self, other: C) -> C:
        pass


print(C.__annotations__)
print("__annotations__" in C.__dict__, C.b)
print(C.m.__annotations__)


class D(C):
    pass


print(D.__annotations__, D.__annotate__)


def g():
    pass


print(g.__annotations__, g.__annotate__)
g.__annotations__ = {"a": 1}
print(g.__annotations__, g.__annotate__)
g.__annotate__ = lambda fmt: {"z": fmt}
print(g.__annotations__)

x: int = 5
y: Later
Later = bytes
mod = sys.modules[__name__]
print(mod.__annotate__ is not None, mod.__annotations__)


def h(a: Nope, b: int) -> Nada:
    pass


fr = annotationlib.get_annotations(h, format=Format.FORWARDREF)
print({k: (v.__forward_arg__ if isinstance(v, annotationlib.ForwardRef) else v) for k, v in fr.items()})
print(annotationlib.get_annotations(h, format=Format.STRING))
class E:
    p: list[int]
    q: "Fwd"
    r: Unknown | None


print(annotationlib.get_annotations(E, format=Format.STRING))


class Gen[T]:
    v: T

    def m[U](self, u: U, w: list[T]) -> T:
        pass


print(Gen.__annotations__, Gen.m.__annotations__)


def outer():
    local_t = int

    def inner(a: local_t) -> local_t:
        pass

    return inner


print(outer().__annotations__)


class Scoped:
    Alias = int

    def m(self, a: Alias):
        pass


print(Scoped.m.__annotations__)
