__module_time = __Module()


def _time_time():
    return __clock_wall()


def _time_monotonic():
    return __clock_mono()


def _time_ns():
    return int(__clock_wall() * 1000000000)


def _time_monotonic_ns():
    return int(__clock_mono() * 1000000000)


def _time_sleep(seconds):
    if seconds < 0:
        raise ValueError("sleep length must be non-negative")
    end = __clock_mono() + seconds
    while __clock_mono() < end:
        pass


__module_time.time = _time_time
__module_time.time_ns = _time_ns
__module_time.monotonic = _time_monotonic
__module_time.monotonic_ns = _time_monotonic_ns
__module_time.perf_counter = _time_monotonic
__module_time.perf_counter_ns = _time_monotonic_ns
__module_time.process_time = _time_monotonic
__module_time.process_time_ns = _time_monotonic_ns
__module_time.sleep = _time_sleep


class struct_time(tuple):
    def __new__(cls, seq):
        return tuple.__new__(cls, tuple(seq))

    @property
    def tm_year(self):
        return self[0]

    @property
    def tm_mon(self):
        return self[1]

    @property
    def tm_mday(self):
        return self[2]

    @property
    def tm_hour(self):
        return self[3]

    @property
    def tm_min(self):
        return self[4]

    @property
    def tm_sec(self):
        return self[5]

    @property
    def tm_wday(self):
        return self[6]

    @property
    def tm_yday(self):
        return self[7]

    @property
    def tm_isdst(self):
        return self[8]


def _time_gmtime(seconds=None):
    if seconds is None:
        seconds = __clock_wall()
    parts = __date_parts("*t", int(seconds // 1))
    if parts is None:
        raise OverflowError("timestamp out of range for platform time_t")
    return struct_time((parts["year"], parts["month"], parts["day"], parts["hour"], parts["min"], parts["sec"], (parts["wday"] + 5) % 7, parts["yday"], 0))


def _time_seconds(t):
    return __clock_wall({"year": t[0], "month": t[1], "day": t[2], "hour": t[3], "min": t[4], "sec": t[5]})


def _time_strftime(fmt, t=None):
    if t is None:
        t = _time_gmtime()
    out = __date_parts(fmt, int(_time_seconds(t)))
    if out is None:
        raise ValueError("Invalid format string")
    return out


def _time_asctime(t=None):
    return _time_strftime("%a %b %e %H:%M:%S %Y", t)


def _time_ctime(seconds=None):
    return _time_asctime(_time_gmtime(seconds))


__module_time.struct_time = struct_time
__module_time.gmtime = _time_gmtime
__module_time.localtime = _time_gmtime
__module_time.mktime = lambda t: float(_time_seconds(t))
__module_time.strftime = _time_strftime
__module_time.asctime = _time_asctime
__module_time.ctime = _time_ctime
__module_time.timezone = 0
__module_time.altzone = 0
__module_time.daylight = 0
__module_time.tzname = ("UTC", "UTC")
