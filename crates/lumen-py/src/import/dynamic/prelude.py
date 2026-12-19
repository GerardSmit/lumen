_bind = __bind
_rawget = __rawget
_rawset = __rawset
_hasown = __hasown
_raw_remove = __raw_remove
_keys = __keys
_cell_get = __cell_get
_super_get = __super_get
_allocate = __allocate
_typecode = __typecode
__ready = False
# Defined at the end of the prelude, which already tests for them.
bytes = bytearray = memoryview = None


def __is_class(x):
    return __typecode(x) == 25 and __class_name(x) is not None


# Calls that pass `**` use it, from the first class the prelude makes on.
def __kw_merge(d, other, f):
    # A plain dict is read directly: the prelude defines its methods later.
    if __typecode(other) == 18:
        keys = _keys(other)
    elif hasattr(other, "keys"):
        keys = other.keys()
    else:
        raise TypeError(f"{getattr(f, '__qualname__', 'function')}() argument after ** must be a mapping, not {type(other).__name__}")
    for k in keys:
        if k in d:
            raise TypeError(f"{getattr(f, '__qualname__', 'function')}() got multiple values for keyword argument '{k}'")
        d[k] = other[k]


__class_meta(object, type)
__class_meta(type, type)


__INPLACE_NAMES = (
    "__iadd__", "__isub__", "__imul__", "__itruediv__", "__ifloordiv__", "__imod__", "__ipow__", "__iand__", "__ior__",
    "__ixor__", "__ilshift__", "__irshift__",
)


def __inplace_op(op, a, b):
    if op >= len(__INPLACE_NAMES):
        return None
    f = __getattr(type(a), __INPLACE_NAMES[op], None)
    if f is None:
        return None
    r = f(a, b)
    if r is NotImplemented:
        return None
    return (r,)


def __matmul(a, b):
    ta, tb = type(a), type(b)
    f = __getattr(ta, "__matmul__", None)
    g = None if ta is tb else __getattr(tb, "__rmatmul__", None)
    if g is not None and issubclass(tb, ta) and g is not __getattr(ta, "__rmatmul__", None):
        r = g(b, a)
        if r is not NotImplemented:
            return r
        g = None
    if f is not None:
        r = f(a, b)
        if r is not NotImplemented:
            return r
    if g is not None:
        r = g(b, a)
        if r is not NotImplemented:
            return r
    raise TypeError(f"unsupported operand type(s) for @: '{ta.__name__}' and '{tb.__name__}'")


def __imatmul(a, b):
    f = __getattr(type(a), "__imatmul__", None)
    if f is not None:
        r = f(a, b)
        if r is not NotImplemented:
            return r
    try:
        return __matmul(a, b)
    except TypeError:
        raise TypeError(
            f"unsupported operand type(s) for @=: '{type(a).__name__}' and '{type(b).__name__}'"
        ) from None


def __pos(x):
    f = __getattr(type(x), "__pos__", None)
    if f is not None:
        return f(x)
    if isinstance(x, (int, float, complex)):
        return -(-x)
    raise TypeError(f"bad operand type for unary +: '{type(x).__name__}'")


def __slice_key(start, stop, step):
    return slice(start, stop, step)


def __is_type_native(x):
    return (
        __box_name(x) is not None or x is bool or x is range or x is enumerate or x is zip or x is map
        or x is filter or x is reversed
    )


def __fiber_type(x):
    info = __fiber_info(x)
    if info is None:
        return generator
    if info[0] == 2:
        return coroutine
    if info[0] == 17:
        return async_generator
    return generator


def __type_of(x):
    t = __typecode(x)
    if t == 25:
        if __class_name(x) is None:
            return __metatable(x)
        m = __class_meta(x)
        return type if m is None else m
    if t == 4 or t == 6 or t == 38:
        return int
    if t == 5:
        return float
    if t == 3:
        return bool
    if t == 16:
        return str
    if t == 17:
        return list
    if t == 18:
        return dict
    if t == 19:
        return set
    if t == 41:
        return frozenset
    if t == 24:
        return tuple
    if t == 34:
        if __bytes_kind(x) == 1:
            return bytes
        return bytearray
    if t == 0:
        return NoneType
    if t == 27 or t == 22 or t == 23:
        return __fiber_type(x)
    if t == 20:
        if __function_bound(x) is not None:
            return method
        return function
    if t == 8:
        if __is_type_native(x):
            return type
        return builtin_function_or_method
    return __metatable(x)


def __object_init_subclass(cls, **kw):
    if kw:
        raise TypeError(cls.__name__ + ".__init_subclass__() takes no keyword arguments")


def __object_ne(self, other):
    return not (self == other)


def __object_repr(self):
    c = type(self)
    return "<" + str(c.__module__) + "." + str(c.__qualname__) + " object at 0x" + __hex_id(id(self)) + ">"


def __hex_id(n):
    digits = "0123456789abcdef"
    if n == 0:
        return "0"
    s = ""
    while n:
        s = digits[n & 15] + s
        n = n >> 4
    return s


def __object_str(self):
    return repr(self)


def __type_prepare(*args, **kw):
    return {}


def __type_instancecheck(cls, x):
    return __isinstance(x, cls)


def __type_subclasscheck(cls, sub):
    return __issubclass(sub, cls)


def __type_subclasses(cls):
    subs = __rawget(cls, "\x00subs")
    return [] if subs is None else list(subs)


def __type_mro(cls):
    return list(__class_chain(cls))


def __unhashable(self):
    raise TypeError("unhashable type: '" + type(self).__name__ + "'")


def __bname(b):
    n = __name_of(b, __typecode(b))
    if isinstance(n, str):
        return n
    return __tname(b)


def __class_bases(cls):
    b = __rawget(cls, "\x00bases")
    if b is not None:
        return b
    if cls is object:
        return ()
    p = __metatable(cls)
    if p is None:
        return (object,)
    return (p,)


def __abstract_refusal(cls, names):
    names = sorted(names)
    if not names:
        __rawset(cls, "\x00refusal", None)
        __class_flags(cls, __class_flags(cls) & 9)
        return
    shown = ", ".join(names)
    word = "method" if len(names) == 1 else "methods"
    __rawset(cls, "\x00refusal", "Can't instantiate abstract class " + __class_name(cls) + " with abstract " + word + " " + shown)
    __class_flags(cls, __class_flags(cls) | 4)


def __type_setattr(cls, name, value):
    if name == "__name__":
        if __typecode(value) != 16:
            raise TypeError("can only assign string to " + __class_name(cls) + ".__name__, not '" + __tname(value) + "'")
        __class_rename(cls, value)
        return None
    if name == "__bases__" or name == "__mro__" or name == "__base__":
        raise AttributeError("attribute '" + name + "' of 'type' objects is not writable")
    __field_set(cls, name, value)
    if name == "__abstractmethods__":
        __abstract_refusal(cls, value)
    return None


def __type_delattr(cls, name):
    if name == "__name__" or name == "__mro__" or name == "__bases__":
        raise TypeError("cannot delete '" + name + "' attribute of immutable type '" + __class_name(cls) + "'")
    if not __field_delete(cls, name):
        __no_attr(cls, name)
    if name == "__abstractmethods__":
        __abstract_refusal(cls, ())


def __wrap_getattr(user):
    def getattr_hook(self, name):
        if name[:2] == "__" and name[-2:] == "__":
            r = __special(self, name)
            if r is not __missing:
                return r
        return user(self, name)
    return getattr_hook


def __calc_meta(meta, bases):
    winner = meta
    for b in bases:
        bm = __type_of(b)
        if issubclass(winner, bm):
            continue
        if issubclass(bm, winner):
            winner = bm
            continue
        raise TypeError("metaclass conflict: the metaclass of a derived class must be a (non-strict) subclass of the metaclasses of all its bases")
    return winner


def __type_new(mcs, name, bases=None, ns=None, **kw):
    if bases is None:
        if ns is not None:
            raise TypeError("type() takes 1 or 3 arguments")
        return __type_of(name)
    if ns is None:
        raise TypeError("type() takes 1 or 3 arguments")
    if __typecode(name) != 16:
        raise TypeError("type.__new__() argument 1 must be str, not " + __tname(name))
    if __typecode(ns) != 18:
        raise TypeError("type.__new__() argument 3 must be dict, not " + __tname(ns))
    given = []
    real = []
    has_object = False
    for b in bases:
        given.append(b)
        if not __is_class(b):
            b = __box_class(b)
            if b is None:
                raise TypeError("subclassing the built-in type '" + __bname(given[-1]) + "' is not supported")
        real.append(b)
        for c in __class_chain(b):
            if c is object:
                has_object = True
    full = list(real)
    if not has_object:
        full.append(object)
    cls = __class_create(name, full, mcs)
    __rawset(cls, "\x00bases", tuple(given) if given else (object,))
    closed = False
    slot_names = []
    if "__slots__" in ns:
        slots = ns["__slots__"]
        if __typecode(slots) == 16:
            slots = (slots,)
        closed = True
        for b in real:
            if b is not object and __class_flags(b) & 1 == 0:
                closed = False
        for s in slots:
            if s == "__dict__":
                closed = False
            elif s != "__weakref__":
                if s[:2] == "__" and s[-2:] != "__" and name.lstrip("_"):
                    s = "_" + name.lstrip("_") + s
                if s in ns:
                    raise ValueError("'" + s + "' in __slots__ conflicts with class variable")
                slot_names.append(s)
    for k in list(ns):
        v = ns[k]
        if k == "__init_subclass__" or k == "__class_getitem__":
            if __typecode(v) == 20:
                v = classmethod(v)
        elif k == "__hash__" and v is None:
            v = __unhashable
        elif k == "__getattr__" and __typecode(v) == 20:
            v = __wrap_getattr(v)
        __rawset(cls, k, v)
    if "__eq__" in ns and "__hash__" not in ns:
        __rawset(cls, "__hash__", __unhashable)
    if "__module__" not in ns:
        __rawset(cls, "__module__", "builtins")
    if "__qualname__" not in ns:
        __rawset(cls, "__qualname__", name)
    if "__doc__" not in ns:
        __rawset(cls, "__doc__", None)
    for s in slot_names:
        member = _Slot(s)
        __class_flags(member, 128)
        __rawset(cls, s, member)
    flags = 1 if closed else 0
    for b in real:
        flags |= __class_flags(b) & 8
    if flags:
        __class_flags(cls, flags)
    for k in list(ns):
        v = ns[k]
        if __typecode(v) == 25 and __class_name(v) is None:
            owner = __metatable(v)
            f = None if owner is None else __getattr(owner, "__set_name__", None)
            if f is not None:
                f(v, cls, k)
    for b in real:
        subs = __rawget(b, "\x00subs")
        if subs is None:
            subs = []
            __rawset(b, "\x00subs", subs)
        subs.append(cls)
    if __ready:
        init = __super_get(cls, cls, "__init_subclass__")
        init(**kw)
    return cls


def __build_class__(body, name, *bases, **kw):
    orig = bases
    if bases:
        out = []
        changed = False
        for b in bases:
            t = __typecode(b)
            if t == 25 or t == 8:
                out.append(b)
            else:
                f = __getattr(b, "__mro_entries__", None)
                if f is None:
                    out.append(b)
                else:
                    out.extend(f(orig))
                    changed = True
        if changed:
            bases = tuple(out)
    meta = None
    if "metaclass" in kw:
        meta = kw["metaclass"]
        del kw["metaclass"]
    if meta is None:
        meta = type if not bases else __type_of(bases[0])
    if __is_class(meta):
        meta = __calc_meta(meta, bases)
    prepare = __getattr(meta, "__prepare__", None)
    ns = {} if prepare is None else prepare(name, bases, **kw)
    body(ns)
    if bases is not orig:
        ns["__orig_bases__"] = orig
    cell = None
    if "__classcell__" in ns:
        cell = ns["__classcell__"]
        if __typecode(ns) == 18:
            del ns["__classcell__"]
    if __typecode(ns) == 18 and "__classdictcell__" in ns:
        del ns["__classdictcell__"]
    cls = meta(name, bases, ns, **kw)
    if cell is not None:
        __cell_set(cell, cls)
    return cls


object.__init__ = __ignore
object.__new__ = __allocate
object.__getattribute__ = __field_get
object.__setattr__ = __field_set
object.__delattr__ = __field_delete
object.__eq__ = __raw_equal
object.__ne__ = __object_ne
object.__repr__ = __object_repr
object.__str__ = __object_str
type.__new__ = __type_new
type.__call__ = __instantiate
type.__init__ = __ignore
type.__prepare__ = __type_prepare
type.__instancecheck__ = __type_instancecheck
type.__subclasscheck__ = __type_subclasscheck
type.__subclasses__ = __type_subclasses
type.mro = __type_mro
type.__setattr__ = __type_setattr
type.__delattr__ = __type_delattr


__BOXES = []


class _Box:
    def __new__(cls, *args, **kw):
        o = _allocate(cls)
        c = cls._ctor
        if c is list or c is dict or c is set:
            _rawset(o, "\x00v", c())
        else:
            _rawset(o, "\x00v", c(*args, **kw))
        return o

    def __init__(self, *args, **kw):
        c = type(self)._ctor
        v = _rawget(self, "\x00v")
        if c is list:
            v.clear()
            if args:
                v.extend(args[0])
        elif c is dict:
            v.clear()
            v.update(*args, **kw)
        elif c is set:
            v.clear()
            if args:
                v.update(args[0])

    def __getattr__(self, name):
        return getattr(_rawget(self, "\x00v"), name)

    def __eq__(self, other):
        return _rawget(self, "\x00v") == other

    def __ne__(self, other):
        return _rawget(self, "\x00v") != other

    def __hash__(self):
        return hash(_rawget(self, "\x00v"))

    def __repr__(self):
        return repr(_rawget(self, "\x00v"))

    def __str__(self):
        return str(_rawget(self, "\x00v"))

    def __format__(self, spec):
        return ("{:" + spec + "}").format(_rawget(self, "\x00v"))

    def __neg__(self):
        return -_rawget(self, "\x00v")

    def __pos__(self):
        return +_rawget(self, "\x00v")

    def __invert__(self):
        return ~_rawget(self, "\x00v")

    def __abs__(self):
        return abs(_rawget(self, "\x00v"))


__class_flags(_Box, 8)


class NoneType:
    pass


class function:
    pass


class method:
    pass


class builtin_function_or_method:
    pass


class generator:
    pass


class coroutine:
    pass


class async_generator:
    pass


class frame:
    pass


__NO = object()
__missing = object()


def __exc(e):
    if callable(e):
        e = e()
    h = __handled
    if h is not False and h is not None and h is not e and getattr(e, "__context__", None) is None:
        try:
            e.__context__ = h
        except AttributeError:
            pass
    return e


def __delattr(o, name):
    if __typecode(o) == 25:
        if not __field_remove(o, name):
            __no_attr(o, name)
        return None
    if not __hasattr(o, name):
        __no_attr(o, name)
    __delattr_native(o, name)


def __chain(e, prev):
    if prev is not False and prev is not None and prev is not e:
        try:
            if getattr(e, "__context__", None) is None:
                e.__context__ = prev
        except AttributeError:
            pass


def __context(mgr, is_async):
    enter, exit = ("__aenter__", "__aexit__") if is_async else ("__enter__", "__exit__")
    t = type(mgr)
    if __getattr(t, enter, None) is None or __getattr(t, exit, None) is None:
        what = "asynchronous context manager" if is_async else "context manager"
        raise TypeError(f"'{t.__name__}' object does not support the {what} protocol")
    return (getattr(mgr, exit), getattr(mgr, enter))


def __with_exit(exit, exc):
    global __handled
    saved = __handled
    __handled = exc
    try:
        return exit(type(exc), exc, getattr(exc, "__traceback__", None))
    finally:
        __handled = saved


def __raise_from(e, cause):
    e = __exc(e)
    if cause is not None:
        e.__cause__ = __exc(cause)
    return e


def _pname(p):
    n = p._pname
    if n is None and p.fget is not None:
        n = getattr(p.fget, "__name__", None)
    return n if n is not None else "?"


def _property_copy(p, g, s, d):
    n = type(p)(g, s, d, p.__doc__)
    n._pname = p._pname
    return n


class property:
    def __init__(self, fget=None, fset=None, fdel=None, doc=None):
        self.fget = fget
        self.fset = fset
        self.fdel = fdel
        if doc is None and fget is not None:
            doc = getattr(fget, "__doc__", None)
        self.__doc__ = doc
        self._pname = None
        self.__isabstractmethod__ = False
        for f in (fget, fset, fdel):
            if f is not None and getattr(f, "__isabstractmethod__", False):
                self.__isabstractmethod__ = True

    def __set_name__(self, owner, name):
        self._pname = name

    def __getattr__(self, name):
        if name == "__name__":
            for f in (self.fget, self.fset, self.fdel):
                if f is not None:
                    n = getattr(f, "__name__", None)
                    if n is not None:
                        return n
            if self._pname is not None:
                return self._pname
        raise AttributeError("'property' object has no attribute '" + name + "'")

    def __get__(self, obj, owner=None):
        if obj is None:
            return self
        f = self.fget
        if f is None:
            raise AttributeError("property '" + _pname(self) + "' of '" + type(obj).__name__ + "' object has no getter")
        return f(obj)

    def __set__(self, obj, value):
        f = self.fset
        if f is None:
            raise AttributeError("property '" + _pname(self) + "' of '" + type(obj).__name__ + "' object has no setter")
        f(obj, value)

    def __delete__(self, obj):
        f = self.fdel
        if f is None:
            raise AttributeError("property '" + _pname(self) + "' of '" + type(obj).__name__ + "' object has no deleter")
        f(obj)

    def getter(self, fget):
        return _property_copy(self, fget, self.fset, self.fdel)

    def setter(self, fset):
        return _property_copy(self, self.fget, fset, self.fdel)

    def deleter(self, fdel):
        return _property_copy(self, self.fget, self.fset, fdel)


class staticmethod:
    def __init__(self, f):
        self.__func__ = f
        self.__wrapped__ = f
        self.__isabstractmethod__ = getattr(f, "__isabstractmethod__", False)
        self.__doc__ = getattr(f, "__doc__", None)

    def __get__(self, obj, owner=None):
        return self.__func__

    def __call__(self, *args, **kw):
        return self.__func__(*args, **kw)


class classmethod:
    def __init__(self, f):
        self.__func__ = f
        self.__wrapped__ = f
        self.__isabstractmethod__ = getattr(f, "__isabstractmethod__", False)
        self.__doc__ = getattr(f, "__doc__", None)

    def __get__(self, obj, owner=None):
        if owner is None:
            owner = type(obj)
        return _bind(self.__func__, owner)


class _Slot:
    def __init__(self, name):
        self._name = name

    def __get__(self, obj, owner=None):
        if obj is None:
            return self
        if not _hasown(obj, self._name):
            raise AttributeError("'" + type(obj).__name__ + "' object has no attribute '" + self._name + "'")
        return _rawget(obj, self._name)

    def __set__(self, obj, value):
        _rawset(obj, self._name, value)

    def __delete__(self, obj):
        if not _raw_remove(obj, self._name):
            raise AttributeError("'" + type(obj).__name__ + "' object has no attribute '" + self._name + "'")


class _Cell:
    def __init__(self, c):
        self._c = c

    def _contents(self):
        return _cell_get(self._c)

    cell_contents = property(_contents)

    def __repr__(self):
        return "<cell at 0x0>"


class _DictProxy:
    def __init__(self, owner, readonly):
        self._o = owner
        self._ro = readonly

    def __getitem__(self, key):
        if _hasown(self._o, key):
            return _rawget(self._o, key)
        raise KeyError(key)

    def __setitem__(self, key, value):
        if self._ro:
            raise TypeError("'mappingproxy' object does not support item assignment")
        _rawset(self._o, key, value)

    def __delitem__(self, key):
        if self._ro:
            raise TypeError("'mappingproxy' object does not support item deletion")
        if not _raw_remove(self._o, key):
            raise KeyError(key)

    def __contains__(self, key):
        return _hasown(self._o, key)

    def _names(self):
        return [k for k in _keys(self._o) if not (isinstance(k, str) and k[:1] == "\x00")]

    def __iter__(self):
        return iter(self._names())

    def __len__(self):
        return len(self._names())

    def keys(self):
        return self._names()

    def values(self):
        return [_rawget(self._o, k) for k in self._names()]

    def items(self):
        return [(k, _rawget(self._o, k)) for k in self._names()]

    def get(self, key, default=None):
        if _hasown(self._o, key):
            return _rawget(self._o, key)
        return default

    def setdefault(self, key, default=None):
        if _hasown(self._o, key):
            return _rawget(self._o, key)
        self[key] = default
        return default

    def pop(self, key, *default):
        if _hasown(self._o, key):
            v = _rawget(self._o, key)
            del self[key]
            return v
        if default:
            return default[0]
        raise KeyError(key)

    def update(self, other=(), **kw):
        if self._ro:
            raise AttributeError("'mappingproxy' object has no attribute 'update'")
        if hasattr(other, "keys"):
            for k in other.keys():
                self[k] = other[k]
        else:
            for k, v in other:
                self[k] = v
        for k in kw:
            self[k] = kw[k]

    def copy(self):
        return dict(self.items())

    def __eq__(self, other):
        return dict(self.items()) == other

    def __repr__(self):
        r = repr(dict(self.items()))
        return "mappingproxy(" + r + ")" if self._ro else r


class super:
    def __init__(self, t=None, obj=None):
        _rawset(self, "_t", t)
        _rawset(self, "_o", obj)

    def __getattribute__(self, name):
        if name == "__class__":
            return super
        o = _rawget(self, "_o")
        try:
            return _super_get(_rawget(self, "_t"), o, name)
        except AttributeError:
            inner = _rawget(o, "\x00v") if _typecode(o) == 25 else None
            if inner is None:
                raise
            return getattr(inner, name)


def __new_object(cls, *args):
    return cls.__new__(cls, *args)


def __object_reduce(self):
    cls = type(self)
    state = {k: v for k, v in self.__dict__.items()} or None
    items = iter(self) if isinstance(self, list) else None
    pairs = iter(self.items()) if isinstance(self, dict) else None
    return __new_object, (cls,), state, items, pairs


def __object_reduce_ex(self, protocol):
    return self.__reduce__()


object.__reduce__ = __object_reduce
object.__reduce_ex__ = __object_reduce_ex
object.__init_subclass__ = classmethod(__object_init_subclass)
__ready = True


def print(*args, sep=" ", end="\n", file=None, flush=False):
    if sep is None:
        sep = " "
    if end is None:
        end = "\n"
    parts = []
    for a in args:
        parts.append(str(a))
    text = sep.join(parts) + end
    if file is None:
        __write(text)
    else:
        file.write(text)


def ord(c):
    return __codepoint(c, 0)


def sum(iterable, start=0):
    return _sum_native(iterable, start)


def min(*args, key=None, default=__NO):
    if len(args) == 1:
        items = args[0]
    else:
        items = args
    best = __NO
    best_key = None
    for x in items:
        k = x if key is None else key(x)
        if best is __NO or k < best_key:
            best = x
            best_key = k
    if best is __NO:
        if default is __NO:
            raise ValueError("min() arg is an empty sequence")
        return default
    return best


def max(*args, key=None, default=__NO):
    if len(args) == 1:
        items = args[0]
    else:
        items = args
    best = __NO
    best_key = None
    for x in items:
        k = x if key is None else key(x)
        if best is __NO or best_key < k:
            best = x
            best_key = k
    if best is __NO:
        if default is __NO:
            raise ValueError("max() arg is an empty sequence")
        return default
    return best


def divmod(a, b):
    return (a // b, a % b)


def round(x, ndigits=None):
    if isinstance(x, float):
        if ndigits is None:
            if x != x:
                raise ValueError("cannot convert float NaN to integer")
            if x == _f_inf or x == -_f_inf:
                raise OverflowError("cannot convert float infinity to integer")
            return int(__round_even(x))
        if x != x or x == _f_inf or x == -_f_inf:
            return x
        if ndigits >= 0:
            if ndigits > 400:
                return x
            return float(("{:." + str(ndigits) + "f}").format(x))
        if ndigits < -400:
            return 0.0 * x
        p = 10.0 ** (-ndigits)
        return __round_even(x / p) * p
    if isinstance(x, int):
        if ndigits is None or ndigits >= 0:
            return int(x)
        p = 10 ** (-ndigits)
        q, r = divmod(int(x), p)
        twice = r * 2
        if twice > p or (twice == p and q % 2 == 1):
            q += 1
        return q * p
    if ndigits is None:
        return x.__round__()
    return x.__round__(ndigits)


def __merge_sort(order, keys, reverse):
    n = len(order)
    if n < 2:
        return order
    mid = n // 2
    left = __merge_sort(order[:mid], keys, reverse)
    right = __merge_sort(order[mid:], keys, reverse)
    out = []
    i = 0
    j = 0
    nl = len(left)
    nr = len(right)
    while i < nl and j < nr:
        if reverse:
            take_right = keys[left[i]] < keys[right[j]]
        else:
            take_right = keys[right[j]] < keys[left[i]]
        if take_right:
            out.append(right[j])
            j += 1
        else:
            out.append(left[i])
            i += 1
    while i < nl:
        out.append(left[i])
        i += 1
    while j < nr:
        out.append(right[j])
        j += 1
    return out


def sorted(iterable, key=None, reverse=False):
    items = list(iterable)
    n = len(items)
    if n < 2:
        return items
    keys = items
    if key is not None:
        keys = []
        for x in items:
            keys.append(key(x))
    order = []
    i = 0
    while i < n:
        order.append(i)
        i += 1
    order = __merge_sort(order, keys, reverse)
    out = []
    for i in order:
        out.append(items[i])
    return out


def __box_of(b):
    for p in __BOXES:
        if p[0] is b:
            return p[1]
    return None


def __box_name(b):
    if b is int:
        return "int"
    if b is float:
        return "float"
    if b is str:
        return "str"
    if b is tuple:
        return "tuple"
    if b is list:
        return "list"
    if b is dict:
        return "dict"
    if b is set:
        return "set"
    if b is frozenset:
        return "frozenset"
    if b is bytes:
        return "bytes"
    if b is bytearray:
        return "bytearray"
    return None


def _bx_len(self):
    return len(_rawget(self, "\x00v"))


def _bx_iter(self):
    return iter(_rawget(self, "\x00v"))


def _bx_contains(self, item):
    return item in _rawget(self, "\x00v")


def _bx_getitem(self, key):
    return _rawget(self, "\x00v")[key]


def _bx_setitem(self, key, value):
    _rawget(self, "\x00v")[key] = value


def _bx_delitem(self, key):
    del _rawget(self, "\x00v")[key]


def _bx_members(b):
    ns = {"_ctor": b, "__module__": "builtins"}
    if b is not int and b is not float:
        ns["__len__"] = _bx_len
        ns["__iter__"] = _bx_iter
        ns["__contains__"] = _bx_contains
    if b is not int and b is not float and b is not set and b is not frozenset:
        ns["__getitem__"] = _bx_getitem
    if b is list or b is dict or b is bytearray:
        ns["__setitem__"] = _bx_setitem
        ns["__delitem__"] = _bx_delitem
    return ns


def __box_class(b):
    w = __box_of(b)
    if w is not None:
        return w
    n = __box_name(b)
    if n is None:
        return None
    ns = _bx_members(b)
    ns["__qualname__"] = n
    w = type(n, (_Box,), ns)
    __BOXES.append((b, w))
    return w


_is_class = __is_class


def _is_builtin_type(x):
    return __is_builtin_type(x)


class _Union:
    def __init__(self, args):
        self.__args__ = args

    def __repr__(self):
        names = []
        for a in self.__args__:
            names.append("None" if a is None else (a.__name__ if _is_class(a) or _is_builtin_type(a) else repr(a)))
        return " | ".join(names)

    def __eq__(self, other):
        return isinstance(other, _Union) and set(self.__args__) == set(other.__args__)

    def __hash__(self):
        return hash(frozenset(self.__args__))

    def __or__(self, other):
        return _arith_other(8, self, other)[0]


def __is_type_operand(x):
    return x is None or __is_class(x) or __is_builtin_type(x) or (__typecode(x) == 25 and __metatable(x) is _Union)


def __arith_other(op, a, b):
    if op == 8 and __is_type_operand(a) and __is_type_operand(b):
        args = []
        for side in (a, b):
            if __typecode(side) == 25 and __class_name(side) is None:
                args.extend(side.__args__)
            else:
                args.append(side)
        return (_Union(tuple(args)),)
    return None


_arith_other = __arith_other


def isinstance(x, cls):
    k = __typecode(cls)
    if k == 25 and __class_name(cls) is None and __metatable(cls) is _Union:
        return isinstance(x, cls.__args__)
    if k == 24:
        for c in cls:
            if isinstance(x, c):
                return True
        return False
    t = __typecode(x)
    if t == 25:
        w = __box_of(cls)
        if w is not None:
            return __isinstance(x, w)
    if cls is int:
        return t == 4 or t == 6 or t == 3 or t == 38
    if cls is float:
        return t == 5
    if cls is bool:
        return t == 3
    if cls is str:
        return t == 16
    if cls is list:
        return t == 17
    if cls is dict:
        return t == 18
    if cls is set:
        return t == 19
    if cls is frozenset:
        return t == 41
    if cls is tuple:
        return t == 24
    if cls is bytes:
        return t == 34 and __bytes_kind(x) == 1
    if cls is bytearray:
        return t == 34 and __bytes_kind(x) == 2
    if cls is object:
        return True
    if cls is type:
        return t == 8 or (t == 25 and __class_name(x) is not None)
    if k == 25:
        m = __class_meta(cls)
        if m is not None and m is not type:
            f = __getattr(m, "__instancecheck__", None)
            if f is not None and f is not __type_instancecheck:
                return bool(f(cls, x))
    return __isinstance(x, cls)


def issubclass(cls, base):
    if __typecode(base) == 25 and __class_name(base) is None and __metatable(base) is _Union:
        return issubclass(cls, base.__args__)
    if __typecode(base) == 24:
        for b in base:
            if issubclass(cls, b):
                return True
        return False
    if cls is base or base is object:
        return True
    if cls is bool and base is int:
        return True
    if __typecode(cls) == 25:
        w = __box_of(base)
        if w is not None:
            return __issubclass(cls, w)
    if __typecode(base) == 25:
        m = __class_meta(base)
        if m is not None and m is not type:
            f = __getattr(m, "__subclasscheck__", None)
            if f is not None and f is not __type_subclasscheck:
                return bool(f(base, cls))
    return __issubclass(cls, base)


def dir(o=__NO):
    if o is __NO:
        return sorted(__keys(__globals()))
    f = __getattr(type(o), "__dir__", None) if __typecode(o) == 25 else None
    if f is not None:
        return sorted(f(o))
    names = set()
    t = __typecode(o)
    if t == 25:
        if __is_class(o):
            chain = __class_chain(o)
        else:
            names.update(__keys(o))
            chain = __class_chain(type(o))
        for c in chain:
            names.update(__keys(c))
    return sorted(names)


def vars(o=__NO):
    if o is __NO:
        return __globals()
    return o.__dict__


def delattr(o, name):
    __delattr(o, name)


class __Module:
    pass


__Module.__name__ = "module"
__Module.__qualname__ = "module"


class ellipsis:
    def __repr__(self):
        return "Ellipsis"


Ellipsis = ellipsis()


class NotImplementedType:
    def __repr__(self):
        return "NotImplemented"


NotImplemented = NotImplementedType()


def __match_seq(x):
    t = __typecode(x)
    return t == 17 or t == 24


def __match_map(x):
    return __typecode(x) == 18


def __match_keys(subj, keys):
    out = []
    for k in keys:
        if k not in subj:
            return None
        out.append(subj[k])
    return tuple(out)


def __match_rest(subj, keys):
    d = {}
    for k in subj.keys():
        if k not in keys:
            d[k] = subj[k]
    return d


def __match_class(subj, cls, names, npos, nkw):
    if not isinstance(subj, cls):
        return None
    out = []
    if npos > 0:
        if cls is int or cls is str or cls is float or cls is bool or cls is list or cls is dict or cls is tuple or cls is set or cls is frozenset:
            if npos > 1:
                raise TypeError(getattr(cls, "__name__", "?") + "() accepts 1 positional sub-pattern (" + str(npos) + " given)")
            out.append(subj)
        else:
            args = getattr(cls, "__match_args__", ())
            if npos > len(args):
                raise TypeError(getattr(cls, "__name__", "?") + "() accepts " + str(len(args)) + " positional sub-pattern" + ("" if len(args) == 1 else "s") + " (" + str(npos) + " given)")
            i = 0
            while i < npos:
                if not hasattr(subj, args[i]):
                    return None
                out.append(getattr(subj, args[i]))
                i += 1
    for n in names:
        if not hasattr(subj, n):
            return None
        out.append(getattr(subj, n))
    return tuple(out)


def __import_star(m, dest):
    names = getattr(m, "__all__", None)
    if names is None:
        names = [k for k in __keys(m) if not k.startswith("_")]
    if dest is None:
        g = __globals()
        for k in names:
            g[k] = getattr(m, k)
    else:
        for k in names:
            setattr(dest, k, getattr(m, k))


__missing = object()


def __modlookup(m, name):
    v = getattr(m, name, __missing)
    if v is __missing:
        try:
            return __globals()[name]
        except KeyError:
            raise NameError("name '" + name + "' is not defined")
    return v


def __import_from(m, name):
    v = getattr(m, name, __missing)
    if v is __missing:
        raise ImportError("cannot import name '" + name + "' from '" + str(getattr(m, "__name__", "?")) + "'")
    return v


def __s_swapcase(s):
    out = []
    for c in s:
        if c.isupper():
            out.append(c.lower())
        elif c.islower():
            out.append(c.upper())
        else:
            out.append(c)
    return "".join(out)


def __s_title(s):
    out = []
    prev = False
    for c in s:
        if c.isalpha():
            if prev:
                out.append(c.lower())
            else:
                out.append(c.upper())
            prev = True
        else:
            out.append(c)
            prev = False
    return "".join(out)


def __s_casefold(s):
    return s.lower()


def __s_index(s, sub, *rest):
    i = s.find(sub, *rest)
    if i < 0:
        raise ValueError("substring not found")
    return i


def __s_rindex(s, sub, *rest):
    i = s.rfind(sub, *rest)
    if i < 0:
        raise ValueError("substring not found")
    return i


def __s_rsplit(s, sep=None, maxsplit=-1):
    if sep is not None:
        parts = s.split(sep)
        if maxsplit < 0 or len(parts) - 1 <= maxsplit:
            return parts
        cut = len(parts) - maxsplit
        return [sep.join(parts[:cut])] + parts[cut:]
    rest = s.rstrip()
    out = []
    while maxsplit != 0 and rest:
        i = len(rest)
        while i > 0 and not rest[i - 1].isspace():
            i -= 1
        out.append(rest[i:])
        rest = rest[:i].rstrip()
        maxsplit -= 1
    if rest:
        out.append(rest)
    out.reverse()
    return out


def __s_rpartition(s, sep):
    i = s.rfind(sep)
    if i < 0:
        return ("", "", s)
    return (s[:i], sep, s[i + len(sep):])


def __s_zfill(s, width):
    n = width - len(s)
    if n <= 0:
        return s
    if s[:1] == "-" or s[:1] == "+":
        return s[:1] + "0" * n + s[1:]
    return "0" * n + s


def __s_expandtabs(s, tabsize=8):
    out = []
    col = 0
    for c in s:
        if c == "\t":
            if tabsize > 0:
                n = tabsize - col % tabsize
                out.append(" " * n)
                col += n
        else:
            out.append(c)
            if c == "\n" or c == "\r":
                col = 0
            else:
                col += 1
    return "".join(out)


def __s_isalnum(s):
    if not s:
        return False
    for c in s:
        if not (c.isalpha() or c.isdigit()):
            return False
    return True


def __s_istitle(s):
    prev = False
    seen = False
    for c in s:
        if c.isupper():
            if prev:
                return False
            prev = True
            seen = True
        elif c.islower():
            if not prev:
                return False
        else:
            prev = False
    return seen


def __s_translate(s, table):
    out = []
    for c in s:
        k = ord(c)
        if k in table:
            v = table[k]
            if v is not None:
                if isinstance(v, int):
                    out.append(chr(v))
                else:
                    out.append(v)
        else:
            out.append(c)
    return "".join(out)


def __str_maketrans(x, y=None, z=None):
    d = {}
    if y is None:
        for k in x.keys():
            if isinstance(k, str):
                d[ord(k)] = x[k]
            else:
                d[k] = x[k]
        return d
    i = 0
    while i < len(x):
        d[ord(x[i])] = ord(y[i])
        i += 1
    if z is not None:
        for c in z:
            d[ord(c)] = None
    return d


def __l_index(l, x, start=0, stop=None):
    if stop is None:
        stop = len(l)
    i = start
    while i < stop:
        if l[i] is x or l[i] == x:
            return i
        i += 1
    raise ValueError(repr(x) + " is not in list")


def __l_sort(l, key=None, reverse=False):
    l[:] = sorted(l, key, reverse)


def __d_popitem(d):
    if not d:
        raise KeyError("popitem(): dictionary is empty")
    k = list(d)[-1]
    return (k, d.pop(k))


def __dict_fromkeys(keys, value=None):
    d = {}
    for k in keys:
        d[k] = value
    return d


def __set_isdisjoint(a, b):
    for x in b:
        if x in a:
            return False
    return True


def __set_issuperset(a, b):
    for x in b:
        if x not in a:
            return False
    return True


def __set_update(a, *others):
    for o in others:
        for x in o:
            a.add(x)


def __set_pop(a):
    for x in a:
        a.discard(x)
        return x
    raise KeyError("pop from an empty set")


def __set_remove(a, x):
    if x not in a:
        raise KeyError(x)
    a.discard(x)


def __set_difference_update(a, *others):
    for o in others:
        for x in o:
            a.discard(x)


def __set_intersection_update(a, *others):
    for o in others:
        keep = set(o)
        for x in list(a):
            if x not in keep:
                a.discard(x)


def __set_symmetric_difference_update(a, other):
    for x in set(other):
        if x in a:
            a.discard(x)
        else:
            a.add(x)


def __s_isidentifier(s):
    if not s:
        return False
    first = True
    for c in s:
        if c == "_" or c.isalpha():
            first = False
        elif first or not c.isdigit():
            return False
    return True


def __s_isnumeric(s):
    return s.isdigit()


def __s_isascii(s):
    for c in s:
        if ord(c) > 127:
            return False
    return True


def __s_isprintable(s):
    for c in s:
        k = ord(c)
        if k < 32 or (k > 126 and k < 161):
            return False
    return True


def __i_bit_length(n):
    return __bit_length(n)


def __i_conjugate(n):
    return n


def __i_is_integer(n):
    return True


def __f_is_integer(x):
    return x % 1 == 0


__STR = {
    "swapcase": __s_swapcase, "title": __s_title, "casefold": __s_casefold, "index": __s_index,
    "rindex": __s_rindex, "rsplit": __s_rsplit, "rpartition": __s_rpartition, "zfill": __s_zfill,
    "expandtabs": __s_expandtabs, "isalnum": __s_isalnum, "istitle": __s_istitle, "translate": __s_translate,
    "isidentifier": __s_isidentifier, "isnumeric": __s_isnumeric, "isdecimal": __s_isnumeric,
    "isascii": __s_isascii, "isprintable": __s_isprintable,
}
__LIST = {"index": __l_index, "sort": __l_sort}
__FSET = {"isdisjoint": __set_isdisjoint, "issuperset": __set_issuperset}
__TUPLE = {"index": __l_index}
__DICT = {"popitem": __d_popitem}
__SET = {
    "isdisjoint": __set_isdisjoint, "issuperset": __set_issuperset, "update": __set_update, "pop": __set_pop,
    "remove": __set_remove, "difference_update": __set_difference_update,
    "intersection_update": __set_intersection_update,
    "symmetric_difference_update": __set_symmetric_difference_update,
}
def __g_result(r):
    if r.done:
        raise StopIteration(r.value)
    return r.value


def __g_send(g, v=None):
    if v is not None:
        info = __fiber_info(g)
        if info is not None and not info[2]:
            raise TypeError("can't send non-None value to a just-started generator")
    return __g_result(__iter_next(g, v))


def __g_throw(g, e, v=None, tb=None):
    if callable(e):
        e = e() if v is None else e(v)
    return __g_result(__iter_throw(g, e))


def __g_close(g):
    __iter_return(g, None)


def __g_iter(g):
    return g


def __g_next(g):
    return next(g)


__GEN = {
    "send": __g_send, "throw": __g_throw, "close": __g_close, "__iter__": __g_iter, "__next__": __g_next,
    "__await__": __g_iter,
}
__INT = {"bit_length": __i_bit_length, "conjugate": __i_conjugate, "is_integer": __i_is_integer}
__FLOAT = {"is_integer": __f_is_integer, "conjugate": __i_conjugate}


__NATIVE_NAMES = []


def __native_name(obj):
    if not __NATIVE_NAMES:
        d = {}
        g = __globals()
        for k in g:
            if not k.startswith("_") and __typecode(g[k]) == 8:
                if g[k] not in d:
                    d[g[k]] = k
        __NATIVE_NAMES.append(d)
    return __NATIVE_NAMES[0].get(obj)


def __name_of(obj, t):
    if t == 25:
        n = __class_name(obj)
        if n is not None:
            return n
    elif t == 20:
        n = __fname(obj)
        if n is not None:
            return n
    elif t == 8:
        if obj is int:
            return "int"
        if obj is float:
            return "float"
        if obj is str:
            return "str"
        if obj is list:
            return "list"
        if obj is tuple:
            return "tuple"
        if obj is dict:
            return "dict"
        if obj is set:
            return "set"
        if obj is frozenset:
            return "frozenset"
        if obj is range:
            return "range"
        if obj is enumerate:
            return "enumerate"
        if obj is zip:
            return "zip"
        if obj is map:
            return "map"
        if obj is filter:
            return "filter"
        if obj is reversed:
            return "reversed"
        if obj is len:
            return "len"
        if obj is abs:
            return "abs"
        n = __native_name(obj)
        if n is not None:
            return n
    elif t == 3 and obj is bool:
        return "bool"
    return __missing


def __tname(obj):
    t = __typecode(obj)
    if t == 0:
        return "NoneType"
    if t == 20:
        return "function"
    c = type(obj)
    n = __name_of(c, __typecode(c))
    if isinstance(n, str):
        return n
    return "object"


def __no_attr(obj, name):
    if __typecode(obj) == 25 and __class_name(obj) is not None:
        raise AttributeError("type object '" + __class_name(obj) + "' has no attribute '" + name + "'")
    raise AttributeError("'" + __tname(obj) + "' object has no attribute '" + name + "'")


class _Code:
    def __init__(self, name, argcount):
        self.co_name = name
        self.co_argcount = argcount


def __class_special(cls, name):
    if name == "__name__":
        return __class_name(cls)
    if name == "__qualname__":
        return __class_name(cls)
    if name == "__class__":
        m = __class_meta(cls)
        return type if m is None else m
    if name == "__dict__":
        return _DictProxy(cls, True)
    if name == "__mro__":
        return tuple(__class_chain(cls))
    if name == "__bases__":
        return __class_bases(cls)
    if name == "__base__":
        b = __class_bases(cls)
        return b[0] if b else None
    if name == "__module__":
        return "builtins"
    if name == "__doc__":
        return None
    if name == "__annotations__":
        f = __getattr(cls, "__annotate__", None)
        d = {} if f is None else f(1)
        __rawset(cls, "__annotations__", d)
        return d
    return __missing


def __object_special(obj, name):
    if name == "__class__":
        return __metatable(obj)
    if name == "__dict__":
        if __object_flags(obj) & 1:
            return __missing
        d = __rawget(obj, "\x00dict")
        if d is None:
            d = _DictProxy(obj, False)
            __rawset(obj, "\x00dict", d)
        return d
    return __missing


def __function_special(obj, name):
    if name == "__name__" or name == "__qualname__":
        return __fname(obj)
    if name == "__dict__":
        return _DictProxy(__function_fields(obj), False)
    if name == "__self__" or name == "__func__":
        bound = __function_bound(obj)
        if bound is None:
            return __missing
        return bound[0] if name == "__self__" else bound[1]
    if name == "__type_params__":
        return ()
    if name == "__code__":
        return _Code(__fname(obj), __arity(obj))
    if name == "__defaults__" or name == "__kwdefaults__" or name == "__closure__":
        parts = __function_parts(obj)
        if name == "__defaults__":
            return parts[1]
        if name == "__kwdefaults__":
            return parts[2]
        cells = parts[0]
        if cells is None:
            return None
        return tuple([_Cell(c) for c in cells])
    if name == "__annotations__":
        f = __getattr(obj, "__annotate__", None)
        d = {} if f is None else f(1)
        setattr(obj, "__annotations__", d)
        return d
    if name == "__module__":
        return "__main__"
    if name == "__doc__":
        return None
    return __missing


def __fiber_special(obj, name):
    info = __fiber_info(obj)
    if info is None or len(name) < 4 or name[2] != "_":
        return __missing
    prefix = name[:2]
    if prefix != "gi" and prefix != "cr" and prefix != "ag":
        return __missing
    field = name[3:]
    if field == "running":
        return info[1] == "running"
    if field == "suspended":
        return info[1] == "suspended"
    if field == "frame":
        if info[1] == "dead":
            return None
        return frame()
    if field == "yieldfrom" or field == "await":
        return None
    if field == "code":
        return None
    return __missing


def __special(obj, name):
    t = __typecode(obj)
    if t == 25:
        if __class_name(obj) is not None:
            return __class_special(obj, name)
        return __object_special(obj, name)
    if t == 20:
        r = __function_special(obj, name)
        if r is not __missing:
            return r
    if name == "__class__":
        return __type_of(obj)
    if name == "__name__" or name == "__qualname__":
        return __name_of(obj, t)
    if name == "__new__":
        return __type_of(obj).__new__
    if name == "__dict__" and t == 8:
        return {}
    if name == "__doc__":
        return None
    if name == "__module__":
        return "builtins"
    if t == 22 or t == 27 or t == 23:
        r = __fiber_special(obj, name)
        if r is not __missing:
            return r
    if t == 4 or t == 6 or t == 3 or t == 38:
        if name == "real" or name == "numerator":
            return int(obj)
        if name == "imag":
            return 0
        if name == "denominator":
            return 1
    elif t == 5:
        if name == "real":
            return obj
        if name == "imag":
            return 0.0
    return __missing


__DUNDER = {
    "__len__": lambda a: len(a),
    "__getitem__": lambda a, k: a[k],
    "__iter__": lambda a: iter(a),
    "__reversed__": lambda a: reversed(a),
    "__contains__": lambda a, x: x in a,
    "__add__": lambda a, b: a + b,
    "__radd__": lambda a, b: b + a,
    "__sub__": lambda a, b: a - b,
    "__rsub__": lambda a, b: b - a,
    "__mul__": lambda a, b: a * b,
    "__rmul__": lambda a, b: b * a,
    "__truediv__": lambda a, b: a / b,
    "__rtruediv__": lambda a, b: b / a,
    "__floordiv__": lambda a, b: a // b,
    "__rfloordiv__": lambda a, b: b // a,
    "__mod__": lambda a, b: a % b,
    "__rmod__": lambda a, b: b % a,
    "__pow__": lambda a, b: a ** b,
    "__rpow__": lambda a, b: b ** a,
    "__and__": lambda a, b: a & b,
    "__rand__": lambda a, b: b & a,
    "__or__": lambda a, b: a | b,
    "__ror__": lambda a, b: b | a,
    "__xor__": lambda a, b: a ^ b,
    "__rxor__": lambda a, b: b ^ a,
    "__lshift__": lambda a, b: a << b,
    "__rlshift__": lambda a, b: b << a,
    "__rshift__": lambda a, b: a >> b,
    "__rrshift__": lambda a, b: b >> a,
    "__neg__": lambda a: -a,
    "__pos__": lambda a: +a,
    "__abs__": lambda a: abs(a),
    "__invert__": lambda a: ~a,
    "__eq__": lambda a, b: a == b,
    "__ne__": lambda a, b: a != b,
    "__lt__": lambda a, b: a < b,
    "__le__": lambda a, b: a <= b,
    "__gt__": lambda a, b: a > b,
    "__ge__": lambda a, b: a >= b,
    "__hash__": lambda a: hash(a),
    "__str__": lambda a: str(a),
    "__repr__": lambda a: repr(a),
    "__bool__": lambda a: bool(a),
    "__int__": lambda a: int(a),
    "__index__": lambda a: int(a),
    "__float__": lambda a: float(a),
    "__format__": lambda a, spec="": format(a, spec),
    "__call__": lambda a, *args, **kw: a(*args, **kw),
}


def __setitem_method(a, k, v):
    a[k] = v


def __delitem_method(a, k):
    del a[k]


__DUNDER["__setitem__"] = __setitem_method
__DUNDER["__delitem__"] = __delitem_method


def __builtin_new(base):
    def new(cls, *args):
        o = _allocate(cls)
        _rawset(o, "\x00v", base(*args))
        return o
    return new


def __fallback(obj, name):
    found = __missing if obj is None else __getattr(obj, name, __missing)
    if found is not __missing:
        return found
    r = __special(obj, name)
    if r is not __missing:
        return r
    t = __typecode(obj)
    f = None
    if t == 16:
        f = __STR.get(name)
    elif t == 17:
        f = __LIST.get(name)
    elif t == 24:
        f = __TUPLE.get(name)
    elif t == 18:
        f = __DICT.get(name)
    elif t == 19:
        f = __SET.get(name)
    elif t == 41:
        f = __FSET.get(name)
    elif t == 34:
        f = __BYTES.get(name)
    elif t == 4 or t == 6 or t == 3 or t == 38:
        f = __INT.get(name)
    elif t == 5:
        f = __FLOAT.get(name)
    elif t == 22 or t == 27 or t == 23:
        f = __GEN.get(name)
    elif __is_builtin_type(obj):
        if name == "__new__":
            return __builtin_new(obj)
        if obj is str and name == "maketrans":
            return __str_maketrans
        if obj is dict and name == "fromkeys":
            return __dict_fromkeys
        if name == "fromhex":
            return _f_fromhex if obj is float else _by_fromhex
        if obj is int and name == "from_bytes":
            return _by_from_bytes
        if __builtin_type_has(obj, name):
            return __unbound_method(name)
    if f is None:
        d = __DUNDER.get(name)
        if d is not None:
            if __is_builtin_type(obj) or (t == 25 and __class_name(obj) is not None):
                return d
            f = d
    if f is None:
        __no_attr(obj, name)

    def bound(*args, **kw):
        return f(obj, *args, **kw)
    return bound


def __exc_extra(o, args):
    if isinstance(o, SystemExit):
        o.code = args[0] if len(args) == 1 else (None if len(args) == 0 else args)


def __exc_init(self, *args):
    self.args = args
    __exc_extra(self, args)


def __exc_str(self):
    args = getattr(self, "args", ())
    if len(args) == 0:
        return ""
    if len(args) == 1:
        return str(args[0])
    return str(args)


def __exc_repr(self):
    parts = []
    for a in getattr(self, "args", ()):
        parts.append(repr(a))
    return __class_name(type(self)) + "(" + ", ".join(parts) + ")"


def __key_str(self):
    args = getattr(self, "args", ())
    if len(args) == 1:
        return repr(args[0])
    return __exc_str(self)


def __exc_with_traceback(self, tb):
    return self


def __exc_new(cls, *args):
    o = __create(cls)
    o.args = args
    __exc_extra(o, args)
    return o


def __stop_value(self):
    args = getattr(self, "args", ())
    if len(args) == 0:
        return None
    return args[0]


StopIteration.value = property(__stop_value)


def __exc_add_note(self, note):
    if __typecode(note) != 16:
        raise TypeError("note must be a str, not '" + __tname(note) + "'")
    notes = getattr(self, "__notes__", None)
    if notes is None:
        notes = []
        self.__notes__ = notes
    notes.append(note)


def __exc_suppress(self):
    return self.__cause__ is not None


BaseException.__new__ = __exc_new
BaseException.__init__ = __exc_init
BaseException.__str__ = __exc_str
BaseException.__repr__ = __exc_repr
BaseException.with_traceback = __exc_with_traceback
BaseException.add_note = __exc_add_note
BaseException.__suppress_context__ = property(__exc_suppress)
BaseException.__cause__ = None
BaseException.__context__ = None
BaseException.__traceback__ = None
KeyError.__str__ = __key_str
