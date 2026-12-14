#!/usr/bin/env python3
"""Cross-language differential stress/fuzz harness: runs the same program on every Lumen tier and on
the reference runtime (node, CPython, Luau, Godot, .NET) and compares stdout. See README.md."""

import argparse
import concurrent.futures as cf
import copy
import hashlib
import json
import os
import re
import subprocess
import sys
import tempfile
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import gen  # noqa: E402
import render  # noqa: E402

ROOT = HERE.parent.parent
CORPUS = ROOT / 'tests' / 'crosstest' / 'corpus'
TEMPLATES = HERE / 'templates'
EXT = render.EXT
COMMENT = render.COMMENT
LANG_OF_EXT = {v: k for k, v in EXT.items()}
IS_WIN = os.name == 'nt'

COMMON = [
    ('default', {}),
    ('jit0', {'LUMEN_VM_JIT': '0'}),
    ('eager', {'LUMEN_VM_JIT': 'eager'}),
    ('splice', {'LUMEN_VM_JIT': 'eager', 'LUMEN_VM_JIT_SPLICE': '1'}),
]
JS_EXTRA = [
    ('interp', {'LUMEN_TIER': 'interp'}),
    ('bc0', {'LUMEN_TIER_THRESHOLD': '0'}),
    ('bc0-jit0', {'LUMEN_TIER_THRESHOLD': '0', 'LUMEN_VM_JIT': '0'}),
    ('bc0-eager', {'LUMEN_TIER_THRESHOLD': '0', 'LUMEN_VM_JIT': 'eager'}),
    ('bc0-splice', {'LUMEN_TIER_THRESHOLD': '0', 'LUMEN_VM_JIT': 'eager', 'LUMEN_VM_JIT_SPLICE': '1'}),
]


def configs(lang, only=None):
    cs = COMMON + (JS_EXTRA if lang == 'js' else [])
    if only:
        cs = [c for c in cs if c[0] in only]
    return cs


def exe(name):
    return name + '.exe' if IS_WIN else name


def find_lumen(arg):
    if arg:
        return arg
    if os.environ.get('CROSSTEST_LUMEN'):
        return os.environ['CROSSTEST_LUMEN']
    for prof in ('fast', 'release', 'debug'):
        p = ROOT / 'target' / prof / exe('lumen-cli')
        if p.exists():
            return str(p)
    sys.exit('crosstest: no Lumen CLI; pass --lumen or set CROSSTEST_LUMEN')


class Tools:
    def __init__(self, a):
        self.lumen = find_lumen(a.lumen)
        self.node = os.environ.get('CROSSTEST_NODE', 'node')
        self.python = os.environ.get('CROSSTEST_PYTHON', 'python' if IS_WIN else 'python3')
        self.luau = os.environ.get('CROSSTEST_LUAU', 'luau')
        self.godot = os.environ.get('CROSSTEST_GODOT', 'godot')
        self.dotnet = os.environ.get('CROSSTEST_DOTNET', 'dotnet')
        self.timeout = a.timeout
        self.jobs = a.jobs
        self.work = Path(a.work or os.environ.get('CROSSTEST_WORK') or Path(tempfile.gettempdir()) / 'lumen-crosstest')
        self.work.mkdir(parents=True, exist_ok=True)
        env = {k: v for k, v in os.environ.items() if not k.startswith('LUMEN_')}
        env['PYTHONDONTWRITEBYTECODE'] = '1'
        env['DOTNET_CLI_TELEMETRY_OPTOUT'] = '1'
        env['DOTNET_NOLOGO'] = '1'
        self.env = env

    def ref_cmd(self, lang, target):
        if lang == 'js':
            return [self.node, target.path]
        if lang == 'py':
            return [self.python, '-B', target.path]
        if lang == 'luau':
            return [self.luau, target.path]
        if lang == 'gd':
            return [self.godot, '--headless', '--script', str(HERE / 'godot_main.gd'), '--', target.path]
        return [self.dotnet, target.path]


class Target:
    def __init__(self, path, case=None, build_error=None):
        self.path, self.case, self.build_error = str(path), case, build_error


class Result:
    __slots__ = ('status', 'out', 'err', 'rc', 'secs')

    def __init__(self, status, out, err, rc, secs):
        self.status, self.out, self.err, self.rc, self.secs = status, out, err, rc, secs


def norm(s):
    lines = [ln.rstrip() for ln in s.replace('\r\n', '\n').replace('\r', '\n').split('\n')]
    while lines and not lines[-1]:
        lines.pop()
    return '\n'.join(lines)


def run_proc(cmd, env, timeout, cwd):
    t0 = time.time()
    try:
        p = subprocess.Popen(cmd, env=env, cwd=cwd, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                             stdin=subprocess.DEVNULL, start_new_session=not IS_WIN)
    except OSError as e:
        return Result('error', '', f'spawn failed: {e}', None, time.time() - t0)
    try:
        so, se = p.communicate(timeout=timeout)
    except subprocess.TimeoutExpired:
        # Kill the whole tree: Godot's console launcher leaves a child holding the pipes.
        if IS_WIN:
            subprocess.run(['taskkill', '/F', '/T', '/PID', str(p.pid)], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        else:
            os.killpg(p.pid, 9)
        try:
            so, _ = p.communicate(timeout=10)
        except subprocess.TimeoutExpired:
            p.kill()
            so = b''
        return Result('timeout', norm((so or b'').decode('utf-8', 'replace')), 'timeout', None, time.time() - t0)
    out = norm(so.decode('utf-8', 'replace'))
    err = se.decode('utf-8', 'replace')
    return Result('ok' if p.returncode == 0 else 'error', out, err, p.returncode, time.time() - t0)


def run_ref(t, lang, target):
    if target.build_error:
        return Result('error', '', target.build_error, None, 0)
    env = dict(t.env)
    if target.case:
        env['CROSSTEST_CASE'] = target.case
    r = run_proc(t.ref_cmd(lang, target), env, t.timeout, str(t.work))
    if lang == 'gd':
        lines = r.out.split('\n')
        if lines and lines[0].startswith('Godot Engine v'):
            lines = lines[1:]
            if lines and not lines[0]:
                lines = lines[1:]
        r.out = '\n'.join(lines)
        if 'SCRIPT ERROR' in r.err or 'ERROR:' in r.err or 'Parse Error' in r.err:
            r.status = 'error'
    return r


def run_lumen(t, lang, target, cfg_env):
    if target.build_error:
        return Result('error', '', target.build_error, None, 0)
    env = dict(t.env)
    env.update(cfg_env)
    env['LUMEN_TIMEOUT_MS'] = str(int(t.timeout * 1000))
    if target.case:
        env['CROSSTEST_CASE'] = target.case
    r = run_proc([t.lumen, target.path], env, t.timeout + 10, str(t.work))
    if r.status != 'timeout':
        rc = r.rc or 0
        if 'panicked at' in r.err or rc >= 0xC0000000 or rc < 0 or rc == 101 or 'has overflowed its stack' in r.err:
            r.status = 'crash'
        elif rc != 0 and 'script timed out' in r.err:
            r.status = 'timeout'
        elif rc == 0:
            r.status = 'ok'
    return r


# ---- C# batches ------------------------------------------------------------------------------

CS_ERR = re.compile(r'([A-Za-z0-9_]+)\.cs\(\d+,\d+\): error (CS\d+: .*?)(?: \[|$)')


def cs_build(t, slot, sources):
    """Build `sources` (case name -> C# program) into one assembly in work/cs/<slot>; returns
    case -> Target. Cases that do not compile get a Target with build_error set."""
    d = t.work / 'cs' / slot
    (d / 'src').mkdir(parents=True, exist_ok=True)
    for case, src in sources.items():
        (d / 'src' / f'{case}.cs').write_text(src.replace('namespace Prog;', f'namespace {case};', 1), encoding='utf-8')
    base = (ROOT / 'crates' / 'lumen-cil' / 'tests' / 'corpus' / 'Prog.csproj').read_text(encoding='utf-8')
    base = base.replace('<OutputType>Exe</OutputType>',
                        '<OutputType>Exe</OutputType><AssemblyName>app</AssemblyName><StartupObject>Dispatch</StartupObject>')
    failed = {}
    good = list(sources)
    for _ in range(4):
        cases = '\n'.join(f'      case "{c}": {c}.P.Main(); break;' for c in good)
        (d / 'Dispatch.cs').write_text(
            'static class Dispatch {\n  public static void Main() {\n'
            '    switch (System.Environment.GetEnvironmentVariable("CROSSTEST_CASE")) {\n'
            f'{cases}\n    }}\n  }}\n}}\n', encoding='utf-8')
        items = '\n'.join([f'    <Compile Include="src\\{c}.cs" />' for c in good] + ['    <Compile Include="Dispatch.cs" />'])
        proj = re.sub(r'<ItemGroup>.*?</ItemGroup>', lambda _: f'<ItemGroup>\n{items}\n  </ItemGroup>', base, flags=re.S)
        (d / 'app.csproj').write_text(proj, encoding='utf-8')
        r = run_proc([t.dotnet, 'build', 'app.csproj', '-c', 'Release', '-o', 'out', '--nologo', '-v:q', '-clp:NoSummary'],
                     t.env, 900, str(d))
        if r.status == 'ok':
            break
        bad = {}
        for m in CS_ERR.finditer(r.out + '\n' + r.err):
            if m.group(1) in sources:
                bad.setdefault(m.group(1), m.group(2))
        if not bad:
            msg = (r.out + r.err)[-2000:]
            return {c: Target(d / 'out' / 'app.dll', c, 'C# build failed: ' + msg) for c in sources}
        failed.update(bad)
        good = [c for c in good if c not in bad]
    dll = d / 'out' / 'app.dll'
    return {c: Target(dll, c, f'C# compile error: {failed[c]}' if c in failed else None) for c in sources}


# ---- execution -------------------------------------------------------------------------------

class Outcome:
    def __init__(self, src, ref, runs):
        self.src, self.ref, self.runs = src, ref, runs


def prepare(t, lang, sources, slot='p'):
    if lang == 'cs':
        built = cs_build(t, slot, {f'C{i}': s for i, s in enumerate(sources)})
        return [built[f'C{i}'] for i in range(len(sources))]
    out = []
    for i, s in enumerate(sources):
        d = t.work / 'run' / lang / slot / str(i)
        d.mkdir(parents=True, exist_ok=True)
        p = d / ('prog' + EXT[lang])
        p.write_text(s, encoding='utf-8', newline='\n')
        out.append(Target(p))
    return out


def execute(t, lang, sources, cfgs, slot='p', pool=None):
    """Run every source on the reference and, when the reference succeeds, on each config."""
    targets = prepare(t, lang, sources, slot)

    def one(i):
        ref = run_ref(t, lang, targets[i])
        runs = {}
        if ref.status == 'ok':
            for name, env in cfgs:
                r = run_lumen(t, lang, targets[i], env)
                if r.status == 'timeout' and kind_of(ref, r) and not getattr(t, 'no_confirm', False):
                    # Confirm a hang with a longer limit: the tree-walking tier can be 200x slower.
                    slow = copy.copy(t)
                    slow.timeout = t.timeout * 6
                    r2 = run_lumen(slow, lang, targets[i], env)
                    if r2.status != 'timeout':
                        r = r2
                runs[name] = r
        return Outcome(sources[i], ref, runs)

    own = pool is None
    pool = pool or cf.ThreadPoolExecutor(t.jobs)
    try:
        return list(pool.map(one, range(len(sources))))
    finally:
        if own:
            pool.shutdown()


def kind_of(ref, r):
    if ref.status != 'ok':
        return None
    if r.status == 'ok':
        return 'stdout' if r.out != ref.out else None
    if r.status == 'timeout' and ref.secs * 50 > r.secs:
        return None  # slow, not hung: the slower tiers run far behind the reference
    return r.status


def err_sig(r):
    for ln in r.err.splitlines():
        if 'panicked at' in ln:
            return ln.split('panicked at', 1)[1].strip()
    for ln in r.err.splitlines():
        ln = ln.strip()
        if ln:
            ln = re.sub(r'\S*prog\.\w+', 'PROG', ln)
            ln = re.sub(r'\b(on|in) [A-Za-z_]\w*\(\)', r'\1 FN()', ln)
            return re.sub(r'\d+', '#', ln)[:200]
    return ''


def findings(o):
    return {cfg: kind_of(o.ref, r) for cfg, r in o.runs.items() if kind_of(o.ref, r)}


# ---- minimizer -------------------------------------------------------------------------------

CONT = re.compile(r'^(\}\s*)?(else|elif|elseif|except|catch|finally)\b')
CLOSE = re.compile(r'^(\}[);,]*|end[);,]*)$')
# The generator's while-loop counters: removing one alone only makes the loop endless.
LOOP_INC = re.compile(r'^(i\d+ \+= 1|i\d+\+\+;|(i\d+) = \2 \+ 1)$')
# Dropping a lone 'return' makes a function return null/undefined/None, whose meaning (in a sort
# comparator, say) differs between languages more than it shows a bug.
KEEP = re.compile(r'^return\b')


def indent(s):
    return len(s) - len(s.lstrip(' \t'))


def blocks(lines):
    """For every line, the span it heads: the line, its deeper-indented body, else-style
    continuations and, unless it is itself a continuation, the closing `}`/`end`."""
    n = len(lines)
    res = []
    for i, ln in enumerate(lines):
        s = ln.strip()
        if not s:
            continue
        ind = indent(ln)
        cont = bool(CONT.match(s))
        j = i + 1
        while True:
            while j < n and (not lines[j].strip() or indent(lines[j]) > ind):
                j += 1
            if j < n and indent(lines[j]) == ind and CONT.match(lines[j].strip()):
                j += 1
                continue
            if not cont and j < n and indent(lines[j]) == ind and CLOSE.match(lines[j].strip()):
                j += 1
            break
        if CLOSE.match(s):
            continue
        while j > i + 1 and not lines[j - 1].strip():
            j -= 1
        res.append((i, j))
    return res


def minimize(t, lang, src, cfg, cfg_env, kind, sig, pool, slot, max_tests=1500, max_secs=1200, base_secs=None):
    t = copy.copy(t)
    t.no_confirm = True
    if base_secs is not None and kind != 'timeout':
        t.timeout = min(t.timeout, max(3.0, 4 * base_secs))
    cache = {}
    t0 = time.time()
    tests = 0

    def check(cands):
        nonlocal tests
        todo = [c for c in dict.fromkeys(cands) if c not in cache]
        if todo:
            outs = execute(t, lang, todo, [(cfg, cfg_env)], slot=slot, pool=pool)
            for c, o in zip(todo, outs):
                ok = False
                if o.ref.status == 'ok':
                    r = o.runs[cfg]
                    ok = kind_of(o.ref, r) == kind and (kind not in ('error', 'crash') or err_sig(r) == sig)
                cache[c] = ok
            tests += len(todo)
        return [cache[c] for c in cands]

    def removable(lines):
        return [b for b in blocks(lines)
                if not (b[1] == b[0] + 1 and (LOOP_INC.match(lines[b[0]].strip()) or KEEP.match(lines[b[0]].strip())))]

    def budget_left():
        return tests < max_tests and time.time() - t0 < max_secs

    lines = src.split('\n')
    while lines and not lines[-1]:
        lines.pop()
    # Coarse pass: drop runs of consecutive outermost blocks (whole functions, main's statements).
    for depth in (0, 1):
        gran = 8
        while gran >= 1 and budget_left():
            bl = removable(lines)
            levels = sorted(set(indent(lines[a]) for a, _ in bl))
            if depth >= len(levels):
                break
            units = [b for b in bl if indent(lines[b[0]]) == levels[depth]]
            if len(units) < 2:
                break
            size = max(1, len(units) // gran)
            spans = [(units[i][0], units[min(i + size, len(units)) - 1][1]) for i in range(0, len(units), size)]
            spans = [s for s in spans if not any(KEEP.match(lines[j].strip()) and indent(lines[j]) == levels[depth] for j in range(*s))]
            spans.sort(key=lambda s: s[0] - s[1])
            hit = None
            for k in range(0, len(spans), max(2, t.jobs)):
                part = spans[k:k + max(2, t.jobs)]
                res = check(['\n'.join(lines[:a] + lines[b:]) + '\n' for a, b in part])
                hit = next((part[i] for i, ok in enumerate(res) if ok), None)
                if hit or not budget_left():
                    break
            if hit:
                lines = lines[:hit[0]] + lines[hit[1]:]
            else:
                gran //= 2
    changed = True
    while changed and budget_left():
        changed = False
        pos = 0
        while budget_left():
            bl = [b for b in removable(lines) if b[0] >= pos]
            if not bl:
                break
            batch = bl[:max(2, t.jobs)]
            cands = ['\n'.join(lines[:a] + lines[b:]) + '\n' for a, b in batch]
            res = check(cands)
            hit = next((k for k, ok in enumerate(res) if ok), None)
            if hit is None:
                pos = batch[-1][0] + 1
                continue
            a, b = batch[hit]
            lines = lines[:a] + lines[b:]
            pos = a
            changed = True
    return '\n'.join(lines) + '\n', tests


# ---- signatures, records, corpus -------------------------------------------------------------

KIND_LABEL = {'stdout': 'wrong-output', 'error': 'lumen-error', 'timeout': 'timeout'}


def kind_label(kind, r):
    if kind == 'crash':
        return 'crash: ' + (err_sig(r) or f'exit {r.rc}')
    return KIND_LABEL[kind]


def signature(lang, o):
    """(lang, diverging configs, kind): wrong-output | lumen-error | crash: <first message line> | timeout."""
    f = findings(o)
    kinds = sorted(set(kind_label(k, o.runs[c]) for c, k in f.items()))
    return (lang, tuple(sorted(f)), ' + '.join(kinds))


def sig_id(sig):
    return hashlib.sha1(repr(sig).encode()).hexdigest()[:10]


_INFO = {}


def cached(key, fn):
    if key not in _INFO:
        try:
            _INFO[key] = fn()
        except Exception as e:  # noqa: BLE001 - a missing tool only loses metadata
            _INFO[key] = f'unknown ({e})'
    return _INFO[key]


def first_line(cmd, cwd=None):
    p = subprocess.run(cmd, capture_output=True, timeout=60, cwd=cwd, stdin=subprocess.DEVNULL)
    text = (p.stdout or p.stderr).decode('utf-8', 'replace').strip()
    return text.splitlines()[0] if text else ''


def ref_info(t, lang):
    def version():
        if lang == 'js':
            return 'node ' + first_line([t.node, '--version'])
        if lang == 'py':
            return first_line([t.python, '--version'])
        if lang == 'luau':
            return 'Luau CLI (' + Path(t.luau).name + ')'
        if lang == 'gd':
            return 'Godot ' + first_line([t.godot, '--headless', '--version'])
        return '.NET SDK ' + first_line([t.dotnet, '--version'])
    return cached(('ref', lang), version)


def lumen_info(t):
    def info():
        commit = first_line(['git', 'rev-parse', 'HEAD'], cwd=ROOT)
        dirty = bool(first_line(['git', 'status', '--porcelain', '--untracked-files=no'], cwd=ROOT))
        st = os.stat(t.lumen)
        return {'binary': Path(t.lumen).name, 'version': first_line([t.lumen, '--version']),
                'binary_mtime': time.strftime('%Y-%m-%dT%H:%M:%S', time.localtime(st.st_mtime)),
                'git_commit': commit + (' (dirty tree)' if dirty else ''), 'git_branch': first_line(['git', 'rev-parse', '--abbrev-ref', 'HEAD'], cwd=ROOT)}
    return cached('lumen', info)


def origin_text(origin):
    if 'seed' in origin:
        dis = ''.join(f' --disable {d}' for d in origin.get('disable') or [])
        return f'gen.py seed {origin["seed"]} (crosstest.py gen --lang {origin["lang"]} --seed {origin["seed"]}{dis})'
    if 'template' in origin:
        return f'template {origin["template"]} N={origin["depth"]} ITERS={origin["iters"]}'
    return f'file {origin.get("file", "?")}'


def portable(cmd):
    out = [Path(cmd[0]).name]
    for a in cmd[1:]:
        a = str(a)
        out.append(Path(a).relative_to(ROOT).as_posix() if a.startswith(str(ROOT)) else a)
    return out


def record(t, lang, o, origin, sig, count, path):
    cfg_env = dict(configs(lang))
    first = sig[1][0]
    rel = path.relative_to(ROOT).as_posix()
    return {
        'signature': {'lang': sig[0], 'configs': list(sig[1]), 'kind': sig[2]},
        'id': path.stem,
        'count': count,
        'origin': origin,
        'diverging': {c: {'env': cfg_env[c], 'status': o.runs[c].status, 'kind': findings(o)[c],
                          'stdout': o.runs[c].out.split('\n')[:40], 'stderr': err_sig(o.runs[c])}
                      for c in sig[1]},
        'reference': {'runtime': ref_info(t, lang), 'command': portable(t.ref_cmd(lang, Target('<file>'))),
                      'stdout': o.ref.out.split('\n')[:40]},
        'lumen': lumen_info(t),
        'first_config': first,
        'repro': f'python3 -B scripts/crosstest/crosstest.py repro {rel}',
        'updated': time.strftime('%Y-%m-%dT%H:%M:%S'),
    }


def header(lang, rec):
    c = COMMENT[lang]
    first = rec['first_config']
    d = rec['diverging'][first]
    env = ' '.join(f'{k}={v}' for k, v in d['env'].items()) or '(no LUMEN_* variables)'
    lines = [f'{c} crosstest: {rec["signature"]["kind"]} on {", ".join(rec["signature"]["configs"])} ({rec["count"]} program(s) seen)',
             f'{c} origin: {origin_text(rec["origin"])}',
             f'{c} config {first}: {env}',
             f'{c} reference: {rec["reference"]["runtime"]}',
             f'{c} lumen: {rec["lumen"]["version"]}, tree {rec["lumen"]["git_commit"]}, binary built {rec["lumen"]["binary_mtime"]}',
             f'{c} repro: {rec["repro"]}',
             f'{c} expected (reference):']
    lines += [f'{c} | {ln}' for ln in rec['reference']['stdout'][:30]]
    lines.append(f'{c} actual ({first}, {d["status"]}):')
    lines += [f'{c} | {ln}' for ln in d['stdout'][:30]]
    if d['status'] != 'ok' and d['stderr']:
        lines.append(f'{c} stderr ({first}): {d["stderr"]}')
    return '\n'.join(lines) + '\n'


def strip_header(lang, src):
    c = COMMENT[lang] + ' '
    lines = src.split('\n')
    i = 0
    if lines and lines[0].startswith(c + 'crosstest:'):
        while i < len(lines) and lines[i].startswith(c):
            i += 1
    return '\n'.join(lines[i:])


def archive(t, lang, o, origin, count):
    """Store the example of o's signature: one file pair per signature, the smallest example kept,
    the count accumulated. Files are overwritten in place."""
    sig = signature(lang, o)
    d = CORPUS / lang
    d.mkdir(parents=True, exist_ok=True)
    sid = sig_id(sig)
    path, side = d / f'{sid}{EXT[lang]}', d / f'{sid}.json'
    body = strip_header(lang, o.src)
    total = count
    if side.exists():
        old = json.loads(side.read_text(encoding='utf-8'))
        total += old.get('count', 0)
        old_body = strip_header(lang, path.read_text(encoding='utf-8')) if path.exists() else None
        if old_body is not None and len(old_body.splitlines()) <= len(body.splitlines()):
            old['count'] = total
            old['updated'] = time.strftime('%Y-%m-%dT%H:%M:%S')
            side.write_text(json.dumps(old, indent=2) + '\n', encoding='utf-8', newline='\n')
            path.write_text(header(lang, old) + old_body, encoding='utf-8', newline='\n')
            return path, old
    rec = record(t, lang, o, origin, sig, total, path)
    side.write_text(json.dumps(rec, indent=2) + '\n', encoding='utf-8', newline='\n')
    path.write_text(header(lang, rec) + body, encoding='utf-8', newline='\n')
    return path, rec


# ---- run report ------------------------------------------------------------------------------

class Report:
    def __init__(self, cmd, argv):
        self.cmd, self.argv = cmd, argv
        self.langs = {}          # lang -> {'programs', 'ref_fail', 'diverging', 'per_config': {cfg: n}}
        self.sigs = []           # dicts: sig, count, path, src, rec, raw

    def lang(self, lg):
        return self.langs.setdefault(lg, {'programs': 0, 'ref_fail': 0, 'diverging': 0, 'per_config': {}})

    def add_outcomes(self, lg, outs, cfgs):
        s = self.lang(lg)
        for c, _ in cfgs:
            s['per_config'].setdefault(c, 0)
        for o in outs:
            s['programs'] += 1
            if o.ref.status != 'ok':
                s['ref_fail'] += 1
            elif findings(o):
                s['diverging'] += 1
                for c in findings(o):
                    s['per_config'][c] += 1

    def write(self, t):
        out = [f'# crosstest report', '',
               f'Command: `crosstest.py {" ".join(self.argv)}`  ',
               f'Finished: {time.strftime("%Y-%m-%d %H:%M:%S")}  ',
               f'Lumen: {lumen_info(t)["version"]}, tree {lumen_info(t)["git_commit"]}, binary `{t.lumen}`', '',
               '## Totals', '', '| language | reference | programs | reference failures | diverging | per config |',
               '|---|---|---|---|---|---|']
        for lg, s in self.langs.items():
            pc = ', '.join(f'{c} {n}' for c, n in s['per_config'].items())
            out.append(f'| {lg} | {ref_info(t, lg)} | {s["programs"]} | {s["ref_fail"]} | {s["diverging"]} | {pc} |')
        out += ['', f'## Signatures ({len(self.sigs)})', '']
        if not self.sigs:
            out.append('No divergences.')
        for e in sorted(self.sigs, key=lambda e: -e['count']):
            lg, cfgs, kind = e['sig']
            out += [f'### {lg}: {kind} on {", ".join(cfgs)}', '',
                    f'{e["count"]} program(s) in this run. Example: {e.get("origin_text", "")}  ']
            if e.get('path'):
                rel = Path(e['path']).relative_to(ROOT).as_posix()
                out += [f'Archived: `{rel}`  ', f'Repro: `python3 -B scripts/crosstest/crosstest.py repro {rel}`', '']
            else:
                out += [f'Raw program: `{e["raw"]}` (not minimized)', '']
            if e.get('src'):
                fence = {'js': 'js', 'py': 'python', 'luau': 'lua', 'gd': 'gdscript', 'cs': 'csharp'}[lg]
                out += [f'```{fence}', e['src'].rstrip('\n'), '```', '']
            if e.get('expected') is not None:
                out += ['Expected (reference):', '```', '\n'.join(e['expected'][:30]), '```',
                        f'Actual ({e["first"]}, {e["status"]}):', '```', '\n'.join(e['actual'][:30]) + (f'\n{e["stderr"]}' if e.get('stderr') else ''), '```', '']
        p = ROOT / 'tests' / 'crosstest' / 'report.md'
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text('\n'.join(out) + '\n', encoding='utf-8', newline='\n')
        print(f'report: {p}')


# ---- triage ----------------------------------------------------------------------------------

def save_raw(t, lang, tag, src):
    d = t.work / 'findings' / lang
    d.mkdir(parents=True, exist_ok=True)
    p = d / f'{tag}{EXT[lang]}'
    p.write_text(src, encoding='utf-8', newline='\n')
    return p


def triage(t, lang, items, cfgs, pool, args, label, report):
    """items: (tag, Outcome, origin) with findings. Buckets them by signature, minimizes the
    smallest of each bucket and archives it (one file per signature)."""
    buckets = {}
    for tag, o, origin in items:
        buckets.setdefault(signature(lang, o), []).append((tag, o, origin))
    archived = []
    order = [n for n, _ in cfgs]
    for sig, members in sorted(buckets.items(), key=lambda kv: -len(kv[1])):
        members.sort(key=lambda m: len(m[1].src))
        tag, o, origin = members[0]
        raw = save_raw(t, lang, tag, o.src)
        entry = {'sig': sig, 'count': len(members), 'raw': str(raw), 'origin_text': origin_text(origin)}
        report.sigs.append(entry)
        print(f'  [{label} {lang}] {len(members)} program(s): {sig[2]} on {", ".join(sig[1])}  (e.g. {raw})', flush=True)
        if args.no_minimize:
            continue
        for tag, o, origin in members[:args.per_bucket]:
            f = findings(o)
            first = min(f, key=order.index)
            kind = f[first]
            base = max([o.ref.secs] + [r.secs for r in o.runs.values()])
            small, n = minimize(t, lang, o.src, first, dict(cfgs)[first], kind, err_sig(o.runs[first]), pool,
                                slot='m', max_tests=args.max_tests, base_secs=base)
            fin = execute(t, lang, [small], cfgs, slot='m', pool=pool)[0]
            if not findings(fin):
                print(f'    minimized program no longer diverges ({n} tests); kept raw {raw}', flush=True)
                continue
            fsig = signature(lang, fin)
            ff = findings(fin)
            ffirst = min(ff, key=order.index)
            entry.update(src=small, first=ffirst, status=fin.runs[ffirst].status, expected=fin.ref.out.split('\n'),
                         actual=fin.runs[ffirst].out.split('\n'),
                         stderr=err_sig(fin.runs[ffirst]) if fin.runs[ffirst].status != 'ok' else '')
            if fsig != sig:
                print(f'    minimized program diverges as: {fsig[2]} on {", ".join(fsig[1])}', flush=True)
            if args.no_archive:
                p = save_raw(t, lang, tag + '-min', small)
            else:
                p, _ = archive(t, lang, fin, origin, len(members))
                entry['path'] = str(p)
            archived.append(p)
            print(f'    minimized in {n} tests: {len(small.splitlines())} lines -> {p}', flush=True)
    return archived


# ---- commands --------------------------------------------------------------------------------

def langs_of(arg):
    return gen.LANGS if arg == 'all' else arg.split(',')


def cmd_fuzz(t, args, report):
    langs = langs_of(args.lang)
    pool = cf.ThreadPoolExecutor(t.jobs)
    per_lang = {lg: [] for lg in langs}
    for i in range(args.count):
        lg = langs[i % len(langs)]
        per_lang[lg].append(args.seed * 100000 + i)
    totals = {}
    for lg in langs:
        cfgs = configs(lg, args.configs)
        seeds = per_lang[lg]
        hits, reffail = [], []
        t0 = time.time()
        chunk = args.chunk if lg != 'cs' else max(args.chunk, 150)
        for k in range(0, len(seeds), chunk):
            part = seeds[k:k + chunk]
            srcs = [render.render(gen.generate(s, lg, args.disable)) for s in part]
            outs = execute(t, lg, srcs, cfgs, slot=f'f{k // chunk % 2}', pool=pool)
            report.add_outcomes(lg, outs, cfgs)
            for s, o in zip(part, outs):
                if o.ref.status != 'ok':
                    reffail.append((s, o))
                elif findings(o):
                    hits.append((f'seed{s}', o, {'seed': s, 'lang': lg, 'disable': args.disable}))
            print(f'[fuzz {lg}] {min(k + chunk, len(seeds))}/{len(seeds)} programs, {len(hits)} diverging, '
                  f'{len(reffail)} reference failures, {time.time() - t0:.0f}s', flush=True)
        for s, o in reffail[:5]:
            p = save_raw(t, lg, f'reffail-seed{s}', o.src)
            print(f'  reference failed ({o.ref.status}): {p}: {err_sig(o.ref)[:160]}')
        archived = triage(t, lg, hits, cfgs, pool, args, 'fuzz', report) if hits else []
        totals[lg] = (len(seeds), len(hits), len(reffail), len(archived))
    pool.shutdown()
    print('summary:')
    for lg, (n, h, rf, ar) in totals.items():
        print(f'  {lg}: {n} programs, {h} diverging, {rf} reference failures, {ar} archived')


def load_templates(lang):
    out = []
    for p in sorted(TEMPLATES.glob('*' + EXT[lang])):
        src = p.read_text(encoding='utf-8')
        first = src.split('\n', 1)[0]
        m = re.search(r'crosstest-stress:\s*depths=([\d,]+)\s+iters=(\d+)', first)
        if not m:
            continue
        out.append((p.stem, [int(x) for x in m.group(1).split(',')], int(m.group(2)), src))
    return out


def cmd_stress(t, args, report):
    pool = cf.ThreadPoolExecutor(t.jobs)
    bad_total = 0
    for lg in langs_of(args.lang):
        cfgs = configs(lg, args.configs)
        metas, srcs = [], []
        for name, depths, iters, src in load_templates(lg):
            for dep in depths:
                metas.append((f'{name}-n{dep}', {'template': name, 'depth': dep, 'iters': iters}))
                srcs.append(src.replace('__N__', str(dep)).replace('__ITERS__', str(iters)))
        if not srcs:
            continue
        t0 = time.time()
        outs = execute(t, lg, srcs, cfgs, slot='s', pool=pool)
        report.add_outcomes(lg, outs, cfgs)
        hits = []
        for (tag, origin), o in zip(metas, outs):
            if o.ref.status != 'ok':
                print(f'  [stress {lg}] {tag}: reference failed ({o.ref.status}): {err_sig(o.ref)[:200]}')
            elif findings(o):
                hits.append((tag, o, origin))
                print(f'  [stress {lg}] {tag}: ' + ', '.join(f'{c}={k}' for c, k in sorted(findings(o).items())))
        print(f'[stress {lg}] {len(srcs)} programs, {len(hits)} diverging, {time.time() - t0:.0f}s', flush=True)
        bad_total += len(hits)
        if hits:
            triage(t, lg, hits, cfgs, pool, args, 'stress', report)
    pool.shutdown()
    return 1 if bad_total else 0


def cmd_replay(t, args, report):
    pool = cf.ThreadPoolExecutor(t.jobs)
    still = fixed = broken = 0
    for lg in langs_of(args.lang):
        files = sorted((CORPUS / lg).glob('*' + EXT[lg])) if (CORPUS / lg).exists() else []
        if not files:
            continue
        cfgs = configs(lg, args.configs)
        outs = execute(t, lg, [f.read_text(encoding='utf-8') for f in files], cfgs, slot='r', pool=pool)
        for f, o in zip(files, outs):
            rel = f.relative_to(ROOT).as_posix()
            if o.ref.status != 'ok':
                broken += 1
                print(f'REF-FAIL  {rel}: {err_sig(o.ref)[:160]}')
            elif findings(o):
                still += 1
                print(f'DIVERGES  {rel}: ' + ', '.join(f'{c}={k}' for c, k in sorted(findings(o).items())))
            else:
                fixed += 1
                print(f'passes    {rel}')
    pool.shutdown()
    print(f'replay: {still} still diverge, {fixed} pass, {broken} reference failures')
    return 1 if still or broken else 0


def cmd_repro(t, args, report):
    """Rerun files on the reference and every config; print status, time and a diff per divergence."""
    import difflib
    pool = cf.ThreadPoolExecutor(t.jobs)
    bad = 0
    for f in args.files:
        lg = LANG_OF_EXT[Path(f).suffix]
        cfgs = configs(lg, args.configs)
        o = execute(t, lg, [Path(f).read_text(encoding='utf-8')], cfgs, slot='c', pool=pool)[0]
        print(f'{f}: reference ({ref_info(t, lg)}) {o.ref.status} {o.ref.secs:.2f}s {err_sig(o.ref)[:200] if o.ref.status != "ok" else ""}')
        for cfg, r in o.runs.items():
            k = kind_of(o.ref, r)
            bad += bool(k)
            env = ' '.join(f'{a}={b}' for a, b in dict(cfgs)[cfg].items())
            print(f'  {cfg:11} {r.status:8} {r.secs:6.2f}s {kind_label(k, r) if k else "same"}  [{env}]')
            if k == 'stdout' or (k and r.out != o.ref.out):
                diff = difflib.unified_diff(o.ref.out.split('\n'), r.out.split('\n'), 'reference', cfg, lineterm='', n=1)
                for ln in list(diff)[:args.diff_lines]:
                    print('      ' + ln)
            if k and r.status != 'ok':
                print('      stderr: ' + err_sig(r)[:300])
    pool.shutdown()
    return 1 if bad else 0


def cmd_minimize(t, args, report):
    """Minimize and archive the divergences of given files (e.g. raw findings)."""
    pool = cf.ThreadPoolExecutor(t.jobs)
    for f in args.files:
        lg = LANG_OF_EXT[Path(f).suffix]
        cfgs = configs(lg, args.configs)
        src = Path(f).read_text(encoding='utf-8')
        o = execute(t, lg, [src], cfgs, slot='c', pool=pool)[0]
        report.add_outcomes(lg, [o], cfgs)
        if o.ref.status != 'ok' or not findings(o):
            print(f'{f}: no divergence (reference {o.ref.status})')
            continue
        origin, count = {'file': f}, 1
        m = re.match(r'seed(\d+)', Path(f).stem)
        side = Path(f).with_suffix('.json')
        if side.exists():
            old = json.loads(side.read_text(encoding='utf-8'))
            origin, count = old.get('origin', origin), old.get('count', 1)
        elif m:
            origin = {'seed': int(m.group(1)), 'lang': lg}
        triage(t, lg, [(Path(f).stem, o, origin)] * count, cfgs, pool, args, 'minimize', report)
    pool.shutdown()


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    sub = ap.add_subparsers(dest='cmd', required=True)
    common = argparse.ArgumentParser(add_help=False)
    common.add_argument('--lang', default='all', help='js|py|luau|gd|cs|all or a comma list')
    common.add_argument('--jobs', type=int, default=max(1, (os.cpu_count() or 2) // 2))
    common.add_argument('--timeout', type=float, default=30.0, help='seconds per run')
    common.add_argument('--lumen', help='lumen-cli binary (else $CROSSTEST_LUMEN, else target/{fast,release,debug})')
    common.add_argument('--work', help='scratch dir (else $CROSSTEST_WORK, else <tmp>/lumen-crosstest)')
    common.add_argument('--configs', type=lambda s: s.split(','), help='only these Lumen configs')
    common.add_argument('--no-minimize', action='store_true')
    common.add_argument('--no-archive', action='store_true', help='write minimized findings to the work dir only')
    common.add_argument('--per-bucket', type=int, default=1, help='programs minimized per distinct divergence')
    common.add_argument('--max-tests', type=int, default=1500, help='minimizer budget per finding')
    common.add_argument('--no-report', action='store_true', help='do not rewrite tests/crosstest/report.md')
    f = sub.add_parser('fuzz', parents=[common])
    f.add_argument('--seed', type=int, default=1)
    f.add_argument('--count', type=int, default=100)
    f.add_argument('--chunk', type=int, default=96)
    f.add_argument('--disable', action='append', default=[], choices=['class'], help='generator feature to leave out')
    sub.add_parser('stress', parents=[common])
    sub.add_parser('replay', parents=[common])
    for name in ('repro', 'check'):
        ck = sub.add_parser(name, parents=[common], help='rerun files on the reference and every config, with diffs')
        ck.add_argument('files', nargs='+')
        ck.add_argument('--diff-lines', type=int, default=40)
    mn = sub.add_parser('minimize', parents=[common], help='minimize and archive divergent files')
    mn.add_argument('files', nargs='+')
    g = sub.add_parser('gen', parents=[common], help='print one generated program')
    g.add_argument('--seed', type=int, default=1)
    g.add_argument('--disable', action='append', default=[], choices=['class'])
    args = ap.parse_args()
    if args.cmd == 'gen':
        if args.lang == 'all':
            args.lang = 'js'
        sys.stdout.write(render.render(gen.generate(args.seed, args.lang, args.disable)))
        return 0
    t = Tools(args)
    report = Report(args.cmd, sys.argv[1:])
    cmds = {'fuzz': cmd_fuzz, 'stress': cmd_stress, 'replay': cmd_replay, 'repro': cmd_repro, 'check': cmd_repro,
            'minimize': cmd_minimize}
    rc = cmds[args.cmd](t, args, report) or 0
    if args.cmd in ('fuzz', 'stress') and not args.no_report:
        report.write(t)
    return rc


if __name__ == '__main__':
    sys.exit(main())
