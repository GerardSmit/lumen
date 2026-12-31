"""Compile ordinary programs of every frontend to standalone native code and compare each with its hosted run.

Hosted mode (the default) builds the target runtime archive once for this machine, compiles every
selected program with `lumen-cli compile --backend llvm --llvm-dynamic`, links it with
programs/driver.c and the archive, runs it with a timeout and compares stdout and the exit class
with `lumen-cli <program>`. The hosted run is the oracle. A recorded .out file is only checked
against it and reported. Each result is pass, compile-refused, link-error, crash, timeout or
mismatch (skipped when no oracle can exist). Corpora are discovered unchanged, the acceptance
programs live in programs/<language>/. The probes (probes.py) also know their output without the
hosted run, and so do the Test262 scripts that --test262 adds.

Some programs of the corpora are known to fail. programs/known.json names them per system. A run fails
when another program does, and when one of these passes, until it is taken from the list. One
that is listed for its time only runs with --run-slow, and may pass then.

With --wasm the programs become WebAssembly modules that run under Node (programs/wasm.mjs)
instead. The module needs no C compiler: src/wasm.rs is its host.

With --console the same programs become console case batches (hosted output embedded in the
driver) that boot on the selected targets through the archives in --archive-dir. A batch holds
as many programs as fit in the memory of the smallest selected console.
"""
import argparse
import base64
from collections import Counter, defaultdict
from concurrent.futures import ThreadPoolExecutor, as_completed
from dataclasses import dataclass, field
import hashlib
from itertools import zip_longest
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import threading
import time

import cases
from console_targets import RUNTIME_SERVICES, missing_services, runtime_services
import probes
from feature_sources import LANGUAGES

HERE = Path(__file__).resolve().parent
REPO = HERE.parent.parent
CRATES = REPO / "crates"
PROGRAMS = HERE / "programs"
KNOWN = PROGRAMS / "known.json"

PASS, REFUSED, LINK_ERROR, CRASH, TIMEOUT, MISMATCH, SKIPPED = (
    "pass", "compile-refused", "link-error", "crash", "timeout", "mismatch", "skipped")
STATUSES = (PASS, REFUSED, LINK_ERROR, CRASH, TIMEOUT, MISMATCH, SKIPPED)
FAILURES = frozenset({LINK_ERROR, CRASH, TIMEOUT, MISMATCH})

SUFFIX = LANGUAGES
GROUPS = ("numeric", "control", "calls", "text", "collections", "objects", "exceptions",
          "iteration", "suspension")
CAPABILITIES = ("general", "restricted", "unsupported", "unverified")
ENTRY_SYMBOLS = ("lumen_program_open", "lumen_program_main")
UNSUPPORTED_EXIT = 77
# Portable bitcode one console image may hold, in bytes. Native code takes up to about twice as much.
# The other machines have too little memory for the runtime of whole programs.
CONSOLE_CODE = {"ds": 1_000_000, "gc": 6_000_000, "wii": 6_000_000, "wiiu": 6_000_000, "3ds": 6_000_000,
                "psp": 5_000_000, "vita": 6_000_000}
CONSOLES = tuple(CONSOLE_CODE)
ORIGINS = ("acceptance", "probe", "test262", "corpus")
CONSOLE_CAPTURE = 4096
# Live objects and slab chunks a program may use.
CONSOLE_LIMITS = (16384, 64)
BATCH = 60
WASM_TARGET = "wasm32-unknown-unknown"
# What every current browser has; the engine's own browser build needs simd128 too.
WASM_FEATURES = "+simd128,+bulk-memory,+mutable-globals,+nontrapping-fptoint,+sign-ext"
# Linear memory for the stack of compiled code and the runtime.
WASM_STACK = 1 << 20

# Where unchanged programs live: (root, suffix, recursive).
CORPORA = {
    "luau": [(CRATES / "lumen-luau/tests/conformance", ".luau", False)],
    "python": [(CRATES / "lumen-py/tests/py", ".py", True)],
    "gdscript": [(CRATES / "lumen-gdscript/tests/conformance", ".gd", True)],
    "pascal": [(CRATES / "lumen-pascal/tests/scripts", ".pas", False)],
    "javascript": [(CRATES / "lumen-js/tests/fixtures", ".js", False),
                   (CRATES / "lumen-js/tests/ts_fixtures", ".js", False)],
    "typescript": [(CRATES / "lumen-js/tests/ts_fixtures", ".ts", False)],
}
# GDScript's recorded files are Godot test-runner transcripts, not program output.
TRANSCRIPTS = frozenset({"gdscript"})


@dataclass(frozen=True)
class Program:
    language: str
    name: str
    path: Path
    origin: str
    groups: tuple = ()
    recorded: Path | None = None
    # What a probe prints, known without a run: the text, or the names and values of its lines.
    known: str | tuple | None = None


@dataclass
class Result:
    language: str
    name: str
    origin: str
    status: str
    detail: str = ""
    phase: str = ""
    operation: str = ""
    groups: tuple = ()
    recorded: str = ""
    seconds: float = 0.0

    def row(self):
        return {k: (list(v) if isinstance(v, tuple) else v) for k, v in self.__dict__.items()}


@dataclass
class Run:
    status: int | None
    stdout: bytes = b""
    stderr: str = ""
    timed_out: bool = False


class Skip(Exception):
    """No oracle can exist for this program."""


# Discovery

def host_system():
    return {"win32": "windows", "darwin": "macos"}.get(sys.platform, "linux")


def corpus_runs_here(text, system):
    first = text.splitlines()[0] if text.strip() else ""
    prefix = "# corpus: only "
    return not first.startswith(prefix) or first[len(prefix):].strip() == system


def transcript_runs(text):
    """Only scripts whose Godot transcript reports success are ordinary programs."""
    lines = text.splitlines()
    return bool(lines) and lines[0].strip() == "GDTEST_OK"


def discover(language, root, suffix, recursive, system=None):
    system = system or host_system()
    if not root.is_dir():
        return []
    paths = root.rglob("*" + suffix) if recursive else root.glob("*" + suffix)
    found = []
    for path in sorted(paths):
        rel = path.relative_to(root)
        if (not path.is_file() or any(p.startswith(("_", ".")) for p in rel.parts)
                or path.name.endswith(".notest" + suffix)):
            continue
        recorded = path.with_suffix(".out")
        recorded = recorded if recorded.is_file() else None
        if language == "python" and not corpus_runs_here(path.read_text(encoding="utf-8", errors="replace"), system):
            continue
        if language in TRANSCRIPTS:
            if not recorded or not transcript_runs(recorded.read_text(encoding="utf-8", errors="replace")):
                continue
            recorded = None
        found.append(Program(language, f"corpus/{language}/{rel.with_suffix('').as_posix()}", path, "corpus",
                             recorded=recorded))
    return found


def acceptance(manifest=None, root=None):
    root = root or PROGRAMS
    table = json.loads((manifest or root / "acceptance.json").read_text(encoding="utf-8"))
    found = []
    for key, row in sorted(table.items()):
        language, _, file = key.partition("/")
        if language not in LANGUAGES or not file or not (root / key).is_file():
            raise ValueError(f"acceptance entry {key!r} names no program")
        if not row["groups"] or not set(row["groups"]) <= set(GROUPS):
            raise ValueError(f"acceptance entry {key!r} has unknown operation groups")
        found.append(Program(language, f"programs/{language}/{Path(file).stem}", root / key, "acceptance",
                             groups=tuple(row["groups"])))
    return found


def generated(folder, test262=None):
    """The probe programs, and the listed Test262 scripts when their checkout is given."""
    found = [Program(language, f"probes/{language}", path, "probe", known=tuple(lines))
             for language, path, lines in probes.write(folder)]
    if test262:
        found.extend(Program("javascript", f"test262/{name}", path, "test262", known=text)
                     for name, path, text in probes.write_test262(folder / "test262", test262))
    return found


def inventory(root=None):
    """Every program on disk, acceptance programs first."""
    found = acceptance(root=root)
    for language, places in CORPORA.items():
        for place, suffix, recursive in places:
            found.extend(discover(language, place, suffix, recursive))
    return found


def shard(text):
    index, _, parts = text.partition("/")
    if not (index.isdigit() and parts.isdigit() and 1 <= int(index) <= int(parts)):
        raise argparse.ArgumentTypeError("expected a part such as 1/4")
    return int(index), int(parts)


def select(programs, languages=(), filters=(), origins=(), limit=0):
    chosen = []
    taken = Counter()
    for program in programs:
        if languages and program.language not in languages:
            continue
        if origins and program.origin not in origins:
            continue
        if filters and not any(f in program.name for f in filters):
            continue
        key = program.language, program.origin
        if limit and taken[key] >= limit:
            continue
        taken[key] += 1
        chosen.append(program)
    return chosen


# Digests and caches

def digest(*parts):
    h = hashlib.sha256()
    for part in parts:
        data = part if isinstance(part, bytes) else str(part).encode()
        h.update(len(data).to_bytes(8, "little"))
        h.update(data)
    return h.hexdigest()


def file_digest(path):
    h = hashlib.sha256()
    with Path(path).open("rb") as f:
        for block in iter(lambda: f.read(1 << 20), b""):
            h.update(block)
    return h.hexdigest()


def source_stamp(roots, base, suffixes=(".rs", ".toml", ".lock")):
    """Cheap identity of build inputs: names, sizes and modification times."""
    h = hashlib.sha256()
    for root in roots:
        files = [root] if root.is_file() else sorted(p for p in root.rglob("*") if p.is_file() and p.suffix in suffixes)
        for path in files:
            st = path.stat()
            h.update(f"{path.relative_to(base).as_posix()}:{st.st_size}:{st.st_mtime_ns}\n".encode())
    return h.hexdigest()


class Hosted:
    """Hosted outputs by digest of the tool and the program."""

    def __init__(self, folder):
        self.folder = folder
        folder.mkdir(parents=True, exist_ok=True)

    def get(self, key):
        path = self.folder / (key + ".json")
        try:
            row = json.loads(path.read_text(encoding="utf-8"))
            return Run(row["status"], base64.b64decode(row["stdout"]), row["stderr"])
        except (OSError, ValueError, KeyError):
            return None

    def put(self, key, run):
        if run.timed_out or run.status is None:
            return
        row = {"status": run.status, "stdout": base64.b64encode(run.stdout).decode(), "stderr": run.stderr[:2000]}
        (self.folder / (key + ".json")).write_text(json.dumps(row), encoding="utf-8")


# Comparison

def normalize(data):
    text = data.decode("utf-8", "replace") if isinstance(data, bytes) else data
    return text.replace("\r\n", "\n").rstrip()


def clip(text, size=900):
    return text if len(text) <= size else text[:size - 3] + "..."


def short_diff(expected, got):
    want, have = normalize(expected).split("\n"), normalize(got).split("\n")
    for i, (a, b) in enumerate(zip_longest(want, have, fillvalue="<end>"), 1):
        if a != b:
            return f"line {i}: expected {clip(a)!r}, got {clip(b)!r}"
    return ""


def is_crash(status):
    return status is not None and (status < 0 or status >= 0xC0000000 or 128 <= status < 192)


def first_line(text, preferred=("error",)):
    lines = [line.strip() for line in text.splitlines() if line.strip()]
    for line in lines:
        if line.lower().startswith(preferred) or any(p in line.lower() for p in preferred):
            return re.sub(r"^error(\[\w+\])?:\s*", "", line, flags=re.I)
    return lines[0] if lines else ""


def diagnostic(proc_stderr, status):
    return clip(first_line(proc_stderr), 300) or f"exit {status}"


GROUP_WORDS = (
    ("suspension", ("yield", "await", "coroutine", "promise", "fiber", "signal", "async", "generator", "resume")),
    ("exceptions", ("throw", "catch", "exception", "raise", "finally", "error", "protected")),
    ("iteration", ("iterat", "next", "forin", "for_in", "unpack", "range", "enumerate")),
    ("calls", ("call", "closure", "upvalue", "vararg", "return", "method", "construct", "arity", "capture")),
    ("objects", ("class", "object", "field", "prototype", "super", "accessor", "instance", "attribute", "property", "hook")),
    ("text", ("text", "string", "concat", "format", "utf", "unicode")),
    ("collections", ("list", "table", "array", "dict", "map", "set", "index", "slice", "append", "tuple", "delete", "contains", "len")),
    ("numeric", ("arith", "number", "float", "integer", "convert", "math", "shift", "compare", "negat", "invert",
                "divide", "division", "remainder", "modulo")),
    ("control", ("jump", "branch", "loop", "switch", "goto")),
)


def group_of(text):
    lowered = text.lower()
    for group, words in GROUP_WORDS:
        if any(w in lowered for w in words):
            return group
    return "other"


def normalize_diagnostic(text):
    text = re.sub(r"^(?:[A-Za-z]:)?[^\s:]+:\d+(?::\d+)?:\s*", "", text.strip())
    text = re.sub(r"^error(\[\w+\])?:\s*", "", text, flags=re.I)
    return clip(re.sub(r"\d+", "N", re.sub(r"\s+", " ", text)), 100)


def operation_of(text):
    """The operation a refusal names, else the message with its numbers removed."""
    named = (re.search(r"(?:operation|opcode|instruction|intrinsic|service)\s+[`'\"]([^`'\"]+)[`'\"]", text, re.I)
             or re.search(r"[`'\"]([A-Z][A-Za-z0-9_:]*)[`'\"]", text))
    return named.group(1) if named else normalize_diagnostic(text)


def classify_compile(run):
    """None when an object was produced, else a status and a detail."""
    if run.timed_out:
        return TIMEOUT, "compiler exceeded its time limit"
    if run.status == 0:
        return None
    if is_crash(run.status) or run.status == 101 or "panicked at" in run.stderr:
        return CRASH, "compiler: " + diagnostic(run.stderr, run.status)
    return REFUSED, diagnostic(run.stderr, run.status)


def failure(stderr):
    """The final message of a failed run and where the runtime raised it."""
    lines = [line.strip() for line in stderr.splitlines() if line.strip()]
    if not lines:
        return ""
    origin = next((line for line in reversed(lines) if line.startswith("raise ")), "")
    return clip(lines[-1], 120) + (f" [{origin}]" if origin and origin != lines[-1] else "")


def classify_run(native, hosted):
    """Compare a linked run with the hosted oracle: a status and a detail."""
    if native.timed_out:
        return TIMEOUT, "run exceeded its time limit"
    if native.status == UNSUPPORTED_EXIT:
        return REFUSED, diagnostic(native.stderr, native.status)
    if native.status == 70 or is_crash(native.status):
        return CRASH, f"exit {native.status}: {clip(first_line(native.stderr, ('panic', 'error')), 200)}"
    if (native.status == 0) != (hosted.status == 0):
        return MISMATCH, f"exit {native.status}, hosted {hosted.status}: {failure(native.stderr)}"
    if normalize(native.stdout) != normalize(hosted.stdout):
        return MISMATCH, short_diff(hosted.stdout, native.stdout)
    return PASS, ""


def unexpected(hosted, known):
    """How the hosted run differs from what the program is known to print. Empty when it does not."""
    if known is None:
        return ""
    text = normalize(hosted.stdout)
    if hosted.status != 0:
        return f"exit {hosted.status}: {failure(hosted.stderr)}"
    return short_diff(known, text) if isinstance(known, str) else probes.difference(text, known)


def recorded_state(hosted, recorded):
    if recorded is None:
        return ""
    return "match" if normalize(hosted.stdout) == normalize(recorded.read_bytes()) else "differs"


# Reports

def per_language(results):
    table = {}
    for r in results:
        table.setdefault(r.language, Counter())[r.status] += 1
    return table


def refusal_groups(results):
    """Refusals by the operation they name, most frequent first."""
    groups = defaultdict(list)
    for r in results:
        if r.status == REFUSED:
            groups[r.operation or operation_of(r.detail)].append(r)
    rows = [{"operation": op, "group": group_of(op), "count": len(items),
             "languages": sorted({r.language for r in items}),
             "example": items[0].name, "detail": items[0].detail}
            for op, items in groups.items()]
    return sorted(rows, key=lambda row: (-row["count"], row["operation"]))


def summary_lines(results, top=15):
    table = per_language(results)
    lines = [f"{'language':<12}" + "".join(f"{s:>16}" for s in STATUSES) + f"{'total':>8}"]
    for language in sorted(table):
        counts = table[language]
        lines.append(f"{language:<12}" + "".join(f"{counts[s]:>16}" for s in STATUSES) + f"{sum(counts.values()):>8}")
    groups = refusal_groups(results)
    if groups:
        lines.extend(["", "Compile refusals by operation"])
        for row in groups[:top]:
            lines.append(f"{row['count']:>5}  {row['operation']}  [{row['group']}; {', '.join(row['languages'])}]  "
                         f"e.g. {row['example']}")
        if len(groups) > top:
            lines.append(f"{'':>5}  ... {len(groups) - top} more operations in the JSON report")
    for r in results:
        if r.status in FAILURES and r.origin != "corpus":
            lines.append(f"{r.origin.upper()} {r.status}: {r.name}: {r.detail}")
    return lines


def capability(passed, assigned, refused, failed):
    """general: every assigned program passes and nothing refuses. restricted: some pass.
    unsupported: results exist and all are refusals. unverified: no result, or a failure."""
    if not assigned and not refused:
        return "unverified"
    if failed and not passed:
        return "unverified"
    if passed and passed == assigned and not refused and not failed:
        return "general"
    if passed:
        return "restricted"
    return "unsupported" if refused else "unverified"


def capabilities(results, languages=None):
    """Per language and operation group, derived from the results of this run.

    Passing evidence comes from acceptance programs, which declare their groups. A refusal counts
    against the group its operation belongs to, whichever program hit it, and against the groups
    of an acceptance program it stopped."""
    languages = languages or sorted(LANGUAGES)
    assigned, passed, failed, refused = (defaultdict(Counter) for _ in range(4))
    for r in results:
        if r.status == SKIPPED:
            continue
        if r.status == REFUSED:
            for group in {*r.groups, group_of(r.operation or operation_of(r.detail))}:
                refused[r.language][group] += 1
        for group in r.groups:
            assigned[r.language][group] += 1
            if r.status == PASS:
                passed[r.language][group] += 1
            elif r.status in FAILURES:
                failed[r.language][group] += 1
    report = {}
    for language in languages:
        report[language] = {}
        for group in GROUPS:
            counts = dict(passed=passed[language][group], assigned=assigned[language][group],
                          refused=refused[language][group], failed=failed[language][group])
            report[language][group] = {"status": capability(*counts.values()), **counts}
    return report


def read_capabilities(*paths):
    reports = [json.loads(Path(path).read_text(encoding="utf-8")) for path in paths]
    if len(reports) == 1:
        caps = reports[0]["capabilities"]
    else:
        caps = capabilities([Result(**dict(row, groups=tuple(row["groups"]))) for report in reports for row in report["results"]])
    for language, groups in caps.items():
        if language not in LANGUAGES or set(groups) != set(GROUPS) or any(
                row["status"] not in CAPABILITIES for row in groups.values()):
            raise ValueError(f"invalid capability report for {language}")
    return caps


def capability_table(caps):
    lines = ["### Standalone dynamic tier by operation group", "",
             "Derived from the last programs.py run. unverified means no passing or refusing evidence.", "",
             "| Language | " + " | ".join(GROUPS) + " |", "|---|" + "---|" * len(GROUPS)]
    for language, groups in caps.items():
        lines.append(f"| {language} | " + " | ".join(groups[g]["status"] for g in GROUPS) + " |")
    lines.append("")
    return lines


def read_known(target, path=None):
    path = path or KNOWN
    return json.loads(path.read_text(encoding="utf-8")).get(target, {}) if path.is_file() else {}


def surprises(results, known):
    """What went otherwise than the list of known failures says."""
    lines = []
    for r in results:
        listed = known.get(r.name) if r.origin == "corpus" else None
        if r.status in FAILURES and listed is None:
            lines.append(f"NEW {r.status}: {r.name}: {r.detail}")
        elif r.status in FAILURES and listed not in (r.status, TIMEOUT):
            lines.append(f"CHANGED {listed} to {r.status}: {r.name}: {r.detail}")
        elif r.status == PASS and listed not in (None, TIMEOUT):
            lines.append(f"FIXED: {r.name} passes, take it from {KNOWN.name}")
    return lines


def leave_slow(programs, known):
    """The programs to run, and results for those known to exceed their time."""
    slow = [p for p in programs if p.origin == "corpus" and known.get(p.name) == TIMEOUT]
    names = {p.name for p in slow}
    return ([p for p in programs if p.name not in names],
            [Result(p.language, p.name, p.origin, TIMEOUT, "known to exceed its time, not run") for p in slow])


def record_known(reports, path=None):
    """List the programs of the corpora that failed in these reports of one system."""
    path = path or KNOWN
    targets = {report["target"] for report in reports}
    if len(targets) != 1:
        raise ValueError("expected the reports of one system")
    known = json.loads(path.read_text(encoding="utf-8")) if path.is_file() else {}
    known[targets.pop()] = {row["name"]: row["status"]
                            for row in sorted((row for report in reports for row in report["results"]), key=lambda row: row["name"])
                            if row["origin"] == "corpus" and row["status"] in FAILURES}
    path.write_text(json.dumps(known, indent=2, sort_keys=True) + "\n", encoding="utf-8")


def report_document(results, build, target):
    return {"version": 1, "build": build, "target": target,
            "summary": {k: dict(v) for k, v in per_language(results).items()},
            "refusals": refusal_groups(results),
            "capabilities": capabilities(results),
            "recorded_differs": sorted(r.name for r in results if r.recorded == "differs"),
            "results": [r.row() for r in results]}


# Tools

def run_process(cmd, timeout, *, cwd=None, env=None):
    cmd = [str(c) for c in cmd]
    try:
        done = subprocess.run(cmd, capture_output=True, timeout=timeout, cwd=cwd, env=env, stdin=subprocess.DEVNULL)
    except subprocess.TimeoutExpired as err:
        return Run(None, err.stdout or b"", (err.stderr or b"").decode("utf-8", "replace"), True)
    except OSError as err:
        return Run(127, b"", f"cannot start {cmd[0]}: {err}")
    return Run(done.returncode, done.stdout, done.stderr.decode("utf-8", "replace"))


def default_lumen():
    exe = "lumen-cli.exe" if os.name == "nt" else "lumen-cli"
    for profile in ("fast", "debug", "release"):
        path = REPO / "target" / profile / exe
        if path.is_file():
            return path
    return None


def runtime_archive(target, rebuild=False, services=(), *, wasm=False):
    """Build the runtime archive once per set of optional services. Reused while its sources are unchanged."""
    extra = missing_services(services, ["dynamic-codecs"]) + (["wasm-host"] if wasm else [])
    out = target / ("runtime-" + "+".join(extra) if extra else "runtime")
    stamp_file = out / "stamp"
    roots = [HERE / "Cargo.toml", HERE / "Cargo.lock", HERE / "src", CRATES / "lumen-vm/Cargo.toml",
             CRATES / "lumen-vm/src", CRATES / "lumen-common/Cargo.toml", CRATES / "lumen-common/src"]
    stamp = source_stamp([r for r in roots if r.exists()], REPO)
    release = out / WASM_TARGET / "release" if wasm else out / "release"
    found = sorted([*release.glob("liblumen_console_gc.a"), *release.glob("lumen_console_gc.lib")]) if release.is_dir() else []
    if found and not rebuild and stamp_file.is_file() and stamp_file.read_text(encoding="utf-8") == stamp:
        return found[0]
    env = dict(os.environ, CARGO_PROFILE_RELEASE_LTO="false", CARGO_PROFILE_RELEASE_CODEGEN_UNITS="16",
               CARGO_PROFILE_RELEASE_OPT_LEVEL="2")
    done = run_process(["cargo", "build", "--release", "--manifest-path", HERE / "Cargo.toml", "--target-dir", out,
                        "--features", ",".join(["trace", "dynamic-codecs", *extra]),
                        *(["--target", WASM_TARGET] if wasm else [])], 3600, env=env)
    if done.status != 0:
        raise RuntimeError("cannot build the runtime archive:\n" + done.stderr[-2000:])
    found = sorted([*release.glob("liblumen_console_gc.a"), *release.glob("lumen_console_gc.lib")])
    if not found:
        raise RuntimeError(f"no runtime archive in {release}")
    stamp_file.write_text(stamp, encoding="utf-8")
    return found[0]


def driver_object(target, clang, *, defines=()):
    text = b"".join((PROGRAMS / name).read_bytes() for name in ("driver.c", "dynamic.h", "hosted.h"))
    obj = target / "driver" / (digest(text, clang, *defines)[:16] + ".o")
    if not obj.is_file():
        obj.parent.mkdir(parents=True, exist_ok=True)
        done = run_process([clang, "-O2", "-DLUMEN_HOSTED", *defines, "-Wno-missing-prototypes",
                            "-I", PROGRAMS, "-c", PROGRAMS / "driver.c", "-o", obj], 300)
        if done.status != 0:
            raise RuntimeError("cannot compile the driver:\n" + done.stderr[-2000:])
    return obj


@dataclass
class Toolchain:
    lumen: Path
    clang: str
    archive: Path
    driver: Path
    work: Path
    hosted: Hosted
    cli: str
    timeouts: dict
    target: Path = None
    rebuild: bool = False
    wasm: bool = False
    budget: int = 0
    services: tuple = ()
    archives: dict = field(default_factory=dict)
    archive_lock: threading.Lock = field(default_factory=threading.Lock)

    def archive_for(self, services):
        """The runtime archive with the optional services a compile reported."""
        key = tuple(missing_services(services, ["dynamic-codecs"]))
        if not key:
            return self.archive
        with self.archive_lock:
            if key not in self.archives:
                self.archives[key] = runtime_archive(self.target, self.rebuild, key, wasm=self.wasm)
            return self.archives[key]

    def link_command(self, obj, exe, archive=None):
        if self.wasm:
            return ["wasm-ld", "--no-entry", "--export=lumen_run", "--gc-sections", "--stack-first", "-z",
                    f"stack-size={WASM_STACK}", obj, archive or self.archive, "-o", exe]
        cmd = [self.clang, self.driver, obj, archive or self.archive, "-o", exe]
        if sys.platform == "darwin":
            # Use the system linker for Mach-O. The hosted driver allows 14 MiB of program stack.
            return [*cmd, "-Wl,-stack_size,0x1000000"]
        if shutil.which("lld-link") or shutil.which("ld.lld"):
            cmd.insert(1, "-fuse-ld=lld")
        if os.name == "nt":
            cmd.append("-Wl,/STACK:16777216")
        elif sys.platform.startswith("linux"):
            cmd.append("-lm")
        return cmd


def compile_command(lumen, entry, output, emit, *, console=False, wasm=False, exports=(), keep_source=False):
    cmd = [lumen, "compile", entry, "--backend", "llvm", "--llvm-dynamic", "--emit", emit, "-o", output]
    if keep_source:
        cmd.append("--keep-source")
    for export in exports:
        cmd.extend(["--llvm-dynamic-export", export])
    if wasm:
        cmd.extend(["--target", WASM_TARGET, "--llvm-features", WASM_FEATURES])
    if console:
        cmd.extend(["--llvm-console", "portable", "--llvm-opt", "size"])
    return cmd


def slug(name):
    return re.sub(r"[^A-Za-z0-9_.-]+", "_", name)[-40:] + "-" + digest(name)[:8]


def hosted_run(tools, program, entry):
    key = digest(tools.cli, program.language, entry.read_bytes())
    run = tools.hosted.get(key)
    if run is None:
        run = run_process([tools.lumen, entry], tools.timeouts["hosted"], cwd=program.path.parent)
        tools.hosted.put(key, run)
    return run


def execute(tools, program):
    """Compile, link and run one program in its own folder."""
    start = time.monotonic()
    folder = tools.work / slug(program.name)
    folder.mkdir(parents=True, exist_ok=True)

    def done(status, detail="", phase="", recorded=""):
        operation = operation_of(detail) if status == REFUSED else ""
        return Result(program.language, program.name, program.origin, status, detail, phase, operation,
                      program.groups, recorded, round(time.monotonic() - start, 2))

    try:
        entry = program.path
        hosted = hosted_run(tools, program, entry)
        if hosted.timed_out:
            return done(TIMEOUT, "hosted run exceeded its time limit", "hosted")
        wrong = unexpected(hosted, program.known)
        if wrong:
            return done(MISMATCH, wrong, "hosted")
        recorded = recorded_state(hosted, program.recorded)
        obj = folder / ("program.obj" if os.name == "nt" and not tools.wasm else "program.o")
        obj.unlink(missing_ok=True)
        # The hosted engine exposes the original spelling of a function.
        cmd = compile_command(tools.lumen, entry, obj, "obj", wasm=tools.wasm,
                              keep_source=program.language in ("javascript", "typescript"))
        built = run_process(cmd, tools.timeouts["compile"])
        verdict = classify_compile(built)
        if verdict is None and not obj.is_file():
            verdict = REFUSED, "the compiler wrote no object"
        if verdict:
            if verdict[0] == REFUSED and hosted.status != 0 and verdict[1].rsplit(": line ", 1)[-1] in hosted.stderr:
                return done(SKIPPED, "the hosted run rejects it too: " + verdict[1], "hosted")
            return done(*verdict, "compile", recorded)
        exe = folder / ("program.wasm" if tools.wasm else "program.exe" if os.name == "nt" else "program")
        exe.unlink(missing_ok=True)
        linked = run_process(tools.link_command(obj, exe, tools.archive_for(runtime_services(built.stderr))),
                              tools.timeouts["link"])
        if linked.status != 0 or not exe.is_file():
            return done(LINK_ERROR, clip(first_line(linked.stderr, ("undefined", "error")), 300), "link", recorded)
        command = ["node", PROGRAMS / "wasm.mjs", exe] if tools.wasm else [exe]
        native = run_process(command, tools.timeouts["run"], cwd=program.path.parent)
        return done(*classify_run(native, hosted), "run", recorded)
    except Skip as skip:
        return done(SKIPPED, str(skip), "hosted")
    except Exception as err:
        return done(CRASH, f"harness error: {err!r}", "harness")


def run_all(tools, programs, jobs):
    results = []
    with ThreadPoolExecutor(max_workers=max(1, jobs)) as pool:
        pending = [pool.submit(execute, tools, p) for p in programs]
        for count, future in enumerate(as_completed(pending), 1):
            r = future.result()
            results.append(r)
            print(f"[{count}/{len(pending)}] {r.status} {r.name}" + (f": {r.detail}" if r.detail else ""), flush=True)
    order = {p.name: i for i, p in enumerate(programs)}
    return sorted(results, key=lambda r: order[r.name])


# Console batches

@dataclass
class Prepared:
    program: Program
    bitcode: bytes
    expected: bytes


def prepare_console(tools, program):
    start = time.monotonic()
    folder = tools.work / slug(program.name)
    folder.mkdir(parents=True, exist_ok=True)

    def skipped(status, detail, phase):
        return Result(program.language, program.name, program.origin, status, detail, phase,
                      operation_of(detail) if status == REFUSED else "", program.groups, "",
                      round(time.monotonic() - start, 2))

    try:
        entry = program.path
        hosted = hosted_run(tools, program, entry)
        if hosted.timed_out:
            return skipped(TIMEOUT, "hosted run exceeded its time limit", "hosted")
        wrong = unexpected(hosted, program.known)
        if wrong:
            return skipped(MISMATCH, wrong, "hosted")
        expected = hosted.stdout.replace(b"\r\n", b"\n")
        if len(expected) > CONSOLE_CAPTURE:
            return skipped(SKIPPED, f"output exceeds the {CONSOLE_CAPTURE} byte console capture", "hosted")
        bc = folder / "program.bc"
        bc.unlink(missing_ok=True)
        cmd = compile_command(tools.lumen, entry, bc, "llvm-bc", console=True,
                              keep_source=program.language in ("javascript", "typescript"))
        built = run_process(cmd, tools.timeouts["compile"])
        verdict = classify_compile(built)
        if verdict is None and not bc.is_file():
            verdict = REFUSED, "the compiler wrote no bitcode"
        if verdict:
            return skipped(*verdict, "compile")
        missing = missing_services(runtime_services(built.stderr), tools.services)
        if missing:
            return skipped(SKIPPED, "needs an archive with --" + " --".join(missing), "compile")
        if bc.stat().st_size > tools.budget:
            return skipped(SKIPPED, f"{bc.stat().st_size} bytes of bitcode, a console image holds {tools.budget}", "compile")
        return Prepared(program, bc.read_bytes(), expected), hosted.status != 0
    except Skip as skip:
        return skipped(SKIPPED, str(skip), "hosted")
    except Exception as err:
        return skipped(CRASH, f"harness error: {err!r}", "harness")


def c_bytes(data):
    return ", ".join(str(b) for b in data) or "0"


def render_driver(rows, limits=CONSOLE_LIMITS):
    """rows: (open symbol, main symbol, expected bytes, hosted run failed)."""
    if not rows:
        raise ValueError("a console batch needs a program")
    template = (PROGRAMS / "driver.c").read_text(encoding="utf-8")
    header = (PROGRAMS / "dynamic.h").read_text(encoding="utf-8")
    markers = ('#include "dynamic.h"', "/* DECLARATIONS */", "/* PROGRAMS */")
    if any(template.count(m) != 1 for m in markers):
        raise ValueError("driver.c lost a template marker")
    declarations, entries = [], []
    for i, (open_symbol, main_symbol, expected, fails) in enumerate(rows):
        declarations.append(f"extern Status {open_symbol}(Context *);\nextern Status {main_symbol}(Context *);\n"
                            f"static const unsigned char expected_{i}[] = {{{c_bytes(expected)}}};")
        entries.append(f"{{{open_symbol}, {main_symbol}, expected_{i}, {len(expected)}u, {int(bool(fails))}u}},")
    names = ("LIVE", "CHUNKS")
    limit_text = "".join(f"#define LUMEN_PROGRAM_{name} {n}u\n" for name, n in zip(names, limits, strict=True))
    template = template.replace(markers[0], limit_text + header)
    template = template.replace(markers[1], "\n".join(declarations))
    return template.replace(markers[2], "\n    ".join(entries))


def isolate(module, index, exports=()):
    """Rename the entry points per program and make every other definition internal, so
    several programs share one console image whatever symbols the compiler chose."""
    from llvmlite import binding as llvm

    symbols = [*ENTRY_SYMBOLS, *exports]
    names = {symbol: f"lumen_program_{index}_{symbol.rpartition('_')[2]}" for symbol in symbols}
    for symbol in symbols:
        if module.get_function(symbol).is_declaration:
            raise ValueError(f"program {index} does not define {symbol}")
    for item in [*module.functions, *module.global_variables]:
        if item.is_declaration:
            continue
        if item.name in names:
            item.name = names[item.name]
        else:
            item.linkage = llvm.Linkage.internal
    return [names[symbol] for symbol in symbols]


def write_batch(folder, items, index, parts, unsupported):
    from llvmlite import binding as llvm

    merged = llvm.parse_assembly("")
    rows = []
    for n, item in enumerate(items):
        module = llvm.parse_bitcode(item.prepared.bitcode)
        open_symbol, main_symbol = isolate(module, n)
        merged.link_in(module)
        rows.append((open_symbol, main_symbol, item.prepared.expected, item.fails))
    merged.verify()
    folder.mkdir(parents=True, exist_ok=True)
    cases.save_module(folder, "cases", merged)
    (folder / "driver.c").write_text(render_driver(rows), encoding="utf-8")
    (folder / "unsupported.json").write_text(json.dumps(unsupported, indent=2) + "\n", encoding="utf-8")
    cases.write_manifest(folder, [i.prepared.program.name for i in items],
                         ("cases.bc", "driver.c", "unsupported.json"), checks=len(items), shard=index, parts=parts,
                         unsupported=dict(Counter(row["reason"] for row in unsupported)), heap=True)


@dataclass
class Entry:
    prepared: Prepared
    fails: bool


def fit(sizes, budget):
    """Split a sequence of sizes, in order, into runs of at most BATCH items within the budget."""
    groups, used = [], 0
    for index, size in enumerate(sizes):
        if not groups or len(groups[-1]) == BATCH or used + size > budget:
            groups.append([])
            used = 0
        groups[-1].append(index)
        used += size
    return groups


def assemble(folder, ready, refused, budget):
    """Console batches that fit in memory, the refusals listed once with the first batch."""
    cases.clear_batches(folder)
    items = [Entry(p, fails) for p, fails in ready]
    groups = [[items[i] for i in group] for group in fit([len(p.bitcode) for p, _ in ready], budget)]
    unsupported = [{"name": r.name, "reason": r.operation or r.detail} for r in refused]
    batches = []
    for index, group in enumerate(groups, 1):
        batch = folder if len(groups) == 1 else folder / f"part-{index}"
        write_batch(batch, group, index, len(groups), unsupported if index == 1 else [])
        batches.append(batch)
    return batches


def console(args, tools, programs):
    folder = args.out.resolve()
    folder.mkdir(parents=True, exist_ok=True)
    ready, results = [], []
    with ThreadPoolExecutor(max_workers=max(1, args.jobs)) as pool:
        for outcome in pool.map(lambda p: prepare_console(tools, p), programs):
            if isinstance(outcome, Result):
                results.append(outcome)
            else:
                ready.append(outcome)
    refused = [r for r in results if r.status == REFUSED]
    print(*summary_lines(results), sep="\n")
    batches = assemble(folder, ready, refused, tools.budget)
    if args.json:
        args.json.write_text(json.dumps(report_document(results, args.build, "console"), indent=2) + "\n",
                             encoding="utf-8")
    if not batches:
        print("no program compiled for the consoles", file=sys.stderr)
        return 1
    flags = cases.emit_batches(batches, args.only)
    if args.archive_dir:
        import ci
        ci.run_cases(folder.parent, args.archive_dir, args.only, args.timeout, flags, args.config)
    return int(any(r.status in FAILURES for r in results))


def build_tools(args):
    lumen = (args.lumen or default_lumen())
    if not lumen:
        raise ValueError("pass --lumen with a lumen-cli built with the LLVM dynamic backend")
    lumen = lumen.resolve()
    target = args.target_dir.resolve()
    target.mkdir(parents=True, exist_ok=True)
    clang = shutil.which("clang")
    for tool in ("wasm-ld", "node") if args.wasm else ("clang",):
        if not shutil.which(tool):
            raise ValueError(f"{tool} is required")
    hosted_only = not args.only
    archive = runtime_archive(target, args.rebuild, wasm=args.wasm) if hosted_only else None
    driver = driver_object(target, clang) if hosted_only and not args.wasm else None
    timeouts = {"hosted": args.timeout, "run": args.timeout, "compile": args.compile_timeout,
                "link": args.compile_timeout}
    return Toolchain(lumen, clang, archive, driver, target / ("work-wasm" if args.wasm else "work"),
                     Hosted(target / "hosted"), file_digest(lumen), timeouts, target=target, rebuild=args.rebuild,
                     wasm=args.wasm, budget=min((CONSOLE_CODE[name] for name in args.only), default=0),
                     services=tuple(args.services))


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--lumen", type=Path, help="lumen-cli with the LLVM dynamic backend and every frontend")
    parser.add_argument("--target-dir", type=Path, default=HERE / "target" / "programs")
    parser.add_argument("--language", choices=sorted(LANGUAGES), nargs="+", default=[])
    parser.add_argument("--filter", nargs="+", default=[], help="keep programs whose name contains one of these")
    parser.add_argument("--origin", choices=ORIGINS, nargs="+", default=[], help="default: all")
    parser.add_argument("--test262", type=Path, help="Test262 checkout, adds the scripts of programs/test262.json")
    parser.add_argument("--limit", type=int, default=0, help="at most this many programs per language and origin")
    parser.add_argument("--jobs", type=int, default=max(1, (os.cpu_count() or 2) // 2))
    parser.add_argument("--timeout", type=int, default=30, help="seconds for a hosted or native run")
    parser.add_argument("--compile-timeout", type=int, default=180)
    parser.add_argument("--json", type=Path, help="write the machine-readable report here")
    parser.add_argument("--build", default="local", help="revision recorded in the report")
    parser.add_argument("--rebuild", action="store_true", help="rebuild the runtime archive")
    parser.add_argument("--list", action="store_true", help="print the selected programs and stop")
    parser.add_argument("--shard", type=shard, help="run only one part of the selection, such as 1/4")
    parser.add_argument("--capabilities", type=Path, nargs="+", help="print the capability table of earlier --json reports")
    parser.add_argument("--run-slow", action="store_true", help="also run the programs that are known to exceed their time")
    parser.add_argument("--record-known", type=Path, nargs="+", metavar="REPORT",
                        help="list what failed in these --json reports of one system as known")
    parser.add_argument("--require-acceptance", action="store_true", help="fail unless every acceptance program, probe and Test262 script passes")
    parser.add_argument("--wasm", action="store_true", help="compile to WebAssembly and run under Node")
    consoles = parser.add_argument_group("console targets")
    consoles.add_argument("--only", choices=CONSOLES, nargs="+", default=[],
                          help="emit case batches for these consoles instead of running on the host")
    consoles.add_argument("--out", type=Path, help="case batch folder (required with --only)")
    consoles.add_argument("--archive-dir", type=Path, help="archives built with --dynamic, boots the batches")
    consoles.add_argument("--services", nargs="+", choices=sorted(set(RUNTIME_SERVICES.values())), default=[],
                          help="optional services of these archives, a program that needs another one is skipped")
    consoles.add_argument("--config", type=Path)
    args = parser.parse_args(argv)
    if args.capabilities:
        print(*capability_table(read_capabilities(*args.capabilities)), sep="\n")
        return 0
    if args.record_known:
        record_known([json.loads(path.read_text(encoding="utf-8")) for path in args.record_known])
        return 0
    if args.only and not args.out:
        parser.error("--only requires --out")
    if args.only and args.wasm:
        parser.error("--wasm and --only are separate targets")
    if "test262" in args.origin and not args.test262:
        parser.error("--origin test262 requires --test262")
    available = generated(args.target_dir.resolve() / "generated", args.test262) + inventory()
    programs = select(available, args.language, args.filter, args.origin, args.limit)
    if args.shard:
        programs = programs[args.shard[0] - 1::args.shard[1]]
    if args.list:
        print(*(f"{p.name}\t{p.path}" for p in programs), sep="\n")
        return 0
    if not programs:
        parser.error("no program matches")
    tools = build_tools(args)
    if args.only:
        return console(args, tools, programs)
    known = {} if args.wasm else read_known(sys.platform)
    programs, slow = (programs, []) if args.run_slow else leave_slow(programs, known)
    results = run_all(tools, programs, args.jobs) + slow
    print(*summary_lines(results), sep="\n")
    if args.json:
        args.json.parent.mkdir(parents=True, exist_ok=True)
        args.json.write_text(json.dumps(report_document(results, args.build, WASM_TARGET if args.wasm else sys.platform), indent=2) + "\n",
                             encoding="utf-8")
    failed = surprises(results, known)
    print(*failed, sep="\n")
    refused = args.require_acceptance and any(r.origin != "corpus" and r.status != PASS for r in results)
    return int(bool(failed or refused))


if __name__ == "__main__":
    sys.exit(main())
