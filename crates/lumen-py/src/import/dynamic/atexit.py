__module_atexit = __Module()
_atexit_funcs = []


def _atexit_register(func, *args, **kwargs):
    _atexit_funcs.append((func, args, kwargs))
    return func


def _atexit_unregister(func):
    _atexit_funcs[:] = [f for f in _atexit_funcs if f[0] != func]


def _atexit_run():
    while _atexit_funcs:
        func, args, kwargs = _atexit_funcs.pop()
        func(*args, **kwargs)


def _atexit_clear():
    _atexit_funcs[:] = []


def _atexit_ncallbacks():
    return len(_atexit_funcs)


__module_atexit.register = _atexit_register
__module_atexit.unregister = _atexit_unregister
__module_atexit._run_exitfuncs = _atexit_run
__module_atexit._clear = _atexit_clear
__module_atexit._ncallbacks = _atexit_ncallbacks
