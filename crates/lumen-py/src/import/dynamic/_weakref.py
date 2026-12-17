__module__weakref = __Module()


class _WeakRef:
    def __init__(self, obj, callback=None):
        self._obj = obj

    def __call__(self):
        return self._obj

    def __eq__(self, other):
        return isinstance(other, _WeakRef) and self._obj is other._obj

    def __hash__(self):
        return hash(self._obj)


def _weak_proxy(obj, callback=None):
    return obj


def _weak_count(obj):
    return 0


def _weak_refs(obj):
    return []


def _weak_remove_dead(*args):
    pass


_WeakRef.__name__ = "ReferenceType"
__module__weakref.ref = _WeakRef
__module__weakref.ReferenceType = _WeakRef
__module__weakref.ProxyType = _WeakRef
__module__weakref.CallableProxyType = _WeakRef
__module__weakref.proxy = _weak_proxy
__module__weakref.getweakrefcount = _weak_count
__module__weakref.getweakrefs = _weak_refs
__module__weakref._remove_dead_weakref = _weak_remove_dead
