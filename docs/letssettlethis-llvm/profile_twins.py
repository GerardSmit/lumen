"""Measure regular body entries and numeric returns in a separate diagnostic executable.

Use an unoptimized .ll file and the matching LUMEN_VM_JIT_LOG output. Calls are
observable and change optimization. Never time this executable against Node.
"""
import argparse
import hashlib
import json
from pathlib import Path
import re
import subprocess

from inspect_ir import DEFINITION, module_names, open_ir
from profile_services import CONSOLE, HERE, WORD_HELPERS, native_labels, phase_names, twin_units


BODY = (1 << 27) + 0x10_0000
TWIN = (1 << 27) + 0x40_0000


DIRECT = (1 << 27) + 0x30_0000
COPY = (1 << 27) + 0x50_0001
CLEAR = (1 << 27) + 0x50_0005
REPLACE = (1 << 27) + 0x50_0006
OWNERS = re.compile(rb"@lumen_local_\d+\(ptr [^,]+, ptr (%[-\w.]+), (?:ptr (%[-\w.]+), )?i32 (\d+)(?:, i32 (\d+))?\)")

OPERANDS = re.compile(rb"@lumen_local_\d+\(ptr [^,]+, ptr (%[-\w.]+), i32 (\d+), i32 (\d+), i32 \d+\)")


def direct_probe(line, caller, target):
    """Observe the original callee before the direct helper changes its slots."""
    variant = target - DIRECT
    if not BODY <= caller < BODY + 0x10_0000 or not 0 <= variant <= 72:
        return b""
    if 32 <= variant < 48:  # construction
        return b""
    args = OPERANDS.search(line)
    if not args or variant % 16 > 8:
        raise ValueError(f"unrecognized direct call {line[:176]!r}")
    # Unit, count, receiver and result count are independent of SSA numbering.
    mode = variant % 16 + (16 if variant >= 48 else 0) + (32 if int(args[3]) & 511 == 2 else 0)
    return (f"  call void @record_target(i32 {caller - BODY}, i32 {mode}, ptr ".encode() +
            args[1] + b", i32 " + args[2] + b")\n")


def owner_probe(line, caller, target):
    """Measure a destination before the helper releases anything."""
    if not BODY <= caller < BODY + 0x10_0000 or target not in (COPY, CLEAR, REPLACE):
        return b""
    args = OWNERS.search(line)
    if not args or bool(args[2]) != (target == COPY) or bool(args[4]) != (target == CLEAR):
        raise ValueError(f"unrecognized ownership helper {line[:176]!r}")
    if target == CLEAR and int(args[4]) < int(args[3]):
        raise ValueError("invalid clear range")
    return (f"  call void @record_owner(i32 {caller - BODY}, ptr ".encode() + args[1] +
            b", ptr " + (args[2] or b"null") + b", i32 " + args[3] +
            b", i32 " + (args[4] or b"0") + b")\n")


class FlowTrace:
    """Map private block ids to printed order. Instrument only reachable blocks."""
    LABEL = re.compile(rb"^\d+:")
    FLOW = re.compile(r"^\[llvm\] flow (\d+) (\w+) (\d+) (\d+)$")
    ORDER = re.compile(r"^\[llvm\] order lumen_local_(\d+) ([0-9 ]+)$")

    def __init__(self, lines):
        self.by_unit, self.sites, self.active = {}, [], None
        self.pending = ()
        blocks = {}
        for line in lines:
            if not line.startswith("[llvm] "):
                continue
            match = self.FLOW.match(line)
            if match:
                unit, edge, pc, block = match.groups()
                row = dict(unit=int(unit), edge=edge, pc=int(pc), block=int(block), windows={})
                blocks.setdefault(int(unit), {}).setdefault(int(block), []).append(row)
                continue
            match = self.ORDER.match(line)
            if not match:
                continue
            unit = int(match[1]) - BODY
            if unit not in blocks:
                continue
            rows = blocks.pop(unit)
            sequence = list(map(int, match[2].split()))
            if len(set(sequence)) != len(sequence):
                raise ValueError(f"duplicate lowered block in body {unit}")
            self.by_unit[unit] = len(sequence), {i: rows[n] for i, n in enumerate(sequence) if n in rows}
        if blocks:
            raise ValueError(f"missing block order for {sorted(blocks)[:10]}")

    def start(self, unit):
        self.active = self.by_unit.pop(unit, None)
        self.index = 0
        self.pending = self.active[1].get(0, ()) if self.active else ()

    def step(self, line, out):
        if line.startswith(b"}"):
            if self.pending or self.index + 1 < self.active[0]:
                raise ValueError("the IR does not match the recorded block order")
            self.active = None
        elif self.LABEL.match(line):
            if self.pending:
                raise ValueError("missing terminator at a recorded block")
            self.index += 1
            self.pending = self.active[1].get(self.index, ())
        elif self.pending and line.strip() and not line.lstrip().startswith(b";") and b" = phi " not in line:
            for row in self.pending:
                row["ordinal"] = self.index
                site = (1 << 31) + len(self.sites)
                out.write(f"  call void @record_guest(i32 {site}, i32 -1)\n".encode())
                self.sites.append(row)
            self.pending = ()

    def finish(self):
        if self.active or self.by_unit:
            raise ValueError("unmatched body in the block log")


class GuardTrace:
    """Follow a twin's miss counter up to its call in the unoptimized body.

    These labels are IR line numbers, independent of the linker layout.
    Include both arms. Short-circuit guards do not all use the same polarity.
    """
    lookup = re.compile(rb"\bload i32, ptr @lumen_state_209_(\d+),")
    branch = re.compile(rb"^  br i1 (%[-\w.]+|true|false), label %([-\w.]+), label %([-\w.]+)")

    def __init__(self):
        self.target = None
        self.sites = []

    def step(self, line, at, caller, index, out):
        if line.startswith((b"define ", b"}")):
            self.target = None
        if caller is None or not BODY <= caller < BODY + 0x10_0000:
            return
        if index is not None:
            self.target = None
        if b"@lumen_state_209_" in line:
            hit = self.lookup.search(line)
            if hit:
                self.target = int(hit[1]), at
        if self.target is None or not line.startswith(b"  br i1 "):
            return
        branch = self.branch.match(line)
        if not branch:
            raise ValueError(f"unrecognized guard at line {at}")
        target, start = self.target
        identifier = (1 << 30) + len(self.sites)
        reg = f"%probe.branch.{at}".encode()
        out.write(b"  " + reg + b" = zext i1 " + branch[1] + b" to i32\n")
        out.write(f"  call void @record_guest(i32 {identifier}, i32 ".encode() + reg + b")\n")
        self.sites.append(dict(caller=caller - BODY, twin=target, start=start, line=at,
                               on_true=branch[2].decode(), on_false=branch[3].decode(),
                               taken=0, skipped=0))


def instrument(source, log, dest):
    """Count complete guest entries and completed twins including nested calls."""
    mapping = twin_units(log)
    names = None
    bodies, returns = set(), set()
    digest = hashlib.sha256()
    frame = caller = None
    sites = []
    guards = GuardTrace()
    with log.open(encoding="utf-8", errors="replace") as stream:
        flow = FlowTrace(stream)
    calls = re.compile(rb"\bcall .*?@lumen_local_(\d+)\(")
    number = 0
    with open_ir(source) as src, dest.open("wb") as out:
        for at, line in enumerate(src, 1):
            digest.update(line)
            if b'c"LMD1' in line:
                _, names = module_names(line)
            if line.startswith(b"define "):
                frame = caller = None
                func = DEFINITION.match(line)
                if func and func[1].startswith(b"lumen_local_"):
                    caller = local = int(func[1][12:])
                    if BODY <= local < BODY + 0x10_0000:
                        unit = local - BODY
                        bodies.add(unit)
                        flow.start(unit)
                        out.write(line)
                        out.write(f"  call void @record_guest(i32 {unit}, i32 -1)\n".encode())
                        continue
                    if TWIN <= local < TWIN + 0x10_0000:
                        frame = local - TWIN
                        if frame not in mapping:
                            raise ValueError(f"twin #{frame} missing from the exact IR log")
            if flow.active:
                flow.step(line, out)
            if line.startswith(b"}"):
                frame = caller = None
            index = None
            if caller is not None and b"@lumen_local_" in line and b"call " in line:
                hit = calls.search(line)
                if hit:
                    out.write(direct_probe(line, caller, int(hit[1])))
                    out.write(owner_probe(line, caller, int(hit[1])))
                if hit and int(hit[1]) - TWIN in mapping:
                    out.write(f"  call void @record_guest(i32 {(1 << 29) + len(sites)}, i32 -1)\n".encode())
                    index = int(hit[1]) - TWIN
                    sites.append((caller, index))
            guards.step(line, at, caller, index, out)
            if frame is not None and line.startswith(b"  ret "):
                unit = (1 << 28) + frame
                result = line[6:].strip()
                if result.startswith(b"i32 "):
                    status = result[4:]
                elif result.startswith(b"{ i32, "):
                    status = f"%probe.status.{number}".encode()
                    out.write(b"  " + status + b" = extractvalue " + result + b", 0\n")
                    number += 1
                else:
                    raise ValueError(f"unexpected twin result {result[:100]!r}")
                out.write(f"  call void @record_guest(i32 {unit}, i32 ".encode() + status + b")\n")
                returns.add(frame)
            out.write(line)
        out.write(b"\ndeclare void @record_guest(i32, i32)\ndeclare void @record_target(i32, i32, ptr, i32)\ndeclare void @record_owner(i32, ptr, ptr, i32, i32)\n")
    if names is None or bodies != set(range(len(names))):
        raise ValueError("the module image and body IDs disagree")
    if returns != set(mapping):
        raise ValueError("expected an unoptimized body for every twin")
    flow.finish()
    return digest.hexdigest(), names, mapping, sites, guards.sites, flow.sites


def tracer(units, phases, span, sites, guards, edges=0):
    return f"#define UNITS {units + span + sites + guards + edges}\n#define GUARDS {guards}\n#define SITES {sites}\n#define GUESTS {units}\n#define VARIANTS {span}\n#define WINDOWS {phases + 1}\n" + r"""
#include "dynamic.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
""" + WORD_HELPERS + r"""
#define BUCKETS 32768u
typedef struct { uint32_t window, unit, mode, native; uint64_t count; } Target;
static Target targets[BUCKETS];
typedef struct { uint64_t body, success, bail; } Count;
static Count counts[WINDOWS][UNITS];
static unsigned boundary;
static Clock original;
static void add_target(unsigned unit, unsigned mode, unsigned id) {
    unsigned w = boundary & 1 ? 1 + boundary / 2 : 0;
    if (w >= WINDOWS || unit >= GUESTS) abort();
    unsigned k = unit * 4099u + id * 31u + w * 113u + mode * 71u;
    for (unsigned j = 0; j < BUCKETS; ++j) {
        Target *p = &targets[(k + j) % BUCKETS];
        if (!p->count) *p = (Target){w, unit, mode, id, 0};
        if (p->window == w && p->unit == unit && p->mode == mode && p->native == id) {
            ++p->count;
            return;
        }
    }
    abort();
}
void record_target(uint32_t unit, uint32_t mode, const void *regs, uint32_t at) {
    unsigned t = tag(regs, at);
    unsigned id = t == 8 ? native_bucket(payload(regs, at)) : (t == 16 ? 4097 : 4098);
    add_target(unit, mode, id);
}
void record_owner(uint32_t unit, const void *regs, const void *source, uint32_t at, uint32_t end) {
    if (source) {
        unsigned a = tag(regs, at), b = tag(source, 0);
        unsigned same = a >= 16 && a == b && payload(regs, at) == payload(source, 0);
        add_target(unit, 64, (a >= 16) + 2 * (b >= 16) + 4 * same);
    } else if (end) {
        unsigned counted = 0;
        for (uint32_t j = at; j < end; ++j) counted += tag(regs, j) >= 16;
        add_target(unit, 65, (counted ? 1u : 0u) + (end - at == 1 ? 2u : 0u));
    } else {
        add_target(unit, 66, tag(regs, at) >= 16);
    }
}
static void finish(void) {
    for (unsigned j = 0; j < BUCKETS; ++j) {
        Target v = targets[j];
        if (v.count) fprintf(stderr, "target %u %u %u %u %llu\n",
            v.window, v.unit, v.mode, v.native, (unsigned long long)v.count);
    }
    fprintf(stderr, "boundaries %u\n", boundary);
    for (unsigned w = 0; w < WINDOWS; ++w)
        for (unsigned i = 0; i < UNITS; ++i) {
            Count n = counts[w][i];
            if (n.body || n.success || n.bail)
                fprintf(stderr, "unit %u %u %llu %llu %llu\n", w, i,
                    (unsigned long long)n.body, (unsigned long long)n.success, (unsigned long long)n.bail);
        }
}
static double observe(uint32_t source) {
    const double seconds = original(source);
    if (source == 1) ++boundary;
    return seconds;
}
void observe_clock(Context *ctx, Clock clock) {
    original = clock;
    if (atexit(finish)) abort();
    lumen_v1_set_clock(ctx, observe);
}
void record_guest(uint32_t unit, int32_t status) {
    unsigned w = boundary & 1 ? 1 + boundary / 2 : 0;
    if (unit >= (1u << 31)) unit = GUESTS + VARIANTS + SITES + GUARDS + (unit - (1u << 31));
    else if (unit >= (1u << 30)) unit = GUESTS + VARIANTS + SITES + (unit - (1u << 30));
    else if (unit >= (1u << 29)) unit = GUESTS + VARIANTS + (unit - (1u << 29));
    else if (unit >= (1u << 28)) unit = GUESTS + (unit - (1u << 28));
    if (w >= WINDOWS || unit >= UNITS) abort();
    Count *at = &counts[w][unit];
    if (status == -1) ++at->body;
    else if (status == 0) ++at->success;
    else ++at->bail;
}
"""


def profile(ll, log, runtime, driver, reference, folder, *, work=None):
    folder.mkdir(exist_ok=True, parents=True)
    work = folder if work is None else work
    work.mkdir(exist_ok=True, parents=True)
    traced, obj = work / "counted.ll", work / "counted.obj"
    digest, names, mapping, sites, guards, flow = instrument(ll, log, traced)
    span = max(mapping, default=-1) + 1
    phases = phase_names(reference)
    counter, observed = folder / "counter.c", folder / "observer.obj"
    counter.write_text(tracer(len(names), len(phases), span, len(sites), len(guards), len(flow)), encoding="ascii")
    subprocess.run(["llvm-objcopy", "--redefine-sym", "lumen_v1_set_clock=observe_clock", driver, observed], check=True)
    subprocess.run(["clang", "-Wno-override-module", "-O1", "-Xclang", "-disable-llvm-passes",
                    "-c", traced, "-o", obj], check=True, timeout=3600)
    exe = work / "counted.exe"
    subprocess.run(["clang", "-O2", "-fuse-ld=lld", "-I", CONSOLE / "programs",
                    counter, observed, obj, runtime, "-Wl,/STACK:16777216", "-o", exe], check=True)
    out, err = folder / "run.out", folder / "run.err"
    with out.open("wb") as stream, err.open("wb") as trace:
        subprocess.run([exe], check=True, stdout=stream, stderr=trace, timeout=1800)
    subprocess.run(["node", HERE / "check-state.mjs", reference, out], check=True)
    windows = ["outside", *phases]
    counts = {name: {} for name in windows}
    variants = {index: dict(unit=i, name=names[i], success=0, bail=0) for index, i in mapping.items()}
    active = [0] * len(sites)
    summary = [[0] * 3 for _ in names]
    raw = err.read_text(encoding="utf-8", errors="replace")
    if re.findall(r"^boundaries (\d+)$", raw, re.M) != [str(len(phases) * 2)]:
        raise ValueError("unexpected number of clock calls")
    def record(i, body, success, bail):
        return dict(unit=i, name=names[i], body=body, success=success, bail=bail)
    for row in re.findall(r"^unit (\d+) (\d+) (\d+) (\d+) (\d+)$", raw, re.M):
        w, i, body, success, bail = map(int, row)
        if i >= len(names) + span + len(sites) + len(guards):
            site = flow[i - len(names) - span - len(sites) - len(guards)]
            site["windows"][windows[w]] = body
            continue
        if i >= len(names) + span + len(sites):
            g = guards[i - len(names) - span - len(sites)]
            g["taken"] += bail
            g["skipped"] += success
            continue
        if i >= len(names) + span:
            active[i - len(names) - span] += body
            continue
        if i >= len(names):
            index = i - len(names)
            variants[index]["success"] += success
            variants[index]["bail"] += bail
            i = mapping[index]
        group = counts[windows[w]].setdefault(i, record(i, 0, 0, 0))
        for j, (field, calls) in enumerate(zip(("body", "success", "bail"), (body, success, bail))):
            group[field] += calls
            summary[i][j] += calls
    labels = [*native_labels(), "reference", "other"]
    targets = []
    owners = []
    kinds = {
        64: ("copy", {0: "plain", 1: "drop", 2: "retain", 3: "both", 7: "same"}),
        65: ("clear", {0: "plain run", 1: "counted run", 2: "plain", 3: "counted"}),
        66: ("replace", {0: "plain", 1: "counted"}),
    }
    for row in re.findall(r"^target (\d+) (\d+) (\d+) (\d+) (\d+)$", raw, re.M):
        w, i, mode, target, total = map(int, row)
        if mode in kinds:
            op, categories = kinds[mode]
            owners.append(dict(phase=windows[w], unit=i, name=names[i], operation=op,
                               category=categories[target], count=total))
            continue
        targets.append(dict(phase=windows[w], unit=i, name=names[i], target=labels[target],
                            args=mode & 15, receives=bool(mode & 16), result=bool(mode & 32), count=total))
    ordered = lambda rows: sorted(rows, key=lambda x: x["body"] + x["success"], reverse=True)
    report = {
        "ir_sha256": digest, "twins": mapping,
        "all": ordered(record(i, *row) for i, row in enumerate(summary) if any(row)),
        "phases": {name: ordered(rows.values()) for name, rows in counts.items()},
        "variants": variants,
        "direct_targets": sorted(targets, key=lambda x: -x["count"]),
        "ownership": sorted(owners, key=lambda x: -x["count"]),
        "guards": guards,
        "flow": [dict(row, name=names[row["unit"]]) for row in flow],
        "direct_calls": [
            dict(caller=caller, twin=index, count=active[j])
            for j, (caller, index) in enumerate(sites)
        ],
    }
    if not report["all"]:
        raise ValueError("no guest entries were observed")
    (folder / "calls.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(folder, "twins", len(mapping), "body/success/bail", list(map(sum, zip(*summary))))
    for row in report["all"][:10]:
        print(row)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("ll", "log", "runtime", "driver", "reference", "folder"):
        parser.add_argument(name, type=Path)
    profile(**{k: v.resolve() for k, v in vars(parser.parse_args()).items()})
