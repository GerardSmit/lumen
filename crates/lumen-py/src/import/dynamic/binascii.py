__module_binascii = __Module()


class _BinasciiError(ValueError):
    pass


class _BinasciiIncomplete(Exception):
    pass


def _ba_bytes(data):
    if isinstance(data, str):
        if not data.isascii():
            raise ValueError("string argument should contain only ASCII characters")
        return data.encode("ascii")
    return bytes(data)


def _ba_run(operation, data, a=0, b=0):
    try:
        return __bytes_codec(operation, data, a, b)
    except ValueError as e:
        raise _BinasciiError(str(e))


def _ba_hexlify(data, sep=None, bytes_per_sep=1):
    out = __bytes_codec(0, bytes(data))
    if sep is None:
        return out
    if isinstance(sep, str):
        sep = sep.encode("ascii")
    n = len(out) // 2
    step = abs(bytes_per_sep)
    if step == 0 or step >= n:
        return out
    pieces = []
    if bytes_per_sep > 0:
        end = len(out)
        while end > 0:
            pieces.append(out[max(0, end - 2 * step):end])
            end -= 2 * step
        pieces.reverse()
    else:
        for at in range(0, len(out), 2 * step):
            pieces.append(out[at:at + 2 * step])
    return sep.join(pieces)


def _ba_unhexlify(data):
    data = _ba_bytes(data)
    if len(data) % 2:
        raise _BinasciiError("Odd-length string")
    try:
        return __bytes_codec(1, data)
    except ValueError:
        raise _BinasciiError("Non-hexadecimal digit found")


def _ba_a2b_base64(data, /, *, strict_mode=False):
    return _ba_run(3, _ba_bytes(data), 1 if strict_mode else 0)


def _ba_b2a_base64(data, /, *, newline=True):
    out = __bytes_codec(2, bytes(data), 0, 1)
    return out + b"\n" if newline else out


def _ba_a2b_uu(data):
    return _ba_run(5, _ba_bytes(data))


def _ba_b2a_uu(data, /, *, backtick=False):
    return _ba_run(4, bytes(data), 1 if backtick else 0)


def _ba_crc_hqx(data, crc, /):
    return __bytes_codec(6, bytes(data), crc)


def _ba_a2b_qp(data, header=False):
    return __bytes_codec(8, _ba_bytes(data), 1 if header else 0)


def _ba_b2a_qp(data, quotetabs=False, istext=True, header=False):
    flags = (1 if quotetabs else 0) | (2 if istext else 0) | (4 if header else 0)
    return __bytes_codec(7, bytes(data), flags)


__module_binascii.Error = _BinasciiError
__module_binascii.Incomplete = _BinasciiIncomplete
__module_binascii.hexlify = _ba_hexlify
__module_binascii.b2a_hex = _ba_hexlify
__module_binascii.unhexlify = _ba_unhexlify
__module_binascii.a2b_hex = _ba_unhexlify
__module_binascii.a2b_base64 = _ba_a2b_base64
__module_binascii.b2a_base64 = _ba_b2a_base64
__module_binascii.a2b_uu = _ba_a2b_uu
__module_binascii.b2a_uu = _ba_b2a_uu
def _ba_crc32(data, value=0, /):
    return __crc32(bytes(data), value)


__module_binascii.crc32 = _ba_crc32
__module_binascii.crc_hqx = _ba_crc_hqx
__module_binascii.a2b_qp = _ba_a2b_qp
__module_binascii.b2a_qp = _ba_b2a_qp
