__module_decimal = __Module()
__module__decimal = __module_decimal

MAX_PREC = 999999999999999999
MAX_EMAX = 999999999999999999
MIN_EMIN = -999999999999999999
MIN_ETINY = MIN_EMIN - (MAX_PREC - 1)

ROUND_UP = "ROUND_UP"
ROUND_DOWN = "ROUND_DOWN"
ROUND_HALF_UP = "ROUND_HALF_UP"
ROUND_HALF_EVEN = "ROUND_HALF_EVEN"
ROUND_HALF_DOWN = "ROUND_HALF_DOWN"
ROUND_CEILING = "ROUND_CEILING"
ROUND_FLOOR = "ROUND_FLOOR"
ROUND_05UP = "ROUND_05UP"

_ROUND_INDEX = {
    "ROUND_UP": 0, "ROUND_DOWN": 1, "ROUND_HALF_UP": 2, "ROUND_HALF_EVEN": 3,
    "ROUND_HALF_DOWN": 4, "ROUND_CEILING": 5, "ROUND_FLOOR": 6, "ROUND_05UP": 7,
}


class DecimalException(ArithmeticError):
    pass


class Clamped(DecimalException):
    pass


class InvalidOperation(DecimalException):
    pass


class ConversionSyntax(InvalidOperation):
    pass


class DivisionImpossible(InvalidOperation):
    pass


class DivisionUndefined(InvalidOperation, ZeroDivisionError):
    pass


class InvalidContext(InvalidOperation):
    pass


class DivisionByZero(DecimalException, ZeroDivisionError):
    pass


class Inexact(DecimalException):
    pass


class Rounded(DecimalException):
    pass


class Subnormal(DecimalException):
    pass


class Overflow(Inexact, Rounded):
    pass


class Underflow(Inexact, Rounded, Subnormal):
    pass


class FloatOperation(DecimalException, TypeError):
    pass


_SIGNALS = [InvalidOperation, FloatOperation, DivisionByZero, Overflow, Underflow, Subnormal, Inexact, Rounded, Clamped]
_SIGNAL_MASKS = [922, 1024, 4, 2048, 16384, 8192, 64, 4096, 1]
_ORDER = [
    (2, ConversionSyntax), (8, DivisionImpossible), (16, DivisionUndefined), (128, InvalidContext),
    (256, InvalidOperation), (4, DivisionByZero), (2048, Overflow), (16384, Underflow),
    (1024, FloatOperation), (8192, Subnormal), (64, Inexact), (4096, Rounded), (1, Clamped),
]
_ALL_SIGNALS = 922 | 1024 | 4 | 2048 | 16384 | 8192 | 64 | 4096 | 1


def _mask_of(signal):
    for i in range(9):
        if _SIGNALS[i] is signal:
            return _SIGNAL_MASKS[i]
    raise KeyError(signal)


class _SignalDict:
    def __init__(self, context, name):
        self._context = context
        self._name = name

    def _bits(self):
        return self._context._flags if self._name == "flags" else self._context._traps

    def __getitem__(self, signal):
        return bool(self._bits() & _mask_of(signal))

    def __setitem__(self, signal, value):
        mask = _mask_of(signal)
        bits = self._bits()
        bits = (bits | mask) if value else (bits & ~mask)
        if self._name == "flags":
            self._context._flags = bits
        else:
            self._context._traps = bits

    def __iter__(self):
        return iter(_SIGNALS)

    def __len__(self):
        return 9

    def __contains__(self, signal):
        return signal in _SIGNALS

    def keys(self):
        return list(_SIGNALS)

    def values(self):
        return [self[s] for s in _SIGNALS]

    def items(self):
        return [(s, self[s]) for s in _SIGNALS]

    def get(self, signal, default=None):
        return self[signal] if signal in _SIGNALS else default

    def copy(self):
        return dict(self.items())

    def __eq__(self, other):
        if isinstance(other, _SignalDict):
            other = other.copy()
        return self.copy() == other

    def __repr__(self):
        return repr(self.copy())


def _signal_mask(signals):
    bits = 0
    for s in signals:
        bits |= _mask_of(s)
    return bits


def _signals_to_mask(value):
    if isinstance(value, int):
        return value
    if isinstance(value, dict) or isinstance(value, _SignalDict):
        bits = 0
        for s in _SIGNALS:
            if s not in value:
                raise KeyError(s)
            if value[s]:
                bits |= _mask_of(s)
        return bits
    return _signal_mask(value)


def _signal(context, status):
    context._flags |= status & _ALL_SIGNALS
    trapped = status & (context._traps | 512)
    if trapped:
        for bit, cls in _ORDER:
            if trapped & bit:
                raise cls([cls])


class Context:
    def __init__(self, prec=None, rounding=None, Emin=None, Emax=None, capitals=None, clamp=None, flags=None, traps=None):
        self._prec = 28 if prec is None else _check_range(prec, 1, MAX_PREC, "prec")
        self._emin = -999999 if Emin is None else _check_range(Emin, MIN_EMIN, 0, "Emin")
        self._emax = 999999 if Emax is None else _check_range(Emax, 0, MAX_EMAX, "Emax")
        self.rounding = ROUND_HALF_EVEN if rounding is None else _check_rounding(rounding)
        self.capitals = 1 if capitals is None else capitals
        self.clamp = 0 if clamp is None else clamp
        self._flags = 0 if flags is None else _signals_to_mask(flags)
        self._traps = (922 | 4 | 2048) if traps is None else _signals_to_mask(traps)
        self.flags = _SignalDict(self, "flags")
        self.traps = _SignalDict(self, "traps")

    @property
    def prec(self):
        return self._prec

    @prec.setter
    def prec(self, value):
        self._prec = _check_range(value, 1, MAX_PREC, "prec")

    @property
    def Emin(self):
        return self._emin

    @Emin.setter
    def Emin(self, value):
        self._emin = _check_range(value, MIN_EMIN, 0, "Emin")

    @property
    def Emax(self):
        return self._emax

    @Emax.setter
    def Emax(self, value):
        self._emax = _check_range(value, 0, MAX_EMAX, "Emax")

    def _tuple(self, rounding=None):
        return (self._prec, self._emax, self._emin, _ROUND_INDEX[rounding or self.rounding],
                1 if self.clamp else 0, 1 if self.capitals else 0)

    def copy(self):
        other = Context(self._prec, self.rounding, self._emin, self._emax, self.capitals, self.clamp)
        other._flags = self._flags
        other._traps = self._traps
        return other

    __copy__ = copy

    def clear_flags(self):
        self._flags = 0

    def clear_traps(self):
        self._traps = 0

    def Etiny(self):
        return self._emin - self._prec + 1

    def Etop(self):
        return self._emax - self._prec + 1

    def __repr__(self):
        return ("Context(prec=%d, rounding=%s, Emin=%d, Emax=%d, capitals=%d, clamp=%d, flags=%s, traps=%s)" % (
            self._prec, self.rounding, self._emin, self._emax, self.capitals, self.clamp,
            [s for s in _SIGNALS if self.flags[s]], [s for s in _SIGNALS if self.traps[s]]))

    def create_decimal(self, num="0"):
        value = Decimal(num, self)
        return _wrap(_run(41, self, value._t))

    def create_decimal_from_float(self, f):
        value = Decimal.from_float(f)
        return _wrap(_run(41, self, value._t))

    def _a(self, a):
        return _need(a)._t

    def add(self, a, b): return _wrap(_run(0, self, self._a(a), self._a(b)))
    def subtract(self, a, b): return _wrap(_run(1, self, self._a(a), self._a(b)))
    def multiply(self, a, b): return _wrap(_run(2, self, self._a(a), self._a(b)))
    def divide(self, a, b): return _wrap(_run(3, self, self._a(a), self._a(b)))
    def divide_int(self, a, b): return _wrap(_run(4, self, self._a(a), self._a(b)))
    def remainder(self, a, b): return _wrap(_run(5, self, self._a(a), self._a(b)))
    def remainder_near(self, a, b): return _wrap(_run(6, self, self._a(a), self._a(b)))
    def fma(self, a, b, c): return _wrap(_run(7, self, self._a(a), self._a(b), self._a(c)))
    def plus(self, a): return _wrap(_run(10, self, self._a(a)))
    def minus(self, a): return _wrap(_run(11, self, self._a(a)))
    def abs(self, a): return _wrap(_run(12, self, self._a(a)))
    def sqrt(self, a): return _wrap(_run(13, self, self._a(a)))
    def exp(self, a): return _wrap(_run(14, self, self._a(a)))
    def ln(self, a): return _wrap(_run(15, self, self._a(a)))
    def log10(self, a): return _wrap(_run(16, self, self._a(a)))
    def logb(self, a): return _wrap(_run(21, self, self._a(a)))
    def normalize(self, a): return _wrap(_run(20, self, self._a(a)))
    def scaleb(self, a, b): return _wrap(_run(22, self, self._a(a), self._a(b)))
    def next_minus(self, a): return _wrap(_run(23, self, self._a(a)))
    def next_plus(self, a): return _wrap(_run(24, self, self._a(a)))
    def next_toward(self, a, b): return _wrap(_run(25, self, self._a(a), self._a(b)))
    def compare(self, a, b): return _wrap(_run(26, self, self._a(a), self._a(b)))
    def compare_signal(self, a, b): return _wrap(_run(27, self, self._a(a), self._a(b)))
    def compare_total(self, a, b): return _wrap(_run(32, self, self._a(a), self._a(b)))
    def compare_total_mag(self, a, b): return _wrap(_run(33, self, self._a(a), self._a(b)))
    def max(self, a, b): return _wrap(_run(28, self, self._a(a), self._a(b)))
    def min(self, a, b): return _wrap(_run(29, self, self._a(a), self._a(b)))
    def max_mag(self, a, b): return _wrap(_run(30, self, self._a(a), self._a(b)))
    def min_mag(self, a, b): return _wrap(_run(31, self, self._a(a), self._a(b)))
    def logical_and(self, a, b): return _wrap(_run(34, self, self._a(a), self._a(b)))
    def logical_or(self, a, b): return _wrap(_run(35, self, self._a(a), self._a(b)))
    def logical_xor(self, a, b): return _wrap(_run(36, self, self._a(a), self._a(b)))
    def logical_invert(self, a): return _wrap(_run(37, self, self._a(a)))
    def rotate(self, a, b): return _wrap(_run(38, self, self._a(a), self._a(b)))
    def shift(self, a, b): return _wrap(_run(39, self, self._a(a), self._a(b)))
    def quantize(self, a, b): return _wrap(_run(17, self, self._a(a), self._a(b)))
    def to_integral_exact(self, a): return _wrap(_run(18, self, self._a(a)))
    def to_integral_value(self, a): return _wrap(_run(19, self, self._a(a)))
    to_integral = to_integral_value

    def divmod(self, a, b):
        q, r = _run(40, self, self._a(a), self._a(b))
        return (_wrap(q), _wrap(r))

    def power(self, a, b, modulo=None):
        if modulo is None:
            return _wrap(_run(8, self, self._a(a), self._a(b)))
        return _wrap(_run(9, self, self._a(a), self._a(b), self._a(modulo)))

    def negate(self, a): return self.minus(a)
    def copy_abs(self, a): return _need(a).copy_abs()
    def copy_negate(self, a): return _need(a).copy_negate()
    def copy_sign(self, a, b): return _need(a).copy_sign(b)
    def copy_decimal(self, a): return _need(a)
    def canonical(self, a): return a
    def is_canonical(self, a): return True
    def is_finite(self, a): return _need(a).is_finite()
    def is_infinite(self, a): return _need(a).is_infinite()
    def is_nan(self, a): return _need(a).is_nan()
    def is_normal(self, a): return _need(a).is_normal(self)
    def is_qnan(self, a): return _need(a).is_qnan()
    def is_signed(self, a): return _need(a).is_signed()
    def is_snan(self, a): return _need(a).is_snan()
    def is_subnormal(self, a): return _need(a).is_subnormal(self)
    def is_zero(self, a): return _need(a).is_zero()
    def number_class(self, a): return _need(a).number_class(self)
    def radix(self): return Decimal(10)
    def same_quantum(self, a, b): return _need(a).same_quantum(b)
    def to_eng_string(self, a): return _need(a).to_eng_string(self)
    def to_sci_string(self, a): return _need(a).__str__()
    def apply(self, a): return self.plus(a)


def _check_range(value, low, high, name):
    if not isinstance(value, int):
        raise TypeError("%s must be an integer" % name)
    if value < low or value > high:
        raise ValueError("valid range for %s is [%s, %s]" % (name, "MIN_EMIN" if low == MIN_EMIN else low, "MAX_PREC" if name == "prec" else ("MAX_EMAX" if high == MAX_EMAX else high)))
    return value


def _check_rounding(value):
    if value not in _ROUND_INDEX:
        raise TypeError("valid values for rounding are the ROUND_* constants")
    return value


def _decimal_context(prec, rounding, traps):
    return Context(prec, rounding, None, None, None, None, None, traps)


_default_template = _decimal_context(28, ROUND_HALF_EVEN, 922 | 4 | 2048)
DefaultContext = _default_template
BasicContext = _decimal_context(9, ROUND_HALF_UP, 922 | 4 | 2048 | 16384 | 1)
ExtendedContext = _decimal_context(9, ROUND_HALF_EVEN, 0)
_current = None


def getcontext():
    global _current
    if _current is None:
        _current = DefaultContext.copy()
    return _current


def setcontext(context):
    global _current
    if context is DefaultContext or context is BasicContext or context is ExtendedContext:
        context = context.copy()
        context._flags = 0
    _current = context


class _LocalContext:
    def __init__(self, context, overrides):
        self._new = context
        self._overrides = overrides

    def __enter__(self):
        self._saved = getcontext()
        new = self._new.copy() if self._new is not None else self._saved.copy()
        for name, value in self._overrides.items():
            if name == "flags" or name == "traps":
                value = _signals_to_mask(value)
                if name == "flags":
                    new._flags = value
                else:
                    new._traps = value
            elif name == "prec":
                new.prec = value
            elif name == "Emin":
                new.Emin = value
            elif name == "Emax":
                new.Emax = value
            elif name == "rounding":
                new.rounding = _check_rounding(value)
            else:
                setattr(new, name, value)
        setcontext(new)
        return new

    def __exit__(self, *exc):
        setcontext(self._saved)
        return False


def localcontext(ctx=None, **kwargs):
    return _LocalContext(ctx, kwargs)


def _native(op, context, a=None, b=None, c=None):
    return __decimal_op(op, context, a, b, c)


def _run(op, context, a, b=None, c=None, rounding=None):
    if context is None:
        context = getcontext()
    result, status = _native(op, context._tuple(rounding), a, b, c)
    if status:
        _signal(context, status)
    return result


def _query(op, a, b=None, context=None):
    return _native(op, None if context is None else context._tuple(), a, b)


def _wrap(value):
    if isinstance(value, str):
        return Decimal("0", None, value)
    return value


def _need(value):
    if isinstance(value, Decimal):
        return value
    if isinstance(value, int):
        return Decimal(value)
    raise TypeError("conversion from %s to Decimal is not supported" % type(value).__name__)


def _other(value):
    if isinstance(value, Decimal):
        return value
    if isinstance(value, int):
        return Decimal(value)
    return NotImplemented


def _from_tuple(value):
    if len(value) != 3:
        raise ValueError("argument must be a sequence of length 3")
    sign, digits, exp = value
    if sign not in (0, 1):
        raise ValueError("sign must be an integer with the value 0 or 1")
    for d in digits:
        if not isinstance(d, int) or d < 0 or d > 9:
            raise ValueError("coefficient must be a tuple of digits")
    text = "".join([str(d) for d in digits])
    prefix = "-" if sign else ""
    if exp == "F":
        return prefix + "Infinity"
    if exp == "n":
        return prefix + "NaN" + text.lstrip("0")
    if exp == "N":
        return prefix + "sNaN" + text.lstrip("0")
    if not isinstance(exp, int):
        raise ValueError("exponent must be an integer")
    return prefix + (text or "0") + "E" + str(exp)


class DecimalTuple:
    def __init__(self, sign, digits, exponent):
        self.sign = sign
        self.digits = digits
        self.exponent = exponent

    def _items(self):
        return (self.sign, self.digits, self.exponent)

    def __iter__(self):
        return iter(self._items())

    def __getitem__(self, i):
        return self._items()[i]

    def __len__(self):
        return 3

    def __eq__(self, other):
        return self._items() == tuple(other)

    def __hash__(self):
        return hash(self._items())

    def __repr__(self):
        return "DecimalTuple(sign=%r, digits=%r, exponent=%r)" % self._items()


class Decimal:
    def __init__(self, value="0", context=None, _raw=None):
        if _raw is not None:
            self._t = _raw
            return
        if isinstance(value, Decimal):
            self._t = value._t
        elif isinstance(value, str):
            text = value.strip()
            if "_" in text:
                if text.startswith("_") or text.endswith("_") or "__" in text:
                    text = ""
                text = text.replace("_", "")
            parsed = _query(59, text) if text else None
            if parsed is None:
                _signal(context or getcontext(), 2 | 256)
                parsed = "NaN"
            self._t = parsed
        elif isinstance(value, int):
            self._t = str(int(value))
        elif isinstance(value, float):
            ctx = context or getcontext()
            ctx._flags |= 1024
            if ctx._traps & 1024:
                raise FloatOperation([FloatOperation])
            self._t = _native(55, None, value)
        elif isinstance(value, (tuple, list)):
            parsed = _query(59, _from_tuple(value))
            self._t = parsed
        else:
            raise TypeError("conversion from %s to Decimal is not supported" % type(value).__name__)

    @classmethod
    def from_float(cls, f):
        if isinstance(f, int):
            return cls(f)
        if not isinstance(f, float):
            raise TypeError("argument must be int or float")
        return Decimal("0", None, _native(55, None, f))

    def __str__(self):
        if getcontext().capitals:
            return self._t
        return self._t.replace("E", "e")

    def __repr__(self):
        return "Decimal('" + str(self) + "')"

    def __hash__(self):
        h = _query(53, self._t)
        if h is None:
            if _flag_bits(self) & 8:
                raise TypeError("Cannot hash a signaling NaN value.")
            return 0
        return h

    def __reduce__(self):
        return (Decimal, (self._t,))

    def __copy__(self):
        return self

    def __deepcopy__(self, memo):
        return self

    def __format__(self, spec, _override=None):
        if not spec:
            return str(self)
        try:
            return _native(60, getcontext()._tuple(), self._t, spec)
        except ValueError:
            raise ValueError("invalid format string")

    def __bool__(self):
        return not (_flag_bits(self) & 16)

    def __int__(self):
        bits = _flag_bits(self)
        if bits & 12:
            raise ValueError("cannot convert NaN to integer")
        if bits & 2:
            raise OverflowError("cannot convert Infinity to integer")
        return int(_query(57, self._t))

    __trunc__ = __int__

    def __float__(self):
        value = _query(54, self._t)
        if value is None:
            if _flag_bits(self) & 8:
                raise ValueError("cannot convert signaling NaN to float")
            return float("-nan") if self._t.startswith("-") else float("nan")
        return value

    def __complex__(self):
        return complex(float(self))

    def __floor__(self):
        return int(self.to_integral_value(ROUND_FLOOR))

    def __ceil__(self):
        return int(self.to_integral_value(ROUND_CEILING))

    def __round__(self, n=None):
        bits = _flag_bits(self)
        if n is None:
            if bits & 12:
                raise ValueError("cannot round a NaN")
            if bits & 2:
                raise OverflowError("cannot round an infinity")
            return int(_native(58, (28, 999999, -999999, 3, 0, 1), self._t))
        if not isinstance(n, int):
            raise TypeError("optional arg must be an integer")
        return self.quantize(Decimal((0, (1,), -n)), ROUND_HALF_EVEN)

    def __neg__(self): return _wrap(_run(11, None, self._t))
    def __pos__(self): return _wrap(_run(10, None, self._t))
    def __abs__(self): return _wrap(_run(12, None, self._t))

    def _binary(self, op, other, reverse):
        other = _other(other)
        if other is NotImplemented:
            return NotImplemented
        if reverse:
            return _wrap(_run(op, None, other._t, self._t))
        return _wrap(_run(op, None, self._t, other._t))

    def __add__(self, o): return self._binary(0, o, False)
    def __radd__(self, o): return self._binary(0, o, True)
    def __sub__(self, o): return self._binary(1, o, False)
    def __rsub__(self, o): return self._binary(1, o, True)
    def __mul__(self, o): return self._binary(2, o, False)
    def __rmul__(self, o): return self._binary(2, o, True)
    def __truediv__(self, o): return self._binary(3, o, False)
    def __rtruediv__(self, o): return self._binary(3, o, True)
    def __floordiv__(self, o): return self._binary(4, o, False)
    def __rfloordiv__(self, o): return self._binary(4, o, True)
    def __mod__(self, o): return self._binary(5, o, False)
    def __rmod__(self, o): return self._binary(5, o, True)

    def __divmod__(self, other):
        other = _other(other)
        if other is NotImplemented:
            return NotImplemented
        q, r = _run(40, None, self._t, other._t)
        return (_wrap(q), _wrap(r))

    def __rdivmod__(self, other):
        other = _other(other)
        if other is NotImplemented:
            return NotImplemented
        return other.__divmod__(self)

    def __pow__(self, other, modulo=None):
        other = _other(other)
        if other is NotImplemented:
            return NotImplemented
        if modulo is None:
            return _wrap(_run(8, None, self._t, other._t))
        modulo = _other(modulo)
        if modulo is NotImplemented:
            return NotImplemented
        return _wrap(_run(9, None, self._t, other._t, modulo._t))

    def __rpow__(self, other):
        other = _other(other)
        if other is NotImplemented:
            return NotImplemented
        return other.__pow__(self)

    def _order(self, other):
        if isinstance(other, float):
            other = Decimal("0", None, _native(55, None, other))
        else:
            other = _other(other)
        if other is NotImplemented:
            return NotImplemented
        return _query(65, self._t, other._t)

    def __eq__(self, other):
        order = self._order(other)
        if order is NotImplemented:
            return NotImplemented
        return order == 0

    def __ne__(self, other):
        order = self._order(other)
        if order is NotImplemented:
            return NotImplemented
        return order != 0

    def _ordered(self, other, test):
        order = self._order(other)
        if order is NotImplemented:
            return NotImplemented
        if order is None:
            _signal(getcontext(), 256)
            return False
        return test(order)

    def __lt__(self, o): return self._ordered(o, lambda x: x < 0)
    def __le__(self, o): return self._ordered(o, lambda x: x <= 0)
    def __gt__(self, o): return self._ordered(o, lambda x: x > 0)
    def __ge__(self, o): return self._ordered(o, lambda x: x >= 0)

    @property
    def real(self):
        return self

    @property
    def imag(self):
        return Decimal(0)

    def conjugate(self):
        return self

    def adjusted(self): return _query(63, self._t)
    def canonical(self): return self
    def is_canonical(self): return True
    def is_finite(self): return not (_flag_bits(self) & 14)
    def is_infinite(self): return bool(_flag_bits(self) & 2)
    def is_nan(self): return bool(_flag_bits(self) & 12)
    def is_qnan(self): return bool(_flag_bits(self) & 4)
    def is_snan(self): return bool(_flag_bits(self) & 8)
    def is_signed(self): return self._t.startswith("-")
    def is_zero(self): return bool(_flag_bits(self) & 16)
    def is_normal(self, context=None): return _query(51, self._t, None, context or getcontext())
    def is_subnormal(self, context=None): return _query(52, self._t, None, context or getcontext())
    def number_class(self, context=None): return _query(50, self._t, None, context or getcontext())
    def radix(self): return Decimal(10)
    def copy_abs(self): return Decimal("0", None, self._t.lstrip("-"))
    def copy_negate(self): return Decimal("0", None, self._t[1:] if self._t.startswith("-") else "-" + self._t)

    def copy_sign(self, other, context=None):
        other = _need(other)
        base = self._t.lstrip("-")
        return Decimal("0", None, ("-" + base) if other._t.startswith("-") else base)

    def same_quantum(self, other, context=None):
        return _query(64, self._t, _need(other)._t)

    def as_tuple(self):
        sign, digits, exp = _query(61, self._t)
        if isinstance(exp, str):
            digits = digits.lstrip("0")
            return DecimalTuple(sign, tuple([int(c) for c in digits]), exp)
        return DecimalTuple(sign, tuple([int(c) for c in digits]), exp)

    def as_integer_ratio(self):
        bits = _flag_bits(self)
        if bits & 12:
            raise ValueError("cannot convert NaN to integer ratio")
        if bits & 2:
            raise OverflowError("cannot convert Infinity to integer ratio")
        n, d = _query(56, self._t)
        return (int(n), int(d))

    def to_eng_string(self, context=None):
        return _query(66, self._t, None, context or getcontext())

    def _unary(self, op, context):
        return _wrap(_run(op, context, self._t))

    def _pair(self, op, other, context):
        return _wrap(_run(op, context, self._t, _need(other)._t))

    def sqrt(self, context=None): return self._unary(13, context)
    def exp(self, context=None): return self._unary(14, context)
    def ln(self, context=None): return self._unary(15, context)
    def log10(self, context=None): return self._unary(16, context)
    def logb(self, context=None): return self._unary(21, context)
    def normalize(self, context=None): return self._unary(20, context)
    def next_minus(self, context=None): return self._unary(23, context)
    def next_plus(self, context=None): return self._unary(24, context)
    def logical_invert(self, context=None): return self._unary(37, context)
    def next_toward(self, other, context=None): return self._pair(25, other, context)
    def scaleb(self, other, context=None): return self._pair(22, other, context)
    def compare(self, other, context=None): return self._pair(26, other, context)
    def compare_signal(self, other, context=None): return self._pair(27, other, context)
    def compare_total(self, other, context=None): return self._pair(32, other, context)
    def compare_total_mag(self, other, context=None): return self._pair(33, other, context)
    def max(self, other, context=None): return self._pair(28, other, context)
    def min(self, other, context=None): return self._pair(29, other, context)
    def max_mag(self, other, context=None): return self._pair(30, other, context)
    def min_mag(self, other, context=None): return self._pair(31, other, context)
    def logical_and(self, other, context=None): return self._pair(34, other, context)
    def logical_or(self, other, context=None): return self._pair(35, other, context)
    def logical_xor(self, other, context=None): return self._pair(36, other, context)
    def rotate(self, other, context=None): return self._pair(38, other, context)
    def shift(self, other, context=None): return self._pair(39, other, context)
    def remainder_near(self, other, context=None): return self._pair(6, other, context)

    def fma(self, other, third, context=None):
        return _wrap(_run(7, context, self._t, _need(other)._t, _need(third)._t))

    def quantize(self, exp, rounding=None, context=None):
        if rounding is not None:
            _check_rounding(rounding)
        return _wrap(_run(17, context, self._t, _need(exp)._t, None, rounding))

    def to_integral_exact(self, rounding=None, context=None):
        return _wrap(_run(18, context, self._t, None, None, rounding))

    def to_integral_value(self, rounding=None, context=None):
        return _wrap(_run(19, context, self._t, None, None, rounding))

    to_integral = to_integral_value


def _flag_bits(value):
    return _query(62, value._t)


__module_decimal.__version__ = "1.70"
__module_decimal.__libmpdec_version__ = "2.5.1"
__module_decimal.__all__ = [
    "Decimal", "Context", "DecimalTuple", "DefaultContext", "BasicContext", "ExtendedContext",
    "DecimalException", "Clamped", "InvalidOperation", "DivisionByZero", "Inexact", "Rounded",
    "Subnormal", "Overflow", "Underflow", "FloatOperation", "DivisionImpossible", "InvalidContext",
    "ConversionSyntax", "DivisionUndefined", "ROUND_DOWN", "ROUND_HALF_UP", "ROUND_HALF_EVEN",
    "ROUND_CEILING", "ROUND_FLOOR", "ROUND_UP", "ROUND_HALF_DOWN", "ROUND_05UP", "setcontext",
    "getcontext", "localcontext", "MAX_PREC", "MAX_EMAX", "MIN_EMIN", "MIN_ETINY", "HAVE_THREADS",
    "HAVE_CONTEXTVAR",
]
HAVE_THREADS = True
HAVE_CONTEXTVAR = True
__module_decimal.Decimal = Decimal
__module_decimal.Context = Context
__module_decimal.DecimalTuple = DecimalTuple
__module_decimal.DefaultContext = DefaultContext
__module_decimal.BasicContext = BasicContext
__module_decimal.ExtendedContext = ExtendedContext
__module_decimal.DecimalException = DecimalException
__module_decimal.Clamped = Clamped
__module_decimal.InvalidOperation = InvalidOperation
__module_decimal.DivisionByZero = DivisionByZero
__module_decimal.Inexact = Inexact
__module_decimal.Rounded = Rounded
__module_decimal.Subnormal = Subnormal
__module_decimal.Overflow = Overflow
__module_decimal.Underflow = Underflow
__module_decimal.FloatOperation = FloatOperation
__module_decimal.DivisionImpossible = DivisionImpossible
__module_decimal.InvalidContext = InvalidContext
__module_decimal.ConversionSyntax = ConversionSyntax
__module_decimal.DivisionUndefined = DivisionUndefined
__module_decimal.ROUND_DOWN = ROUND_DOWN
__module_decimal.ROUND_HALF_UP = ROUND_HALF_UP
__module_decimal.ROUND_HALF_EVEN = ROUND_HALF_EVEN
__module_decimal.ROUND_CEILING = ROUND_CEILING
__module_decimal.ROUND_FLOOR = ROUND_FLOOR
__module_decimal.ROUND_UP = ROUND_UP
__module_decimal.ROUND_HALF_DOWN = ROUND_HALF_DOWN
__module_decimal.ROUND_05UP = ROUND_05UP
__module_decimal.setcontext = setcontext
__module_decimal.getcontext = getcontext
__module_decimal.localcontext = localcontext
__module_decimal.MAX_PREC = MAX_PREC
__module_decimal.MAX_EMAX = MAX_EMAX
__module_decimal.MIN_EMIN = MIN_EMIN
__module_decimal.MIN_ETINY = MIN_ETINY
__module_decimal.HAVE_THREADS = HAVE_THREADS
__module_decimal.HAVE_CONTEXTVAR = HAVE_CONTEXTVAR
