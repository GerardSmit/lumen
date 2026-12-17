__module__contextvars = __Module()
_cv_current = [{}]
_cv_missing = object()


class _Token:
    def __init__(self, var, old):
        self.var = var
        self.old_value = old
        self.MISSING = _cv_missing


class _ContextVar:
    def __init__(self, name, default=_cv_missing):
        self.name = name
        self._default = default

    def get(self, *default):
        d = _cv_current[0]
        if self in d:
            return d[self]
        if default:
            return default[0]
        if self._default is not _cv_missing:
            return self._default
        raise LookupError(self)

    def set(self, value):
        d = dict(_cv_current[0])
        old = d.get(self, _cv_missing)
        d[self] = value
        _cv_current[0] = d
        return _Token(self, old)

    def reset(self, token):
        d = dict(_cv_current[0])
        if token.old_value is _cv_missing:
            d.pop(self, None)
        else:
            d[self] = token.old_value
        _cv_current[0] = d

    def __repr__(self):
        return "<ContextVar name=" + repr(self.name) + ">"


class _Context:
    def __init__(self, values=None):
        self._values = dict(_cv_current[0]) if values is None else values

    def run(self, callable, *args, **kwargs):
        saved = _cv_current[0]
        _cv_current[0] = dict(self._values)
        try:
            return callable(*args, **kwargs)
        finally:
            self._values = _cv_current[0]
            _cv_current[0] = saved

    def copy(self):
        return _Context(dict(self._values))

    def __getitem__(self, var):
        return self._values[var]

    def __contains__(self, var):
        return var in self._values

    def __len__(self):
        return len(self._values)

    def get(self, var, default=None):
        return self._values.get(var, default)


def _copy_context():
    return _Context(dict(_cv_current[0]))


_ContextVar.__name__ = "ContextVar"
_Context.__name__ = "Context"
_Token.__name__ = "Token"
__module__contextvars.ContextVar = _ContextVar
__module__contextvars.Context = _Context
__module__contextvars.Token = _Token
__module__contextvars.copy_context = _copy_context
