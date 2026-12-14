# crosstest-stress: depths=1,8,50,95,96,97,100,120 iters=10
import functools
state = 0
class E(Exception):
    def __init__(self, code):
        self.code = code
def thrower(n):
    if n == 0:
        raise E(7)
    return n
def by_sort(n):
    if n == 0:
        thrower(0)
    r = [0]
    def key(x):
        if r[0] == 0:
            r[0] = by_sort(n - 1) + 1
        return x
    sorted([2, 1], key=key)
    return r[0]
def by_map(n):
    return thrower(0) if n == 0 else list(map(by_map, [n - 1]))[0] + 1
def catch_at(n, at):
    global state
    if n == at:
        try:
            return by_map(n)
        except E as e:
            state += 1
            return -e.code
    return catch_at(n + 1, at) + 1
def finally_chain(n):
    global state
    if n == 0:
        thrower(0)
    try:
        return finally_chain(n - 1)
    finally:
        state += 2
def rethrow(n):
    if n == 0:
        thrower(0)
    try:
        return list(map(rethrow, [n - 1]))[0]
    except E as e:
        e.code += 1
        raise
def ok(x):
    return x > 0 and thrower(x) > 0
def main():
    for i in range(__ITERS__):
        out = []
        for f, tag in ((by_sort, 's'), (by_map, 'm'), (finally_chain, 'f'), (rethrow, 'r')):
            try:
                out.append(f(__N__))
            except E as e:
                out.append(tag + str(e.code))
        out.append(catch_at(0, __N__ >> 1))
        out.append(ok(5))
        out.append(state)
        if i == 0 or i == __ITERS__ - 1:
            print(' '.join(str(x) for x in out))
main()
