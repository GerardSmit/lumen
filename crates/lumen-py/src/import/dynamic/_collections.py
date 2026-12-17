__module__collections = __Module()


class _Deque:
    def __init__(self, iterable=(), maxlen=None):
        self.maxlen = maxlen
        self._d = []
        for x in iterable:
            self.append(x)

    def append(self, x):
        self._d.append(x)
        if self.maxlen is not None and len(self._d) > self.maxlen:
            del self._d[0]

    def appendleft(self, x):
        self._d.insert(0, x)
        if self.maxlen is not None and len(self._d) > self.maxlen:
            self._d.pop()

    def pop(self):
        if not self._d:
            raise IndexError("pop from an empty deque")
        return self._d.pop()

    def popleft(self):
        if not self._d:
            raise IndexError("pop from an empty deque")
        return self._d.pop(0)

    def extend(self, iterable):
        for x in list(iterable):
            self.append(x)

    def extendleft(self, iterable):
        for x in list(iterable):
            self.appendleft(x)

    def clear(self):
        self._d = []

    def rotate(self, n=1):
        size = len(self._d)
        if size:
            n = n % size
            if n:
                self._d = self._d[-n:] + self._d[:-n]

    def count(self, x):
        return self._d.count(x)

    def index(self, x, *args):
        return self._d.index(x, *args)

    def remove(self, x):
        self._d.remove(x)

    def reverse(self):
        self._d.reverse()

    def insert(self, i, x):
        self._d.insert(i, x)

    def copy(self):
        return type(self)(self._d, self.maxlen)

    def __len__(self):
        return len(self._d)

    def __iter__(self):
        return iter(self._d)

    def __reversed__(self):
        return reversed(self._d)

    def __getitem__(self, i):
        return self._d[i]

    def __setitem__(self, i, v):
        self._d[i] = v

    def __delitem__(self, i):
        del self._d[i]

    def __contains__(self, x):
        return x in self._d

    def __eq__(self, other):
        return isinstance(other, _Deque) and self._d == other._d

    def __repr__(self):
        if self.maxlen is None:
            return "deque(" + repr(self._d) + ")"
        return "deque(" + repr(self._d) + ", maxlen=" + repr(self.maxlen) + ")"


class _DefaultDict:
    def __init__(self, default_factory=None, *args, **kwargs):
        self.default_factory = default_factory
        self._d = dict(*args, **kwargs)

    def __missing__(self, key):
        if self.default_factory is None:
            raise KeyError(key)
        value = self.default_factory()
        self._d[key] = value
        return value

    def __getitem__(self, key):
        if key in self._d:
            return self._d[key]
        return self.__missing__(key)

    def __setitem__(self, key, value):
        self._d[key] = value

    def __delitem__(self, key):
        del self._d[key]

    def __contains__(self, key):
        return key in self._d

    def __len__(self):
        return len(self._d)

    def __iter__(self):
        return iter(self._d)

    def __eq__(self, other):
        if isinstance(other, _DefaultDict):
            return self._d == other._d
        return self._d == other

    def get(self, key, default=None):
        return self._d.get(key, default)

    def keys(self):
        return self._d.keys()

    def values(self):
        return self._d.values()

    def items(self):
        return self._d.items()

    def pop(self, key, *default):
        return self._d.pop(key, *default)

    def setdefault(self, key, default=None):
        return self._d.setdefault(key, default)

    def update(self, *args, **kwargs):
        self._d.update(*args, **kwargs)

    def clear(self):
        self._d.clear()

    def copy(self):
        c = type(self)(self.default_factory)
        c._d = dict(self._d)
        return c

    def __repr__(self):
        return "defaultdict(" + repr(self.default_factory) + ", " + repr(self._d) + ")"


_Deque.__name__ = "deque"
_DefaultDict.__name__ = "defaultdict"
__module__collections.deque = _Deque
__module__collections.defaultdict = _DefaultDict
