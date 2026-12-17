def bytes(source=0, encoding=None, errors=None):
    if isinstance(source, str):
        if encoding is None:
            raise TypeError("string argument without an encoding")
        return __text_encode(source, encoding, "strict" if errors is None else errors)
    return __bytes_make(source, False)


def bytearray(source=0, encoding=None, errors=None):
    if isinstance(source, str):
        if encoding is None:
            raise TypeError("string argument without an encoding")
        return __bytes_make(__text_encode(source, encoding, "strict" if errors is None else errors), True)
    return __bytes_make(source, True)


def _by_kind(x):
    return __bytes_kind(x)


def _by_new(like, items):
    return __bytes_make(items, __bytes_kind(like) == 2)


def _by_hex(b, sep=None, per=1):
    digits = "0123456789abcdef"
    out = []
    for x in b:
        out.append(digits[x >> 4] + digits[x & 15])
    if sep is None:
        return "".join(out)
    return sep.join(out)


def _by_fromhex(s):
    s = "".join(s.split())
    if len(s) % 2:
        raise ValueError("non-hexadecimal number found in fromhex() arg at position " + str(len(s)))
    items = []
    for i in range(0, len(s), 2):
        items.append(int(s[i:i + 2], 16))
    return __bytes_make(items, False)


def _by_rfind(b, sub, start=None, end=None):
    return __bytes_find(b, sub, start, end, True)


def _by_index(b, sub, start=None, end=None):
    i = __bytes_find(b, sub, start, end, False)
    if i < 0:
        raise ValueError("subsection not found")
    return i


def _by_rindex(b, sub, start=None, end=None):
    i = __bytes_find(b, sub, start, end, True)
    if i < 0:
        raise ValueError("subsection not found")
    return i


def _by_count(b, sub, start=None, end=None):
    n = 0
    at = 0 if start is None else start
    step = 1 if isinstance(sub, int) else max(len(sub), 1)
    while True:
        i = __bytes_find(b, sub, at, end, False)
        if i < 0:
            return n
        n += 1
        at = i + step


def _by_startswith(b, prefix, start=None, end=None):
    if isinstance(prefix, tuple):
        for p in prefix:
            if _by_startswith(b, p, start, end):
                return True
        return False
    s = 0 if start is None else start
    part = b[s:end]
    return part[:len(prefix)] == prefix


def _by_endswith(b, suffix, start=None, end=None):
    if isinstance(suffix, tuple):
        for p in suffix:
            if _by_endswith(b, p, start, end):
                return True
        return False
    s = 0 if start is None else start
    part = b[s:end]
    return len(suffix) <= len(part) and part[len(part) - len(suffix):] == suffix


def _by_join(sep, parts):
    out = []
    first = True
    for p in parts:
        if not first:
            out.extend(sep)
        first = False
        out.extend(p)
    return _by_new(sep, out)


def _by_split(b, sep=None, maxsplit=-1):
    if sep is None:
        return _by_split_space(b, maxsplit)
    if len(sep) == 0:
        raise ValueError("empty separator")
    out = []
    at = 0
    while maxsplit < 0 or len(out) < maxsplit:
        i = __bytes_find(b, sep, at, None, False)
        if i < 0:
            break
        out.append(b[at:i])
        at = i + len(sep)
    out.append(b[at:])
    return out


def _by_split_space(b, maxsplit):
    out = []
    n = len(b)
    i = 0
    while i < n:
        while i < n and _by_space(b[i]):
            i += 1
        if i >= n:
            break
        if maxsplit >= 0 and len(out) >= maxsplit:
            out.append(b[i:])
            return out
        j = i
        while j < n and not _by_space(b[j]):
            j += 1
        out.append(b[i:j])
        i = j
    return out


def _by_rsplit(b, sep=None, maxsplit=-1):
    if maxsplit < 0:
        return _by_split(b, sep, maxsplit)
    parts = []
    rest = b
    while len(parts) < maxsplit:
        if sep is None:
            rest = _by_rstrip(rest)
            i = len(rest)
            while i > 0 and not _by_space(rest[i - 1]):
                i -= 1
            if i == 0:
                break
            parts.append(rest[i:])
            rest = rest[:i]
        else:
            i = __bytes_find(rest, sep, None, None, True)
            if i < 0:
                break
            parts.append(rest[i + len(sep):])
            rest = rest[:i]
    parts.append(rest)
    parts.reverse()
    return parts


def _by_space(x):
    return x == 32 or 9 <= x <= 13


def _by_in(chars, x):
    if chars is None:
        return _by_space(x)
    return x in chars


def _by_lstrip(b, chars=None):
    i = 0
    n = len(b)
    while i < n and _by_in(chars, b[i]):
        i += 1
    return b[i:]


def _by_rstrip(b, chars=None):
    n = len(b)
    while n > 0 and _by_in(chars, b[n - 1]):
        n -= 1
    return b[:n]


def _by_strip(b, chars=None):
    return _by_lstrip(_by_rstrip(b, chars), chars)


def _by_replace(b, old, new, count=-1):
    if len(old) == 0:
        return b
    out = []
    at = 0
    done = 0
    while count < 0 or done < count:
        i = __bytes_find(b, old, at, None, False)
        if i < 0:
            break
        out.extend(b[at:i])
        out.extend(new)
        at = i + len(old)
        done += 1
    out.extend(b[at:])
    return _by_new(b, out)


def _by_map(b, f):
    return _by_new(b, [f(x) for x in b])


def _by_up(x):
    return x - 32 if 97 <= x <= 122 else x


def _by_low(x):
    return x + 32 if 65 <= x <= 90 else x


def _by_upper(b):
    return _by_map(b, _by_up)


def _by_lower(b):
    return _by_map(b, _by_low)


def _by_all(b, test):
    if len(b) == 0:
        return False
    for x in b:
        if not test(x):
            return False
    return True


def _by_isdigit(b):
    return _by_all(b, lambda x: 48 <= x <= 57)


def _by_isalpha(b):
    return _by_all(b, lambda x: 65 <= x <= 90 or 97 <= x <= 122)


def _by_isalnum(b):
    return _by_all(b, lambda x: 48 <= x <= 57 or 65 <= x <= 90 or 97 <= x <= 122)


def _by_isspace(b):
    return _by_all(b, _by_space)


def _by_isupper(b):
    return len(b) > 0 and _by_lower(b) != b and _by_upper(b) == b


def _by_islower(b):
    return len(b) > 0 and _by_upper(b) != b and _by_lower(b) == b


def _by_isascii(b):
    for x in b:
        if x > 127:
            return False
    return True


def _by_partition(b, sep):
    i = __bytes_find(b, sep, None, None, False)
    if i < 0:
        return (b, _by_new(b, []), _by_new(b, []))
    return (b[:i], _by_new(b, sep), b[i + len(sep):])


def _by_rpartition(b, sep):
    i = __bytes_find(b, sep, None, None, True)
    if i < 0:
        return (_by_new(b, []), _by_new(b, []), b)
    return (b[:i], _by_new(b, sep), b[i + len(sep):])


def _by_zfill(b, width):
    n = len(b)
    if width <= n:
        return b
    sign = b[:1] if n and b[0] in b"+-" else b[:0]
    return _by_new(b, list(sign) + [48] * (width - n) + list(b[len(sign):]))


def _by_ljust(b, width, fill=b" "):
    return _by_new(b, list(b) + list(fill) * max(width - len(b), 0))


def _by_rjust(b, width, fill=b" "):
    return _by_new(b, list(fill) * max(width - len(b), 0) + list(b))


def _by_center(b, width, fill=b" "):
    gap = width - len(b)
    if gap <= 0:
        return b
    left = gap // 2 + (gap & width & 1)
    return _by_new(b, list(fill) * left + list(b) + list(fill) * (gap - left))


def _by_translate(b, table, delete=b""):
    out = []
    for x in b:
        if x in delete:
            continue
        out.append(x if table is None else table[x])
    return _by_new(b, out)


def _by_splitlines(b, keepends=False):
    out = []
    n = len(b)
    at = 0
    i = 0
    while i < n:
        if b[i] == 10 or b[i] == 13:
            end = i + 1
            if b[i] == 13 and end < n and b[end] == 10:
                end += 1
            out.append(b[at:end] if keepends else b[at:i])
            at = end
            i = end
        else:
            i += 1
    if at < n:
        out.append(b[at:])
    return out


def _by_removeprefix(b, p):
    return b[len(p):] if _by_startswith(b, p) else b


def _by_removesuffix(b, p):
    return b[:len(b) - len(p)] if len(p) and _by_endswith(b, p) else b


def _by_copy(b):
    return _by_new(b, b)


def _by_append(b, x):
    __bytes_splice(b, len(b), len(b), __bytes_make([x], False))


def _by_extend(b, items):
    __bytes_splice(b, len(b), len(b), __bytes_make(items, False))


def _by_insert(b, i, x):
    n = len(b)
    if i < 0:
        i = max(0, i + n)
    i = min(i, n)
    __bytes_splice(b, i, i, __bytes_make([x], False))


def _by_pop(b, i=-1):
    n = len(b)
    if n == 0:
        raise IndexError("pop from empty bytearray")
    if i < 0:
        i += n
    if i < 0 or i >= n:
        raise IndexError("pop index out of range")
    v = b[i]
    __bytes_splice(b, i, i + 1, __bytes_make([], False))
    return v


def _by_remove(b, x):
    i = __bytes_find(b, x, None, None, False)
    if i < 0:
        raise ValueError("value not found in bytearray")
    __bytes_splice(b, i, i + 1, __bytes_make([], False))


def _by_clear(b):
    __bytes_splice(b, 0, len(b), __bytes_make([], False))


def _by_reverse(b):
    items = list(b)
    items.reverse()
    __bytes_splice(b, 0, len(b), __bytes_make(items, False))


def _by_to_bytes(n, length=1, byteorder="big", signed=False):
    return __int_to_bytes(n, length, byteorder == "little", signed)


def _by_from_bytes(source, byteorder="big", signed=False):
    return __int_from_bytes(bytes(source), byteorder == "little", signed)


__BYTES = {
    "hex": _by_hex, "rfind": _by_rfind, "index": _by_index, "rindex": _by_rindex, "count": _by_count,
    "startswith": _by_startswith, "endswith": _by_endswith, "join": _by_join, "split": _by_split,
    "rsplit": _by_rsplit, "strip": _by_strip, "lstrip": _by_lstrip, "rstrip": _by_rstrip,
    "replace": _by_replace, "upper": _by_upper, "lower": _by_lower, "isdigit": _by_isdigit,
    "isalpha": _by_isalpha, "isalnum": _by_isalnum, "isspace": _by_isspace, "isupper": _by_isupper,
    "islower": _by_islower, "isascii": _by_isascii, "partition": _by_partition,
    "rpartition": _by_rpartition, "zfill": _by_zfill, "ljust": _by_ljust, "rjust": _by_rjust,
    "center": _by_center, "translate": _by_translate, "splitlines": _by_splitlines,
    "removeprefix": _by_removeprefix, "removesuffix": _by_removesuffix, "copy": _by_copy,
    "append": _by_append, "extend": _by_extend, "insert": _by_insert, "pop": _by_pop,
    "remove": _by_remove, "clear": _by_clear, "reverse": _by_reverse,
}
__INT["to_bytes"] = _by_to_bytes
__INT["from_bytes"] = _by_from_bytes


_mv_typecode = __typecode
_mv_typed_cast = __typed_cast
_mv_typed_new = __typed_new


class memoryview:
    def __new__(cls, obj):
        t = _mv_typecode(obj)
        if t == 39:
            return _mv_typed_cast(obj, None, cls)
        if t == 34:
            return _mv_typed_new(1, obj, 0, None, cls, 0)
        raise TypeError("memoryview: a bytes-like object is required, not '" + type(obj).__name__ + "'")


__BUILTIN_SNAP = dict(__globals())


def __restore_builtin(name):
    v = __BUILTIN_SNAP.get(name, __missing)
    if v is not __missing:
        __globals()[name] = v
