# The exception that a generator handles stays with it while it waits.
import asyncio
import sys


def handles():
    try:
        raise ValueError("first")
    except ValueError as e:
        yield "waits"
        try:
            raise KeyError("second")
        except KeyError as k:
            yield repr(k.__context__), repr(sys.exception())
        yield repr(sys.exception())
        try:
            raise
        except ValueError as again:
            yield again is e
    yield sys.exception()


for value in handles():
    print(value, sys.exception())


def asks():
    while True:
        yield repr(sys.exception())


a = asks()
print(next(a))
try:
    raise OSError("outside")
except OSError:
    print(next(a), list(handles()), repr(sys.exception()))
    try:
        raise TypeError("inside")
    except TypeError:
        print(next(a))
    print(next(a))
print(next(a))


def raises_again():
    try:
        yield
    finally:
        try:
            raise
        except RuntimeError as e:
            print("nothing", e)
        except LookupError as e:
            print("reraised", repr(e), repr(e.__context__))


g = raises_again()
next(g)
try:
    raise IndexError("around")
except IndexError:
    g.close()


def through():
    try:
        raise ValueError("of the outer one")
    except ValueError:
        yield from asks()


t = through()
print(next(t), next(t), sys.exception())
try:
    t.throw(KeyError("thrown"))
except KeyError as e:
    print(repr(e), repr(e.__context__))


async def waits(name):
    try:
        raise ValueError(name)
    except ValueError:
        for _ in range(3):
            await asyncio.sleep(0)
            assert str(sys.exception()) == name, sys.exception()
        try:
            {}[name]
        except KeyError as e:
            return repr(e.__context__)


async def main():
    print(await asyncio.gather(*(waits(n) for n in "abc")), sys.exception())


asyncio.run(main())
