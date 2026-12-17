__module__random = __Module()
_rnd_seed = __mt_seed
_rnd_next = __mt_next
_rnd_double = __mt_double
_rnd_bits = __mt_bits
_rnd_clock = __clock_wall


class Random:
    def seed(self, a=None):
        if a is None:
            a = int(_rnd_clock() * 1000000)
        if not isinstance(a, int):
            a = hash(a)
        if a < 0:
            a = -a
        key = []
        while a:
            key.append(a & 0xFFFFFFFF)
            a >>= 32
        self._state = _rnd_seed(key)

    def random(self):
        return _rnd_double(self._state)

    def getrandbits(self, k):
        if k < 0:
            raise ValueError("number of bits must be non-negative")
        if k == 0:
            return 0
        words = _rnd_bits(self._state, k)
        result = 0
        shift = 0
        for w in words:
            result |= w << shift
            shift += 32
        return result

    def getstate(self):
        return tuple(self._state)

    def setstate(self, state):
        if len(state) != 625:
            raise ValueError("state vector is the wrong size")
        self._state = list(state)


__module__random.Random = Random
