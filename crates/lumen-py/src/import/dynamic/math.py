__module_math = __Module()


def __m_floor(x):
    return int(__floor(x))


def __m_ceil(x):
    return int(__ceil(x))


def __m_trunc(x):
    return int(__truncate(x))


def __m_log(x, base=None):
    if base is None:
        return __log(x)
    return __log(x) / __log(base)


def __m_gcd(*args):
    r = 0
    for a in args:
        r = __gcd(r, a)
    return r


def __m_factorial(n):
    if n < 0:
        raise ValueError("factorial() not defined for negative values")
    r = 1
    i = 2
    while i <= n:
        r = r * i
        i += 1
    return r


def __m_isqrt(n):
    if n < 0:
        raise ValueError("isqrt() argument must be nonnegative")
    return __isqrt(n)


def __m_isinf(x):
    return not __is_finite(x) and not __is_nan(x)


__module_math.pi = 3.141592653589793
__module_math.tau = 6.283185307179586
__module_math.e = 2.718281828459045
__module_math.inf = 1e308 * 10.0
__module_math.nan = __module_math.inf - __module_math.inf
__module_math.sqrt = __sqrt
__module_math.sin = __sin
__module_math.cos = __cos
__module_math.tan = __tan
__module_math.asin = __asin
__module_math.acos = __acos
__module_math.atan = __atan
__module_math.atan2 = __atan2
__module_math.sinh = __sinh
__module_math.cosh = __cosh
__module_math.tanh = __tanh
__module_math.exp = __exp
__module_math.log2 = __log2
__module_math.log10 = __log10
__module_math.hypot = __hypot
__module_math.fmod = __fmod
__module_math.fabs = abs
__module_math.degrees = __degrees
__module_math.radians = __radians
__module_math.cbrt = __cbrt
__module_math.isnan = __is_nan
__module_math.isfinite = __is_finite
__module_math.isinf = __m_isinf
__module_math.floor = __m_floor
__module_math.ceil = __m_ceil
__module_math.trunc = __m_trunc
__module_math.log = __m_log
__module_math.gcd = __m_gcd
__module_math.factorial = __m_factorial
__module_math.isqrt = __m_isqrt
__module_math.pow = pow


def __m_lcm(*args):
    r = 1
    for a in args:
        a = abs(a)
        if a == 0:
            return 0
        r = r // __m_gcd(r, a) * a
    return r


def __m_comb(n, k):
    if n < 0 or k < 0:
        raise ValueError("n and k must be non-negative integers")
    if k > n:
        return 0
    k = min(k, n - k)
    r = 1
    for i in range(1, k + 1):
        r = r * (n - k + i) // i
    return r


def __m_perm(n, k=None):
    if k is None:
        k = n
    if n < 0 or k < 0:
        raise ValueError("n and k must be non-negative integers")
    if k > n:
        return 0
    r = 1
    for i in range(n - k + 1, n + 1):
        r *= i
    return r


def __m_prod(it, start=1):
    r = start
    for x in it:
        r = r * x
    return r


def __m_isclose(a, b, rel_tol=1e-09, abs_tol=0.0):
    if a == b:
        return True
    if __m_isinf_(a) or __m_isinf_(b):
        return False
    d = abs(b - a)
    return d <= abs(rel_tol * b) or d <= abs(rel_tol * a) or d <= abs_tol


def __m_isinf_(x):
    return x == __module_math.inf or x == -__module_math.inf


def __m_modf(x):
    i = __truncate(x)
    return (x - i, float(i))


def __m_ldexp(x, i):
    return x * 2.0 ** i


def __m_dist(p, q):
    s = 0.0
    for a, b in zip(p, q):
        s += (a - b) * (a - b)
    return __sqrt(s)


__module_math.copysign = __copysign
__module_math.lcm = __m_lcm
__module_math.comb = __m_comb
__module_math.perm = __m_perm
__module_math.prod = __m_prod
__module_math.fsum = __fsum
__module_math.isclose = __m_isclose
__module_math.modf = __m_modf
__module_math.ldexp = __m_ldexp
__module_math.expm1 = __expm1
__module_math.log1p = __log1p
__module_math.asinh = __asinh
__module_math.acosh = __acosh
__module_math.atanh = __atanh
__module_math.erf = __erf
__module_math.erfc = __erfc
__module_math.gamma = __gamma
__module_math.lgamma = __lgamma
__module_math.dist = __m_dist


def __m_ulp(x):
    x = abs(float(x))
    if __is_nan(x) or __m_isinf(x):
        return x
    n = __nextafter(x, __module_math.inf)
    if __m_isinf(n):
        return x - __nextafter(x, 0.0)
    return n - x


def __m_sumprod(p, q):
    total = 0
    n = 0
    for a, b in zip(p, q, strict=True):
        total = total + a * b
    return total


__module_math.remainder = __remainder
__module_math.nextafter = lambda x, y, steps=1: __nextafter(float(x), float(y))
__module_math.ulp = __m_ulp
__module_math.exp2 = __exp2
__module_math.fma = __fma
__module_math.sumprod = __m_sumprod
