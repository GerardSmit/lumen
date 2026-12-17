__module_zlib = __Module()


class _ZlibError(Exception):
    pass


_Z_FINISH = 4


def _zlib_mode(wbits):
    if wbits < 0:
        return 2
    if wbits >= 16:
        return 4
    return 0


def _zlib_run(mode, data, level_or_limit):
    try:
        return __zlib(mode, data, level_or_limit)
    except ValueError as e:
        raise _ZlibError(str(e))


def _zlib_crc32(data, value=0):
    return __crc32(data, value)


def _zlib_adler32(data, value=1):
    return __adler32(data, value)


def _zlib_compress(data, /, level=-1, wbits=15):
    return _zlib_run(_zlib_mode(wbits), data, level)


def _zlib_decompress(data, /, wbits=15, bufsize=16384):
    if wbits < 0:
        mode = 3
    elif wbits >= 32:
        mode = 5 if bytes(data[:2]) == b"\x1f\x8b" else 1
    elif wbits >= 16:
        mode = 5
    else:
        mode = 1
    return _zlib_run(mode, data, None)


class _Compress:
    def __init__(self, level=-1, method=8, wbits=15, memLevel=8, strategy=0, zdict=None):
        self._level = level
        self._wbits = wbits
        self._parts = []
        self._done = False

    def compress(self, data):
        if self._done:
            raise _ZlibError("Error -2 while compressing data: inconsistent stream state")
        self._parts.append(bytes(data))
        return b""

    def flush(self, mode=_Z_FINISH):
        if mode != _Z_FINISH:
            return b""
        self._done = True
        return _zlib_run(_zlib_mode(self._wbits), b"".join(self._parts), self._level)

    def copy(self):
        other = _Compress(self._level, 8, self._wbits)
        other._parts = list(self._parts)
        return other


class _Decompress:
    def __init__(self, wbits=15, zdict=None):
        self._wbits = wbits
        self._parts = []
        self.eof = False
        self.unused_data = b""
        self.unconsumed_tail = b""

    def decompress(self, data, max_length=0):
        if self.eof:
            self.unused_data += bytes(data)
            return b""
        self._parts.append(bytes(data))
        whole = b"".join(self._parts)
        try:
            out = _zlib_decompress(whole, self._wbits)
        except _ZlibError as e:
            if "NeedsMoreInput" in str(e) or "Failed to finish" in str(e):
                return b""
            raise
        self.eof = True
        self._parts = []
        return out

    def flush(self, length=16384):
        return b""

    def copy(self):
        other = _Decompress(self._wbits)
        other._parts = list(self._parts)
        return other


def _zlib_compressobj(level=-1, method=8, wbits=15, memLevel=8, strategy=0, zdict=None):
    return _Compress(level, method, wbits, memLevel, strategy, zdict)


def _zlib_decompressobj(wbits=15, zdict=None):
    return _Decompress(wbits, zdict)


__module_zlib.error = _ZlibError
__module_zlib.crc32 = _zlib_crc32
__module_zlib.adler32 = _zlib_adler32
__module_zlib.compress = _zlib_compress
__module_zlib.decompress = _zlib_decompress
__module_zlib.compressobj = _zlib_compressobj
__module_zlib.decompressobj = _zlib_decompressobj
__module_zlib.MAX_WBITS = 15
__module_zlib.DEFLATED = 8
__module_zlib.DEF_MEM_LEVEL = 8
__module_zlib.DEF_BUF_SIZE = 16384
__module_zlib.Z_NO_COMPRESSION = 0
__module_zlib.Z_BEST_SPEED = 1
__module_zlib.Z_BEST_COMPRESSION = 9
__module_zlib.Z_DEFAULT_COMPRESSION = -1
__module_zlib.Z_DEFAULT_STRATEGY = 0
__module_zlib.Z_FILTERED = 1
__module_zlib.Z_HUFFMAN_ONLY = 2
__module_zlib.Z_RLE = 3
__module_zlib.Z_FIXED = 4
__module_zlib.Z_NO_FLUSH = 0
__module_zlib.Z_PARTIAL_FLUSH = 1
__module_zlib.Z_SYNC_FLUSH = 2
__module_zlib.Z_FULL_FLUSH = 3
__module_zlib.Z_FINISH = 4
__module_zlib.Z_BLOCK = 5
__module_zlib.Z_TREES = 6
__module_zlib.ZLIB_VERSION = "1.3.1"
__module_zlib.ZLIB_RUNTIME_VERSION = "1.3.1"
