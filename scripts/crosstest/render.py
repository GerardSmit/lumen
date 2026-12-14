"""Renders a gen.Program as JavaScript, Python, Luau, GDScript or C# source.

Every statement goes on its own line(s) and every block is indented one level deeper than its
header, with closers (`}`, `end`) on their own line: the minimizer removes whole indented blocks.
"""

from gen import M, S

EXT = {'js': '.js', 'py': '.py', 'luau': '.luau', 'gd': '.gd', 'cs': '.cs'}
COMMENT = {'js': '//', 'py': '#', 'luau': '--', 'gd': '#', 'cs': '//'}


def assigned_globals(stmts, out):
    for s in stmts:
        if s.k == 'set' and s.a[2]:
            out.add(s.a[0])
        for v in s.a:
            if isinstance(v, list) and v and isinstance(v[0], S):
                assigned_globals(v, out)
    return out


class Base:
    IND = '  '
    AND, OR = '&&', '||'
    EQ, NE = '===', '!=='
    TRUE, FALSE = 'true', 'false'
    H = {'out': 'out', 'nz': 'nz', 'lsum': 'lsum'}
    PASS = None

    def __init__(self, p):
        self.p = p
        self.lines = []
        self.subst = {}

    def ln(self, lvl, s):
        self.lines.append(self.IND * lvl + s)

    def x(self, e):
        return getattr(self, 'x_' + e.k)(e)

    def xs(self, es):
        return ', '.join(self.x(e) for e in es)

    def x_lit(self, e):
        v = e.a[0]
        return f'({v})' if v < 0 else str(v)

    def x_var(self, e):
        return self.subst.get(e.a[0], e.a[0])

    x_gvar = x_var

    def x_blit(self, e):
        return self.TRUE if e.a[0] else self.FALSE

    def x_slit(self, e):
        return '"' + e.a[0] + '"'

    def x_bin(self, e):
        return f'({self.x(e.a[1])} {e.a[0]} {self.x(e.a[2])})'

    def x_cmp(self, e):
        op = {'==': self.EQ, '!=': self.NE}.get(e.a[0], e.a[0])
        return f'({self.x(e.a[1])} {op} {self.x(e.a[2])})'

    def x_and(self, e):
        return f'({self.x(e.a[0])} {self.AND} {self.x(e.a[1])})'

    def x_or(self, e):
        return f'({self.x(e.a[0])} {self.OR} {self.x(e.a[1])})'

    def x_not(self, e):
        return f'(!{self.x(e.a[0])})'

    def x_call(self, e):
        return f'{e.a[0]}({self.xs(e.a[1])})'

    def x_callv(self, e):
        return f'{self.x(e.a[0])}({self.xs(e.a[1])})'

    def x_nz(self, e):
        return f'{self.H["nz"]}({self.x(e.a[0])})'

    def x_lsum(self, e):
        return f'{self.H["lsum"]}({e.a[0]})'

    def x_idx(self, e):
        return f'{e.a[0]}[{self.x(e.a[1])}]'

    def x_cat(self, e):
        return f'({self.x(e.a[0])} + {self.x(e.a[1])})'

    def block(self, lvl, stmts):
        n = len(self.lines)
        for s in stmts:
            getattr(self, 's_' + s.k)(lvl, *s.a)
        if len(self.lines) == n and self.PASS:
            self.ln(lvl, self.PASS)

    def s_out(self, lvl, e):
        self.ln(lvl, f'{self.H["out"]}({self.x(e)}){self.SEMI}')

    def s_expr(self, lvl, e):
        self.ln(lvl, f'{self.x(e)}{self.SEMI}')

    def s_ret(self, lvl, e):
        self.ln(lvl, f'return {self.x(e)}{self.SEMI}')

    def s_break(self, lvl):
        self.ln(lvl, f'break{self.SEMI}')

    def s_continue(self, lvl):
        self.ln(lvl, f'continue{self.SEMI}')

    def s_set(self, lvl, n, e, is_global):
        self.ln(lvl, f'{self.subst.get(n, n)} = {self.x(e)}{self.SEMI}')

    def s_chk(self, lvl, e):
        self.ln(lvl, f'{self.H.get("chk", "chk")}({self.x(e)}){self.SEMI}')

    def s_outck(self, lvl):
        self.ln(lvl, f'{self.H["out"]}(cks){self.SEMI}')

    def s_setf(self, lvl, o, f, e):
        self.ln(lvl, f'{o}.{f} = {self.x(e)}{self.SEMI}')

    SELF = 'this'

    def x_field(self, e):
        return f'{e.a[0]}.{e.a[1]}'

    def x_sfield(self, e):
        return f'{self.SELF}.{e.a[0]}'

    def x_mcall(self, e):
        return f'{e.a[0]}.m({self.xs(e.a[1])})'

    def x_new(self, e):
        return f'new K({self.xs(e.a[0])})'

    def render(self):
        self.prelude()
        for g, v in self.p.globals:
            self.global_decl(g, v)
        if self.p.klass is not None:
            for lvl, s in self.klass(self.x(self.p.klass['m'])):
                self.ln(lvl, s)
        self.fn_decls()
        for f in self.p.fns:
            getattr(self, 'fn_' + f.kind, self.fn_plain)(f)
        self.main()
        return '\n'.join(self.lines) + '\n'

    def fn_decls(self):
        pass


class Brace(Base):
    SEMI = ';'

    def s_if(self, lvl, c, then, els):
        self.ln(lvl, f'if ({self.x(c)}) {{')
        self.block(lvl + 1, then)
        if els is not None:
            self.ln(lvl, '} else {')
            self.block(lvl + 1, els)
        self.ln(lvl, '}')

    def s_while(self, lvl, v, n, body):
        self.ln(lvl, f'{self.INT} {v} = 0;')
        self.ln(lvl, f'while ({v} < {n}) {{')
        self.ln(lvl + 1, f'{v}++;')
        self.block(lvl + 1, body)
        self.ln(lvl, '}')

    def s_for(self, lvl, v, n, body):
        self.ln(lvl, f'for ({self.INT} {v} = 0; {v} < {n}; {v}++) {{')
        self.block(lvl + 1, body)
        self.ln(lvl, '}')

    def s_try(self, lvl, body, code, handler, ex):
        self.ln(lvl, 'try {')
        self.block(lvl + 1, body)
        self.catch(lvl, code, ex)
        self.block(lvl + 1, handler)
        self.ln(lvl, '}')

    def body_fn(self, lvl, header, body):
        self.ln(lvl, header + ' {')
        self.block(lvl + 1, body)
        self.ln(lvl, '}')


class JS(Brace):
    INT = 'let'

    def klass(self, m):
        return [(0, 'class K {'), (1, 'constructor(x, y) {'), (2, 'this.x = x;'), (2, 'this.y = y;'), (1, '}'),
                (1, 'm(a) {'), (2, f'return {m};'), (1, '}'), (0, '}')]

    def x_md(self, e):
        return f'((({self.x(e.a[0])} % {M}) + {M}) % {M})'

    def x_div(self, e):
        op, a, b = e.a[0], self.x(e.a[1]), self.x(e.a[2])
        return {'fdiv': f'Math.floor({a} / {b})', 'fmod': f'fmodi({a}, {b})',
                'tdiv': f'Math.trunc({a} / {b})', 'tmod': f'({a} % {b})'}[op]

    def x_tern(self, e):
        return f'({self.x(e.a[0])} ? {self.x(e.a[1])} : {self.x(e.a[2])})'

    def x_b2i(self, e):
        return f'({self.x(e.a[0])} ? 1 : 0)'

    def x_ncall(self, e):
        return f'[{self.x(e.a[1])}].map({e.a[0]})[0]'

    def x_len(self, e):
        return f'{e.a[0]}.length'

    def x_slen(self, e):
        return f'{self.x(e.a[0])}.length'

    def x_at(self, e):
        return f'{e.a[0]}[fmodi({self.x(e.a[1])}, {e.a[0]}.length)]'

    def x_str(self, e):
        return f'String({self.x(e.a[0])})'

    def s_let(self, lvl, n, ty, e):
        kw = 'const' if ty == 'fn' else 'let'
        self.ln(lvl, f'{kw} {n} = {self.x(e)};')

    def s_letlist(self, lvl, n, ty, items):
        self.ln(lvl, f'const {n} = [{self.xs(items)}];')

    def s_push(self, lvl, n, e):
        self.ln(lvl, f'{n}.push({self.x(e)});')

    def s_setat(self, lvl, n, i, e):
        self.ln(lvl, f'{n}[fmodi({self.x(i)}, {n}.length)] = {self.x(e)};')

    def catch(self, lvl, code, ex):
        self.ln(lvl, f'}} catch ({ex}) {{')
        self.ln(lvl + 1, f'if (typeof {ex} !== "number") throw {ex};')
        self.ln(lvl + 1, f'const {code} = {ex};')

    def s_throw(self, lvl, e):
        self.ln(lvl, f'throw {self.x(e)};')

    def s_forgen(self, lvl, v, g, args, body):
        self.ln(lvl, f'for (const {v} of {g}({self.xs(args)})) {{')
        self.block(lvl + 1, body)
        self.ln(lvl, '}')

    def s_yield(self, lvl, e):
        self.ln(lvl, f'yield {self.x(e)};')

    def s_sort(self, lvl, dst, src, f, x1, x2):
        self.ln(lvl, f'const {dst} = {src}.slice();')
        self.ln(lvl, f'{dst}.sort(({x1}, {x2}) => {f}({x1}, {x2}) ? -1 : ({f}({x2}, {x1}) ? 1 : 0));')

    def s_map(self, lvl, dst, src, f, closure, x):
        fx = f if closure or len(f) % 2 else f'({x}) => {f}({x})'
        self.ln(lvl, f'const {dst} = {src}.map({fx});')

    def s_filter(self, lvl, dst, src, f, x):
        self.ln(lvl, f'const {dst} = {src}.filter({f});')

    def s_letfn(self, lvl, n, x, e):
        self.ln(lvl, f'const {n} = ({x}) => {self.x(e)};')

    def prelude(self):
        if self.p.strict:
            self.ln(0, "'use strict';")
        self.ln(0, 'function out(x) { console.log(String(x)); }')
        self.ln(0, 'let cks = 7;')
        self.ln(0, f'function chk(x) {{ cks = (((cks * 31 + x) % {M}) + {M}) % {M}; }}')
        self.ln(0, 'function nz(x) { return x === 0 ? 1 : x; }')
        self.ln(0, 'function fmodi(a, b) { const r = a % b; return r !== 0 && (r < 0) !== (b < 0) ? r + b : r; }')
        self.ln(0, f'function lsum(a) {{ let h = 7; for (let i = 0; i < a.length; i++) {{ h = (((h * 31 + a[i]) % {M}) + {M}) % {M}; }} return h; }}')

    def global_decl(self, g, v):
        self.ln(0, f'{"var" if self.p.js_var else "let"} {g} = {v if v >= 0 else f"({v})"};')

    def params(self, f):
        return ', '.join(n for n, _ in f.params)

    def fn_plain(self, f):
        self.body_fn(0, f'function {f.name}({self.params(f)})', f.body)

    def fn_gen(self, f):
        self.body_fn(0, f'function* {f.name}({self.params(f)})', f.body)

    def fn_mk(self, f):
        x, e = f.extra['x'], f.extra['expr']
        self.ln(0, f'function {f.name}({self.params(f)}) {{')
        if len(f.name) % 2:
            self.ln(1, f'return ({x}) => {self.x(e)};')
        else:
            self.ln(1, f'return function ({x}) {{ return {self.x(e)}; }};')
        self.ln(0, '}')

    def fn_ctr(self, f):
        x, cnt = f.extra['x'], f.extra['cnt']
        self.ln(0, f'function {f.name}({self.params(f)}) {{')
        self.ln(1, f'let {cnt} = {f.params[0][0]};')
        self.ln(1, f'return ({x}) => {{')
        self.ln(2, f'{cnt} = {self.x(f.extra["step"])};')
        self.ln(2, f'return {cnt};')
        self.ln(1, '};')
        self.ln(0, '}')

    def main(self):
        self.body_fn(0, 'function main()', self.p.main)
        self.ln(0, 'main();')


class CS(Brace):
    INT = 'long'
    H = {'out': 'Out', 'nz': 'Nz', 'lsum': 'Lsum', 'chk': 'Chk'}
    TY = {'int': 'long', 'bool': 'bool', 'str': 'string', 'fn': 'Func<long, long>', 'obj': 'K'}

    def klass(self, m):
        return [(1, 'class K {'), (2, 'public long x;'), (2, 'public long y;'), (2, 'public K(long x, long y) {'),
                (3, 'this.x = x;'), (3, 'this.y = y;'), (2, '}'), (2, 'public long m(long a) {'), (3, f'return {m};'),
                (2, '}'), (1, '}')]

    def x_lit(self, e):
        v = e.a[0]
        return f'({v}L)' if v < 0 else f'{v}L'

    def x_md(self, e):
        return f'((({self.x(e.a[0])} % {M}L) + {M}L) % {M}L)'

    def x_div(self, e):
        op, a, b = e.a[0], self.x(e.a[1]), self.x(e.a[2])
        return {'fdiv': f'Fdiv({a}, {b})', 'fmod': f'Fmod({a}, {b})', 'tdiv': f'({a} / {b})', 'tmod': f'({a} % {b})'}[op]

    def x_cmp(self, e):
        return f'({self.x(e.a[1])} {e.a[0]} {self.x(e.a[2])})'

    def x_tern(self, e):
        return f'({self.x(e.a[0])} ? {self.x(e.a[1])} : {self.x(e.a[2])})'

    def x_b2i(self, e):
        return f'({self.x(e.a[0])} ? 1L : 0L)'

    def x_ncall(self, e):
        return f'new List<long> {{ {self.x(e.a[1])} }}.ConvertAll(new Converter<long, long>({e.a[0]}))[0]'

    def x_idx(self, e):
        return f'{e.a[0]}[(int){self.x(e.a[1])}]'

    def x_len(self, e):
        return f'{e.a[0]}.Count'

    def x_slen(self, e):
        return f'{self.x(e.a[0])}.Length'

    def x_at(self, e):
        return f'{e.a[0]}[(int)Fmod({self.x(e.a[1])}, {e.a[0]}.Count)]'

    def x_str(self, e):
        return f'({self.x(e.a[0])}).ToString()'

    def s_let(self, lvl, n, ty, e):
        self.ln(lvl, f'{self.TY[ty]} {n} = {self.x(e)};')

    def s_letlist(self, lvl, n, ty, items):
        if ty == 'fnlist':
            self.ln(lvl, f'var {n} = new List<Func<long, long>>();')
        else:
            self.ln(lvl, f'var {n} = new List<long> {{ {self.xs(items)} }};')

    def s_push(self, lvl, n, e):
        self.ln(lvl, f'{n}.Add({self.x(e)});')

    def s_setat(self, lvl, n, i, e):
        self.ln(lvl, f'{n}[(int)Fmod({self.x(i)}, {n}.Count)] = {self.x(e)};')

    def catch(self, lvl, code, ex):
        self.ln(lvl, f'}} catch (Exception {ex}) {{')
        self.ln(lvl + 1, f'long {code} = Code({ex});')

    def s_throw(self, lvl, e):
        self.ln(lvl, f'throw new E({self.x(e)});')

    def s_sort(self, lvl, dst, src, f, x1, x2):
        self.ln(lvl, f'var {dst} = new List<long>({src});')
        self.ln(lvl, f'{dst}.Sort((long {x1}, long {x2}) => {f}({x1}, {x2}) ? -1 : ({f}({x2}, {x1}) ? 1 : 0));')

    def s_map(self, lvl, dst, src, f, closure, x):
        self.ln(lvl, f'var {dst} = {src}.ConvertAll((long {x}) => {f}({x}));')

    def s_filter(self, lvl, dst, src, f, x):
        self.ln(lvl, f'var {dst} = {src}.FindAll((long {x}) => {f}({x}));')

    def s_letfn(self, lvl, n, x, e):
        self.ln(lvl, f'Func<long, long> {n} = (long {x}) => {self.x(e)};')

    def prelude(self):
        for s in [
            'using System;',
            'using System.Collections.Generic;',
            'namespace Prog;',
            'class E : Exception {',
            '  public long Code;',
            '  public E(long c) { Code = c; }',
            '}',
            'static class P {',
            '  static void Out(long x) { Console.WriteLine(x); }',
            '  static void Out(string x) { Console.WriteLine(x); }',
            '  static long cks = 7;',
            f'  static void Chk(long x) {{ cks = (((cks * 31 + x) % {M}) + {M}) % {M}; }}',
            '  static long Nz(long x) { return x == 0 ? 1 : x; }',
            '  static long Fdiv(long a, long b) { long q = a / b; if (a % b != 0 && ((a < 0) != (b < 0))) q--; return q; }',
            '  static long Fmod(long a, long b) { long r = a % b; if (r != 0 && ((r < 0) != (b < 0))) r += b; return r; }',
            f'  static long Lsum(List<long> a) {{ long h = 7; foreach (long x in a) h = (((h * 31 + x) % {M}) + {M}) % {M}; return h; }}',
            '  static long Code(Exception x) { for (Exception? e = x; e != null; e = e.InnerException) if (e is E k) return k.Code; throw new Exception("unexpected " + x.GetType().Name); }',
        ]:
            self.lines.append(s)

    def global_decl(self, g, v):
        self.ln(1, f'static long {g} = {v}L;')

    def params(self, f):
        return ', '.join(f'long {n}' for n, _ in f.params)

    def fn_plain(self, f):
        self.body_fn(1, f'static {self.TY[f.ret]} {f.name}({self.params(f)})', f.body)

    def fn_mk(self, f):
        x, e = f.extra['x'], f.extra['expr']
        self.ln(1, f'static Func<long, long> {f.name}({self.params(f)}) {{')
        self.ln(2, f'return (long {x}) => {self.x(e)};')
        self.ln(1, '}')

    def fn_ctr(self, f):
        x, cnt = f.extra['x'], f.extra['cnt']
        self.ln(1, f'static Func<long, long> {f.name}({self.params(f)}) {{')
        self.ln(2, f'long {cnt} = {f.params[0][0]};')
        self.ln(2, f'return (long {x}) => {{')
        self.ln(3, f'{cnt} = {self.x(f.extra["step"])};')
        self.ln(3, f'return {cnt};')
        self.ln(2, '};')
        self.ln(1, '}')

    def main(self):
        self.body_fn(1, 'public static void Main()', self.p.main)
        self.ln(0, '}')


class Indent(Base):
    SEMI = ''
    AND, OR = 'and', 'or'
    EQ, NE = '==', '!='
    PASS = 'pass'

    def x_not(self, e):
        return f'(not {self.x(e.a[0])})'

    def x_tern(self, e):
        return f'({self.x(e.a[1])} if {self.x(e.a[0])} else {self.x(e.a[2])})'

    def x_b2i(self, e):
        return f'(1 if {self.x(e.a[0])} else 0)'

    def s_if(self, lvl, c, then, els):
        self.ln(lvl, f'if {self.x(c)}:')
        self.block(lvl + 1, then)
        if els is not None:
            self.ln(lvl, 'else:')
            self.block(lvl + 1, els)

    def s_for(self, lvl, v, n, body):
        self.ln(lvl, f'for {v} in range({n}):')
        self.block(lvl + 1, body)

    def s_while(self, lvl, v, n, body):
        self.ln(lvl, f'{self.LET}{v} = 0')
        self.ln(lvl, f'while {v} < {n}:')
        self.ln(lvl + 1, f'{v} += 1')
        self.block(lvl + 1, body)

    def s_push(self, lvl, n, e):
        self.ln(lvl, f'{n}.append({self.x(e)})')


class PY(Indent):
    IND = '    '
    SELF = 'self'

    def klass(self, m):
        return [(0, 'class K:'), (1, 'def __init__(self, x, y):'), (2, 'self.x = x'), (2, 'self.y = y'),
                (1, 'def m(self, a):'), (2, f'return {m}')]

    def x_new(self, e):
        return f'K({self.xs(e.a[0])})'
    TRUE, FALSE = 'True', 'False'
    LET = ''

    def x_md(self, e):
        return f'({self.x(e.a[0])} % {M})'

    def x_div(self, e):
        op, a, b = e.a[0], self.x(e.a[1]), self.x(e.a[2])
        return {'fdiv': f'({a} // {b})', 'fmod': f'({a} % {b})', 'tdiv': f'tdivi({a}, {b})', 'tmod': f'tmodi({a}, {b})'}[op]

    def x_ncall(self, e):
        return f'list(map({e.a[0]}, [{self.x(e.a[1])}]))[0]'

    def x_len(self, e):
        return f'len({e.a[0]})'

    def x_slen(self, e):
        return f'len({self.x(e.a[0])})'

    def x_at(self, e):
        return f'{e.a[0]}[{self.x(e.a[1])} % len({e.a[0]})]'

    def x_str(self, e):
        return f'str({self.x(e.a[0])})'

    def s_let(self, lvl, n, ty, e):
        self.ln(lvl, f'{n} = {self.x(e)}')

    def s_letlist(self, lvl, n, ty, items):
        self.ln(lvl, f'{n} = [{self.xs(items)}]')

    def s_setat(self, lvl, n, i, e):
        self.ln(lvl, f'{n}[{self.x(i)} % len({n})] = {self.x(e)}')

    def s_try(self, lvl, body, code, handler, ex):
        self.ln(lvl, 'try:')
        self.block(lvl + 1, body)
        self.ln(lvl, f'except Exc as {ex}:')
        self.ln(lvl + 1, f'{code} = {ex}.args[0]')
        self.block(lvl + 1, handler)

    def s_throw(self, lvl, e):
        self.ln(lvl, f'raise Exc({self.x(e)})')

    def s_forgen(self, lvl, v, g, args, body):
        self.ln(lvl, f'for {v} in {g}({self.xs(args)}):')
        self.block(lvl + 1, body)

    def s_yield(self, lvl, e):
        self.ln(lvl, f'yield {self.x(e)}')

    def s_sort(self, lvl, dst, src, f, x1, x2):
        self.ln(lvl, f'{dst} = sorted({src}, key=functools.cmp_to_key(lambda {x1}, {x2}: -1 if {f}({x1}, {x2}) else (1 if {f}({x2}, {x1}) else 0)))')

    def s_map(self, lvl, dst, src, f, closure, x):
        self.ln(lvl, f'{dst} = list(map({f}, {src}))')

    def s_filter(self, lvl, dst, src, f, x):
        self.ln(lvl, f'{dst} = list(filter({f}, {src}))')

    def s_letfn(self, lvl, n, x, e):
        self.ln(lvl, f'def {n}({x}):')
        self.ln(lvl + 1, f'return {self.x(e)}')

    def prelude(self):
        for s in [
            'import functools',
            'class Exc(Exception):',
            '    pass',
            'def out(x):',
            '    print(x)',
            'cks = 7',
            'def chk(x):',
            '    global cks',
            f'    cks = (cks * 31 + x) % {M}',
            'def nz(x):',
            '    return 1 if x == 0 else x',
            'def tdivi(a, b):',
            '    q = abs(a) // abs(b)',
            '    return q if (a < 0) == (b < 0) else -q',
            'def tmodi(a, b):',
            '    return a - b * tdivi(a, b)',
            'def lsum(a):',
            '    h = 7',
            '    for x in a:',
            f'        h = (h * 31 + x) % {M}',
            '    return h',
        ]:
            self.lines.append(s)

    def global_decl(self, g, v):
        self.ln(0, f'{g} = {v}')

    def def_fn(self, name, params, body):
        self.ln(0, f'def {name}({params}):')
        gs = sorted(assigned_globals(body, set()))
        if gs:
            self.ln(1, 'global ' + ', '.join(gs))
        self.block(1, body)

    def fn_plain(self, f):
        self.def_fn(f.name, ', '.join(n for n, _ in f.params), f.body)

    def fn_mk(self, f):
        x, e = f.extra['x'], f.extra['expr']
        self.ln(0, f'def {f.name}({f.params[0][0]}):')
        self.ln(1, f'def l{x}({x}):')
        self.ln(2, f'return {self.x(e)}')
        self.ln(1, f'return l{x}')

    def fn_ctr(self, f):
        x, cnt = f.extra['x'], f.extra['cnt']
        self.ln(0, f'def {f.name}({f.params[0][0]}):')
        self.ln(1, f'{cnt} = {f.params[0][0]}')
        self.ln(1, f'def l{x}({x}):')
        self.ln(2, f'nonlocal {cnt}')
        self.ln(2, f'{cnt} = {self.x(f.extra["step"])}')
        self.ln(2, f'return {cnt}')
        self.ln(1, f'return l{x}')

    def main(self):
        self.def_fn('main', '', self.p.main)
        self.ln(0, 'main()')


class GD(Indent):
    IND = '\t'
    SELF = 'self'

    def klass(self, m):
        return [(0, 'class K:'), (1, 'var x'), (1, 'var y'), (1, 'func _init(x0, y0):'), (2, 'x = x0'), (2, 'y = y0'),
                (1, 'func m(a):'), (2, f'return {m}')]

    def x_new(self, e):
        return f'K.new({self.xs(e.a[0])})'
    LET = 'var '

    def x_md(self, e):
        return f'((({self.x(e.a[0])} % {M}) + {M}) % {M})'

    def x_div(self, e):
        op, a, b = e.a[0], self.x(e.a[1]), self.x(e.a[2])
        return {'fdiv': f'fdivi({a}, {b})', 'fmod': f'fmodi({a}, {b})', 'tdiv': f'({a} / {b})', 'tmod': f'({a} % {b})'}[op]

    def x_ncall(self, e):
        return f'[{self.x(e.a[1])}].map({e.a[0]})[0]'

    def x_callv(self, e):
        return f'{self.x(e.a[0])}.call({self.xs(e.a[1])})'

    def x_len(self, e):
        return f'{e.a[0]}.size()'

    def x_slen(self, e):
        return f'{self.x(e.a[0])}.length()'

    def x_at(self, e):
        return f'{e.a[0]}[fmodi({self.x(e.a[1])}, {e.a[0]}.size())]'

    def x_str(self, e):
        return f'str({self.x(e.a[0])})'

    def s_let(self, lvl, n, ty, e):
        self.ln(lvl, f'var {n} = {self.x(e)}')

    def s_letlist(self, lvl, n, ty, items):
        self.ln(lvl, f'var {n} = [{self.xs(items)}]')

    def s_setat(self, lvl, n, i, e):
        self.ln(lvl, f'{n}[fmodi({self.x(i)}, {n}.size())] = {self.x(e)}')

    def s_sort(self, lvl, dst, src, f, x1, x2):
        self.ln(lvl, f'var {dst} = {src}.duplicate()')
        self.ln(lvl, f'{dst}.sort_custom({f})')

    def s_map(self, lvl, dst, src, f, closure, x):
        self.ln(lvl, f'var {dst} = {src}.map({f})')

    def s_filter(self, lvl, dst, src, f, x):
        self.ln(lvl, f'var {dst} = {src}.filter({f})')

    def prelude(self):
        for s in [
            'extends RefCounted',
            'func out(x):',
            '\tprint(x)',
            'var cks = 7',
            'func chk(x):',
            f'\tcks = (((cks * 31 + x) % {M}) + {M}) % {M}',
            'func nz(x):',
            '\treturn 1 if x == 0 else x',
            'func fdivi(a, b):',
            '\tvar q = a / b',
            '\tif a % b != 0 and ((a < 0) != (b < 0)):',
            '\t\tq -= 1',
            '\treturn q',
            'func fmodi(a, b):',
            '\tvar r = a % b',
            '\tif r != 0 and ((r < 0) != (b < 0)):',
            '\t\tr += b',
            '\treturn r',
            'func lsum(a):',
            '\tvar h = 7',
            '\tfor x in a:',
            f'\t\th = (((h * 31 + x) % {M}) + {M}) % {M}',
            '\treturn h',
        ]:
            self.lines.append(s)

    def global_decl(self, g, v):
        self.ln(0, f'var {g} = {v}')

    def fn_plain(self, f):
        self.ln(0, f'func {f.name}({", ".join(n for n, _ in f.params)}):')
        self.block(1, f.body)

    def fn_mk(self, f):
        x, e = f.extra['x'], f.extra['expr']
        self.ln(0, f'func {f.name}({f.params[0][0]}):')
        self.ln(1, f'return func({x}): return {self.x(e)}')

    def fn_ctr(self, f):
        x, cnt = f.extra['x'], f.extra['cnt']
        self.ln(0, f'func {f.name}({f.params[0][0]}):')
        self.ln(1, f'var {cnt} = [{f.params[0][0]}]')
        self.subst = {cnt: f'{cnt}[0]'}
        self.ln(1, f'var l{x} = func({x}):')
        self.ln(2, f'{cnt}[0] = {self.x(f.extra["step"])}')
        self.ln(2, f'return {cnt}[0]')
        self.subst = {}
        self.ln(1, f'return l{x}')

    def main(self):
        self.ln(0, 'func main():')
        self.block(1, self.p.main)


class LUAU(Base):
    SEMI = ''
    SELF = 'self'

    def klass(self, m):
        return [(0, 'local K = {}'), (0, 'K.__index = K'), (0, 'function K.new(x, y)'), (1, 'return setmetatable({x = x, y = y}, K)'),
                (0, 'end'), (0, 'function K:m(a)'), (1, f'return {m}'), (0, 'end')]

    def x_new(self, e):
        return f'K.new({self.xs(e.a[0])})'

    def x_mcall(self, e):
        return f'{e.a[0]}:m({self.xs(e.a[1])})'
    AND, OR = 'and', 'or'
    EQ, NE = '==', '~='

    def x_not(self, e):
        return f'(not {self.x(e.a[0])})'

    def x_md(self, e):
        return f'({self.x(e.a[0])} % {M})'

    def x_div(self, e):
        op, a, b = e.a[0], self.x(e.a[1]), self.x(e.a[2])
        return {'fdiv': f'({a} // {b})', 'fmod': f'({a} % {b})', 'tdiv': f'tdivi({a}, {b})', 'tmod': f'tmodi({a}, {b})'}[op]

    def x_tern(self, e):
        return f'(if {self.x(e.a[0])} then {self.x(e.a[1])} else {self.x(e.a[2])})'

    def x_b2i(self, e):
        return f'(if {self.x(e.a[0])} then 1 else 0)'

    def x_ncall(self, e):
        return f'pc({e.a[0]}, {self.x(e.a[1])})'

    def x_idx(self, e):
        return f'{e.a[0]}[{self.x(e.a[1])} + 1]'

    def x_len(self, e):
        return f'#{e.a[0]}'

    def x_slen(self, e):
        return f'#{self.x(e.a[0])}'

    def x_at(self, e):
        return f'{e.a[0]}[{self.x(e.a[1])} % #{e.a[0]} + 1]'

    def x_cat(self, e):
        return f'({self.x(e.a[0])} .. {self.x(e.a[1])})'

    def x_str(self, e):
        return f'istr({self.x(e.a[0])})'

    def s_let(self, lvl, n, ty, e):
        self.ln(lvl, f'local {n} = {self.x(e)}')

    def s_letlist(self, lvl, n, ty, items):
        self.ln(lvl, f'local {n} = {{{self.xs(items)}}}')

    def s_if(self, lvl, c, then, els):
        self.ln(lvl, f'if {self.x(c)} then')
        self.block(lvl + 1, then)
        if els is not None:
            self.ln(lvl, 'else')
            self.block(lvl + 1, els)
        self.ln(lvl, 'end')

    def s_for(self, lvl, v, n, body):
        self.ln(lvl, f'for {v} = 0, {n - 1} do')
        self.block(lvl + 1, body)
        self.ln(lvl, 'end')

    def s_while(self, lvl, v, n, body):
        self.ln(lvl, f'local {v} = 0')
        self.ln(lvl, f'while {v} < {n} do')
        self.ln(lvl + 1, f'{v} = {v} + 1')
        self.block(lvl + 1, body)
        self.ln(lvl, 'end')

    def s_push(self, lvl, n, e):
        if len(n) % 2:
            self.ln(lvl, f'table.insert({n}, {self.x(e)})')
        else:
            self.ln(lvl, f'{n}[#{n} + 1] = {self.x(e)}')

    def s_setat(self, lvl, n, i, e):
        self.ln(lvl, f'{n}[{self.x(i)} % #{n} + 1] = {self.x(e)}')

    def s_try(self, lvl, body, code, handler, ex):
        ok = 'ok' + ex[1:]
        self.ln(lvl, f'local {ok}, {ex} = pcall(function()')
        self.block(lvl + 1, body)
        self.ln(lvl, 'end)')
        self.ln(lvl, f'if not {ok} then')
        self.ln(lvl + 1, f'if type({ex}) ~= "table" then error({ex}, 0) end')
        self.ln(lvl + 1, f'local {code} = {ex}.code')
        self.block(lvl + 1, handler)
        self.ln(lvl, 'end')

    def s_throw(self, lvl, e):
        self.ln(lvl, f'error({{code = {self.x(e)}}}, 0)')

    def s_forgen(self, lvl, v, g, args, body):
        self.ln(lvl, f'for {v} in {g}({self.xs(args)}) do')
        self.block(lvl + 1, body)
        self.ln(lvl, 'end')

    def s_yield(self, lvl, e):
        self.ln(lvl, f'coroutine.yield({self.x(e)})')

    def s_sort(self, lvl, dst, src, f, x1, x2):
        self.ln(lvl, f'local {dst} = table.clone({src})')
        self.ln(lvl, f'table.sort({dst}, {f})')

    def s_map(self, lvl, dst, src, f, closure, x):
        self.ln(lvl, f'local {dst} = map({src}, {f})')

    def s_filter(self, lvl, dst, src, f, x):
        self.ln(lvl, f'local {dst} = filter({src}, {f})')

    def s_letfn(self, lvl, n, x, e):
        self.ln(lvl, f'local function {n}({x})')
        self.ln(lvl + 1, f'return {self.x(e)}')
        self.ln(lvl, 'end')

    def prelude(self):
        for s in [
            'local function out(x) if x == 0 then print(0) else print(x) end end',
            'local function istr(x) if x == 0 then return "0" end return tostring(x) end',
            'local cks = 7',
            f'local function chk(x) cks = (cks * 31 + x) % {M} end',
            'local function nz(x) if x == 0 then return 1 end return x end',
            'local function tdivi(a, b) local q = math.abs(a) // math.abs(b) if (a < 0) ~= (b < 0) then q = -q end return q end',
            'local function tmodi(a, b) return a - b * tdivi(a, b) end',
            f'local function lsum(a) local h = 7 for i = 1, #a do h = (h * 31 + a[i]) % {M} end return h end',
            'local function map(a, f) local r = {} for i = 1, #a do r[i] = f(a[i]) end return r end',
            'local function filter(a, f) local r = {} for i = 1, #a do if f(a[i]) then r[#r + 1] = a[i] end end return r end',
            'local function pc(f, x) local ok, v = pcall(f, x) if not ok then error(v, 0) end return v end',
        ]:
            self.lines.append(s)

    def global_decl(self, g, v):
        self.ln(0, f'{"local " if self.p.local_globals else ""}{g} = {v}')

    def fn_decls(self):
        if self.p.local_fns:
            self.ln(0, 'local ' + ', '.join([f.name for f in self.p.fns] + ['main']))

    def fn_plain(self, f):
        self.ln(0, f'function {f.name}({", ".join(n for n, _ in f.params)})')
        self.block(1, f.body)
        self.ln(0, 'end')

    def fn_gen(self, f):
        self.ln(0, f'function {f.name}({", ".join(n for n, _ in f.params)})')
        self.ln(1, 'return coroutine.wrap(function()')
        self.block(2, f.body)
        self.ln(1, 'end)')
        self.ln(0, 'end')

    def fn_mk(self, f):
        x, e = f.extra['x'], f.extra['expr']
        self.ln(0, f'function {f.name}({f.params[0][0]})')
        self.ln(1, f'return function({x})')
        self.ln(2, f'return {self.x(e)}')
        self.ln(1, 'end')
        self.ln(0, 'end')

    def fn_ctr(self, f):
        x, cnt = f.extra['x'], f.extra['cnt']
        self.ln(0, f'function {f.name}({f.params[0][0]})')
        self.ln(1, f'local {cnt} = {f.params[0][0]}')
        self.ln(1, f'return function({x})')
        self.ln(2, f'{cnt} = {self.x(f.extra["step"])}')
        self.ln(2, f'return {cnt}')
        self.ln(1, 'end')
        self.ln(0, 'end')

    def main(self):
        self.ln(0, 'function main()')
        self.block(1, self.p.main)
        self.ln(0, 'end')
        self.ln(0, 'main()')


RENDERERS = {'js': JS, 'py': PY, 'luau': LUAU, 'gd': GD, 'cs': CS}


def render(p):
    return RENDERERS[p.lang](p).render()
