# crosstest-stress: depths=1,8,50,95,96,97,100,120,128 iters=10
import functools
calls = 0
def key(x):
    global calls
    calls += 1
    return (x * 7) % 11
def via_sort(n):
    if n == 0:
        return 1
    inner = [0]
    def cmp(x, y):
        if inner[0] == 0:
            inner[0] = via_sort(n - 1) + 1
        return (key(x) - key(y)) or (x - y)
    a = sorted([3, 1, 2], key=functools.cmp_to_key(cmp))
    return inner[0] + a[0]
def via_key(n):
    if n == 0:
        return 0
    return sorted([n - 1], key=via_key)[0] and via_key_val(n)
def via_key_val(n):
    return n
def via_map(n):
    if n == 0:
        return 0
    return list(map(via_map, [n - 1]))[0] + 1
def via_reduce(n):
    if n == 0:
        return 0
    return functools.reduce(lambda acc, v: acc + (via_reduce(n - 1) if v == 1 else 1), [1, 2], 0)
def via_max(n):
    if n == 0:
        return 0
    return max([n - 1], key=lambda v: via_max(v)) + 1
def tail_and(x):
    return x > 0 and key(x) >= 0
def via_filter(n):
    if n == 0:
        return len(list(filter(tail_and, [1, 2, 3])))
    return [via_filter(v - 1) for v in filter(lambda v: True, [n])][0] + 1
def main():
    for i in range(__ITERS__):
        r = [via_sort(__N__), via_key(__N__), via_map(__N__), via_reduce(__N__), via_max(__N__), via_filter(__N__)]
        if i == 0 or i == __ITERS__ - 1:
            print(' '.join(str(x) for x in r))
    print(calls > 0)
main()
