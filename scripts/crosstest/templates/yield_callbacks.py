# crosstest-stress: depths=1,8,50,95,96,97,100,120,128 iters=10
log = 0
def counter(n):
    global log
    for i in range(n):
        try:
            yield i
        finally:
            log += 1
def nested(n):
    if n == 0:
        yield 1
        return
    yield from nested(n - 1)
    yield n
def throwing(n):
    for i in range(n):
        if i == 3:
            raise ValueError('g' + str(i))
        yield i
def deep_consume(n):
    if n == 0:
        return sum(map(lambda v: v * 2, counter(5)))
    r = deep_consume(n - 1)
    return r and len(list(counter(2))) + r - 2
def sort_by_gen(n):
    g = counter(1000)
    a = sorted([5, 3, 9, 1], key=lambda x: (next(g), x)[1])
    s = sum(nested(min(n, 60)))
    return ','.join(map(str, a)) + ':' + str(s)
def keyed(n):
    gens = [counter(3) for _ in range(4)]
    return sorted(range(4), key=lambda i: -sum(gens[i]) - i)
def catch_gen(n):
    s = 0
    try:
        for v in throwing(n):
            s += v
    except ValueError as e:
        s += len(str(e))
    return s
def main():
    for i in range(__ITERS__):
        r = [deep_consume(__N__), sort_by_gen(__N__), keyed(__N__), catch_gen(10), log > 0]
        for v in counter(10):
            if v == 2:
                break
        if i == 0 or i == __ITERS__ - 1:
            print(' '.join(str(x) for x in r))
main()
