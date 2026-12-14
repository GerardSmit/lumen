# crosstest-stress: depths=1,8,50,95,96,97,100,120 iters=10
seen = 0
def finite(v):
    return isinstance(v, int) and v >= 0
class Lt:
    def __init__(self, n):
        self.n = n
    def __lt__(self, other):
        global seen
        seen += 1
        return deep_lt(self.n) < deep_lt(other.n)
    def __eq__(self, other):
        return isinstance(other, Lt) and self.n == other.n
    def __hash__(self):
        return via_hash_depth(self.n)
class Wrap:
    def __init__(self, n):
        self.n = n
    def __index__(self):
        return via_index(self.n)
    def __len__(self):
        return via_len(self.n)
    def __iter__(self):
        if self.n == 0:
            yield 0
            return
        for v in Wrap(self.n - 1):
            yield v + 1
    @property
    def depth(self):
        return 0 if self.n == 0 else Wrap(self.n - 1).depth + 1
    def __getattr__(self, name):
        if name == 'dyn':
            return 0 if self.n == 0 else Wrap(self.n - 1).dyn + 1
        raise AttributeError(name)
def deep_lt(n):
    return n
def via_hash_depth(n):
    return n % 7
def via_index(n):
    if n == 0:
        return 1 if finite(n) else 0
    return [0, 1, 2][Wrap(n - 1)] + 1 if n < 2 else int(Wrap(n - 1).__index__()) + 1
def via_len(n):
    return 0 if n == 0 else len(Wrap(n - 1)) + 1
def via_sort(n):
    if n == 0:
        return 0
    a = sorted([Lt(3), Lt(1), Lt(2)])
    return via_sort(n - 1) + a[0].n
def via_with(n):
    class Ctx:
        def __enter__(self):
            return via_with(n - 1) + 1 if n > 0 else 0
        def __exit__(self, *a):
            return False
    with Ctx() as v:
        return v
def main():
    for i in range(__ITERS__):
        r = [len(Wrap(__N__)), list(Wrap(__N__))[0], Wrap(__N__).depth, Wrap(__N__).dyn, via_sort(__N__), via_with(__N__), len({Lt(1), Lt(2), Lt(1)})]
        if i == 0 or i == __ITERS__ - 1:
            print(' '.join(str(x) for x in r), seen > 0)
main()
