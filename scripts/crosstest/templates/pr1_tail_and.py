# crosstest-stress: depths=1,8,50,95,96,97,98,100,119,120,121,128,200,400 iters=20
import math
hits = 0
total = 0
def finite(v):
    return isinstance(v, (int, float)) and math.isfinite(v) and math.isfinite(float(v))
def both(a, b):
    global hits
    hits += 1
    return a > 0 and finite(b)
def pick(a):
    return both(a, a) if a > 2 else finite(a)
def either(a):
    return a < 0 or finite(a)
def sum3(a, b, c):
    return a + b + c
def deep(n):
    global total
    if n == 0:
        return ','.join(str(x) for x in [finite(2), finite(None), finite('x'), both(1, 2), pick(3), either(-1), callable(len)])
    r = deep(n - 1)
    total = sum3(total, 1, 0)
    return r
def deep_tail(n, acc):
    if n == 0:
        return acc > 0 and finite(acc)
    return deep_tail(n - 1, acc + 1)
def deep_lambda(n):
    f = lambda x: x > 0 and finite(x)
    if n == 0:
        return f(1)
    r = deep_lambda(n - 1)
    return r and f(n)
def deep_mixed(n):
    if n == 0:
        return 1 if pick(5) else 0
    a = deep_mixed(n - 1)
    b = 2 if both(n, a) else 3
    return a + b
def main():
    for i in range(__ITERS__):
        s = deep(__N__)
        t = deep_tail(__N__, i)
        u = deep_lambda(__N__)
        m = deep_mixed(__N__)
        k = sum3(i, 2, 3)
        if i == 0 or i == __ITERS__ - 1:
            print(i, s, t, u, m, k)
    print(hits, total)
main()
