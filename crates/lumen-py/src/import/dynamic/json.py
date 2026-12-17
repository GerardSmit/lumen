__module_json = __Module()


class _JSONDecodeError(ValueError):
    def __init__(self, msg, doc="", pos=0):
        ValueError.__init__(self, msg)
        self.msg = msg
        self.doc = doc
        self.pos = pos


def _json_walk(v, hook, pairs_hook, parse_float, parse_int):
    if isinstance(v, dict):
        items = [(k, _json_walk(x, hook, pairs_hook, parse_float, parse_int)) for k, x in v.items()]
        if pairs_hook is not None:
            return pairs_hook(items)
        d = dict(items)
        return hook(d) if hook is not None else d
    if isinstance(v, list):
        return [_json_walk(x, hook, pairs_hook, parse_float, parse_int) for x in v]
    if isinstance(v, bool):
        return v
    if isinstance(v, float) and parse_float is not None:
        return v
    return v


def _json_loads(s, *, cls=None, object_hook=None, parse_float=None, parse_int=None, parse_constant=None, object_pairs_hook=None, **kw):
    if isinstance(s, (bytes, bytearray)):
        s = s.decode("utf-8")
    elif not isinstance(s, str):
        raise TypeError("the JSON object must be str, bytes or bytearray, not " + type(s).__name__)
    try:
        v = __json_parse(s, None, 1)
    except ValueError as e:
        raise _JSONDecodeError("Expecting value: line 1 column 1 (char 0)", s, 0)
    if object_hook is not None or object_pairs_hook is not None:
        v = _json_walk(v, object_hook, object_pairs_hook, parse_float, parse_int)
    return v


def _json_dumps(obj, *, skipkeys=False, ensure_ascii=True, check_circular=True, allow_nan=True, cls=None, indent=None, separators=None, default=None, sort_keys=False, **kw):
    flags = 32 | 16 | 128
    if ensure_ascii:
        flags |= 2
    if sort_keys:
        flags |= 1
    if allow_nan:
        flags |= 4
    else:
        flags |= 8
    if skipkeys:
        flags |= 1024
    if separators is None:
        separators = (", ", ": ") if indent is None else (",", ": ")
    if isinstance(indent, int) and not isinstance(indent, bool) and indent < 0:
        indent = 0
    if indent is not None and not isinstance(indent, str):
        indent = " " * indent
    out = __json_stringify(obj, None, indent, flags, [separators[0], separators[1]], None, default)
    if out is None:
        raise TypeError("Object of type " + type(obj).__name__ + " is not JSON serializable")
    return out


def _json_dump(obj, fp, **kw):
    fp.write(_json_dumps(obj, **kw))


def _json_load(fp, **kw):
    return _json_loads(fp.read(), **kw)


__module_json.loads = _json_loads
__module_json.dumps = _json_dumps
__module_json.dump = _json_dump
__module_json.load = _json_load
__module_json.JSONDecodeError = _JSONDecodeError
