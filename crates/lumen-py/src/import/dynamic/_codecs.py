__module__codecs = __Module()


def _cd_encode(obj, encoding="utf-8", errors="strict"):
    return __text_encode(obj, encoding, errors)


def _cd_decode(obj, encoding="utf-8", errors="strict"):
    return __bytes_decode(obj, encoding, errors)


def _cd_lookup(encoding):
    __text_encode("", encoding, "strict")
    return encoding


__module__codecs.encode = _cd_encode
__module__codecs.decode = _cd_decode
__module__codecs.lookup = _cd_lookup
