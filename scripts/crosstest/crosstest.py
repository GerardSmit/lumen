#!/usr/bin/env python3
"""Cross-language differential stress/fuzz harness: runs the same program on every Lumen tier and on
the reference runtime (node, CPython, Luau, Godot, .NET) and compares stdout. See README.md."""

import argparse
import concurrent.futures as cf
import copy
import hashlib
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
                runs[name] = run_lumen(t, lang, targets[i], env)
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
        res.append((i, j))
    return res


def minimize(t, lang, src, cfg, cfg_env, kind, sig, pool, slot, max_tests=1500, max_secs=1200, base_secs=None):
    if base_secs is not None and kind != 'timeout':
        t = copy.copy(t)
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


# ---- corpus ----------------------------------------------------------------------------------

def header(lang, o, diverging):
    c = COMMENT[lang]
    first = diverging[0]
    r = o.runs[first]
    kinds = sorted(set(k for _, k in diverging_kinds(o)))
    lines = [f'{c} crosstest: {lang} {"/".join(kinds)} divergence; diverging configs: {", ".join(diverging)}',
             f'{c} expected (reference):']
    lines += [f'{c} | {ln}' for ln in o.ref.out.split('\n')[:30]]
    lines.append(f'{c} actual ({first}, {r.status}):')
    lines += [f'{c} | {ln}' for ln in r.out.split('\n')[:30]]
    sig = err_sig(r)
    if r.status != 'ok' and sig:
        lines.append(f'{c} stderr ({first}): {sig}')
    return '\n'.join(lines) + '\n'


def diverging_kinds(o):
    return sorted(findings(o).items())


def archive(lang, o):
    diverging = [c for c, _ in diverging_kinds(o)]
    body = o.src
    h = hashlib.sha1(body.encode()).hexdigest()[:10]
    d = CORPUS / lang
    d.mkdir(parents=True, exist_ok=True)
    p = d / f'{h}{EXT[lang]}'
    p.write_text(header(lang, o, diverging) + body, encoding='utf-8', newline='\n')
    return p


# ---- reporting / triage ----------------------------------------------------------------------

def save_raw(t, lang, tag, src):
    d = t.work / 'findings' / lang
    d.mkdir(parents=True, exist_ok=True)
    p = d / f'{tag}{EXT[lang]}'
    p.write_text(src, encoding='utf-8', newline='\n')
    return p


def triage(t, lang, items, cfgs, pool, args, label):
    """items: list of (tag, Outcome) with findings. Minimizes one per bucket and archives."""
    buckets = {}
    for tag, o in items:
        f = findings(o)
        first = min(f, key=lambda c: [n for n, _ in cfgs].index(c))
        r = o.runs[first]
        key = (tuple(sorted(f)), f[first], err_sig(r) if f[first] in ('error', 'crash') else '')
        buckets.setdefault(key, []).append((tag, o, first))
    archived = []
    for key, members in sorted(buckets.items(), key=lambda kv: -len(kv[1])):
        tag, o, first = members[0]
        raw = save_raw(t, lang, tag, o.src)
        kind = key[1]
        print(f'  [{label} {lang}] {len(members)} program(s): {kind} on {", ".join(key[0])}  (e.g. {raw})', flush=True)
        if args.no_minimize:
            continue
        for tag, o, first in members[:args.per_bucket]:
            env = dict(cfgs)[first]
            sig = err_sig(o.runs[first])
            base = max([o.ref.secs] + [r.secs for r in o.runs.values()])
            small, n = minimize(t, lang, o.src, first, env, kind, sig, pool, slot='m',
                                max_tests=args.max_tests, base_secs=base)
            fin = execute(t, lang, [small], cfgs, slot='m', pool=pool)[0]
            if not findings(fin):
                print(f'    minimized program no longer diverges ({n} tests); kept raw {raw}', flush=True)
                continue
            if args.no_archive:
                p = save_raw(t, lang, tag + '-min', small)
            else:
                p = archive(lang, fin)
            archived.append(p)
            print(f'    minimized in {n} tests: {len(small.splitlines())} lines -> {p}', flush=True)
    return archived


# ---- commands --------------------------------------------------------------------------------

def langs_of(arg):
    return gen.LANGS if arg == 'all' else arg.split(',')


def cmd_fuzz(t, args):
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
            srcs = [render.render(gen.generate(s, lg)) for s in part]
            outs = execute(t, lg, srcs, cfgs, slot=f'f{k // chunk % 2}', pool=pool)
            for s, o in zip(part, outs):
                if o.ref.status != 'ok':
                    reffail.append((s, o))
                elif findings(o):
                    hits.append((f'seed{s}', o))
            print(f'[fuzz {lg}] {min(k + chunk, len(seeds))}/{len(seeds)} programs, {len(hits)} diverging, '
                  f'{len(reffail)} reference failures, {time.time() - t0:.0f}s', flush=True)
        for s, o in reffail[:5]:
            p = save_raw(t, lg, f'reffail-seed{s}', o.src)
            print(f'  reference failed ({o.ref.status}): {p}: {err_sig(o.ref)[:160]}')
        archived = triage(t, lg, hits, cfgs, pool, args, 'fuzz') if hits else []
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


def cmd_stress(t, args):
    pool = cf.ThreadPoolExecutor(t.jobs)
    bad_total = 0
    for lg in langs_of(args.lang):
        cfgs = configs(lg, args.configs)
        tags, srcs = [], []
        for name, depths, iters, src in load_templates(lg):
            for dep in depths:
                tags.append(f'{name}-n{dep}')
                srcs.append(src.replace('__N__', str(dep)).replace('__ITERS__', str(iters)))
        if not srcs:
            continue
        t0 = time.time()
        outs = execute(t, lg, srcs, cfgs, slot='s', pool=pool)
        hits = []
        for tag, o in zip(tags, outs):
            if o.ref.status != 'ok':
                print(f'  [stress {lg}] {tag}: reference failed ({o.ref.status}): {err_sig(o.ref)[:200]}')
            elif findings(o):
                hits.append((tag, o))
                print(f'  [stress {lg}] {tag}: ' + ', '.join(f'{c}={k}' for c, k in sorted(findings(o).items())))
        print(f'[stress {lg}] {len(srcs)} programs, {len(hits)} diverging, {time.time() - t0:.0f}s', flush=True)
        bad_total += len(hits)
        if hits:
            triage(t, lg, hits, cfgs, pool, args, 'stress')
    pool.shutdown()
    return 1 if bad_total else 0


def cmd_replay(t, args):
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


def cmd_check(t, args):
    """Run files on the reference and every config; print status, time and the first difference."""
    pool = cf.ThreadPoolExecutor(t.jobs)
    bad = 0
    for f in args.files:
        lg = LANG_OF_EXT[Path(f).suffix]
        cfgs = configs(lg, args.configs)
        o = execute(t, lg, [Path(f).read_text(encoding='utf-8')], cfgs, slot='c', pool=pool)[0]
        print(f'{f}: reference {o.ref.status} {o.ref.secs:.2f}s {err_sig(o.ref)[:200] if o.ref.status != "ok" else ""}')
        for cfg, r in o.runs.items():
            k = kind_of(o.ref, r)
            bad += bool(k)
            line = f'  {cfg:11} {r.status:8} {r.secs:6.2f}s {k or ""}'
            if k == 'stdout':
                a, b = o.ref.out.split('\n'), r.out.split('\n')
                i = next((i for i in range(max(len(a), len(b))) if (a[i:i + 1] or ['<end>']) != (b[i:i + 1] or ['<end>'])), 0)
                line += f'  line {i + 1}: expected {(a[i:i + 1] or ["<end>"])[0]!r}, got {(b[i:i + 1] or ["<end>"])[0]!r}'
            elif k:
                line += '  ' + err_sig(r)[:200]
            print(line)
    pool.shutdown()
    return 1 if bad else 0


def cmd_minimize(t, args):
    """Minimize and archive the divergences of given files (e.g. raw findings)."""
    pool = cf.ThreadPoolExecutor(t.jobs)
    for f in args.files:
        lg = LANG_OF_EXT[Path(f).suffix]
        cfgs = configs(lg, args.configs)
        o = execute(t, lg, [Path(f).read_text(encoding='utf-8')], cfgs, slot='c', pool=pool)[0]
        if o.ref.status != 'ok' or not findings(o):
            print(f'{f}: no divergence (reference {o.ref.status})')
            continue
        triage(t, lg, [(Path(f).stem, o)], cfgs, pool, args, 'minimize')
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
    f = sub.add_parser('fuzz', parents=[common])
    f.add_argument('--seed', type=int, default=1)
    f.add_argument('--count', type=int, default=100)
    f.add_argument('--chunk', type=int, default=96)
    sub.add_parser('stress', parents=[common])
    sub.add_parser('replay', parents=[common])
    ck = sub.add_parser('check', parents=[common], help='run files on the reference and every config')
    ck.add_argument('files', nargs='+')
    mn = sub.add_parser('minimize', parents=[common], help='minimize and archive divergent files')
    mn.add_argument('files', nargs='+')
    g = sub.add_parser('gen', parents=[common], help='print one generated program')
    g.add_argument('--seed', type=int, default=1)
    args = ap.parse_args()
    if args.cmd == 'gen':
        if args.lang == 'all':
            args.lang = 'js'
        sys.stdout.write(render.render(gen.generate(args.seed, args.lang)))
        return 0
    t = Tools(args)
    return {'fuzz': cmd_fuzz, 'stress': cmd_stress, 'replay': cmd_replay, 'check': cmd_check, 'minimize': cmd_minimize}[args.cmd](t, args) or 0


if __name__ == '__main__':
    sys.exit(main())
