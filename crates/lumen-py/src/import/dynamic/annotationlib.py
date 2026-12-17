__module_annotationlib = __Module()


class Format:
    VALUE = 1
    VALUE_WITH_FAKE_GLOBALS = 2
    FORWARDREF = 3
    STRING = 4


class ForwardRef:
    def __init__(self, arg, *, module=None, owner=None, is_argument=True, is_class=False):
        self.__forward_arg__ = arg
        self.__forward_module__ = module
        self.__owner__ = owner

    def __repr__(self):
        return "ForwardRef(" + repr(self.__forward_arg__) + ")"

    def __eq__(self, other):
        return isinstance(other, ForwardRef) and self.__forward_arg__ == other.__forward_arg__

    def __hash__(self):
        return hash(self.__forward_arg__)


def _al_type_repr(value):
    if isinstance(value, type):
        if value.__module__ == "builtins":
            return value.__qualname__
        return value.__module__ + "." + value.__qualname__
    if value is ...:
        return "..."
    if hasattr(value, "__name__") and not isinstance(value, str):
        return value.__name__
    return repr(value)


def _al_get_annotations(obj, *, globals=None, locals=None, eval_str=False, format=1):
    if eval_str:
        raise NotImplementedError("eval_str needs run-time compilation, which this runtime does not have")
    if isinstance(obj, type):
        raw = obj.__dict__.get("__annotations__")
        if raw is None:
            annotate = obj.__dict__.get("__annotate__")
            raw = {} if annotate is None else annotate(1)
        ann = dict(raw)
    else:
        raw = getattr(obj, "__annotations__", None)
        if raw is None:
            annotate = getattr(obj, "__annotate__", None)
            raw = {} if annotate is None else annotate(1)
        ann = dict(raw)
    if format == 4:
        out = {}
        for k in ann:
            v = ann[k]
            out[k] = v if isinstance(v, str) else _al_type_repr(v)
        return out
    return ann


def _al_annotations_to_string(annotations):
    out = {}
    for k in annotations:
        v = annotations[k]
        out[k] = v if isinstance(v, str) else _al_type_repr(v)
    return out


def _al_call_annotate_function(annotate, format, *, owner=None):
    return annotate(1)


def _al_get_annotate(obj):
    return getattr(obj, "__annotate__", None)


__module_annotationlib.Format = Format
__module_annotationlib.ForwardRef = ForwardRef
__module_annotationlib.get_annotations = _al_get_annotations
__module_annotationlib.type_repr = _al_type_repr
__module_annotationlib.annotations_to_string = _al_annotations_to_string
__module_annotationlib.call_annotate_function = _al_call_annotate_function
__module_annotationlib.call_evaluate_function = _al_call_annotate_function
__module_annotationlib.get_annotate_from_class_namespace = lambda ns: ns.get("__annotate__")
