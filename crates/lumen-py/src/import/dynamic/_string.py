__module__string = __Module()


def _formatter_parser(s):
    if not isinstance(s, str):
        raise TypeError("expected str, got " + type(s).__name__)
    return iter(__format_pieces(s))


def _formatter_field_name_split(name):
    if not isinstance(name, str):
        raise TypeError("expected str, got " + type(name).__name__)
    parts = __field_split(name)
    return (parts[0], iter(parts[1]))


__module__string.formatter_parser = _formatter_parser
__module__string.formatter_field_name_split = _formatter_field_name_split
