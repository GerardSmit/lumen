__module__operator = __Module()


def _operator_compare_digest(a, b):
    if isinstance(a, str) and isinstance(b, str):
        a = a.encode("ascii")
        b = b.encode("ascii")
    elif isinstance(a, str) or isinstance(b, str):
        raise TypeError("unsupported operand types(s) or combination of types: '" + type(a).__name__ + "' and '" + type(b).__name__ + "'")
    else:
        a = bytes(a)
        b = bytes(b)
    difference = 0 if len(a) == len(b) else 1
    other = b if len(a) == len(b) else a
    for x, y in zip(a, other):
        difference |= x ^ y
    return difference == 0


__module__operator.__doc__ = None
__module__operator._compare_digest = _operator_compare_digest
