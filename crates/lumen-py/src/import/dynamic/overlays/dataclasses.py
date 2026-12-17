

# Tier overlay: the generated methods are closures over the field list instead of
# source text, which the standalone runtime cannot compile.

def _dc_names(names):
    quoted = ["'" + n + "'" for n in names]
    if len(quoted) == 1:
        return quoted[0]
    if len(quoted) == 2:
        return quoted[0] + " and " + quoted[1]
    return ", ".join(quoted[:-1]) + ", and " + quoted[-1]


def _dc_missing(qual, names, kind):
    word = "argument" if len(names) == 1 else "arguments"
    return TypeError(qual + "() missing " + str(len(names)) + " required " + kind + word + ": " + _dc_names(names))


def _dc_make_init(qual, spec):
    fields, std_fields, kw_fields, frozen, has_post_init, slots = spec
    std = [f for f in std_fields if f.init]
    kwonly = [f for f in kw_fields if f.init]
    allowed = set([f.name for f in std] + [f.name for f in kwonly])
    setter = object.__setattr__ if frozen else setattr

    def __init__(*args, **kwargs):
        if not args:
            raise TypeError(qual + "() missing 1 required positional argument: 'self'")
        self = args[0]
        rest = args[1:]
        if len(rest) > len(std):
            raise TypeError(qual + "() takes " + str(len(std) + 1) + " positional arguments but " + str(len(rest) + 1) + " were given")
        values = {}
        for i in range(len(rest)):
            values[std[i].name] = rest[i]
        for k in kwargs:
            if k in values:
                raise TypeError(qual + "() got multiple values for argument '" + k + "'")
            if k not in allowed:
                raise TypeError(qual + "() got an unexpected keyword argument '" + k + "'")
            values[k] = kwargs[k]
        missing = [f.name for f in std if f.name not in values and f.default is MISSING and f.default_factory is MISSING]
        if missing:
            raise _dc_missing(qual, missing, "positional ")
        missing = [f.name for f in kwonly if f.name not in values and f.default is MISSING and f.default_factory is MISSING]
        if missing:
            raise _dc_missing(qual, missing, "keyword-only ")
        initvars = []
        for f in fields:
            name = f.name
            if f.default_factory is not MISSING:
                if f.init and name in values:
                    v = values[name]
                else:
                    v = f.default_factory()
            elif f.init:
                v = values[name] if name in values else f.default
            elif slots and f.default is not MISSING:
                v = f.default
            else:
                continue
            if f._field_type is _FIELD_INITVAR:
                initvars.append(v)
            else:
                setter(self, name, v)
        if has_post_init:
            getattr(self, _POST_INIT_NAME)(*initvars)
    return __init__


def _dc_make_repr(flds):
    names = [f.name for f in flds]

    @recursive_repr()
    def __repr__(self):
        parts = [n + "=" + repr(getattr(self, n)) for n in names]
        return self.__class__.__qualname__ + "(" + ", ".join(parts) + ")"
    return __repr__


def _dc_make_eq(flds):
    names = [f.name for f in flds]

    def __eq__(self, other):
        if self is other:
            return True
        if other.__class__ is self.__class__:
            result = True
            for n in names:
                result = getattr(self, n) == getattr(other, n)
                if not result:
                    return result
            return result
        return NotImplemented
    return __eq__


_DC_ORDER = {
    "__lt__": lambda a, b: a < b,
    "__le__": lambda a, b: a <= b,
    "__gt__": lambda a, b: a > b,
    "__ge__": lambda a, b: a >= b,
}


def _dc_make_order(name, flds):
    names = [f.name for f in flds]
    op = _DC_ORDER[name]

    def order(self, other):
        if other.__class__ is self.__class__:
            return op(tuple([getattr(self, n) for n in names]), tuple([getattr(other, n) for n in names]))
        return NotImplemented
    return order


def _dc_make_hash(flds):
    names = [f.name for f in flds if (f.compare if f.hash is None else f.hash)]

    def __hash__(self):
        return hash(tuple([getattr(self, n) for n in names]))
    return __hash__


def _dc_make_setattr(cls, flds):
    names = set([f.name for f in flds])

    def __setattr__(self, name, value):
        if type(self) is cls or name in names:
            raise FrozenInstanceError("cannot assign to field " + repr(name))
        super(cls, self).__setattr__(name, value)
    return __setattr__


def _dc_make_delattr(cls, flds):
    names = set([f.name for f in flds])

    def __delattr__(self, name):
        if type(self) is cls or name in names:
            raise FrozenInstanceError("cannot delete field " + repr(name))
        super(cls, self).__delattr__(name)
    return __delattr__


class _FuncBuilder:
    def __init__(self, globals):
        self.names = []
        self.overwrite_errors = {}
        self.unconditional_adds = {}
        self.init_spec = None

    def add_fn(self, name, args, body, *, locals=None, return_type=MISSING,
               overwrite_error=False, unconditional_add=False, decorator=None,
               annotation_fields=None):
        if overwrite_error:
            self.overwrite_errors[name] = overwrite_error
        if unconditional_add:
            self.unconditional_adds[name] = True
        self.names.append(name)

    def build(self, name, cls, fields, field_list):
        if name == "__init__":
            return _dc_make_init(cls.__qualname__ + ".__init__", self.init_spec)
        if name == "__repr__":
            return _dc_make_repr([f for f in field_list if f.repr])
        if name == "__eq__":
            return _dc_make_eq([f for f in field_list if f.compare])
        if name in _DC_ORDER:
            return _dc_make_order(name, [f for f in field_list if f.compare])
        if name == "__hash__":
            return _dc_make_hash(field_list)
        if name == "__setattr__":
            return _dc_make_setattr(cls, field_list)
        if name == "__delattr__":
            return _dc_make_delattr(cls, field_list)
        raise TypeError("cannot generate " + name)

    def add_fns_to_class(self, cls):
        fields = getattr(cls, _FIELDS)
        field_list = [f for f in fields.values() if f._field_type is _FIELD]
        for name in self.names:
            fn = self.build(name, cls, fields, field_list)
            fn.__name__ = name
            fn.__qualname__ = cls.__qualname__ + "." + name
            if self.unconditional_adds.get(name, False):
                setattr(cls, name, fn)
            else:
                already_exists = _set_new_attribute(cls, name, fn)
                if already_exists and (msg_extra := self.overwrite_errors.get(name)):
                    error_msg = f'Cannot overwrite attribute {fn.__name__} in class {cls.__name__}'
                    if not msg_extra is True:
                        error_msg = f'{error_msg} {msg_extra}'
                    raise TypeError(error_msg)


def _init_fn(fields, std_fields, kw_only_fields, frozen, has_post_init,
             self_name, func_builder, slots):
    seen_default = None
    for f in std_fields:
        if f.init:
            if not (f.default is MISSING and f.default_factory is MISSING):
                seen_default = f
            elif seen_default:
                raise TypeError(f'non-default argument {f.name!r} '
                                f'follows default argument {seen_default.name!r}')
    func_builder.init_spec = (fields, std_fields, kw_only_fields, frozen, has_post_init, slots)
    func_builder.add_fn('__init__', [self_name], [])
