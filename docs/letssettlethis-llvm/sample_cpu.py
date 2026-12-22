"""Attribute wprof's Windows x64 main-image samples to linked native and Lumen symbols.

Uses the same uninstrumented COFF object, archive and hosted driver as the timed run.
Self samples identify where execution was observed, not inclusive costs or call counts.
"""

import argparse
from bisect import bisect_right
from collections import Counter
import hashlib
import json
from pathlib import Path
import re
import subprocess

from inspect_ir import image_names
from profile_services import CONSOLE, HERE, guest_name, phase_names, program_text, twin_units


def linked_functions(path):
    data = path.read_text(encoding="utf-8", errors="replace")
    preferred = int(re.search(r"Preferred load address is ([0-9a-f]+)", data, re.I)[1], 16)
    # lld's MSVC map does not reliably include an "f" flag. Restrict
    # symbols to sections explicitly classified as CODE instead. Do not
    # include arbitrary data or absolute addresses from other sections.
    sections = set(re.findall(r"^\s*([0-9a-f]{4}):[0-9a-f]{8}\s+[0-9a-f]+H\s+\S+\s+CODE\b",
                              data, re.M | re.I))
    labels = {}
    for section, symbol, address in re.findall(
            r"^\s*([0-9a-f]{4}):[0-9a-f]{8}\s+(\S+)\s+([0-9a-f]{8,16})\b",
            data, re.M | re.I):
        if section in sections:
            labels.setdefault(int(address, 16) - preferred, symbol)
    if "lumen_program_main" not in labels.values():
        raise ValueError(f"{path} lacks the linked program entry point")
    return labels


def symbol_names(names):
    raw = sorted({n for n in names if n.startswith(("_R", "_ZN"))})
    if not raw:
        return {}
    result = subprocess.run(["llvm-cxxfilt"], text=True, input="\n".join(raw) + "\n",
                            capture_output=True, check=True).stdout.splitlines()
    return dict(zip(raw, result, strict=True))


def compiled_symbols(obj, local, functions):
    """Match names to this exact compilation. Older objects may lack a twin log."""
    log = obj.with_suffix(obj.suffix + ".log")
    twins = {n: functions[unit] for n, unit in twin_units(log).items() if 0 <= unit < len(functions)}
    base = 1 << 27
    special = ("load_constants", "copy_slot", "packed_read_tagged", "packed_read_double", "packed_write")
    calls = ("direct_call", "direct_call_moved", "construct", "direct_call_received", "direct_call_received_moved")
    result = {}
    for symbol in local.values():
        name = guest_name(symbol, functions)
        if name is not None:
            result[symbol] = ("compiled_functions", name)
            continue
        if not symbol.startswith("lumen_local_"):
            continue
        relative = int(symbol.removeprefix("lumen_local_")) - base
        if 0x40_0000 <= relative < 0x50_0000:
            n = relative - 0x40_0000
            result[symbol] = ("compiled_twins", f"twin #{n} {twins.get(n, '')}".strip())
        elif 0x30_0000 <= relative < 0x30_0000 + 16 * len(calls):
            mode, arity = divmod(relative - 0x30_0000, 16)
            result[symbol] = ("compiled_helpers", f"{calls[mode]}({arity})")
        elif 0x50_0000 <= relative < 0x50_0000 + len(special):
            result[symbol] = ("compiled_helpers", special[relative - 0x50_0000])
    return result


def observe_clock(driver, folder):
    """Wrap only the host clock in an auxiliary driver, preserving its return values."""
    renamed = folder / "observed-driver.obj"
    subprocess.run(["llvm-objcopy", "--redefine-sym", "lumen_v1_set_clock=observe_clock",
                    driver, renamed], check=True)
    clock = folder / "clock.c"
    clock.write_text(r"""
#include "dynamic.h"
#include <stdio.h>
#include <stdlib.h>
__declspec(dllimport) int __stdcall QueryPerformanceCounter(int64_t *);
static Clock original;
static int64_t ticks[64];
static unsigned used;
static double timed(uint32_t source) {
    double seconds = original(source);
    if (source == 1 && used < 64) QueryPerformanceCounter(&ticks[used++]);
    return seconds;
}
static void finish(void) {
    for (unsigned i = 0; i < used; ++i) fprintf(stderr, "LSTCLOCK %lld\n", (long long)ticks[i]);
}
void observe_clock(Context *ctx, Clock clock) {
    original = clock;
    if (atexit(finish)) abort();
    lumen_v1_set_clock(ctx, timed);
}
""", encoding="ascii")
    return [renamed, "-I", CONSOLE / "programs", clock]


def caller_candidate(stack, start, text, entries, local, compiled):
    """Find a possible guest return PC, filtering out data and helper addresses.

    An x64 E8 near call ends five bytes after the opcode. An external
    symbol has a zero REL32 addend in the input object. An already resolved
    displacement must point to a known entry. These are conservative
    estimates. An old return address can still survive in a stack slot.
    """
    for word in stack[2:].split(","):
        if not word:
            continue
        end = int(word, 16) - start
        site = end - 5
        if not (entries[0] <= site and end <= len(text) and text[site] == 0xE8):
            continue
        displacement = int.from_bytes(text[site + 1:end], "little", signed=True)
        if displacement and end + displacement not in local:
            continue
        base = entries[bisect_right(entries, site) - 1]
        symbol = local[base]
        group, name = compiled.get(symbol, (None, None))
        if group in ("compiled_functions", "compiled_twins"):
            return (symbol + " " + name).rstrip(), site - base
    return None


def observation_paths(folder, run):
    suffix = f"-{run}" if run > 1 else ""
    return folder / f"run{suffix}.out", folder / f"run{suffix}.err", folder / f"samples{suffix}.tsv"


def timed_samples(folder, phases, repeat):
    """Align each process to its own clocks before combining self samples."""
    for run in range(1, repeat + 1):
        output, trace, samples = observation_paths(folder, run)
        ticks = [int(x) for x in re.findall(r"^LSTCLOCK (\d+)", trace.read_text(errors="replace"), re.M)] if trace.exists() else []
        if len(ticks) != 2 * len(phases) or ticks != sorted(ticks) or any(t <= 0 for t in ticks):
            raise ValueError(f"{trace} has an unexpected wall-clock sequence, cannot attribute phases")
        if phases and phase_names(output) != phases:
            raise ValueError(f"{output} uses a different workload")
        last = -1
        for line in samples.read_text().splitlines():
            micros, at, *stamp = line.split()
            stack = stamp.pop() if stamp and stamp[-1].startswith("r:") else None
            if len(stamp) != int(bool(ticks)):
                raise ValueError("use a wprof built with --qpc support to split CPU samples")
            slot = bisect_right(ticks, int(stamp[0])) if ticks else 0
            window = phases[slot // 2] if slot % 2 else "outside"
            if int(micros) < last:
                raise ValueError(f"{samples} has a decreasing timestamp")
            last = int(micros)
            yield run, window, last, at, stack
        if last == -1:
            raise ValueError(f"no samples recorded for {samples}")


def summarize(obj, folder, repeat=1):
    data = obj.read_bytes()
    header = b"LMD1\x02\0\0\0"
    if data.count(header) != 1 or data[:2] != b"\x64\x86":
        raise ValueError("expected an x64 Windows COFF object with one LMD1 v2 module")
    _, functions = image_names(data[data.index(header):])
    text, local = program_text(obj, data)
    linked = linked_functions(folder / "program.map")
    labels = {v: k for k, v in linked.items()}
    offsets = {v: k for k, v in local.items()}
    start = labels["lumen_program_main"] - offsets["lumen_program_main"]
    if labels["lumen_program_open"] - offsets["lumen_program_open"] != start:
        raise ValueError("program text has been split or reordered by the linker")
    addresses = sorted(linked)
    entries = sorted(local)
    compiled = compiled_symbols(obj, local, functions)
    counts, sections, locations = Counter(), Counter(), Counter()
    trace = folder / "run.err"
    phases = phase_names(folder / "run.out") if trace.exists() and "LSTCLOCK " in trace.read_text(errors="replace") else []
    windows = {name: Counter() for name in ["outside", *phases]}
    parents = {name: Counter() for name in windows}
    guests = {name: Counter() for name in windows}
    stack_samples = 0
    durations = [0] * repeat
    by_run = [Counter() for _ in range(repeat)]
    for run, window, micros, at, stack in timed_samples(folder, phases, repeat):
        if stack is not None:
            stack_samples += 1
        current = windows[window]
        durations[run - 1] = micros
        by_run[run - 1][window] += 1
        if at == "-":
            current["outside_main_image"] += 1
            sections["outside_main_image"] += 1
            continue
        pc = int(at, 16)
        relative = pc - start
        guest = False
        if entries[0] <= relative < len(text):
            base = entries[bisect_right(entries, relative) - 1]
            symbol = local[base]
            group, name = compiled.get(symbol, ("compiled_helpers", None))
            sections[group] += 1
            guest = group in ("compiled_functions", "compiled_twins")
            if name is not None:
                symbol += " " + name
            locations[symbol, relative - base] += 1
        elif pc >= addresses[0]:
            # The map gives starting addresses. Alignment padding and folded
            # symbols go to the nearest preceding entry in this same image.
            symbol = linked[addresses[bisect_right(addresses, pc) - 1]]
            sections["runtime_and_driver"] += 1
        else:
            current["unmapped"] += 1
            sections["unmapped"] += 1
            continue
        counts[symbol] += 1
        current[symbol] += 1
        if guest:
            guests[window][symbol] += 1
        elif stack:
            origin = caller_candidate(stack, start, text, entries, local, compiled)
            if origin is not None:
                parents[window][origin[0], origin[1], symbol] += 1
                guests[window][origin[0]] += 1
    if not sections["compiled_functions"] or not sections["runtime_and_driver"]:
        raise ValueError("unexpectedly empty samples, check the program map")
    names = symbol_names(counts)
    report = {
        "object_sha256": hashlib.sha256(data).hexdigest(),
        "samples": sum(sections.values()), "last_us": durations[-1], "sections": dict(sections),
        "runs": [dict(last_us=d, samples_by_phase=dict(h)) for d, h in zip(durations, by_run)],
        "symbols": [{"count": n, "name": names.get(s, s), "symbol": s} for s, n in counts.most_common()],
        "program_locations": [{"count": n, "symbol": s, "offset": off} for (s, off), n in locations.most_common()],
    }
    if phases:
        report["phases"] = {
            label: {"samples": sum(hist.values()),
                    "symbols": [{"count": n, "name": names.get(s, s)} for s, n in hist.most_common()]}
            for label, hist in windows.items()
        }
        if sum(row["samples"] for row in report["phases"].values()) != report["samples"]:
            raise ValueError("lost samples while assigning phases")
    if stack_samples:
        if stack_samples != report["samples"]:
            raise ValueError("missing stack columns in some samples")
        # A second view of a subset of the self samples. Never add these
        # counts to the process total or present them as exact stack walks.
        report["estimated_guest_callers"] = {
            label: [{"count": n, "caller": caller, "offset": offset, "self": names.get(leaf, leaf)}
                    for (caller, offset, leaf), n in hist.most_common()]
            for label, hist in parents.items()
        }
    # Associate each sample with at most one guest frame. Report the
    # remainder, since the return-PC filter deliberately misses callers.
    report["guest_attribution"] = {}
    for label, hist in guests.items():
        total = sum(windows[label].values())
        inferred = sum(parents[label].values())
        direct = sum(hist.values()) - inferred
        if direct < 0 or direct + inferred > total:
            raise ValueError("a self sample was assigned more than once")
        report["guest_attribution"][label] = dict(
            samples=total, direct=direct, inferred=inferred, unassigned=total-direct-inferred,
            ranked=dict(hist.most_common()),
        )
    (folder / "self.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(folder, report["samples"], sections)
    for row in report["symbols"][:12]:
        print(f'{row["count"]:6d}  {row["name"][:144]}')
    return report


def sample(obj, runtime, driver, reference, wprof, folder, phases=False, callers=False, repeat=1):
    if repeat < 1:
        raise ValueError("repeat must be positive")
    folder.mkdir(exist_ok=True, parents=True)
    exe = folder / "program.exe"
    hosted = observe_clock(driver, folder) if phases else [driver]
    subprocess.run(["clang", "-fuse-ld=lld", *hosted, obj, runtime,
                    "-Wl,/STACK:16777216", f"-Wl,/MAP:{folder / 'program.map'}", "-o", exe], check=True)
    flags = ["--qpc"] if phases else []
    if callers:
        flags.append("--callers")
    for run in range(1, repeat + 1):
        out, trace, samples = observation_paths(folder, run)
        with out.open("wb") as stream, trace.open("wb") as err:
            subprocess.run([wprof, "--rva", samples, *flags, "--", exe],
                           check=True, stdout=stream, stderr=err, timeout=1800)
        subprocess.run(["node", HERE / "check-state.mjs", reference, out], check=True)
    report = summarize(obj, folder, repeat)
    if callers and "estimated_guest_callers" not in report:
        raise ValueError("rebuild wprof with --rva --callers output support")
    return report


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("obj", "runtime", "driver", "reference", "wprof", "folder"):
        parser.add_argument(name, type=Path)
    parser.add_argument("--phases", action="store_true", help="align samples with hosted clock calls")
    parser.add_argument("--callers", action="store_true", help="estimate guest callers of runtime and helper samples")
    parser.add_argument("--repeat", type=int, default=1, help="sample this many processes, checking each output")
    args = parser.parse_args()
    sample(**{k: v.resolve() if isinstance(v, Path) else v for k, v in vars(args).items()})
