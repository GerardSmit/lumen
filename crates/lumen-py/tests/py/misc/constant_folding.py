# Constant expressions, constant conditions and the code they remove.
import math


def scoping():
    if False:
        name = 1
    try:
        return name
    except UnboundLocalError:
        return "local"


def generator():
    return "value"
    yield


def empty_generator():
    if False:
        yield 1


def global_in_dead_code():
    if 0:
        global counter
    counter = 5


print(scoping())
print(type(generator()).__name__, list(empty_generator()))
global_in_dead_code()
print(counter)


def raising(f):
    try:
        return f()
    except Exception as e:
        return type(e).__name__


print(raising(lambda: 1 / 0), raising(lambda: 1 % 0), raising(lambda: "a" + 1), raising(lambda: -"a"), raising(lambda: 1 << -1))
print(raising(lambda: (1, 2)[5]), raising(lambda: 1 in {[]}), raising(lambda: 1 in [1 / 0]))

print(60 * 60 * 24, 2 / 4, 7 // -2, -7 % 3, 2 ** 10, 1 << 70, ~5, not 0, 6 & 3 | 8 ^ 1)
print(9223372036854775807 + 1, -9223372036854775808 - 1, 0.0 * -1, 1 == 1.0, "a" < "b", 1 < 2 < 1)
print("yes" if 1 else "no", "yes" if "" else "no", 0 or 5, 1 and 0, None or "x", () or "empty")

print(__debug__, "debug" if __debug__ else "release")
if __debug__:
    print("checked")
if not __debug__:
    print("unchecked")


def pair():
    return (1, "two", (3.0, -4, None))


print(pair(), pair() is pair())


def member(x):
    return x in (1, 2, 3), x in [1, 2, 3], x in {1, 2, 3}, x not in {"a", "b"}


print(member(2), member("a"), member(2.0))
print(raising(lambda: [] in {1, 2}), raising(lambda: [] in [1, 2]))


class Two:
    def __eq__(self, other):
        return other == 2

    def __hash__(self):
        return hash(2)


print(member(Two()))


def loops():
    out = []
    while True:
        out.append(1)
        if len(out) == 3:
            break
    else:
        out.append("never")
    while 0:
        out.append("never")
    else:
        out.append("else")
    for _ in ():
        out.append("never")
    return out


print(loops())


def in_finally():
    try:
        if 1:
            return "try"
        return "dead"
    finally:
        if 0:
            return "dead"


print(in_finally())


# Math functions run many times at one place, then with what they do not expect there.
def repeat(f, x, n):
    r = None
    for _ in range(n):
        r = f(x)
    return r


class Index:
    def __float__(self):
        return 2.25

    def __abs__(self):
        return "abs"

    def __floor__(self):
        return "floor"


for f, x in (math.floor, 2.5), (math.sqrt, 6.25), (abs, -3), (math.ceil, -0.5), (math.fabs, -2):
    print(repeat(f, x, 5000), repeat(f, x, 1), raising(lambda: repeat(f, "x", 1)))


def floors(values):
    return [raising(lambda: math.floor(v)) for v in values]


print(floors([2.5, -2.5, -0.0, 7, True, 1e20, float("inf"), float("nan"), Index()]))


def each(values, n):
    out = []
    for v in [4.0] * n + values:
        try:
            out.append((math.sqrt(v), abs(v)))
        except (TypeError, ValueError) as e:
            out.append(type(e).__name__)
    return out[n:]


print(each([9, -1.0, True, "x", Index(), 0.25], 5000))


def extremes(pairs, n):
    out = []
    for a, b in [(1.5, 2.5)] * n + pairs:
        out.append((min(a, b), max(a, b)))
    return out[n:]


print(extremes([(1, 2), (2, 1.0), (0.0, -0.0), (1, True), ("a", "b"), (2**70, 1)], 5000))

math_floor = math.floor
math.floor = lambda x: "replaced"
print(floors([2.5]))
math.floor = math_floor
print(floors([2.5]))
