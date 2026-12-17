class complex:
    def __init__(self, real=0.0, imag=0.0):
        if isinstance(real, complex):
            imag = real.imag + imag
            real = real.real
        self.real = float(real)
        self.imag = float(imag)

    def _lift(self, other):
        if isinstance(other, complex):
            return other
        if isinstance(other, (int, float, bool)):
            return complex(other, 0.0)
        return None

    def conjugate(self):
        return complex(self.real, -self.imag)

    def __add__(self, other):
        o = self._lift(other)
        if o is None:
            return NotImplemented
        return complex(self.real + o.real, self.imag + o.imag)

    __radd__ = __add__

    def __sub__(self, other):
        o = self._lift(other)
        if o is None:
            return NotImplemented
        return complex(self.real - o.real, self.imag - o.imag)

    def __rsub__(self, other):
        o = self._lift(other)
        if o is None:
            return NotImplemented
        return complex(o.real - self.real, o.imag - self.imag)

    def __mul__(self, other):
        o = self._lift(other)
        if o is None:
            return NotImplemented
        return complex(self.real * o.real - self.imag * o.imag, self.real * o.imag + self.imag * o.real)

    __rmul__ = __mul__

    def __truediv__(self, other):
        o = self._lift(other)
        if o is None:
            return NotImplemented
        d = o.real * o.real + o.imag * o.imag
        if d == 0.0:
            raise ZeroDivisionError("division by zero")
        return complex((self.real * o.real + self.imag * o.imag) / d, (self.imag * o.real - self.real * o.imag) / d)

    def __rtruediv__(self, other):
        o = self._lift(other)
        if o is None:
            return NotImplemented
        return o.__truediv__(self)

    def __neg__(self):
        return complex(-self.real, -self.imag)

    def __pos__(self):
        return self

    def __abs__(self):
        return _complex_abs(self.real, self.imag)

    def __eq__(self, other):
        o = self._lift(other)
        if o is None:
            return False
        return self.real == o.real and self.imag == o.imag

    def __hash__(self):
        return hash((self.real, self.imag))

    def __bool__(self):
        return self.real != 0.0 or self.imag != 0.0

    def __repr__(self):
        if self.real == 0.0 and not _complex_negzero(self.real):
            return _complex_part(self.imag) + "j"
        sign = "+"
        im = self.imag
        if im < 0 or _complex_negzero(im):
            sign = "-"
            im = -im
        return "(" + _complex_part(self.real) + sign + _complex_part(im) + "j)"


def _complex_abs(re, im):
    return __sqrt(re * re + im * im)


def _complex_negzero(x):
    return False


def _complex_part(x):
    r = repr(x)
    if r.endswith(".0"):
        return r[:-2]
    return r
