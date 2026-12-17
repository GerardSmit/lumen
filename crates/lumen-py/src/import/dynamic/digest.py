__module__md5 = __Module()
__module__sha1 = __Module()
__module__sha2 = __Module()
__module__sha3 = __Module()
__module__blake2 = __Module()
__module__hmac = __Module()


def _digest_run(algo, chunks, key=None, size=None, salt=None, person=None):
    return __digest(algo, chunks, key, size, salt, person)


def _digest_hex(data):
    return __bytes_codec(0, data).decode("ascii")


def _digest_bytes(data):
    if isinstance(data, str):
        raise TypeError("Strings must be encoded before hashing")
    return bytes(data)


class _Hash:
    _algo = ""
    name = ""
    digest_size = 0
    block_size = 0

    def __init__(self, data=b"", *, usedforsecurity=True, string=None):
        if string is not None:
            if data:
                raise TypeError("'data' and 'string' are mutually exclusive and support for 'string' keyword parameter is slated for removal in a future version.")
            data = string
        self._chunks = []
        self.update(data)

    def update(self, data):
        self._chunks.append(_digest_bytes(data))

    def digest(self):
        return _digest_run(self._algo, self._chunks)

    def hexdigest(self):
        return _digest_hex(self.digest())

    def _share(self, other):
        pass

    def copy(self):
        other = self.__class__.__new__(self.__class__)
        other._chunks = list(self._chunks)
        self._share(other)
        return other


class _Shake(_Hash):
    def digest(self, length):
        if length < 0:
            raise ValueError("negative digest length")
        return _digest_run(self._algo, self._chunks, None, length)

    def hexdigest(self, length):
        return _digest_hex(self.digest(length))


class _Blake2(_Hash):
    SALT_SIZE = 0
    PERSON_SIZE = 0
    MAX_KEY_SIZE = 0
    MAX_DIGEST_SIZE = 0

    def __init__(self, data=b"", *, digest_size=None, key=b"", salt=b"", person=b"", fanout=1, depth=1,
                 leaf_size=0, node_offset=0, node_depth=0, inner_size=0, last_node=False,
                 usedforsecurity=True, string=None):
        if fanout != 1 or depth != 1 or leaf_size or node_offset or node_depth or inner_size or last_node:
            raise ValueError("blake2 tree hashing parameters are not supported")
        if digest_size is None:
            digest_size = self.MAX_DIGEST_SIZE
        self.digest_size = digest_size
        self._key = bytes(key)
        self._salt = bytes(salt)
        self._person = bytes(person)
        _digest_run(self._algo, [], self._key, digest_size, self._salt, self._person)
        _Hash.__init__(self, data, string=string)

    def digest(self):
        return _digest_run(self._algo, self._chunks, self._key, self.digest_size, self._salt, self._person)

    def _share(self, other):
        other.digest_size = self.digest_size
        other._key = self._key
        other._salt = self._salt
        other._person = self._person


class _Md5(_Hash):
    _algo = "md5"
    name = "md5"
    digest_size = 16
    block_size = 64


class _Sha1(_Hash):
    _algo = "sha1"
    name = "sha1"
    digest_size = 20
    block_size = 64


class _Sha224(_Hash):
    _algo = "sha224"
    name = "sha224"
    digest_size = 28
    block_size = 64


class _Sha256(_Hash):
    _algo = "sha256"
    name = "sha256"
    digest_size = 32
    block_size = 64


class _Sha384(_Hash):
    _algo = "sha384"
    name = "sha384"
    digest_size = 48
    block_size = 128


class _Sha512(_Hash):
    _algo = "sha512"
    name = "sha512"
    digest_size = 64
    block_size = 128


class _Sha3_224(_Hash):
    _algo = "sha3-224"
    name = "sha3_224"
    digest_size = 28
    block_size = 144


class _Sha3_256(_Hash):
    _algo = "sha3-256"
    name = "sha3_256"
    digest_size = 32
    block_size = 136


class _Sha3_384(_Hash):
    _algo = "sha3-384"
    name = "sha3_384"
    digest_size = 48
    block_size = 104


class _Sha3_512(_Hash):
    _algo = "sha3-512"
    name = "sha3_512"
    digest_size = 64
    block_size = 72


class _Shake128(_Shake):
    _algo = "shake128"
    name = "shake_128"
    block_size = 168


class _Shake256(_Shake):
    _algo = "shake256"
    name = "shake_256"
    block_size = 136


class _Blake2b(_Blake2):
    _algo = "blake2b"
    name = "blake2b"
    block_size = 128
    SALT_SIZE = 16
    PERSON_SIZE = 16
    MAX_KEY_SIZE = 64
    MAX_DIGEST_SIZE = 64


class _Blake2s(_Blake2):
    _algo = "blake2s"
    name = "blake2s"
    block_size = 64
    SALT_SIZE = 8
    PERSON_SIZE = 8
    MAX_KEY_SIZE = 32
    MAX_DIGEST_SIZE = 32


__module__md5.md5 = _Md5
__module__sha1.sha1 = _Sha1
__module__sha2.sha224 = _Sha224
__module__sha2.sha256 = _Sha256
__module__sha2.sha384 = _Sha384
__module__sha2.sha512 = _Sha512
__module__sha3.sha3_224 = _Sha3_224
__module__sha3.sha3_256 = _Sha3_256
__module__sha3.sha3_384 = _Sha3_384
__module__sha3.sha3_512 = _Sha3_512
__module__sha3.shake_128 = _Shake128
__module__sha3.shake_256 = _Shake256
__module__blake2.blake2b = _Blake2b
__module__blake2.blake2s = _Blake2s
__module__blake2.BLAKE2B_SALT_SIZE = 16
__module__blake2.BLAKE2B_PERSON_SIZE = 16
__module__blake2.BLAKE2B_MAX_KEY_SIZE = 64
__module__blake2.BLAKE2B_MAX_DIGEST_SIZE = 64
__module__blake2.BLAKE2S_SALT_SIZE = 8
__module__blake2.BLAKE2S_PERSON_SIZE = 8
__module__blake2.BLAKE2S_MAX_KEY_SIZE = 32
__module__blake2.BLAKE2S_MAX_DIGEST_SIZE = 32


class _UnknownHashError(ValueError):
    pass


_HMAC_ALGOS = {
    "md5": ("md5", 16, 64),
    "sha1": ("sha1", 20, 64),
    "sha224": ("sha224", 28, 64),
    "sha256": ("sha256", 32, 64),
    "sha384": ("sha384", 48, 128),
    "sha512": ("sha512", 64, 128),
    "sha512_224": ("sha512-224", 28, 128),
    "sha512_256": ("sha512-256", 32, 128),
    "sha3_224": ("sha3-224", 28, 144),
    "sha3_256": ("sha3-256", 32, 136),
    "sha3_384": ("sha3-384", 48, 104),
    "sha3_512": ("sha3-512", 64, 72),
    "blake2b": ("blake2b512", 64, 128),
    "blake2s": ("blake2s256", 32, 64),
}


def _hmac_algo(digestmod):
    if not isinstance(digestmod, str):
        raise _UnknownHashError("unsupported hash type")
    name = digestmod.lower().replace("-", "_")
    if name.startswith("sha2_"):
        name = "sha" + name[5:]
    found = _HMAC_ALGOS.get(name)
    if found is None:
        raise _UnknownHashError("unsupported hash type " + digestmod)
    return name, found


class _HmacObject:
    def __init__(self, key, msg, digestmod):
        name, found = _hmac_algo(digestmod)
        self.name = "hmac-" + name
        self._algo = found[0]
        self.digest_size = found[1]
        self.block_size = found[2]
        self._key = _digest_bytes(key)
        self._chunks = []
        if msg is not None:
            self.update(msg)

    def update(self, msg):
        self._chunks.append(_digest_bytes(msg))

    def digest(self):
        return _digest_run(self._algo, self._chunks, self._key)

    def hexdigest(self):
        return _digest_hex(self.digest())

    def copy(self):
        other = self.__class__.__new__(self.__class__)
        other.name = self.name
        other._algo = self._algo
        other.digest_size = self.digest_size
        other.block_size = self.block_size
        other._key = self._key
        other._chunks = list(self._chunks)
        return other


def _hmac_new(key, msg=None, digestmod=None):
    return _HmacObject(key, msg, digestmod)


def _hmac_compute_digest(key, msg, digest):
    name, found = _hmac_algo(digest)
    return _digest_run(found[0], [_digest_bytes(msg)], _digest_bytes(key))


__module__hmac.UnknownHashError = _UnknownHashError
__module__hmac.HMAC = _HmacObject
__module__hmac.new = _hmac_new
__module__hmac.compute_digest = _hmac_compute_digest
