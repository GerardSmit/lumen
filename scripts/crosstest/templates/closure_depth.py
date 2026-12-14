# crosstest-stress: depths=1,8,50,95,96,97,100,120,128,200,300 iters=5
made = []
def mk(n):
    c = n
    def inc():
        nonlocal c
        c = (c * 3 + 1) % 1009
        return c
    get = lambda: c > 0 and c < 2000
    made.append(inc)
    if n == 0:
        return inc, get
    r = mk(n - 1)
    c += r[0]()
    return (lambda: r[0]() + inc()), (lambda: r[1]() and get())
def counter_at(n):
    if n == 0:
        k = 0
        def bump():
            nonlocal k
            k += 1
            return k
        return bump
    f = counter_at(n - 1)
    f()
    return f
def main():
    for i in range(__ITERS__):
        made.clear()
        f, ok = mk(__N__)
        s = 0
        for j in range(20):
            s = (s + f()) % 1000003
        t = 0
        for m in made:
            t = (t * 7 + m()) % 1000003
        c = counter_at(__N__)
        if i == 0 or i == __ITERS__ - 1:
            print(s, t, ok(), c(), c())
main()
