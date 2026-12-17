__module_re = __Module()
_re_table = {}
_re_cache = {}


class _ReError(Exception):
    def __init__(self, msg, pattern=None, pos=None):
        self.msg = msg
        self.pattern = pattern
        self.pos = pos
        self.args = (msg,)

    def __str__(self):
        return self.msg


def _re_exec(regex, string, pos, mode, end):
    return __re_exec(regex, string, pos, mode, end)


def _re_all(regex, string, pos):
    return __re_all(regex, string, pos)


def _re_build(code, groups):
    return __re_build(code, groups)


class _ReMatch:
    def __init__(self, pattern, string, record, pos, endpos):
        self.re = pattern
        self.string = string
        self._caps = record[0]
        self._spans = record[4]
        self.pos = pos
        self.endpos = len(string) if endpos is None else min(endpos, len(string))

    def _index(self, g):
        if isinstance(g, str):
            i = self.re.groupindex.get(g)
            if i is None:
                raise IndexError("no such group")
            return i
        if g < 0 or g > self.re.groups:
            raise IndexError("no such group")
        return g

    def group(self, *groups):
        if not groups:
            return self._caps[0]
        if len(groups) == 1:
            return self._caps[self._index(groups[0])]
        return tuple([self._caps[self._index(g)] for g in groups])

    def __getitem__(self, g):
        return self._caps[self._index(g)]

    def groups(self, default=None):
        return tuple([default if c is None else c for c in self._caps[1:]])

    def groupdict(self, default=None):
        out = {}
        for name, i in self.re.groupindex.items():
            c = self._caps[i]
            out[name] = default if c is None else c
        return out

    def span(self, g=0):
        s = self._spans[self._index(g)]
        if s is None:
            return (-1, -1)
        return (s[0], s[1])

    @property
    def regs(self):
        return tuple([self.span(i) for i in range(len(self._caps))])

    def start(self, g=0):
        return self.span(g)[0]

    def end(self, g=0):
        return self.span(g)[1]

    @property
    def lastindex(self):
        last = None
        for i in range(1, len(self._caps)):
            if self._caps[i] is not None:
                last = i
        return last

    @property
    def lastgroup(self):
        i = self.lastindex
        if i is None:
            return None
        for name, j in self.re.groupindex.items():
            if j == i:
                return name
        return None

    def expand(self, template):
        return _re_expand(self, template)

    def __bool__(self):
        return True

    def __repr__(self):
        s = self.span()
        return "<re.Match object; span=(" + str(s[0]) + ", " + str(s[1]) + "), match=" + repr(self._caps[0]) + ">"


def _re_expand(m, template):
    out = []
    i = 0
    n = len(template)
    while i < n:
        c = template[i]
        if c != "\\":
            out.append(c)
            i += 1
            continue
        i += 1
        if i >= n:
            raise _ReError("bad escape (end of pattern)")
        c = template[i]
        if c == "g":
            if i + 1 >= n or template[i + 1] != "<":
                raise _ReError("missing <")
            end = template.find(">", i + 2)
            if end < 0:
                raise _ReError("missing >, unterminated name")
            name = template[i + 2:end]
            g = int(name) if name.isdigit() else name
            v = m.group(g)
            out.append("" if v is None else v)
            i = end + 1
        elif c.isdigit():
            j = i + 1
            while j < n and j < i + 2 and template[j].isdigit():
                j += 1
            num = int(template[i:j])
            if template[i] == "0":
                out.append(chr(int(template[i:j], 8)))
            else:
                v = m.group(num)
                out.append("" if v is None else v)
            i = j
        elif c == "n":
            out.append("\n")
            i += 1
        elif c == "t":
            out.append("\t")
            i += 1
        elif c == "r":
            out.append("\r")
            i += 1
        elif c == "a":
            out.append("\a")
            i += 1
        elif c == "f":
            out.append("\f")
            i += 1
        elif c == "v":
            out.append("\v")
            i += 1
        elif c == "\\":
            out.append("\\")
            i += 1
        else:
            raise _ReError("bad escape \\" + c)
    return "".join(out)


class _RePattern:
    def __init__(self, pattern, flags, regex, groups, names):
        self.pattern = pattern
        self.flags = flags | 32 if not flags & 256 else flags
        self._regex = regex
        self.groups = groups
        self.groupindex = dict(names)

    def _run(self, string, pos, endpos, mode):
        if not isinstance(string, str):
            raise TypeError("expected string or bytes-like object, got '" + type(string).__name__ + "'")
        record = _re_exec(self._regex, string, pos, mode, endpos)
        if record is None:
            return None
        return _ReMatch(self, string, record, pos, endpos)

    def match(self, string, pos=0, endpos=None):
        return self._run(string, pos, endpos, 1)

    def search(self, string, pos=0, endpos=None):
        return self._run(string, pos, endpos, 0)

    def fullmatch(self, string, pos=0, endpos=None):
        return self._run(string, pos, endpos, 2)

    def _records(self, string, pos, endpos):
        if endpos is not None:
            string = string[:endpos]
        return string, _re_all(self._regex, string, pos)

    def findall(self, string, pos=0, endpos=None):
        string, records = self._records(string, pos, endpos)
        out = []
        for r in records:
            c = r[0]
            if self.groups == 0:
                out.append(c[0])
            elif self.groups == 1:
                out.append("" if c[1] is None else c[1])
            else:
                out.append(tuple(["" if x is None else x for x in c[1:]]))
        return out

    def finditer(self, string, pos=0, endpos=None):
        string, records = self._records(string, pos, endpos)
        for r in records:
            yield _ReMatch(self, string, r, pos, endpos)

    def subn(self, repl, string, count=0):
        records = _re_all(self._regex, string, 0)
        out = []
        last = 0
        n = 0
        for r in records:
            if count and n >= count:
                break
            start, end = r[4][0]
            out.append(string[last:start])
            m = _ReMatch(self, string, r, 0, None)
            if callable(repl):
                out.append(repl(m))
            else:
                out.append(_re_expand(m, repl))
            last = end
            n += 1
        out.append(string[last:])
        return ("".join(out), n)

    def sub(self, repl, string, count=0):
        return self.subn(repl, string, count)[0]

    def split(self, string, maxsplit=0):
        records = _re_all(self._regex, string, 0)
        out = []
        last = 0
        n = 0
        for r in records:
            if maxsplit and n >= maxsplit:
                break
            start, end = r[4][0]
            out.append(string[last:start])
            out.extend(r[0][1:])
            last = end
            n += 1
        out.append(string[last:])
        return out

    def __repr__(self):
        return "re.compile(" + repr(self.pattern) + ")"


def _re_compile(pattern, flags=0):
    if isinstance(pattern, _RePattern):
        if flags:
            raise ValueError("cannot process flags argument with a compiled pattern")
        return pattern
    if not isinstance(pattern, str):
        raise TypeError("first argument must be string or compiled pattern")
    key = (pattern, int(flags))
    p = _re_cache.get(key)
    if p is not None:
        return p
    entry = _re_table.get(key)
    if entry is None:
        raise _ReError("the pattern " + repr(pattern) + " with flags " + str(flags) + " is not a literal known at build time", pattern)
    if isinstance(entry, str):
        raise _ReError(entry, pattern)
    p = _RePattern(pattern, int(flags), _re_build(entry[0], entry[1]), entry[1], entry[2])
    _re_cache[key] = p
    return p


def _re_match(pattern, string, flags=0):
    return _re_compile(pattern, flags).match(string)


def _re_search(pattern, string, flags=0):
    return _re_compile(pattern, flags).search(string)


def _re_fullmatch(pattern, string, flags=0):
    return _re_compile(pattern, flags).fullmatch(string)


def _re_findall(pattern, string, flags=0):
    return _re_compile(pattern, flags).findall(string)


def _re_finditer(pattern, string, flags=0):
    return _re_compile(pattern, flags).finditer(string)


def _re_sub(pattern, repl, string, count=0, flags=0):
    return _re_compile(pattern, flags).sub(repl, string, count)


def _re_subn(pattern, repl, string, count=0, flags=0):
    return _re_compile(pattern, flags).subn(repl, string, count)


def _re_split(pattern, string, maxsplit=0, flags=0):
    return _re_compile(pattern, flags).split(string, maxsplit)


def _re_escape(pattern):
    special = "()[]{}?*+-|^$\\.&~# \t\n\r\v\f"
    return "".join(["\\" + c if c in special else c for c in pattern])


def _re_purge():
    _re_cache.clear()


__module_re.error = _ReError
__module_re.Pattern = _RePattern
__module_re.Match = _ReMatch
__module_re.compile = _re_compile
__module_re.match = _re_match
__module_re.search = _re_search
__module_re.fullmatch = _re_fullmatch
__module_re.findall = _re_findall
__module_re.finditer = _re_finditer
__module_re.sub = _re_sub
__module_re.subn = _re_subn
__module_re.split = _re_split
__module_re.escape = _re_escape
__module_re.purge = _re_purge
__module_re.A = 256
__module_re.ASCII = 256
__module_re.DEBUG = 128
__module_re.I = 2
__module_re.IGNORECASE = 2
__module_re.L = 4
__module_re.LOCALE = 4
__module_re.M = 8
__module_re.MULTILINE = 8
__module_re.S = 16
__module_re.DOTALL = 16
__module_re.U = 32
__module_re.UNICODE = 32
__module_re.X = 64
__module_re.VERBOSE = 64
__module_re.NOFLAG = 0
