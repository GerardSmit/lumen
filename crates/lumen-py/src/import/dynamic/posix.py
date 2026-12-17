__module_posix = __Module()


class stat_result(tuple):
    pass


def _posix_missing(*args, **kw):
    raise FileNotFoundError("no file system is available")


def _posix_getcwd():
    return "/"


def _posix_getpid():
    return 1


def _posix_fspath(p):
    if isinstance(p, (str, bytes)):
        return p
    f = getattr(type(p), "__fspath__", None)
    if f is None:
        raise TypeError("expected str, bytes or os.PathLike object, not " + type(p).__name__)
    return p.__fspath__()


def _posix_urandom(n):
    state = __mt_seed([int(__clock_wall() * 1000000) & 0xFFFFFFFF, n])
    return bytes([__mt_next(state) & 255 for i in range(n)])


def _posix_exit(status=0):
    raise SystemExit(status)


__module_posix.error = OSError
__module_posix.environ = {}
__module_posix.stat_result = stat_result
__module_posix.getcwd = _posix_getcwd
__module_posix.getpid = _posix_getpid
__module_posix.fspath = _posix_fspath
__module_posix._exit = _posix_exit
__module_posix._have_functions = []
__module_posix.stat = _posix_missing
__module_posix.lstat = _posix_missing
__module_posix.listdir = _posix_missing
__module_posix.scandir = _posix_missing
__module_posix.open = _posix_missing
__module_posix.mkdir = _posix_missing
__module_posix.rmdir = _posix_missing
__module_posix.remove = _posix_missing
__module_posix.unlink = _posix_missing
__module_posix.rename = _posix_missing
__module_posix.chdir = _posix_missing
__module_posix.urandom = _posix_urandom
