__module__struct = __Module()


class _StructError(Exception):
    pass


_ST_STD = {"b": "i1", "B": "I1", "h": "i2", "H": "I2", "i": "i4", "I": "I4", "l": "i4", "L": "I4", "q": "i8", "Q": "I8", "f": "f", "d": "d"}
_ST_NATIVE = {"b": "i1", "B": "I1", "h": "i2", "H": "I2", "i": "i4", "I": "I4", "l": "i8", "L": "I8", "q": "i8", "Q": "I8", "f": "f", "d": "d", "n": "i8", "N": "I8", "P": "I8"}
_ST_MODES = {"@": "=!8", "=": "=", "<": "<", ">": ">", "!": ">"}
_ST_CACHE = {}


def _st_compile(fmt):
    if not isinstance(fmt, str):
        raise TypeError("Struct() argument 1 must be a str or bytes object, not " + type(fmt).__name__)
    hit = _ST_CACHE.get(fmt)
    if hit is not None:
        return hit
    mode = "@"
    i = 0
    if fmt[:1] in ("<", ">", "=", "!", "@"):
        mode = fmt[0]
        i = 1
    table = _ST_NATIVE if mode == "@" else _ST_STD
    text = [_ST_MODES[mode]]
    kinds = []
    n = len(fmt)
    while i < n:
        c = fmt[i]
        if c == " " or c == "\t" or c == "\n":
            i += 1
            continue
        count = ""
        while i < n and fmt[i].isdigit():
            count += fmt[i]
            i += 1
        if i >= n:
            raise _StructError("repeat count given without format specifier")
        c = fmt[i]
        i += 1
        k = int(count) if count else 1
        if c == "e" or c == "p":
            raise NotImplementedError("struct format '" + c + "' is not supported")
        if c == "s":
            text.append("c" + str(k))
            kinds.append(("s", k))
        elif c == "x":
            text.append("x" * k)
        elif c == "c":
            for _ in range(k):
                text.append("c1")
                kinds.append(("c", 1))
        elif c == "?":
            for _ in range(k):
                text.append("B")
                kinds.append(("?", 0))
        elif c in table:
            for _ in range(k):
                text.append(table[c])
                kinds.append(("n", 0))
        else:
            raise _StructError("bad char in struct format")
    result = ("".join(text), kinds)
    _ST_CACHE[fmt] = result
    return result


def _st_calcsize(fmt):
    return __binary_size(_st_compile(fmt)[0])


def _st_pack(fmt, *values):
    text, kinds = _st_compile(fmt)
    if len(values) != len(kinds):
        raise _StructError("pack expected " + str(len(kinds)) + " items for packing (got " + str(len(values)) + ")")
    items = []
    for kind, v in zip(kinds, values):
        k = kind[0]
        if k == "?":
            items.append(1 if v else 0)
        elif k == "s":
            if not isinstance(v, (bytes, bytearray)):
                raise _StructError("argument for 's' must be a bytes object")
            items.append(bytes(v[:kind[1]]))
        elif k == "c":
            if not isinstance(v, (bytes, bytearray)) or len(v) != 1:
                raise _StructError("char format requires a bytes object of length 1")
            items.append(bytes(v))
        else:
            if isinstance(v, float) and text.find("f") < 0 and text.find("d") < 0:
                raise _StructError("required argument is not an integer")
            items.append(v)
    try:
        return __bytes_pack(text, items)
    except ValueError as e:
        raise _StructError(_st_message(str(e)))


def _st_message(message):
    if "overflow" in message:
        return "argument out of range"
    return message


def _st_unpack_from(fmt, buffer, offset=0):
    text, kinds = _st_compile(fmt)
    if offset < 0:
        offset += len(buffer)
    if offset < 0 or offset > len(buffer):
        raise _StructError("offset " + str(offset) + " out of range for " + str(len(buffer)) + "-byte buffer")
    size = __binary_size(text)
    if len(buffer) - offset < size:
        raise _StructError("unpack_from requires a buffer of at least " + str(size + offset) + " bytes for unpacking " + str(size) + " bytes at offset " + str(offset) + " (actual buffer size is " + str(len(buffer)) + ")")
    values = __bytes_unpack(text, bytes(buffer), offset)
    out = []
    for kind, v in zip(kinds, values):
        out.append(v != 0 if kind[0] == "?" else v)
    return tuple(out)


def _st_unpack(fmt, buffer):
    size = _st_calcsize(fmt)
    if len(buffer) != size:
        raise _StructError("unpack requires a buffer of " + str(size) + " bytes")
    return _st_unpack_from(fmt, buffer, 0)


def _st_pack_into(fmt, buffer, offset, *values):
    data = _st_pack(fmt, *values)
    if offset < 0:
        offset += len(buffer)
    if offset < 0 or offset + len(data) > len(buffer):
        raise _StructError("pack_into requires a buffer of at least " + str(offset + len(data)) + " bytes")
    buffer[offset:offset + len(data)] = data


def _st_iter_unpack(fmt, buffer):
    size = _st_calcsize(fmt)
    if size == 0 or len(buffer) % size:
        raise _StructError("iterative unpacking requires a buffer of a multiple of " + str(size) + " bytes")
    for at in range(0, len(buffer), size):
        yield _st_unpack_from(fmt, buffer, at)


def _st_clearcache():
    _ST_CACHE.clear()


class _Struct:
    def __init__(self, format):
        self.format = format
        self.size = _st_calcsize(format)

    def pack(self, *values):
        return _st_pack(self.format, *values)

    def unpack(self, buffer):
        return _st_unpack(self.format, buffer)

    def unpack_from(self, buffer, offset=0):
        return _st_unpack_from(self.format, buffer, offset)

    def pack_into(self, buffer, offset, *values):
        _st_pack_into(self.format, buffer, offset, *values)

    def iter_unpack(self, buffer):
        return _st_iter_unpack(self.format, buffer)


__module__struct.error = _StructError
__module__struct.calcsize = _st_calcsize
__module__struct.pack = _st_pack
__module__struct.unpack = _st_unpack
__module__struct.unpack_from = _st_unpack_from
__module__struct.pack_into = _st_pack_into
__module__struct.iter_unpack = _st_iter_unpack
__module__struct._clearcache = _st_clearcache
__module__struct.Struct = _Struct
