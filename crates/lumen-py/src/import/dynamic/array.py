__module_array = __Module()
_typed_from = __typed_from
_array_flags = 2 | 8  # TYPED_TRACKING | TYPED_RANGE_OVERFLOW


class array:
    def __new__(cls, typecode, initializer=None):
        if typecode == "u" or typecode not in "bBhHiIlLqQfd" or len(typecode) != 1:
            raise ValueError("bad typecode (must be b, B, h, H, i, I, l, L, q, Q, f or d)")
        if initializer is None:
            return _typed_from(typecode, [], None, cls, _array_flags)
        if isinstance(initializer, (bytes, bytearray)):
            made = _typed_from(typecode, [], None, cls, _array_flags)
            made.frombytes(initializer)
            return made
        return _typed_from(typecode, initializer, None, cls, _array_flags)


__module_array.array = array
__module_array.ArrayType = array
__module_array.typecodes = "bBhHiIlLqQfd"
