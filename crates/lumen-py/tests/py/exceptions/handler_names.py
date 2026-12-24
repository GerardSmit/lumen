def f():
    try:
        raise ValueError(1)
    except ValueError as e:
        try:
            raise TypeError(2)
        except TypeError as e:
            pass
    return "ok"
def g():
    try:
        raise ValueError(1)
    except ValueError as e:
        del e
    return "ok"
def h(k):
    for i in range(3):
        try:
            raise ValueError(i)
        except ValueError as e:
            if i == 0: del e; continue
            if i == 1:
                try: raise KeyError
                except KeyError as e: break
    try: e
    except UnboundLocalError: return "unbound"
class C:
    try: raise ValueError
    except ValueError as x:
        try: raise TypeError
        except TypeError as x: pass
    y = "x" in dir()
try: raise ValueError
except ValueError as m:
    try: raise TypeError
    except TypeError as m: pass
def gen():
    try: raise ValueError
    except ValueError as e:
        try:
            raise TypeError
        except TypeError as e: yield 1
        yield lambda: e
print(f(), g(), h(1), C.y, "m" in globals(), len(list(gen())))


def left(how):
    """The name is gone after the clause, however that ends."""
    for i in range(2):
        try:
            if i == 1:
                return "e" in locals()
            try:
                raise ValueError(i)
            except ValueError as e:
                if how == "continue":
                    continue
                if how == "raise":
                    raise KeyError(i)
                if how == "assigned":
                    e = 5
        except KeyError:
            pass


print([left(how) for how in ("continue", "raise", "assigned", "end")])


def returned():
    try:
        raise ValueError("kept")
    except ValueError as e:
        return e


def cell():
    try:
        raise ValueError("cell")
    except ValueError as e:
        read = lambda: e
        print(repr(read()))


class Dies:
    def __del__(self):
        print("dies")


def freed():
    held = Dies()
    try:
        raise ValueError(held)
    except ValueError as e:
        return 1


print(repr(returned()))
cell()
print(freed(), "after")
try:
    raise ExceptionGroup("g", [ValueError(1), TypeError(2)])
except* ValueError as g:
    try:
        raise KeyError
    except KeyError as g:
        pass
except* TypeError as g:
    print(g.exceptions)
print("g" in globals())
