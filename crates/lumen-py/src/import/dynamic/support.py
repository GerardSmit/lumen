class slice:
    def __init__(self, *args):
        if len(args) == 1:
            self.start = None
            self.stop = args[0]
            self.step = None
        else:
            self.start = args[0]
            self.stop = args[1]
            self.step = None
            if len(args) > 2:
                self.step = args[2]

    def indices(self, n):
        step = 1 if self.step is None else self.step
        if step == 0:
            raise ValueError("slice step cannot be zero")
        if step > 0:
            lo, hi = 0, n
            dstart, dstop = 0, n
        else:
            lo, hi = -1, n - 1
            dstart, dstop = n - 1, -1
        start = dstart if self.start is None else self.start
        stop = dstop if self.stop is None else self.stop
        if start < 0:
            start += n
            if start < lo:
                start = lo
        elif start > hi:
            start = hi
        if stop < 0:
            stop += n
            if stop < lo:
                stop = lo
        elif stop > hi:
            stop = hi
        return (start, stop, step)

    def __eq__(self, other):
        return isinstance(other, slice) and (self.start, self.stop, self.step) == (other.start, other.stop, other.step)

    def __hash__(self):
        return hash((self.start, self.stop, self.step))

    def __repr__(self):
        return "slice(" + repr(self.start) + ", " + repr(self.stop) + ", " + repr(self.step) + ")"


class BaseExceptionGroup(Exception):
    def __init__(self, message, exceptions):
        self.message = message
        self.exceptions = tuple(exceptions)
        self._naked = False

    def derive(self, excs):
        return type(self)(self.message, excs)

    def subgroup(self, cond):
        return self.split(cond)[0]

    def split(self, cond):
        matched = []
        rest = []
        for e in self.exceptions:
            if isinstance(e, BaseExceptionGroup):
                m, r = e.split(cond)
                if m is not None:
                    matched.append(m)
                if r is not None:
                    rest.append(r)
            elif _eg_match(e, cond):
                matched.append(e)
            else:
                rest.append(e)
        m = None
        r = None
        if matched:
            m = self.derive(matched)
        if rest:
            r = self.derive(rest)
        return (m, r)

    def __str__(self):
        n = len(self.exceptions)
        return self.message + " (" + str(n) + " sub-exception" + ("" if n == 1 else "s") + ")"


class ExceptionGroup(BaseExceptionGroup):
    pass


def _eg_match(e, cond):
    try:
        return isinstance(e, cond)
    except TypeError:
        return cond(e)


def _star_wrap(x):
    if isinstance(x, BaseExceptionGroup):
        return x
    g = ExceptionGroup("", [x])
    g._naked = True
    return g


def _star_match(rem, ty):
    return rem.split(ty)[0]


def _star_rest(rem, ty):
    return rem.split(ty)[1]


def _star_end(rest):
    if rest is None:
        return None
    if rest._naked:
        return rest.exceptions[0]
    return rest


class _ParamSpecArgs:
    def __init__(self, origin):
        self.__origin__ = origin

    def __repr__(self):
        return self.__origin__.__name__ + ".args"


class _ParamSpecKwargs:
    def __init__(self, origin):
        self.__origin__ = origin

    def __repr__(self):
        return self.__origin__.__name__ + ".kwargs"


class _TypeParam:
    def __init__(self, name, kind):
        self.__name__ = name
        self.kind = kind
        self.__bound__ = None
        self.__constraints__ = ()
        self.__covariant__ = False
        self.__contravariant__ = False
        self.__infer_variance__ = False
        if kind == 1:
            self.args = _ParamSpecArgs(self)
            self.kwargs = _ParamSpecKwargs(self)

    def __repr__(self):
        return "~" + self.__name__


def _typevar(name):
    return _TypeParam(name, 0)


def _paramspec(name):
    return _TypeParam(name, 1)


def _typevartuple(name):
    return _TypeParam(name, 2)


def _typevar_bound(name, bound):
    t = _TypeParam(name, 0)
    try:
        t.__bound__ = bound()
    except NameError:
        pass
    return t


def _typevar_constraints(name, constraints):
    t = _TypeParam(name, 0)
    try:
        t.__constraints__ = constraints()
    except NameError:
        pass
    return t


class _GenericBase:
    pass


def _subscript_generic(params):
    return _GenericBase


class _TypeAlias:
    def __init__(self, name, params, fn):
        self.__name__ = name
        self.__type_params__ = params
        self._fn = fn

    def _value(self):
        return self._fn()

    __value__ = property(_value)

    def __repr__(self):
        return self.__name__


def _typealias(t):
    return _TypeAlias(t[0], t[1], t[2])


def _set_type_params(f, params):
    try:
        f.__type_params__ = params
    except Exception:
        pass
    return f


def _display(v):
    if v is not None:
        print(repr(v))


def __is_builtin_type(obj):
    return obj is str or obj is list or obj is dict or obj is set or obj is tuple or obj is int or obj is float


__BUILTIN_METHODS = {
    "str": ("upper", "lower", "strip", "lstrip", "rstrip", "startswith", "endswith", "join", "replace", "split",
            "count", "find", "rfind", "capitalize", "isdigit", "isalpha", "isspace", "isupper", "islower",
            "center", "ljust", "rjust", "splitlines", "partition", "removeprefix", "removesuffix", "format",
            "encode", "swapcase", "title", "casefold", "index", "rindex", "rsplit", "rpartition", "zfill",
            "expandtabs", "isalnum", "istitle", "translate", "isidentifier", "isnumeric", "isdecimal",
            "isascii", "isprintable"),
    "list": ("append", "pop", "insert", "remove", "reverse", "copy", "clear", "extend", "count", "index", "sort"),
    "dict": ("get", "keys", "values", "items", "pop", "update", "setdefault", "copy", "clear", "popitem"),
    "set": ("add", "discard", "union", "intersection", "difference", "symmetric_difference", "issubset",
            "copy", "clear", "isdisjoint", "issuperset", "update", "pop", "remove"),
    "tuple": ("count", "index"),
    "int": ("bit_length", "conjugate", "bit_count", "as_integer_ratio", "to_bytes"),
    "float": ("is_integer", "conjugate", "as_integer_ratio", "hex"),
}


def __builtin_type_has(obj, name):
    if obj is str:
        return name in __BUILTIN_METHODS["str"]
    if obj is list:
        return name in __BUILTIN_METHODS["list"]
    if obj is dict:
        return name in __BUILTIN_METHODS["dict"]
    if obj is set:
        return name in __BUILTIN_METHODS["set"]
    if obj is tuple:
        return name in __BUILTIN_METHODS["tuple"]
    if obj is int:
        return name in __BUILTIN_METHODS["int"]
    return name in __BUILTIN_METHODS["float"]


def __unbound_method(name):
    def unbound(self, *args, **kw):
        return getattr(self, name)(*args, **kw)
    return unbound


def __i_bit_count(n):
    if n < 0:
        n = -n
    c = 0
    while n:
        c += n & 1
        n >>= 1
    return c


def __i_as_integer_ratio(n):
    return (n, 1)


def __f_as_integer_ratio(x):
    if x != x or x == _f_inf or x == -_f_inf:
        raise ValueError("cannot convert to an integer ratio")
    num = x
    den = 1
    while num != __truncate(num):
        num = num * 2.0
        den = den * 2
    n = int(num)
    g = n
    d = den
    while d:
        g, d = d, g % d
    g = abs(g)
    if g > 1:
        n = n // g
        den = den // g
    return (n, den)


_f_inf = 1e308 * 10.0
__INT["bit_count"] = __i_bit_count
__INT["as_integer_ratio"] = __i_as_integer_ratio
__FLOAT["as_integer_ratio"] = __f_as_integer_ratio


def getattr(obj, name, *default):
    try:
        return __fallback(obj, name)
    except AttributeError:
        if default:
            return default[0]
        raise


def hasattr(obj, name):
    try:
        __fallback(obj, name)
        return True
    except AttributeError:
        return False


def __del_slice(obj, start, stop, step):
    n = len(obj)
    s = slice(start, stop, step)
    if step is None or step == 1:
        lo, hi, _ = s.indices(n)
        if hi < lo:
            hi = lo
        obj[lo:hi] = []
        return None
    idx = list(range(*s.indices(n)))
    if step > 0:
        idx.reverse()
    for i in idx:
        del obj[i]


def ascii(x):
    out = []
    for ch in repr(x):
        n = ord(ch)
        if n < 128:
            out.append(ch)
        elif n < 256:
            out.append("\\x" + _hex_pad(n, 2))
        elif n < 65536:
            out.append("\\u" + _hex_pad(n, 4))
        else:
            out.append("\\U" + _hex_pad(n, 8))
    return "".join(out)


def _hex_pad(n, width):
    digits = "0123456789abcdef"
    s = ""
    while n:
        s = digits[n & 15] + s
        n = n >> 4
    return "0" * (width - len(s)) + s


class _DictView:
    def __init__(self, d):
        self._d = d

    def __len__(self):
        return len(self._d)

    def __bool__(self):
        return len(self._d) > 0

    def __and__(self, other):
        return set(self) & set(other)

    def __or__(self, other):
        return set(self) | set(other)

    def __sub__(self, other):
        return set(self) - set(other)

    def __xor__(self, other):
        return set(self) ^ set(other)

    def isdisjoint(self, other):
        for x in other:
            if x in self:
                return False
        return True


class _KeysView(_DictView):
    def __iter__(self):
        return iter(self._d)

    def __reversed__(self):
        return reversed(list(self._d))

    def __contains__(self, key):
        return key in self._d

    def __eq__(self, other):
        return set(self) == set(other)

    def __repr__(self):
        return "dict_keys(" + repr(list(self._d)) + ")"


class _ValuesView(_DictView):
    def __iter__(self):
        d = self._d
        for k in d:
            yield d[k]

    def __reversed__(self):
        return reversed(list(self))

    def __contains__(self, value):
        for v in self:
            if v == value:
                return True
        return False

    def __repr__(self):
        return "dict_values(" + repr(list(self)) + ")"


class _ItemsView(_DictView):
    def __iter__(self):
        d = self._d
        for k in d:
            yield (k, d[k])

    def __reversed__(self):
        return reversed(list(self))

    def __contains__(self, item):
        k, v = item
        return k in self._d and self._d[k] == v

    def __eq__(self, other):
        return set(self) == set(other)

    def __repr__(self):
        return "dict_items(" + repr(list(self)) + ")"


_KeysView.__name__ = "dict_keys"
_ValuesView.__name__ = "dict_values"
_ItemsView.__name__ = "dict_items"


def _d_keys(d):
    return _KeysView(d)


def _d_values(d):
    return _ValuesView(d)


def _d_items(d):
    return _ItemsView(d)


__DICT["keys"] = _d_keys
__DICT["values"] = _d_values
__DICT["items"] = _d_items


def _radix_text(n, kind, prefix):
    if not isinstance(n, int):
        if not hasattr(n, "__index__"):
            raise TypeError("'" + type(n).__name__ + "' object cannot be interpreted as an integer")
        n = n.__index__()
    return ("{:#" + kind + "}").format(n)


def hex(n):
    return _radix_text(n, "x", "0x")


def oct(n):
    return _radix_text(n, "o", "0o")


def bin(n):
    return _radix_text(n, "b", "0b")


def format(value, spec=""):
    if not isinstance(spec, str):
        raise TypeError("format() argument 2 must be str, not " + type(spec).__name__)
    if __typecode(value) == 25:
        cls = type(value)
        if __hasattr(cls, "__format__"):
            return __getattr(cls, "__format__")(value, spec)
        if spec != "":
            raise TypeError("unsupported format string passed to " + type(value).__name__ + ".__format__")
        return str(value)
    if spec == "":
        return str(value)
    return ("{:" + spec + "}").format(value)


def globals():
    return __globals()


def locals():
    return __globals()


def zip(*iterables, strict=False):
    if not strict:
        return __zip(*iterables)
    return _zip_strict(iterables)


def _zip_strict(iterables):
    its = [iter(x) for x in iterables]
    n = len(its)
    if n == 0:
        return
    while True:
        row = []
        for i in range(n):
            try:
                row.append(next(its[i]))
            except StopIteration:
                if i > 0:
                    raise ValueError("zip() argument " + str(i + 1) + " is shorter than argument" + (" 1" if i == 1 else "s 1-" + str(i)))
                for j in range(1, n):
                    try:
                        next(its[j])
                    except StopIteration:
                        continue
                    raise ValueError("zip() argument " + str(j + 1) + " is longer than argument" + (" 1" if j == 1 else "s 1-" + str(j)))
                return
        yield tuple(row)


def map(func, *iterables, strict=False):
    if not strict:
        return __map(func, *iterables)
    return _map_strict(func, iterables)


def _map_strict(func, iterables):
    for row in _zip_strict(iterables):
        yield func(*row)


class _Interpolation:
    __match_args__ = ("value", "expression", "conversion", "format_spec")

    def __init__(self, value, expression="", conversion=None, format_spec=""):
        self.value = value
        self.expression = expression
        self.conversion = conversion
        self.format_spec = format_spec

    def __repr__(self):
        return "Interpolation(" + repr(self.value) + ", " + repr(self.expression) + ", " + repr(self.conversion) + ", " + repr(self.format_spec) + ")"


class _Template:
    def __init__(self, strings, interpolations):
        self.strings = strings
        self.interpolations = interpolations

    @property
    def values(self):
        return tuple([i.value for i in self.interpolations])

    def __iter__(self):
        for k in range(len(self.interpolations)):
            if self.strings[k]:
                yield self.strings[k]
            yield self.interpolations[k]
        if self.strings[-1]:
            yield self.strings[-1]

    def __repr__(self):
        return "Template(strings=" + repr(self.strings) + ", interpolations=" + repr(self.interpolations) + ")"


def _interpolation(parts):
    return _Interpolation(parts[0], parts[1], parts[2], parts[3])


def _template(strings, interpolations):
    return _Template(strings, interpolations)


def _arity_error(name, names, got, required):
    names = names.split(",")[got:required]
    quoted = ["'" + n + "'" for n in names]
    if len(quoted) == 1:
        listing = quoted[0]
    elif len(quoted) == 2:
        listing = quoted[0] + " and " + quoted[1]
    else:
        listing = ", ".join(quoted[:-1]) + ", and " + quoted[-1]
    return TypeError(name + "() missing " + str(len(quoted)) + " required positional argument" + ("" if len(quoted) == 1 else "s") + ": " + listing)


def _f_fromhex(s):
    v = __float_from_hex(s)
    if v is None:
        raise ValueError("invalid hexadecimal floating-point string")
    if (v == _f_inf or v == -_f_inf) and "n" not in s.lower():
        raise OverflowError("hexadecimal value too large to represent as a float")
    return v


__FLOAT["hex"] = __float_hex


class GenericAlias:
    def __init__(self, origin, args):
        self.__origin__ = origin
        if not isinstance(args, tuple):
            args = (args,)
        self.__args__ = args

    def __repr__(self):
        parts = []
        for a in self.__args__:
            parts.append(a.__name__ if hasattr(a, "__name__") else repr(a))
        return self.__origin__.__name__ + "[" + ", ".join(parts) + "]"

    def __eq__(self, other):
        return isinstance(other, GenericAlias) and self.__origin__ is other.__origin__ and self.__args__ == other.__args__

    def __hash__(self):
        return hash((self.__origin__, self.__args__))

    def __call__(self, *args, **kw):
        return self.__origin__(*args, **kw)


def __getitem__(obj, key):
    return GenericAlias(obj, key)


def __register_module(name, module):
    try:
        __module_sys.modules[name] = module
    except NameError:
        pass


def _format_spec(v, spec):
    if __typecode(v) == 25:
        return format(v, spec)
    return ("{:" + spec + "}").format(v)


def _d_update(d, other=(), **kw):
    if hasattr(other, "keys"):
        for k in other.keys():
            d[k] = other[k]
    else:
        for k, v in other:
            d[k] = v
    for k in kw:
        d[k] = kw[k]


__DICT["update"] = _d_update


def _range_index(x):
    if isinstance(x, int):
        return x
    if hasattr(x, "__index__"):
        return x.__index__()
    raise TypeError("'" + type(x).__name__ + "' object cannot be interpreted as an integer")


def _range_steps(start, stop, step):
    if all([-0x8000000000000000 <= x <= 0x7FFFFFFFFFFFFFFF for x in (start, stop, step)]):
        return _range_iter(start, stop, step)
    return _long_range(start, stop, step)

def _long_range(at, stop, step):
    while at < stop if step > 0 else at > stop:
        yield at
        at += step

class range:
    def __init__(self, a, b=None, c=None):
        if b is None:
            self.start = 0
            self.stop = _range_index(a)
            self.step = 1
        else:
            self.start = _range_index(a)
            self.stop = _range_index(b)
            self.step = 1 if c is None else _range_index(c)
        if self.step == 0:
            raise ValueError("range() arg 3 must not be zero")

    def _count(self):
        start = self.start
        stop = self.stop
        step = self.step
        if step > 0:
            if start >= stop:
                return 0
            return (stop - start + step - 1) // step
        if start <= stop:
            return 0
        return (start - stop - step - 1) // (-step)

    def __len__(self):
        return self._count()

    def __bool__(self):
        return self._count() > 0

    def __iter__(self):
        return _range_steps(self.start, self.stop, self.step)

    def __reversed__(self):
        n = self._count()
        return _range_steps(self.start + (n - 1) * self.step, self.start - self.step, -self.step) if n else iter(())

    def __contains__(self, x):
        if isinstance(x, int):
            if self.step > 0:
                if x < self.start or x >= self.stop:
                    return False
            else:
                if x > self.start or x <= self.stop:
                    return False
            return (x - self.start) % self.step == 0
        for v in self:
            if v == x:
                return True
        return False

    def __getitem__(self, i):
        if isinstance(i, slice):
            n = self._count()
            s, e, st = i.indices(n)
            return range(self.start + s * self.step, self.start + e * self.step, self.step * st)
        i = _range_index(i)
        n = self._count()
        if i < 0:
            i += n
        if i < 0 or i >= n:
            raise IndexError("range object index out of range")
        return self.start + i * self.step

    def __eq__(self, other):
        if not isinstance(other, range):
            return NotImplemented
        n = self._count()
        if n != other._count():
            return False
        if n == 0:
            return True
        if self.start != other.start:
            return False
        return n == 1 or self.step == other.step

    def __hash__(self):
        n = self._count()
        if n == 0:
            return hash((0, None, None))
        if n == 1:
            return hash((1, self.start, None))
        return hash((n, self.start, self.step))

    def __repr__(self):
        if self.step == 1:
            return "range(" + repr(self.start) + ", " + repr(self.stop) + ")"
        return "range(" + repr(self.start) + ", " + repr(self.stop) + ", " + repr(self.step) + ")"

    def count(self, x):
        return 1 if x in self else 0

    def index(self, x):
        if x not in self:
            raise ValueError(repr(x) + " is not in range")
        return (x - self.start) // self.step


def __sequence_iter(o):
    i = 0
    while True:
        try:
            v = o[i]
        except IndexError:
            return
        yield v
        i += 1


def iter(obj, sentinel=__NO):
    if sentinel is __NO:
        return _iter_native(obj)
    if not callable(obj):
        raise TypeError("iter(v, w): v must be callable")
    return _call_iter(obj, sentinel)


def _call_iter(f, sentinel):
    while True:
        v = f()
        if v == sentinel:
            return
        yield v


def __index_object(on, key):
    if isinstance(key, slice):
        return on[key.start:key.stop:key.step]
    if hasattr(key, "__index__"):
        return on[key.__index__()]
    raise TypeError(type(on).__name__ + " indices must be integers or slices, not " + type(key).__name__)


_HASH_MOD = 2305843009213693951


def _hash_int(n):
    if n >= 0:
        r = n % _HASH_MOD
    else:
        r = -((-n) % _HASH_MOD)
    return -2 if r == -1 else r


def _hash_float(x):
    if x != x:
        return 0
    if x == _f_inf:
        return 314159
    if x == -_f_inf:
        return -314159
    n, d = __f_as_integer_ratio(x)
    if d == 1:
        return _hash_int(n)
    k = d.bit_length() - 1
    r = (abs(n) * (1 << ((-k) % 61))) % _HASH_MOD
    if n < 0:
        r = -r
    return -2 if r == -1 else r


def hash(x):
    t = __typecode(x)
    if t == 3 or t == 4 or t == 6 or t == 38:
        return _hash_int(int(x))
    if t == 5:
        return _hash_float(x)
    if t == 25:
        cls = type(x)
        if __hasattr(cls, "__hash__"):
            method = __getattr(cls, "__hash__")
            if method is None:
                raise TypeError("unhashable type: '" + cls.__name__ + "'")
            r = method(x)
            if isinstance(r, int):
                return _hash_int(int(r))
            raise TypeError("__hash__ method should return an integer")
        return _hash_int(id(x))
    return _hash_native(x)


def _ev_tokens(s):
    out = []
    i = 0
    n = len(s)
    while i < n:
        c = s[i]
        if c == " " or c == "\n" or c == "\t":
            i += 1
        elif c.isalpha() or c == "_":
            j = i
            while j < n and (s[j].isalnum() or s[j] == "_"):
                j += 1
            out.append(("n", s[i:j]))
            i = j
        elif c.isdigit():
            j = i
            while j < n and (s[j].isdigit() or s[j] == "."):
                j += 1
            t = s[i:j]
            out.append(("c", float(t) if "." in t else int(t)))
            i = j
        elif c == "'" or c == '"':
            j = s.index(c, i + 1)
            out.append(("c", s[i + 1:j]))
            i = j + 1
        elif c in "(),.:=[]":
            out.append(("p", c))
            i += 1
        else:
            raise SyntaxError("expression text is not supported by the standalone runtime: " + s)
    out.append(("e", ""))
    return out


class _EvParser:
    def __init__(self, tokens):
        self.t = tokens
        self.i = 0

    def peek(self, k=0):
        return self.t[self.i + k] if self.i + k < len(self.t) else ("e", "")

    def take(self):
        tok = self.t[self.i]
        self.i += 1
        return tok

    def punct(self, c):
        tok = self.take()
        if tok != ("p", c):
            raise SyntaxError("invalid syntax")

    def expr(self):
        if self.peek() == ("n", "lambda"):
            self.take()
            params = []
            while self.peek() != ("p", ":"):
                params.append(self.take()[1])
                if self.peek() == ("p", ","):
                    self.take()
            self.take()
            return ("lambda", params, self.expr())
        return self.postfix()

    def items(self, close):
        out = []
        trailing = False
        while self.peek() != ("p", close):
            out.append(self.expr())
            trailing = False
            if self.peek() == ("p", ","):
                self.take()
                trailing = True
        self.take()
        return out, trailing

    def postfix(self):
        node = self.primary()
        while True:
            tok = self.peek()
            if tok == ("p", "."):
                self.take()
                node = ("attr", node, self.take()[1])
            elif tok == ("p", "("):
                self.take()
                args = []
                kws = []
                while self.peek() != ("p", ")"):
                    if self.peek()[0] == "n" and self.peek(1) == ("p", "="):
                        name = self.take()[1]
                        self.take()
                        kws.append((name, self.expr()))
                    else:
                        args.append(self.expr())
                    if self.peek() == ("p", ","):
                        self.take()
                self.take()
                node = ("call", node, args, kws)
            else:
                return node

    def primary(self):
        kind, v = self.take()
        if kind == "n":
            return ("name", v)
        if kind == "c":
            return ("const", v)
        if (kind, v) == ("p", "("):
            items, trailing = self.items(")")
            if len(items) == 1 and not trailing:
                return items[0]
            return ("tuple", items)
        if (kind, v) == ("p", "["):
            items, trailing = self.items("]")
            return ("list", items)
        raise SyntaxError("invalid syntax")


def _ev_lookup(name, scope):
    for d in scope:
        if name in d:
            return d[name]
    g = __globals()
    if name in g:
        return g[name]
    raise NameError("name '" + name + "' is not defined")


def _ev_run(a, scope):
    k = a[0]
    if k == "const":
        return a[1]
    if k == "name":
        return _ev_lookup(a[1], scope)
    if k == "tuple":
        return tuple([_ev_run(x, scope) for x in a[1]])
    if k == "list":
        return [_ev_run(x, scope) for x in a[1]]
    if k == "attr":
        return getattr(_ev_run(a[1], scope), a[2])
    if k == "call":
        f = _ev_run(a[1], scope)
        args = [_ev_run(x, scope) for x in a[2]]
        kw = {}
        for name, x in a[3]:
            kw[name] = _ev_run(x, scope)
        return f(*args, **kw)
    params = a[1]
    body = a[2]

    def fn(*args):
        if len(args) != len(params):
            raise TypeError("<lambda>() takes " + str(len(params)) + " positional arguments but " + str(len(args)) + " were given")
        inner = {}
        for i in range(len(params)):
            inner[params[i]] = args[i]
        return _ev_run(body, [inner] + scope)
    return fn


def eval(source, globals=None, locals=None):
    scope = []
    if locals is not None:
        scope.append(locals)
    if globals is not None:
        scope.append(globals)
    return _ev_run(_EvParser(_ev_tokens(source)).expr(), scope)
