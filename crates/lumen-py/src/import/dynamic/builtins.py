__module_builtins = __Module()
for _b_name, _b_value in list(__globals().items()):
    if not _b_name.startswith("_"):
        setattr(__module_builtins, _b_name, _b_value)


class _IncompleteInputError(SyntaxError):
    pass


__module_builtins._IncompleteInputError = _IncompleteInputError
