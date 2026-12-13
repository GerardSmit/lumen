# `for` loops hot enough to run as native code, over iterators other than built-in lists,
# tuples and ranges: generators, map / filter / zip / enumerate, user iterators. Each loop
# runs well past the JIT's loop threshold before anything unusual happens.
import sys

N = 3000


def gen(n):
    for i in range(n):
        yield i


def total_gen():
    t = 0
    for x in gen(N):
        t += x
    return t


print("gen", total_gen())


def ret_gen(n):
    for i in range(n):
        yield i
    return "done"


def drain_returns():
    g = ret_gen(N)
    c = 0
    for x in g:
        c += 1
    try:
        next(g)
    except StopIteration as e:
        print("after", repr(e.value))
    return c


print("ret", drain_returns())


def failing(n):
    for i in range(n):
        if i == 2500:
            raise ValueError("at %d" % i)
        yield i


def catch_failing():
    seen = 0
    try:
        for x in failing(N):
            seen += 1
    except ValueError as e:
        tb = e.__traceback__
        frames = []
        while tb is not None:
            frames.append((tb.tb_frame.f_code.co_name, tb.tb_lineno - tb.tb_frame.f_code.co_firstlineno))
            tb = tb.tb_next
        print("raised", e, seen, frames)


catch_failing()


def peek(n):
    for i in range(n):
        if i == 2500:
            f = sys._getframe(1)
            yield (f.f_code.co_name, f.f_lineno - f.f_code.co_firstlineno, f.f_locals.get("acc"))
        else:
            yield i


def watch():
    acc = 0
    for x in peek(N):
        if isinstance(x, tuple):
            print("peek", x)
        else:
            acc += 1
    return acc


print("watched", watch())


def sq(x):
    return x * x


def map_sum():
    t = 0
    for v in map(sq, range(N)):
        t += v
    return t


print("map", map_sum())


def map2():
    t = 0
    for v in map(lambda a, b: a - b, range(N), range(0, 2 * N, 2)):
        t += v
    return t


print("map2", map2())


def scale(x, k=3):
    return x * k


def map_defaults():
    t = 0
    for v in map(scale, gen(N)):
        t += v
    return t


print("map defaults", map_defaults())


def odd(x):
    return x & 1


def filter_count():
    c = 0
    for v in filter(odd, gen(N)):
        c += v
    return c


print("filter", filter_count())


def filter_none():
    c = 0
    for v in filter(None, map(odd, range(N))):
        c += v
    return c


print("filter none", filter_none())


def zip_enum():
    t = 0
    for i, (a, b) in enumerate(zip(gen(N), map(sq, range(N)))):
        t += i * 3 + a - b
    return t


print("zip", zip_enum())


def strict_zip():
    c = 0
    try:
        for a, b in zip(range(N), range(N - 1), strict=True):
            c += 1
    except ValueError as e:
        print("strict", e, c)


strict_zip()


def bad_map(x):
    if x == 2600:
        raise KeyError(x)
    return x


def map_error():
    c = 0
    try:
        for v in map(bad_map, range(N)):
            c += 1
    except KeyError as e:
        print("map error", e, c)


map_error()


class Countdown:
    def __init__(self, n):
        self.n = n

    def __iter__(self):
        return self

    def __next__(self):
        if self.n == 0:
            raise StopIteration
        self.n -= 1
        return self.n


def user_iter():
    t = 0
    for v in Countdown(N):
        t += v
    return t


print("user", user_iter())


class Exploding(Countdown):
    def __next__(self):
        if self.n == 500:
            raise OSError("boom")
        return super().__next__()


def user_error():
    c = 0
    try:
        for v in Exploding(N):
            c += 1
    except OSError as e:
        print("user error", e, c)


user_error()


def nested_short():
    t = 0
    for i in range(N):
        for v in gen(3):
            t += v
        for w in [i, i]:
            t += w & 1
        for u in iter([]):
            t += 1000
    return t


print("nested", nested_short())


def reentrant():
    g = None

    def inner():
        for i in range(N):
            if i == 2700:
                try:
                    next(g)
                except ValueError as e:
                    yield str(e)
            yield i

    g = inner()
    out = None
    for v in g:
        if isinstance(v, str):
            out = v
    print("reentrant", out)


reentrant()


def stop_in_gen():
    def g():
        for i in range(N):
            if i == 2900:
                raise StopIteration
            yield i

    c = 0
    try:
        for v in g():
            c += 1
    except RuntimeError as e:
        print("pep479", e, type(e.__cause__).__name__, c)


stop_in_gen()


def not_iterator():
    c = 0
    for i in range(N):
        c += i
    try:
        for v in 5:
            c += 1
    except TypeError as e:
        print("type error", e, c)


not_iterator()
