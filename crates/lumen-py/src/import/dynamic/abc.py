__module_abc = __Module()
_abc_issubclass = __issubclass


def _abstractmethod(f):
    try:
        f.__isabstractmethod__ = True
    except Exception:
        pass
    return f


def _abc_cache_token():
    return 0


def _is_abstract(v):
    return getattr(v, "__isabstractmethod__", False)


class ABCMeta(type):
    def __new__(mcs, name, bases, ns, **kw):
        cls = type.__new__(mcs, name, bases, ns, **kw)
        abstracts = set()
        for k in ns:
            if _is_abstract(ns[k]):
                abstracts.add(k)
        for b in bases:
            for k in getattr(b, "__abstractmethods__", ()):
                if _is_abstract(getattr(cls, k, None)):
                    abstracts.add(k)
        cls.__abstractmethods__ = frozenset(abstracts)
        cls._abc_registry = []
        return cls

    def register(cls, subclass):
        cls._abc_registry.append(subclass)
        return subclass

    def __instancecheck__(cls, instance):
        return cls.__subclasscheck__(type(instance))

    def __subclasscheck__(cls, subclass):
        if _abc_issubclass(subclass, cls):
            return True
        for r in cls._abc_registry:
            if issubclass(subclass, r):
                return True
        return False


def _abc_update(cls):
    return cls


class ABC(metaclass=ABCMeta):
    pass


__module_abc.ABCMeta = ABCMeta
__module_abc.ABC = ABC
__module_abc.abstractmethod = _abstractmethod
__module_abc.abstractclassmethod = classmethod
__module_abc.abstractstaticmethod = staticmethod
__module_abc.abstractproperty = property
__module_abc.get_cache_token = _abc_cache_token
__module_abc.update_abstractmethods = _abc_update
