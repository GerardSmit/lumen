__module__types = __Module()


_ns_keys = __keys


class SimpleNamespace:
    def __init__(self, **kw):
        for k in kw:
            setattr(self, k, kw[k])

    def __repr__(self):
        parts = []
        for k in _ns_keys(self):
            parts.append(k + "=" + repr(getattr(self, k)))
        return "namespace(" + ", ".join(parts) + ")"

    def __eq__(self, other):
        if not isinstance(other, SimpleNamespace):
            return NotImplemented
        return self.__dict__ == other.__dict__


class CellType:
    def __init__(self, contents=None):
        self.cell_contents = contents


class TracebackType:
    pass


class GetSetDescriptorType:
    pass


class MemberDescriptorType:
    pass


class MappingProxyType:
    def __init__(self, mapping):
        self._m = mapping

    def __getitem__(self, key):
        return self._m[key]

    def __iter__(self):
        return iter(self._m)

    def __len__(self):
        return len(self._m)

    def __contains__(self, key):
        return key in self._m

    def get(self, key, default=None):
        return self._m.get(key, default)

    def keys(self):
        return self._m.keys()

    def values(self):
        return self._m.values()

    def items(self):
        return self._m.items()

    def copy(self):
        return self._m.copy()

    def __repr__(self):
        return "mappingproxy(" + repr(self._m) + ")"


class UnionType:
    pass


def _bind_method(cls, f, obj):
    return __bind(f, obj)


function.__new__ = _bind_method

__module__types.FunctionType = function
__module__types.LambdaType = function
__module__types.CodeType = _Code
__module__types.MappingProxyType = MappingProxyType
__module__types.SimpleNamespace = SimpleNamespace
__module__types.CellType = CellType
__module__types.GeneratorType = generator
__module__types.CoroutineType = coroutine
__module__types.AsyncGeneratorType = async_generator
__module__types.MethodType = function
__module__types.BuiltinFunctionType = function
__module__types.BuiltinMethodType = function
__module__types.WrapperDescriptorType = function
__module__types.MethodWrapperType = function
__module__types.MethodDescriptorType = function
__module__types.ClassMethodDescriptorType = function
__module__types.ModuleType = __Module
__module__types.TracebackType = TracebackType
__module__types.FrameType = frame
__module__types.GetSetDescriptorType = GetSetDescriptorType
__module__types.MemberDescriptorType = MemberDescriptorType
__module__types.GenericAlias = GenericAlias
__module__types.UnionType = UnionType
__module__types.EllipsisType = ellipsis
__module__types.NoneType = NoneType
__module__types.NotImplementedType = NotImplementedType
