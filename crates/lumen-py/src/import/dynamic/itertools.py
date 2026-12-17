__module_itertools = __Module()


def _it_count(start=0, step=1):
    n = start
    while True:
        yield n
        n += step


def _it_cycle(iterable):
    saved = []
    for x in iterable:
        yield x
        saved.append(x)
    while saved:
        for x in saved:
            yield x


def _it_repeat(obj, times=None):
    if times is None:
        while True:
            yield obj
    else:
        for _ in range(times):
            yield obj


def _it_accumulate(iterable, func=None, initial=None):
    it = iter(iterable)
    total = initial
    if initial is None:
        try:
            total = next(it)
        except StopIteration:
            return
    yield total
    for x in it:
        if func is None:
            total = total + x
        else:
            total = func(total, x)
        yield total


def _it_chain_gen(iterables):
    for it in iterables:
        for x in it:
            yield x


class _ItChain:
    def __init__(self, *iterables):
        self.it = _it_chain_gen(iterables)

    def __iter__(self):
        return self

    def __next__(self):
        return next(self.it)

    @classmethod
    def from_iterable(cls, iterables):
        c = cls()
        c.it = _it_chain_gen(iterables)
        return c


def _it_compress(data, selectors):
    for d, s in zip(data, selectors):
        if s:
            yield d


def _it_dropwhile(predicate, iterable):
    it = iter(iterable)
    for x in it:
        if not predicate(x):
            yield x
            break
    for x in it:
        yield x


def _it_takewhile(predicate, iterable):
    for x in iterable:
        if not predicate(x):
            return
        yield x


def _it_filterfalse(predicate, iterable):
    for x in iterable:
        if predicate is None:
            if not x:
                yield x
        elif not predicate(x):
            yield x


def _it_starmap(function, iterable):
    for args in iterable:
        yield function(*args)


def _it_groupby(iterable, key=None):
    it = iter(iterable)
    try:
        cur = next(it)
    except StopIteration:
        return
    while True:
        if key is None:
            k = cur
        else:
            k = key(cur)
        group = [cur]
        more = False
        for x in it:
            if key is None:
                kx = x
            else:
                kx = key(x)
            if kx == k:
                group.append(x)
            else:
                cur = x
                more = True
                break
        yield k, iter(group)
        if not more:
            return


def _it_islice(iterable, *args):
    if len(args) == 1:
        start = 0
        stop = args[0]
        step = 1
    else:
        start = args[0] or 0
        stop = args[1]
        step = 1
        if len(args) > 2 and args[2] is not None:
            step = args[2]
    it = iter(iterable)
    i = 0
    nxt = start
    while stop is None or nxt < stop:
        while i < nxt:
            try:
                next(it)
            except StopIteration:
                return
            i += 1
        try:
            x = next(it)
        except StopIteration:
            return
        i += 1
        yield x
        nxt += step


def _it_pairwise(iterable):
    it = iter(iterable)
    try:
        prev = next(it)
    except StopIteration:
        return
    for x in it:
        yield prev, x
        prev = x


def _it_batched(iterable, n, strict=False):
    it = iter(iterable)
    while True:
        batch = []
        for x in it:
            batch.append(x)
            if len(batch) == n:
                break
        if not batch:
            return
        if strict and len(batch) != n:
            raise ValueError("batched(): incomplete batch")
        yield tuple(batch)
        if len(batch) < n:
            return


class _ItTeeData:
    def __init__(self, it):
        self.it = it
        self.buf = []


class _ItTee:
    def __init__(self, data, i):
        self.data = data
        self.i = i

    def __iter__(self):
        return self

    def __next__(self):
        d = self.data
        if self.i == len(d.buf):
            d.buf.append(next(d.it))
        v = d.buf[self.i]
        self.i += 1
        return v


def _it_tee(iterable, n=2):
    data = _ItTeeData(iter(iterable))
    return tuple([_ItTee(data, 0) for _ in range(n)])


def _it_zip_longest(*iterables, fillvalue=None):
    its = [iter(i) for i in iterables]
    n = len(its)
    active = n
    while active:
        row = []
        for j in range(n):
            it = its[j]
            if it is None:
                row.append(fillvalue)
                continue
            try:
                row.append(next(it))
            except StopIteration:
                active -= 1
                its[j] = None
                row.append(fillvalue)
        if active:
            yield tuple(row)


def _it_product(*iterables, repeat=1):
    pools = [tuple(p) for p in iterables] * repeat
    result = [[]]
    for pool in pools:
        result = [x + [y] for x in result for y in pool]
    for prod in result:
        yield tuple(prod)


def _it_permutations(iterable, r=None):
    pool = tuple(iterable)
    n = len(pool)
    if r is None:
        r = n
    if r > n:
        return
    indices = list(range(n))
    cycles = list(range(n, n - r, -1))
    yield tuple([pool[i] for i in indices[:r]])
    while n:
        found = False
        for i in reversed(range(r)):
            cycles[i] -= 1
            if cycles[i] == 0:
                indices[i:] = indices[i + 1:] + indices[i:i + 1]
                cycles[i] = n - i
            else:
                j = cycles[i]
                indices[i], indices[-j] = indices[-j], indices[i]
                yield tuple([pool[k] for k in indices[:r]])
                found = True
                break
        if not found:
            return


def _it_combinations(iterable, r):
    pool = tuple(iterable)
    n = len(pool)
    if r > n:
        return
    indices = list(range(r))
    yield tuple([pool[i] for i in indices])
    while True:
        found = False
        for i in reversed(range(r)):
            if indices[i] != i + n - r:
                found = True
                break
        if not found:
            return
        indices[i] += 1
        for j in range(i + 1, r):
            indices[j] = indices[j - 1] + 1
        yield tuple([pool[k] for k in indices])


def _it_combinations_with_replacement(iterable, r):
    pool = tuple(iterable)
    n = len(pool)
    if not n and r:
        return
    indices = [0] * r
    yield tuple([pool[i] for i in indices])
    while True:
        found = False
        for i in reversed(range(r)):
            if indices[i] != n - 1:
                found = True
                break
        if not found:
            return
        indices[i:] = [indices[i] + 1] * (r - i)
        yield tuple([pool[k] for k in indices])


__module_itertools.count = _it_count
__module_itertools.cycle = _it_cycle
__module_itertools.repeat = _it_repeat
__module_itertools.accumulate = _it_accumulate
__module_itertools.chain = _ItChain
__module_itertools.compress = _it_compress
__module_itertools.dropwhile = _it_dropwhile
__module_itertools.takewhile = _it_takewhile
__module_itertools.filterfalse = _it_filterfalse
__module_itertools.starmap = _it_starmap
__module_itertools.groupby = _it_groupby
__module_itertools.islice = _it_islice
__module_itertools.pairwise = _it_pairwise
__module_itertools.batched = _it_batched
__module_itertools.tee = _it_tee
__module_itertools.zip_longest = _it_zip_longest
__module_itertools.product = _it_product
__module_itertools.permutations = _it_permutations
__module_itertools.combinations = _it_combinations
__module_itertools.combinations_with_replacement = _it_combinations_with_replacement
