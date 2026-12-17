__module_inspect = __Module()


def _in_isclass(obj):
    return isinstance(obj, type)


def _in_isfunction(obj):
    return type(obj) is function


def _in_ismodule(obj):
    return isinstance(obj, __Module)


def _in_isgenerator(obj):
    return type(obj) is generator


def _in_iscoroutine(obj):
    return type(obj) is coroutine


def _in_isasyncgen(obj):
    return type(obj) is async_generator


def _in_isawaitable(obj):
    return type(obj) is coroutine or hasattr(obj, "__await__")


def _in_isroutine(obj):
    return type(obj) is function or callable(obj) and not isinstance(obj, type)


def _in_unwrap(func, *, stop=None):
    seen = []
    while hasattr(func, "__wrapped__"):
        if stop is not None and stop(func):
            break
        func = func.__wrapped__
        for s in seen:
            if s is func:
                raise ValueError("wrapper loop when unwrapping")
        seen.append(func)
    return func


def _in_signature(obj, **kw):
    raise ValueError("no signature found for " + repr(obj))


def _in_getdoc(obj):
    d = getattr(obj, "__doc__", None)
    return None if d is None else _in_cleandoc(d)


def _in_cleandoc(doc):
    lines = doc.expandtabs().split("\n")
    margin = None
    for line in lines[1:]:
        content = len(line.lstrip())
        if content:
            indent = len(line) - content
            margin = indent if margin is None else min(margin, indent)
    if lines:
        lines[0] = lines[0].lstrip()
    if margin is not None:
        for i in range(1, len(lines)):
            lines[i] = lines[i][margin:]
    while lines and not lines[-1]:
        lines.pop()
    while lines and not lines[0]:
        lines.pop(0)
    return "\n".join(lines)


def _in_getmembers(obj, predicate=None):
    out = []
    for name in dir(obj):
        try:
            value = getattr(obj, name)
        except AttributeError:
            continue
        if predicate is None or predicate(value):
            out.append((name, value))
    out.sort(key=lambda p: p[0])
    return out


__module_inspect.isclass = _in_isclass
__module_inspect.isfunction = _in_isfunction
__module_inspect.ismethod = _in_isfunction
__module_inspect.isbuiltin = lambda obj: False
__module_inspect.ismodule = _in_ismodule
__module_inspect.isgenerator = _in_isgenerator
__module_inspect.iscoroutine = _in_iscoroutine
__module_inspect.isasyncgen = _in_isasyncgen
__module_inspect.isawaitable = _in_isawaitable
__module_inspect.isroutine = _in_isroutine
__module_inspect.unwrap = _in_unwrap
__module_inspect.signature = _in_signature
__module_inspect.getdoc = _in_getdoc
__module_inspect.cleandoc = _in_cleandoc
__module_inspect.getmembers = _in_getmembers
