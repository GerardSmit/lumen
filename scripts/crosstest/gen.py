"""Random program generator: one typed AST, rendered per language by render.py.

Values stay integers well inside 2^53 (every expression carries a bound; anything that could grow
past it is reduced with a positive modulo), so Python ints, JS/Luau doubles and C#/GDScript int64
agree. Strings are ASCII; lists are 0-based in the AST. Comparators and filter predicates are pure
(languages call them in different orders), and everything that may throw is only called where a
handler is guaranteed.
"""

import random

M = 1000003
VB = 1 << 21          # bound of every variable, parameter and return value
LIM = 1 << 48         # bound of any intermediate value
DEPTH_B = 2000        # bound of a recursion depth parameter

LANGS = ['js', 'py', 'luau', 'gd', 'cs']

CAPS = {
    'js': {'exc', 'gen', 'mutcap'},
    'py': {'exc', 'gen', 'mutcap'},
    'luau': {'exc', 'gen', 'mutcap'},
    'gd': set(),
    'cs': {'exc', 'mutcap'},
}

# Recursion depths per language, kept under each reference's stack limit (Godot ~1024 frames,
# CPython 1000 frames and a small C stack on Windows, Luau 200 nested C calls).
DEPTHS = {
    'js': [8, 50, 95, 96, 97, 100, 120, 128, 200, 300, 500],
    'py': [8, 50, 95, 96, 97, 100, 120, 128, 200, 300, 400],
    'luau': [8, 50, 95, 96, 97, 100, 120, 128, 200, 500, 1000],
    'gd': [8, 50, 95, 96, 97, 100, 120, 128, 200, 300, 400],
    'cs': [8, 50, 95, 96, 97, 100, 120, 128, 200, 500, 1000],
}
CB_DEPTHS = {
    'js': [8, 50, 95, 96, 97, 100, 120, 200],
    'py': [8, 50, 95, 96, 97, 100, 120],
    'luau': [8, 50, 95, 96, 97, 100, 120, 140],
    'gd': [8, 50, 95, 96, 97, 100, 120, 200],
    'cs': [8, 50, 95, 96, 97, 100, 120, 200],
}
LOOP_NS = [1, 2, 3, 5, 7, 10, 16, 20, 30, 50, 64, 100, 128, 200, 300]


class X:
    """Expression: kind, type, operands, bound (|value| for ints, max length or None for str), cost."""
    __slots__ = ('k', 'ty', 'a', 'b', 'c')

    def __init__(self, k, ty, a=(), b=0, c=1):
        self.k, self.ty, self.a, self.b, self.c = k, ty, list(a), b, c


class S:
    __slots__ = ('k', 'a')

    def __init__(self, k, *a):
        self.k, self.a = k, list(a)


class Fn:
    def __init__(self, name, kind, params, ret):
        self.name, self.kind, self.params, self.ret = name, kind, params, ret
        self.body = []
        self.pure = False
        self.throws = False
        self.cost = 1           # per call (per level for recursive kinds)
        self.leaf_cost = 0
        self.extra = {}


class Program:
    def __init__(self, lang):
        self.lang = lang
        self.globals = []       # (name, init)
        self.fns = []
        self.main = []
        self.strict = False
        self.local_fns = True   # Luau: forward-declared local functions vs globals
        self.local_globals = True
        self.js_var = False
        self.klass = None       # {'m': method expr over fields x, y and param a}
        self.cksum = False      # fold values into a running checksum printed at a few points


def lit(v):
    return X('lit', 'int', [v], abs(v), 0)


def var(n, ty='int', b=VB):
    return X('var', ty, [n], b, 0)


def md(x):
    return X('md', 'int', [x], M - 1, x.c + 1)


def fit(x, lim=VB):
    return x if x.b <= lim else md(x)


def binop(op, a, b):
    if op == '*':
        a, b = fit(a, 1 << 24), fit(b, 1 << 24)
        bd = a.b * b.b
    else:
        a, b = fit(a, LIM >> 1), fit(b, LIM >> 1)
        bd = a.b + b.b
    return X('bin', 'int', [op, a, b], bd, a.c + b.c + 1)


def cmp(op, a, b):
    a, b = fit(a, LIM >> 1), fit(b, LIM >> 1)
    return X('cmp', 'bool', [op, a, b], 0, a.c + b.c + 1)


def call(f, args, extra_cost=0):
    c = sum(x.c for x in args) + f.cost + 1 + extra_cost
    return X('call', f.ret, [f.name, args], VB, c)


class Ctx:
    def __init__(self, fn, budget, pure=False, can_throw=False, level='plain'):
        self.fn = fn
        self.budget = budget
        self.cost = 0
        self.pure = pure
        self.can_throw = can_throw
        self.level = level      # plain | wrap | main
        self.scopes = [{}]
        self.loop = 0
        self.in_try = False
        self.gen = False
        self.allow_ret = fn is not None
        self.quiet = False
        self.pushes = []
        self.sizes = {}
        self.depth = 0
        self.method = False

    @property
    def top(self):
        return len(self.scopes) == 1

    def declare(self, name, ty, mut=False, b=VB):
        self.scopes[-1][name] = {'ty': ty, 'mut': mut, 'top': self.top, 'b': b}

    def vars(self, ty, mut=None, top=None):
        out = []
        for sc in self.scopes:
            for n, v in sc.items():
                if v['ty'] == ty and (mut is None or v['mut'] == mut) and (top is None or v['top'] == top):
                    out.append((n, v))
        return out


def wchoice(r, opts):
    total = sum(w for _, w in opts)
    x = r.random() * total
    for k, w in opts:
        x -= w
        if x < 0:
            return k
    return opts[-1][0]


class Gen:
    def __init__(self, seed, lang, disable=()):
        self.disable = set(disable)
        self.r = random.Random(seed)
        self.lang = lang
        self.caps = CAPS[lang]
        self.n = 0
        self.p = Program(lang)
        self.fns = self.p.fns

    def name(self, pre):
        self.n += 1
        return f'{pre}{self.n}'

    # ---- expressions -------------------------------------------------------------------------

    def lit_val(self):
        r = self.r
        k = r.random()
        if k < 0.6:
            return r.randint(-9, 20)
        if k < 0.9:
            return r.randint(-1000, 1000)
        return r.choice([M - 1, 1 << 20, 65535, 99991, -(1 << 20)])

    def int_vars(self, c):
        vs = [(n, v['b']) for n, v in c.vars('int')]
        # Godot reads a member variable operand only when the operator runs, after calls to its
        # right (g * f() sees f's write to g); Lumen reads it first. Globals are only copied into
        # locals in GDScript programs so the two never meet in one expression.
        if self.lang != 'gd' and (c.fn is None or c.fn.kind not in ('cmp',)):
            vs += [(g, VB) for g, _ in self.p.globals]
        return vs

    def callables(self, c, ty, one_param=False):
        out = []
        for f in self.fns:
            if f.ret != ty or f is c.fn:
                continue
            if f.kind == 'plain':
                pass
            elif f.kind in ('rec', 'recb', 'mut', 'cbr'):
                if c.level not in ('wrap', 'main'):
                    continue
            elif f.kind == 'wrap':
                if c.level != 'main':
                    continue
            else:
                continue
            if c.pure and not f.pure:
                continue
            if f.throws and not c.can_throw:
                continue
            if one_param and (len(f.params) != 1 or f.params[0][1] != 'int'):
                continue
            out.append(f)
        return out

    def remaining(self, c):
        return c.budget - c.cost

    def gen_call(self, c, ty, d):
        fs = self.callables(c, ty)
        r = self.r
        while fs:
            f = r.choice(fs)
            fs.remove(f)
            args = []
            extra = 0
            ok = True
            for pn, pt in f.params:
                if pt == 'depth':
                    table = CB_DEPTHS[self.lang] if f.kind == 'cbr' else DEPTHS[self.lang]
                    room = self.remaining(c) // max(1, f.cost)
                    cand = [x for x in table if x <= room]
                    if not cand:
                        ok = False
                        break
                    dep = r.choice(cand[-4:]) if r.random() < 0.6 else r.choice(cand)
                    args.append(lit(dep))
                    extra += dep * f.cost + f.leaf_cost
                else:
                    args.append(fit(self.gen_int(c, d + 1)))
            if not ok:
                continue
            x = call(f, args, extra)
            if x.c > self.remaining(c) and x.c > 40:
                continue
            return x
        return None

    def gen_int(self, c, d=0):
        r = self.r
        opts = [('lit', 3), ('var', 6)]
        if d < 3:
            opts += [('bin', 6), ('div', 0 if c.method else 2), ('md', 1), ('tern', 1), ('b2i', 1)]
            if self.callables(c, 'int'):
                opts.append(('call', 4))
            if self.callables(c, 'int', one_param=True):
                opts.append(('ncall', 1))
            if c.vars('fn'):
                opts.append(('callv', 2))
            if c.vars('nlist'):
                opts += [('at', 2), ('len', 0.5), ('lsum', 0.5)]
            if c.vars('list'):
                opts += [('len', 1), ('lsum', 0.5)]
            if c.vars('str'):
                opts.append(('slen', 1))
            if c.vars('obj'):
                opts += [('field', 2), ('mcall', 1.5)]
            if c.method:
                opts.append(('sfield', 4))
        k = wchoice(r, opts)
        if k == 'lit':
            return lit(self.lit_val())
        if k == 'var':
            vs = self.int_vars(c)
            if not vs:
                return lit(self.lit_val())
            n, b = r.choice(vs)
            return X('gvar' if n.startswith('g') else 'var', 'int', [n], b, 0)
        if k == 'bin':
            return binop(r.choice(['+', '+', '-', '-', '*']), self.gen_int(c, d + 1), self.gen_int(c, d + 1))
        if k == 'div':
            a = fit(self.gen_int(c, d + 1), LIM >> 1)
            if r.random() < 0.7:
                dv = lit(r.choice([-7, -3, -2, -1, 1, 2, 3, 5, 7, 10, 13]))
            else:
                inner = fit(self.gen_int(c, d + 1))
                dv = X('nz', 'int', [inner], max(1, inner.b), inner.c + 1)
            op = r.choice(['fdiv', 'fmod', 'tdiv', 'tmod'])
            bd = a.b if op in ('fdiv', 'tdiv') else min(a.b, dv.b)
            return X('div', 'int', [op, a, dv], bd, a.c + dv.c + 2)
        if k == 'md':
            return md(self.gen_int(c, d + 1))
        if k == 'tern':
            cond = self.gen_bool(c, d + 1)
            a, b = self.gen_int(c, d + 1), self.gen_int(c, d + 1)
            return X('tern', 'int', [cond, a, b], max(a.b, b.b), cond.c + max(a.c, b.c))
        if k == 'b2i':
            cond = self.gen_bool(c, d + 1)
            return X('b2i', 'int', [cond], 1, cond.c)
        if k == 'call':
            x = self.gen_call(c, 'int', d)
            return x if x else lit(self.lit_val())
        if k == 'ncall':
            f = r.choice(self.callables(c, 'int', one_param=True))
            a = fit(self.gen_int(c, d + 1))
            return X('ncall', 'int', [f.name, a], VB, a.c + f.cost + 3)
        if k == 'callv':
            n, v = r.choice(c.vars('fn'))
            a = fit(self.gen_int(c, d + 1))
            return X('callv', 'int', [var(n, 'fn'), [a]], VB, a.c + 8)
        if k == 'at':
            n, v = r.choice(c.vars('nlist'))
            i = fit(self.gen_int(c, d + 1))
            return X('at', 'int', [n, i], VB, i.c + 2)
        if k == 'len':
            n, v = r.choice(c.vars('list') + c.vars('nlist'))
            return X('len', 'int', [n], 100000, 1)
        if k == 'lsum':
            n, v = r.choice(c.vars('list') + c.vars('nlist'))
            return X('lsum', 'int', [n], M - 1, 2 * c.sizes.get(n, 50) + 2)
        if k == 'field':
            n, _ = r.choice(c.vars('obj'))
            return X('field', 'int', [n, r.choice(['x', 'y'])], VB, 1)
        if k == 'mcall':
            n, _ = r.choice(c.vars('obj'))
            a = fit(self.gen_int(c, d + 1))
            return X('mcall', 'int', [n, [a]], VB, a.c + 6)
        if k == 'sfield':
            return X('sfield', 'int', [r.choice(['x', 'y'])], VB, 1)
        if k == 'slen':
            n, v = r.choice(c.vars('str'))
            return X('slen', 'int', [var(n, 'str', v['b'])], 1 << 20, 1)
        raise AssertionError(k)

    def gen_bool(self, c, d=0):
        r = self.r
        opts = [('cmp', 6)]
        if d < 3:
            opts += [('and', 1.5), ('or', 1.5), ('not', 0.7)]
            if self.callables(c, 'bool'):
                opts.append(('call', 3))
        if c.vars('bool'):
            opts.append(('var', 2))
        opts.append(('blit', 0.2))
        k = wchoice(r, opts)
        if k == 'cmp':
            return cmp(r.choice(['<', '<=', '>', '>=', '==', '!=']), self.gen_int(c, d + 1), self.gen_int(c, d + 1))
        if k in ('and', 'or'):
            a, b = self.gen_bool(c, d + 1), self.gen_bool(c, d + 1)
            return X(k, 'bool', [a, b], 0, a.c + b.c)
        if k == 'not':
            a = self.gen_bool(c, d + 1)
            return X('not', 'bool', [a], 0, a.c)
        if k == 'call':
            x = self.gen_call(c, 'bool', d)
            return x if x else cmp('<', self.gen_int(c, d + 1), lit(self.lit_val()))
        if k == 'var':
            n, _ = r.choice(c.vars('bool'))
            return var(n, 'bool')
        return X('blit', 'bool', [r.random() < 0.5], 0, 0)

    def gen_str(self, c, d=0, allow_mut=False):
        r = self.r
        opts = [('slit', 3)]
        strs = c.vars('str') if allow_mut else c.vars('str', mut=False)
        if strs:
            opts.append(('var', 3))
        if d < 2:
            opts.append(('cat', 4))
        k = wchoice(r, opts)
        if k == 'slit':
            s = ''.join(r.choice('abcdefgxyz') for _ in range(r.randint(0, 5)))
            return X('slit', 'str', [s], len(s), 0)
        if k == 'var':
            n, v = r.choice(strs)
            return var(n, 'str', v['b'])
        a = self.gen_str(c, d + 1)
        if r.random() < 0.5:
            b = self.gen_str(c, d + 1)
        else:
            i = fit(self.gen_int(c, d + 1))
            b = X('str', 'str', [i], 8, i.c + 2)
        bd = None if a.b is None or b.b is None else a.b + b.b
        return X('cat', 'str', [a, b], bd, a.c + b.c + 2)

    def gen_ret_expr(self, c, ty):
        r = self.r
        if ty == 'int':
            k = wchoice(r, [('plain', 3), ('call', 2), ('tern', 1)])
            if k == 'call':
                x = self.gen_call(c, 'int', 1)
                if x:
                    return x
            if k == 'tern':
                a = self.gen_call(c, 'int', 1)
                if a:
                    b = self.gen_call(c, 'int', 1) or fit(self.gen_int(c, 1))
                    cond = self.gen_bool(c, 1)
                    return X('tern', 'int', [cond, a, b], VB, cond.c + max(a.c, b.c))
            return fit(self.gen_int(c))
        k = wchoice(r, [('plain', 2), ('and', 2), ('or', 1), ('cc', 1)])
        if k != 'plain':
            x = self.gen_call(c, 'bool', 1)
            if x:
                if k == 'cc':
                    y = self.gen_call(c, 'bool', 1) or self.gen_bool(c, 1)
                    return X('and', 'bool', [y, x], 0, x.c + y.c)
                a = self.gen_bool(c, 1)
                return X(k, 'bool', [a, x], 0, a.c + x.c)
        return self.gen_bool(c)

    # ---- statements --------------------------------------------------------------------------

    def block(self, c, n):
        c.scopes.append({})
        c.depth += 1
        out = []
        for _ in range(n):
            out += self.stmt(c)
        c.depth -= 1
        c.scopes.pop()
        return out

    def loop_body(self, c, n, loopvar):
        saved = (c.budget, c.cost, c.pushes)
        c.budget = max(1, c.budget - c.cost)
        c.cost = 0
        c.loop += 1
        c.pushes = [] if c.loop == 1 else c.pushes
        c.scopes.append({})
        c.depth += 1
        if loopvar:
            c.declare(loopvar, 'int', False, 300)
        body = []
        for _ in range(n):
            body += self.stmt(c)
        c.depth -= 1
        c.scopes.pop()
        c.loop -= 1
        bc = max(1, c.cost)
        pushes = c.pushes
        c.budget, c.cost, c.pushes = saved
        return body, bc, pushes

    def pick_n(self, c, bc, cap=None):
        room = max(1, (c.budget - c.cost) // bc)
        if cap:
            room = min(room, cap)
        cand = [x for x in LOOP_NS if x <= room]
        if not cand:
            return 1
        return self.r.choice(cand[-5:]) if self.r.random() < 0.6 else self.r.choice(cand)

    def stmt(self, c):
        r = self.r
        d = c.depth
        lists = c.vars('list') + c.vars('nlist')
        opts = [('let', 4), ('letb', 0.7), ('lets', 0.7), ('letlist', 1.2)]
        if c.vars('int', mut=True):
            opts.append(('set', 4))
        if c.vars('str', mut=True) and c.loop == 0:
            opts.append(('sets', 0.6))
        if not c.pure and self.p.globals:
            opts.append(('gset', 2))
        if self.lang == 'gd' and self.p.globals:
            opts.append(('gread', 2))
        if d < 3:
            opts += [('if', 3), ('for', 3), ('while', 1)]
            if 'exc' in self.caps:
                opts.append(('try', 1.5))
        if c.loop and d < 4:
            opts.append(('brk', 1.2))
        if c.allow_ret and not c.gen and c.fn is not None and c.fn.kind not in ('gen',):
            opts.append(('ret', 0.8))
        if not c.pure and not c.quiet:
            opts.append(('out', 2))
        if not c.pure and self.callables(c, 'int'):
            opts.append(('expr', 1))
        if lists and c.loop <= 1:
            opts.append(('push', 2))
        if c.vars('nlist'):
            opts.append(('setat', 1))
        if (c.in_try or (c.fn is not None and c.fn.throws)):
            opts.append(('throw', 1))
        if 'gen' in self.caps and any(f.kind == 'gen' and (c.can_throw or not f.throws) for f in self.fns) and not c.pure:
            opts.append(('forgen', 1.5))
        if c.gen:
            opts.append(('yield', 3))
        if lists and any(f.kind == 'cmp' and (c.can_throw or not f.throws) for f in self.fns):
            opts.append(('sort', 1.5))
        if lists and (self.callables(c, 'int', one_param=True) or c.vars('fn')):
            opts.append(('map', 1.5))
        if lists and [f for f in self.callables(c, 'bool', one_param=True) if f.pure]:
            opts.append(('filter', 1))
        if any(f.kind in ('mk', 'ctr') for f in self.fns):
            opts.append(('letmk', 1.5))
            if c.loop == 0:
                opts.append(('cloop', 0.6))
        if 'mutcap' in self.caps and c.top and (c.fn is None or c.fn.kind != 'gen') and not c.pure:
            opts.append(('letfn', 1))
        if self.p.klass is not None:
            opts.append(('letobj', 1.2))
            if c.vars('obj'):
                opts.append(('setf', 2))
        k = wchoice(r, opts)
        before, room = c.cost, c.budget - c.cost
        scope = dict(c.scopes[-1])
        sizes = dict(c.sizes)
        out = getattr(self, 'st_' + k)(c)
        added = c.cost - before
        if added > 40 and added > room:
            c.cost = before
            c.scopes[-1] = scope
            c.sizes = sizes
            return []
        if self.p.cksum and not c.pure:
            out = self.fold(out)
        return out

    def fold(self, stmts):
        """Checksum mode: int outputs and some assignments fold into a running checksum instead."""
        res = []
        for s in stmts:
            if s.k == 'out' and s.a[0].ty == 'int':
                res.append(S('chk', s.a[0]))
                continue
            res.append(s)
            if s.k == 'let' and s.a[1] == 'int' and self.r.random() < 0.5:
                res.append(S('chk', var(s.a[0])))
            elif s.k == 'set' and s.a[1].ty == 'int' and self.r.random() < 0.5:
                res.append(S('chk', X('gvar', 'int', [s.a[0]], VB, 0) if s.a[2] else var(s.a[0])))
        return res

    def st_let(self, c):
        x = fit(self.gen_int(c))
        n = self.name('v')
        c.cost += x.c + 1
        c.declare(n, 'int', True)
        return [S('let', n, 'int', x)]

    def st_letb(self, c):
        x = self.gen_bool(c)
        n = self.name('b')
        c.cost += x.c + 1
        c.declare(n, 'bool')
        return [S('let', n, 'bool', x)]

    def st_lets(self, c):
        x = self.gen_str(c)
        n = self.name('s')
        mut = self.r.random() < 0.4
        c.cost += x.c + 1
        c.declare(n, 'str', mut, None if mut else x.b)
        return [S('let', n, 'str', x)]

    def st_letlist(self, c):
        items = [fit(self.gen_int(c, 1)) for _ in range(self.r.randint(1, 4))]
        n = self.name('a')
        c.cost += sum(x.c for x in items) + 2
        c.declare(n, 'nlist')
        c.sizes[n] = len(items)
        return [S('letlist', n, 'nlist', items)]

    def st_set(self, c):
        n, _ = self.r.choice(c.vars('int', mut=True))
        x = fit(self.gen_int(c))
        if self.r.random() < 0.4:
            x = fit(binop('+', var(n), x))
        c.cost += x.c + 1
        return [S('set', n, x, False)]

    def st_sets(self, c):
        n, _ = self.r.choice(c.vars('str', mut=True))
        x = self.gen_str(c)
        if self.r.random() < 0.6:
            x = X('cat', 'str', [var(n, 'str', None), x], None, x.c + 2)
        c.cost += x.c + 2
        return [S('set', n, x, False)]

    def st_gset(self, c):
        g, _ = self.r.choice(self.p.globals)
        x = fit(self.gen_int(c))
        if self.r.random() < 0.5 and self.lang != 'gd':
            x = fit(binop(self.r.choice(['+', '-', '*']), X('gvar', 'int', [g], VB, 0), x))
        c.cost += x.c + 1
        return [S('set', g, x, True)]

    def st_gread(self, c):
        g, _ = self.r.choice(self.p.globals)
        n = self.name('v')
        c.cost += 1
        c.declare(n, 'int', True)
        return [S('let', n, 'int', X('gvar', 'int', [g], VB, 0))]

    def st_if(self, c):
        cond = self.gen_bool(c)
        c0 = c.cost
        then = self.block(c, self.r.randint(1, 3))
        ct = c.cost - c0
        els = None
        if self.r.random() < 0.5:
            c.cost = c0
            els = self.block(c, self.r.randint(1, 3))
            c.cost = c0 + max(ct, c.cost - c0)
        c.cost += cond.c
        return [S('if', cond, then, els)]

    def st_for(self, c, kind='for'):
        v = self.name('i')
        body, bc, pushes = self.loop_body(c, self.r.randint(1, 4), v)
        n = self.pick_n(c, bc, 64 if pushes else None)
        c.cost += n * bc
        for ln in pushes:
            c.sizes[ln] = c.sizes.get(ln, 1) + n
        return [S(kind, v, n, body)]

    def st_while(self, c):
        return self.st_for(c, 'while')

    def st_brk(self, c):
        return [S('if', self.gen_bool(c), [S(self.r.choice(['break', 'continue']))], None)]

    def st_ret(self, c):
        x = fit(self.gen_int(c)) if c.fn.ret == 'int' else self.gen_bool(c)
        return [S('if', self.gen_bool(c), [S('ret', x)], None)]

    def st_out(self, c):
        r = self.r
        if c.vars('str') and r.random() < 0.3:
            x = self.gen_str(c, allow_mut=True)
            if x.b is None or x.b > 200:
                x = X('slen', 'int', [x], 1 << 20, x.c + 1)
        elif (c.vars('list') or c.vars('nlist')) and r.random() < 0.2:
            n, _ = r.choice(c.vars('list') + c.vars('nlist'))
            x = X('lsum', 'int', [n], M - 1, 2 * c.sizes.get(n, 50))
        else:
            x = fit(self.gen_int(c))
        c.cost += x.c + 2
        return [S('out', x)]

    def st_expr(self, c):
        x = self.gen_call(c, 'int', 0)
        if not x:
            return []
        c.cost += x.c
        return [S('expr', x)]

    def st_push(self, c):
        n, v = self.r.choice(c.vars('list') + c.vars('nlist'))
        x = fit(self.gen_int(c))
        c.cost += x.c + 1
        if c.loop:
            c.pushes.append(n)
        else:
            c.sizes[n] = c.sizes.get(n, 1) + 1
        return [S('push', n, x)]

    def st_setat(self, c):
        n, _ = self.r.choice(c.vars('nlist'))
        i, x = fit(self.gen_int(c, 1)), fit(self.gen_int(c))
        c.cost += i.c + x.c + 2
        return [S('setat', n, i, x)]

    def st_throw(self, c):
        x = fit(self.gen_int(c, 1))
        c.cost += 150
        return [S('if', self.gen_bool(c), [S('throw', x)], None)]

    def st_try(self, c):
        saved = (c.in_try, c.can_throw, c.loop, c.allow_ret)
        c.in_try, c.can_throw, c.loop, c.allow_ret = True, True, 0, False
        body = self.block(c, self.r.randint(1, 3))
        if not any(s.k == 'if' and s.a[1] and s.a[1][0].k == 'throw' for s in body) and self.r.random() < 0.7:
            body += self.st_throw(c)
        c.in_try, c.can_throw, c.loop, c.allow_ret = saved
        code = self.name('k')
        c.scopes.append({})
        c.declare(code, 'int')
        c.depth += 1
        handler = []
        for _ in range(self.r.randint(1, 2)):
            handler += self.stmt(c)
        if not c.pure and not c.quiet and self.r.random() < 0.7:
            handler.append(S('out', var(code)))
        c.depth -= 1
        c.scopes.pop()
        return [S('try', body, code, handler, self.name('e'))]

    def st_forgen(self, c):
        gens = [f for f in self.fns if f.kind == 'gen' and (c.can_throw or not f.throws)]
        g = self.r.choice(gens)
        args = [fit(self.gen_int(c, 1)) for _ in g.params]
        v = self.name('y')
        body, bc, pushes = self.loop_body(c, self.r.randint(1, 3), v)
        n = g.extra['n']
        c.cost += n * bc + g.cost
        for ln in pushes:
            c.sizes[ln] = c.sizes.get(ln, 1) + n
        return [S('forgen', v, g.name, args, body)]

    def st_yield(self, c):
        x = fit(self.gen_int(c))
        c.cost += x.c + 2
        return [S('yield', x)]

    def st_sort(self, c):
        src, v = self.r.choice(c.vars('list') + c.vars('nlist'))
        f = self.r.choice([f for f in self.fns if f.kind == 'cmp' and (c.can_throw or not f.throws)])
        dst = self.name('a')
        size = c.sizes.get(src, 50)
        c.cost += int(size * max(1, size.bit_length()) * 2 * (f.cost + 2))
        c.declare(dst, v['ty'])
        c.sizes[dst] = size
        return [S('sort', dst, src, f.name, self.name('x'), self.name('x'))]

    def st_map(self, c):
        src, v = self.r.choice(c.vars('list') + c.vars('nlist'))
        fs = self.callables(c, 'int', one_param=True)
        fvs = c.vars('fn')
        dst = self.name('a')
        size = c.sizes.get(src, 50)
        if fvs and (not fs or self.r.random() < 0.4):
            fname, _ = self.r.choice(fvs)
            closure, cost = True, 10
        else:
            f = self.r.choice(fs)
            fname, closure, cost = f.name, False, f.cost
        c.cost += size * (cost + 2)
        c.declare(dst, v['ty'])
        c.sizes[dst] = size
        return [S('map', dst, src, fname, closure, self.name('x'))]

    def st_filter(self, c):
        src, v = self.r.choice(c.vars('list') + c.vars('nlist'))
        f = self.r.choice([f for f in self.callables(c, 'bool', one_param=True) if f.pure])
        dst = self.name('a')
        size = c.sizes.get(src, 50)
        c.cost += size * (f.cost + 2)
        c.declare(dst, 'list')
        c.sizes[dst] = size
        return [S('filter', dst, src, f.name, self.name('x'))]

    def st_letmk(self, c):
        f = self.r.choice([f for f in self.fns if f.kind in ('mk', 'ctr')])
        a = fit(self.gen_int(c, 1))
        n = self.name('c')
        c.cost += a.c + 3
        c.declare(n, 'fn')
        return [S('let', n, 'fn', X('call', 'fn', [f.name, [a]], 0, a.c + 3))]

    def st_cloop(self, c):
        mk = self.r.choice([f for f in self.fns if f.kind in ('mk', 'ctr')])
        fs, i, j, acc = self.name('fs'), self.name('i'), self.name('i'), self.name('v')
        n = self.r.choice([2, 3, 5, 8, 16])
        c.scopes.append({i: {'ty': 'int', 'mut': False, 'top': False, 'b': 300}})
        arg = fit(binop('+', var(i, 'int', 300), self.gen_int(c, 2)))
        c.scopes.pop()
        c.scopes.append({j: {'ty': 'int', 'mut': False, 'top': False, 'b': 300}})
        carg = fit(binop(self.r.choice(['+', '*']), var(j, 'int', 300), self.gen_int(c, 2)))
        c.scopes.pop()
        fx = X('callv', 'int', [X('idx', 'fn', [fs, var(j)]), [carg]], VB, 10)
        out = [
            S('letlist', fs, 'fnlist', []),
            S('for', i, n, [S('push', fs, X('call', 'fn', [mk.name, [arg]], 0, 3))]),
            S('let', acc, 'int', lit(0)),
            S('for', j, n, [S('set', acc, fit(binop('+', var(acc), fx)), False)]),
        ]
        c.declare(acc, 'int', True)
        c.cost += n * (arg.c + carg.c + 20)
        if not c.pure and not c.quiet:
            out.append(S('out', var(acc)))
        return out

    def st_letobj(self, c):
        a, b = fit(self.gen_int(c, 1)), fit(self.gen_int(c, 1))
        n = self.name('o')
        c.cost += a.c + b.c + 4
        c.declare(n, 'obj')
        return [S('let', n, 'obj', X('new', 'obj', [[a, b]], 0, a.c + b.c + 4))]

    def st_setf(self, c):
        n, _ = self.r.choice(c.vars('obj'))
        x = fit(self.gen_int(c))
        if self.r.random() < 0.5:
            f = self.r.choice(['x', 'y'])
            x = fit(binop('+', X('field', 'int', [n, f], VB, 1), x))
        else:
            f = self.r.choice(['x', 'y'])
        c.cost += x.c + 2
        return [S('setf', n, f, x)]

    def st_letfn(self, c):
        n, x = self.name('c'), self.name('x')
        saved = (c.pure, c.can_throw)
        c.pure, c.can_throw = True, False
        c.scopes.append({x: {'ty': 'int', 'mut': False, 'top': False, 'b': VB}})
        body = fit(self.gen_int(c, 1))
        c.scopes.pop()
        c.pure, c.can_throw = saved
        c.declare(n, 'fn')
        return [S('letfn', n, x, body)]

    # ---- functions ---------------------------------------------------------------------------

    def params(self, k):
        return [(self.name('p'), 'int') for _ in range(k)]

    def fn_ctx(self, f, budget, level='plain'):
        c = Ctx(f, budget, pure=f.pure, can_throw=f.throws, level=level)
        for pn, pt in f.params:
            c.declare(pn, 'int', False, DEPTH_B if pt == 'depth' else VB)
        return c

    def guard_throw(self, c, f):
        """A throw guarded by a condition on the first parameter (so it triggers for some calls)."""
        p = var(f.params[0][0], 'int', DEPTH_B if f.params[0][1] == 'depth' else VB)
        cond = cmp('==', X('div', 'int', ['fmod', p, lit(self.r.choice([3, 5, 7, 11]))], 13, 2), lit(self.r.randint(0, 2)))
        return S('if', cond, [S('throw', fit(self.gen_int(c, 1)))], None)

    def mk_plain(self, ret, nparams, pure, throws):
        f = Fn(self.name('f'), 'plain', self.params(nparams), ret)
        f.pure, f.throws = pure, throws
        c = self.fn_ctx(f, 1200)
        guard = self.guard_throw(c, f) if throws else None
        body = self.block_top(c, self.r.randint(1, 4))
        if guard:
            body.insert(self.r.randint(0, len(body)), guard)
        body.append(S('ret', self.gen_ret_expr(c, ret)))
        f.body = body
        f.cost = c.cost + 3 + (150 if throws else 0)
        return f

    def block_top(self, c, n):
        out = []
        for _ in range(n):
            out += self.stmt(c)
        return out

    def mk_cmp(self):
        f = Fn(self.name('f'), 'cmp', self.params(2), 'bool')
        f.pure = True
        throws = 'exc' in self.caps and self.r.random() < 0.25
        f.throws = throws
        a, b = f.params[0][0], f.params[1][0]
        keys = [g for g in self.fns if g.kind == 'plain' and g.pure and not g.throws and len(g.params) == 1 and g.ret == 'int' and g.cost < 300]
        body = []
        ka, kb = self.name('v'), self.name('v')
        if throws:
            t = self.r.randint(-5, 30)
            body.append(S('if', X('or', 'bool', [cmp('==', var(a), lit(t)), cmp('==', var(b), lit(t))], 0, 2),
                          [S('throw', lit(self.r.randint(1, 99)))], None))
        if keys and self.r.random() < 0.8:
            g = self.r.choice(keys)
            body.append(S('let', ka, 'int', call(g, [var(a)])))
            body.append(S('let', kb, 'int', call(g, [var(b)])))
            f.cost = 2 * g.cost + 6
        else:
            m = self.r.choice([3, 7, 10, 1000])
            body.append(S('let', ka, 'int', X('div', 'int', ['fmod', var(a), lit(m)], m, 2)))
            body.append(S('let', kb, 'int', X('div', 'int', ['fmod', var(b), lit(m)], m, 2)))
            f.cost = 8
        lt = cmp('<', var(ka), var(kb))
        tie = X('and', 'bool', [cmp('==', var(ka), var(kb)), cmp('<', var(a), var(b))], 0, 2)
        if self.r.random() < 0.5:
            body.append(S('ret', X('or', 'bool', [lt, tie], 0, 4)))
        else:
            body.append(S('if', cmp('!=', var(ka), var(kb)), [S('ret', lt)], None))
            body.append(S('ret', cmp('<', var(a), var(b))))
        f.body = body
        return f

    def mk_factory(self, kind):
        f = Fn(self.name('f'), kind, self.params(1), 'fn')
        f.pure = True
        p = f.params[0][0]
        x = self.name('x')
        c = self.fn_ctx(f, 200)
        c.scopes.append({x: {'ty': 'int', 'mut': False, 'top': False, 'b': VB}})
        if kind == 'mk':
            f.extra = {'x': x, 'expr': fit(self.gen_int(c, 1))}
        else:
            cnt = self.name('v')
            step = fit(binop('+', binop('*', var(cnt), lit(self.r.choice([1, 2, 3, 31]))), var(x)))
            f.extra = {'x': x, 'cnt': cnt, 'step': step}
        f.cost = 5
        return f

    def mk_gen(self):
        f = Fn(self.name('f'), 'gen', self.params(1), 'int')
        f.throws = 'exc' in self.caps and self.r.random() < 0.25
        c = self.fn_ctx(f, 3000)
        c.allow_ret = False
        i = self.name('i')
        n = self.r.choice([1, 3, 5, 10, 20])
        c.gen = True
        body, bc, _ = self.loop_body(c, self.r.randint(0, 3), i)
        y = S('yield', fit(binop('+', var(i, 'int', 300), self.gen_int(c, 1))))
        if 'exc' in self.caps and self.r.random() < 0.35:
            code = self.name('k')
            body.append(S('try', [y], code, [S('yield', var(code))], self.name('e')))
        else:
            body.append(y)
        if f.throws:
            c.scopes.append({i: {'ty': 'int', 'mut': False, 'top': False, 'b': 300}})
            body.insert(0, S('if', cmp('==', var(i, 'int', 300), lit(self.r.randint(0, n))), [S('throw', fit(self.gen_int(c, 1)))], None))
            c.scopes.pop()
        f.body = [S('for', i, n, body)]
        f.extra['n'] = n
        f.cost = n * (bc + 5) + 5
        return f

    def mk_rec(self):
        f = Fn(self.name('f'), 'rec', [(self.name('p'), 'depth'), (self.name('p'), 'int')], 'int')
        f.throws = 'exc' in self.caps and self.r.random() < 0.25
        n, a = f.params[0][0], f.params[1][0]
        c = self.fn_ctx(f, 1500)
        c.quiet = True
        leaf = self.block_top(c, self.r.randint(0, 2))
        leaf.append(S('ret', self.leaf_int(c)))
        f.leaf_cost = c.cost + 5
        c = self.fn_ctx(f, 300)
        c.quiet = True
        body = [S('if', cmp('<=', var(n, 'int', DEPTH_B), lit(0)), leaf, None)]
        if f.throws:
            body.append(S('if', cmp('==', var(n, 'int', DEPTH_B), lit(self.r.choice([1, 7, 50, 90, 96, 97]))), [S('throw', fit(var(a)))], None))
        body += self.block_top(c, self.r.randint(0, 2))
        dec = binop('-', var(n, 'int', DEPTH_B), lit(1))
        k = self.r.choice(['nontail', 'nontail', 'tail', 'tern'])
        rec = X('call', 'int', [f.name, [dec, fit(self.gen_int(c, 1))]], VB, 5)
        if k == 'nontail':
            r = self.name('v')
            body.append(S('let', r, 'int', rec))
            c.declare(r, 'int', True)
            body += self.block_top(c, self.r.randint(0, 2))
            body.append(S('ret', fit(binop(self.r.choice(['+', '-', '*']), var(r), self.gen_int(c, 1)))))
        elif k == 'tail':
            body.append(S('ret', rec))
        else:
            body.append(S('ret', X('tern', 'int', [self.gen_bool(c, 1), rec, fit(self.gen_int(c, 1))], VB, 5)))
        f.body = body
        f.cost = c.cost + 6
        return f

    def leaf_int(self, c):
        bools = self.callables(c, 'bool')
        if bools and self.r.random() < 0.6:
            g = self.r.choice(bools)
            x = call(g, [fit(self.gen_int(c, 2)) for _ in g.params])
            return fit(binop('+', X('b2i', 'int', [x], 1, x.c), self.gen_int(c, 1)))
        return fit(self.gen_int(c))

    def mk_recb(self):
        f = Fn(self.name('f'), 'recb', [(self.name('p'), 'depth'), (self.name('p'), 'int')], 'bool')
        n = f.params[0][0]
        c = self.fn_ctx(f, 1200)
        leaf = self.gen_ret_expr(c, 'bool')
        f.leaf_cost = c.cost + leaf.c + 5
        c = self.fn_ctx(f, 300)
        dec = binop('-', var(n, 'int', DEPTH_B), lit(1))
        rec = X('call', 'bool', [f.name, [dec, fit(self.gen_int(c, 1))]], 0, 5)
        k = self.r.choice(['and', 'or', 'andr', 'let'])
        body = [S('if', cmp('<=', var(n, 'int', DEPTH_B), lit(0)), [S('ret', leaf)], None)]
        if k == 'let':
            r = self.name('b')
            body.append(S('let', r, 'bool', rec))
            c.declare(r, 'bool')
            body.append(S('ret', X(self.r.choice(['and', 'or']), 'bool', [var(r, 'bool'), self.gen_bool(c, 1)], 0, 3)))
        elif k == 'andr':
            body.append(S('ret', X('and', 'bool', [rec, self.gen_bool(c, 1)], 0, 3)))
        else:
            cond = self.gen_bool(c, 1)
            if k == 'and':
                cond = X('or', 'bool', [cond, cmp('>', var(n, 'int', DEPTH_B), lit(0))], 0, 1)
            body.append(S('ret', X(k, 'bool', [cond, rec], 0, 3)))
        f.body = body
        f.cost = c.cost + 8
        return f

    def mk_mutual(self):
        ev = Fn(self.name('f'), 'mut', [(self.name('p'), 'depth'), (self.name('p'), 'int')], 'bool')
        od = Fn(self.name('f'), 'mut', [(self.name('p'), 'depth'), (self.name('p'), 'int')], 'bool')
        for f, g, op in ((ev, od, 'or'), (od, ev, 'and')):
            n, a = f.params[0][0], f.params[1][0]
            c = self.fn_ctx(f, 300)
            leaf = self.gen_bool(c, 1) if self.r.random() < 0.5 else cmp('==', var(n, 'int', DEPTH_B), lit(0))
            dec = binop('-', var(n, 'int', DEPTH_B), lit(1))
            arg = fit(binop('+', var(a), lit(self.r.randint(-3, 3)))) if self.r.random() < 0.7 else fit(self.gen_int(c, 1))
            rec = X('call', 'bool', [g.name, [dec, arg]], 0, 5)
            side = self.gen_bool(c, 2)
            if op == 'and':
                side = X('or', 'bool', [side, cmp('>=', var(n, 'int', DEPTH_B), lit(0))], 0, 1)
                tail = X('and', 'bool', [side, rec], 0, 2)
            else:
                side = X('and', 'bool', [side, cmp('<', var(n, 'int', DEPTH_B), lit(0))], 0, 1)
                tail = X('or', 'bool', [side, rec], 0, 2)
            f.body = [S('if', cmp('<=', var(n, 'int', DEPTH_B), lit(0)), [S('ret', leaf)], None), S('ret', tail)]
            f.cost = c.cost + 8
            f.leaf_cost = 10
        return [ev, od]

    def mk_cbr(self):
        f = Fn(self.name('f'), 'cbr', [(self.name('p'), 'depth')], 'int')
        f.throws = 'exc' in self.caps and self.r.random() < 0.2
        n = f.params[0][0]
        c = self.fn_ctx(f, 800)
        c.quiet = True
        leaf = self.block_top(c, self.r.randint(0, 1))
        leaf.append(S('ret', self.leaf_int(c)))
        f.leaf_cost = c.cost + 5
        c = self.fn_ctx(f, 300)
        c.quiet = True
        body = [S('if', cmp('<=', var(n, 'int', DEPTH_B), lit(0)), leaf, None)]
        if f.throws:
            body.append(S('if', cmp('==', var(n, 'int', DEPTH_B), lit(self.r.choice([1, 7, 50, 96]))), [S('throw', lit(self.r.randint(1, 99)))], None))
        body += self.block_top(c, self.r.randint(0, 1))
        r = self.name('v')
        body.append(S('let', r, 'int', X('ncall', 'int', [f.name, binop('-', var(n, 'int', DEPTH_B), lit(1))], VB, 5)))
        c.declare(r, 'int', True)
        body += self.block_top(c, self.r.randint(0, 1))
        body.append(S('ret', fit(binop('+', var(r), self.gen_int(c, 1)))))
        f.body = body
        f.cost = c.cost + 10
        return f

    def mk_wrap(self):
        f = Fn(self.name('f'), 'wrap', self.params(1), 'int')
        c = self.fn_ctx(f, 20000, level='wrap')
        body = self.block_top(c, self.r.randint(2, 5))
        body.append(S('ret', self.gen_ret_expr(c, 'int')))
        f.body = body
        f.cost = c.cost + 3
        return f

    # ---- program -----------------------------------------------------------------------------

    def probe(self, c, f):
        """Main-level statements that exercise `f` once and in a hot loop."""
        r = self.r
        out = []
        if f.kind in ('cmp',):
            a, dst = self.name('a'), self.name('a')
            items = [lit(r.randint(-20, 40)) for _ in range(r.randint(2, 12))]
            st = [S('letlist', a, 'nlist', items),
                  S('sort', dst, a, f.name, self.name('x'), self.name('x')),
                  S('out', X('lsum', 'int', [dst], M - 1, 30))]
            c.cost += len(items) * 8 * f.cost
            return self.wrap_try(c, st) if f.throws else st
        if f.kind == 'gen':
            acc, v = self.name('v'), self.name('y')
            st = [S('let', acc, 'int', lit(0)),
                  S('forgen', v, f.name, [fit(self.gen_int(c, 1))], [S('set', acc, fit(binop('+', binop('*', var(acc), lit(3)), var(v))), False)]),
                  S('out', var(acc))]
            c.cost += f.cost
            return self.wrap_try(c, st) if f.throws else st
        if f.kind in ('mk', 'ctr'):
            cv = self.name('c')
            st = [S('let', cv, 'fn', X('call', 'fn', [f.name, [lit(r.randint(-5, 50))]], 0, 3)),
                  S('out', X('callv', 'int', [var(cv, 'fn'), [lit(r.randint(0, 9))]], VB, 5)),
                  S('out', X('callv', 'int', [var(cv, 'fn'), [lit(r.randint(0, 9))]], VB, 5))]
            return st
        args = []
        dep = None
        for pn, pt in f.params:
            if pt == 'depth':
                table = CB_DEPTHS[self.lang] if f.kind == 'cbr' else DEPTHS[self.lang]
                fits = [x for x in table if x * f.cost <= c.budget // 4] or table[:1]
                dep = r.choice(fits)
                args.append(lit(dep))
            else:
                args.append(lit(r.randint(-30, 100)))
        x = call(f, args, (dep or 0) * f.cost + f.leaf_cost)
        if f.ret == 'bool':
            x = X('b2i', 'int', [x], 1, x.c)
        st = [S('out', x)]
        c.cost += x.c
        # hot loop
        i, acc = self.name('i'), self.name('v')
        per = (dep or 0) * f.cost + f.leaf_cost + f.cost + 5
        room = max(1, (c.budget - c.cost) // max(1, per))
        n = max([x for x in LOOP_NS if x <= min(room, 300)] or [1])
        if f.kind in ('rec', 'recb', 'mut', 'cbr') and n > 30:
            n = r.choice([3, 10, 30])
        if n > 1:
            hargs = []
            for pn, pt in f.params:
                if pt == 'depth':
                    hargs.append(lit(dep))
                else:
                    hargs.append(fit(binop(r.choice(['+', '*', '-']), var(i, 'int', 300), lit(r.randint(-9, 9)))))
            hx = X('call', f.ret, [f.name, hargs], VB, per)
            if f.ret == 'bool':
                hx = X('b2i', 'int', [hx], 1, per)
            st += [S('let', acc, 'int', lit(r.randint(0, 9))),
                   S('for', i, n, [S('set', acc, fit(binop('+', binop('*', var(acc), lit(7)), hx)), False)]),
                   S('out', var(acc))]
            c.cost += n * per
        return self.wrap_try(c, st) if f.throws else st

    def wrap_try(self, c, st):
        code = self.name('k')
        return [S('try', st, code, [S('out', binop('+', var(code), lit(1000)))], self.name('e'))]

    def generate(self):
        r = self.r
        p = self.p
        p.strict = r.random() < 0.6
        p.local_fns = r.random() < 0.6
        p.local_globals = r.random() < 0.7
        p.js_var = r.random() < 0.3
        p.cksum = r.random() < 0.5
        if r.random() < (0.25 if self.lang == 'gd' else 0.6) and 'class' not in self.disable:
            mc = Ctx(None, 100, pure=True)
            mc.method = True
            mc.declare('a', 'int')
            saved, p.globals = p.globals, []
            p.klass = {'m': fit(self.gen_int(mc, 1))}
            p.globals = saved
        exc = 'exc' in self.caps
        for _ in range(r.randint(1, 4)):
            p.globals.append((self.name('g'), self.lit_val()))
        for _ in range(r.randint(2, 6)):
            ret = 'bool' if r.random() < 0.35 else 'int'
            np = r.choice([1, 1, 2, 3])
            pure = r.random() < 0.5
            throws = exc and not pure and r.random() < 0.2
            self.fns.append(self.mk_plain(ret, np, pure, throws))
        if r.random() < 0.85:
            for _ in range(r.randint(1, 2)):
                self.fns.append(self.mk_plain('bool', 1, True, False))
        if r.random() < 0.6:
            self.fns.append(self.mk_cmp())
        if r.random() < 0.6:
            self.fns.append(self.mk_factory('mk'))
        if r.random() < 0.4:
            self.fns.append(self.mk_factory('ctr'))
        if 'gen' in self.caps and r.random() < 0.5:
            for _ in range(r.randint(1, 2)):
                self.fns.append(self.mk_gen())
        for _ in range(r.randint(1, 2)):
            self.fns.append(self.mk_rec())
        if r.random() < 0.6:
            self.fns.append(self.mk_recb())
        if r.random() < 0.5:
            self.fns.extend(self.mk_mutual())
        if r.random() < 0.6:
            self.fns.append(self.mk_cbr())
        for _ in range(r.randint(0, 2)):
            self.fns.append(self.mk_wrap())
        c = Ctx(None, 100000, level='main')
        c.allow_ret = False
        main = []
        probes = [f for f in self.fns if f.kind not in ('plain',) or r.random() < 0.5]
        r.shuffle(probes)
        for f in probes:
            main += self.probe(c, f)
            if p.cksum:
                main.append(S('outck'))
            if r.random() < 0.4:
                main += self.stmt(c)
        for _ in range(r.randint(2, 6)):
            main += self.stmt(c)
        if p.cksum:
            main.append(S('outck'))
        p.main = main
        return p


def generate(seed, lang, disable=()):
    return Gen(seed, lang, disable).generate()
