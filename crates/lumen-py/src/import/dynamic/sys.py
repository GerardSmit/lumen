__module_sys = __Module()


def _stream_write(err, s):
    if err:
        if s[-1:] == "\n":
            s = s[:-1]
        __print_error(s)
    else:
        __write(s)
    return len(s)


class __Stream:
    def __init__(self, err):
        self.err = err

    def write(self, s):
        return _stream_write(self.err, s)

    def flush(self):
        pass


def __sys_exit(code=0):
    raise SystemExit(code)


__module_sys.argv = []
__module_sys.exit = __sys_exit
__module_sys.stdout = __Stream(False)
__module_sys.stderr = __Stream(True)
__module_sys.maxsize = 9223372036854775807
__module_sys.platform = "lumen"
__module_sys.modules = {}
__module_sys.version_info = (3, 14, 0, "final", 0)
__module_sys.version = "3.14.0"
__module_sys.hexversion = 51249392
__module_sys.byteorder = "little"
__module_sys.path = []
__module_sys.warnoptions = []
__module_sys.implementation = __Module()
__module_sys.implementation.name = "lumen"
__module_sys.implementation.cache_tag = None
__module_sys.flags = __Module()
__module_sys.flags.optimize = 0
__module_sys.flags.debug = 0
__module_sys.flags.dev_mode = False


def __sys_getrecursionlimit():
    return 1000


def __sys_setrecursionlimit(n):
    pass


def __sys_exc_info():
    return (None, None, None)


def __sys_intern(s):
    return s


def __sys_getdefaultencoding():
    return "utf-8"


__module_sys.getrecursionlimit = __sys_getrecursionlimit
__module_sys.setrecursionlimit = __sys_setrecursionlimit
__module_sys.exc_info = __sys_exc_info
__module_sys.intern = __sys_intern
__module_sys.getdefaultencoding = __sys_getdefaultencoding


__sys_digits = [4300]


def __sys_get_int_max_str_digits():
    return __sys_digits[0]


def __sys_set_int_max_str_digits(maxdigits):
    if maxdigits != 0 and maxdigits < 640:
        raise ValueError("maxdigits must be >= 640 or 0 for unlimited")
    __sys_digits[0] = maxdigits


__module_sys.get_int_max_str_digits = __sys_get_int_max_str_digits
__module_sys.set_int_max_str_digits = __sys_set_int_max_str_digits


def __sys_clearcache():
    pass


def __sys_getsizeof(o, default=0):
    return 56


def __sys_getrefcount(o):
    return 2


__module_sys._clearcache = __sys_clearcache
__module_sys.getsizeof = __sys_getsizeof
__module_sys.getrefcount = __sys_getrefcount
__module_sys.maxunicode = 1114111
__module_sys.executable = "lumen"
__module_sys.prefix = ""
__module_sys.exec_prefix = ""
__module_sys.base_prefix = ""
__module_sys.copyright = ""
__module_sys.api_version = 1013
__module_sys.dont_write_bytecode = True
__module_sys.int_info = __Module()
__module_sys.int_info.bits_per_digit = 30
__module_sys.int_info.sizeof_digit = 4
__module_sys.int_info.default_max_str_digits = 4300
__module_sys.int_info.str_digits_check_threshold = 640
__module_sys.float_info = __Module()
__module_sys.float_info.max = 1.7976931348623157e308
__module_sys.float_info.min = 2.2250738585072014e-308
__module_sys.float_info.epsilon = 2.220446049250313e-16
__module_sys.float_info.dig = 15
__module_sys.float_info.mant_dig = 53
__module_sys.float_info.max_exp = 1024
__module_sys.float_info.min_exp = -1021
__module_sys.float_info.max_10_exp = 308
__module_sys.float_info.min_10_exp = -307
__module_sys.float_info.radix = 2
__module_sys.float_info.rounds = 1
__module_sys.flags.inspect = 0
__module_sys.flags.interactive = 0
__module_sys.flags.isolated = 0
__module_sys.flags.no_user_site = 0
__module_sys.flags.no_site = 0
__module_sys.flags.ignore_environment = 0
__module_sys.flags.verbose = 0
__module_sys.flags.bytes_warning = 0
__module_sys.flags.quiet = 0
__module_sys.flags.hash_randomization = 0
__module_sys.flags.utf8_mode = 1
__module_sys.flags.safe_path = False
__module_sys.flags.int_max_str_digits = 4300
__module_sys.flags.warn_default_encoding = 0
__module_sys.stdin = None
__module_sys.__stdout__ = __module_sys.stdout
__module_sys.__stderr__ = __module_sys.stderr


def __sys_getframe(depth=0):
    f = frame()
    f.f_locals = {}
    f.f_globals = __globals()
    f.f_back = None
    f.f_code = _Code("<module>", 0)
    f.f_lineno = 0
    return f


__module_sys._getframe = __sys_getframe


def __sys_is_finalizing():
    return False


__module_sys.is_finalizing = __sys_is_finalizing


def __sys_getfilesystemencoding():
    return "utf-8"


def __sys_getfilesystemencodeerrors():
    return "surrogateescape"


__module_sys.getfilesystemencoding = __sys_getfilesystemencoding
__module_sys.getfilesystemencodeerrors = __sys_getfilesystemencodeerrors
__module_sys.builtin_module_names = ("posix", "sys", "math", "time", "gc", "itertools", "_collections", "_weakref", "_thread", "_types", "_random", "_string", "_md5", "_sha1", "_sha2", "_sha3", "_blake2", "_hmac", "_operator", "atexit", "_io", "_struct", "_codecs", "array", "builtins")
