"""Count executed service calls in a copy of a single-threaded x64 hosted object."""

import argparse
from bisect import bisect_right
from collections import Counter
import json
from pathlib import Path
import re
import shutil
import struct
import subprocess
import sys

from inspect_ir import image_names

IDENTITY_PROBE = "lumen_v1_lookup_identity"
NAME_PROBE = "lumen_v1_lookup_name"
RUNTIME_CALL = rf"(?:lumen_d1_\w+|{IDENTITY_PROBE}|{NAME_PROBE})"
HERE = Path(__file__).resolve().parent
CONSOLE = HERE.parents[1] / "examples/console-gc"
sys.path.insert(0, str(CONSOLE))
from programs import driver_object  # noqa: E402


def twin_units(log):
    """Match private numeric IDs with original unit IDs from the compiler log."""
    twins = {}
    if log.exists():
        pattern = re.compile(r"^\[llvm\] numeric twin (\d+) of .*?: \(Key \{ (?:project: \w+, )?unit: (\d+),")
        with log.open(encoding="utf-8", errors="replace") as stream:
            for line in stream:
                match = pattern.match(line)
                if match:
                    index, unit = map(int, match.groups())
                    twins[index] = unit
    return twins


def phase_names(output):
    """The two silent bundles pair wall-clock calls around these operations."""
    with output.open(encoding="utf-8") as stream:
        metrics = json.loads(stream.readline())
    names = ["generated", "construction", "production"]
    if "firstDraw" in metrics:
        names += ["firstDraw", "frames60"]
    if any(n not in metrics for n in names):
        raise ValueError(f"{output} lacks benchmark phase names")
    return names


def native_labels():
    intrinsic = intrinsic_names()
    return [("method " if i >= 2048 else "") + intrinsic.get(i % 2048, f"#{i % 2048}")
              for i in range(4096)] + ["bound or extended"]


def intrinsic_names():
    abi = (HERE.parents[1] / "crates/lumen-vm/src/aot_abi/dynamic.rs").read_text(encoding="utf-8")
    intrinsic = {int(i): name for name, i in re.findall(r"\b([A-Z][a-zA-Z0-9]+)\s*=\s*(\d+);", abi)
                 if any(c.islower() for c in name)}
    return intrinsic


WORD_HELPERS = r"""
static unsigned tag(const void *regs, uint32_t index) {
    uint32_t t;
    memcpy(&t, (const char *)regs + (size_t)index * 16, sizeof(t));
    return t;
}
static uint64_t payload(const void *regs, uint32_t index) {
    uint64_t bits;
    memcpy(&bits, (const char *)regs + (size_t)index * 16 + 8, sizeof(bits));
    return bits;
}
static unsigned native_bucket(uint64_t word) {
    unsigned id = (unsigned)word;
    return id < 2048 ? id + ((word >> 32) & 1) * 2048 : 4096;
}
"""


def source(services, names, text_size, entry):
    # The service signature and word layout are in lumen-vm/src/aot_abi/dynamic.rs.
    # The driver is single threaded. No stack pointer survives a call.
    declarations = r"""
#include "dynamic.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static uint64_t clears[3], records[8], comparisons[32 * 32], probes[2], named_probes[2];
static uint64_t tests[32], arithmetic[32 * 32], arithmetic_ops[32], native_calls[4097], cells[2 * 32];
static uint64_t field_reads[2 * 32], index_reads[2 * 32], site_reads[2 * 32];
static uint64_t ops[32], mixed_ops[32], keys[32], receivers[32];
/* Count the first eight different slot layouts observed at a single
   field site. Shape tokens are compared as numbers and never dereferenced.
   The bounded tail is a hit count, not a distinct-layout count. */
typedef struct {
    uint32_t name, used;
    uint64_t shapes[8], hits[8], other, slow;
} FieldLayouts;
static FieldLayouts layouts[32768];
static void layout_read(uint32_t id, uint32_t name, uint64_t shape) {
    if (!id || id >= 32768) return;
    FieldLayouts *entry = layouts + id;
    entry->name = name;
    if (!shape) { ++entry->slow; return; }
    for (unsigned i = 0; i < entry->used; ++i) {
        if (entry->shapes[i] == shape) { ++entry->hits[i]; return; }
    }
    if (entry->used == 8) { ++entry->other; return; }
    entry->shapes[entry->used] = shape;
    ++entry->hits[entry->used++];
}
extern Status counted_lumen_program_main(Context *);
#ifdef PROFILE_METRICS
typedef struct {
    uint32_t allocations, reads, writes, releases, polls, observations, peak_slab_bytes, live, owners;
} Metrics;
extern Status lumen_v1_metrics(const Context *, Metrics *);
static void snapshot(const Context *ctx, const char *label) {
    Metrics info;
    if (lumen_v1_metrics(ctx, &info) != LUMEN_OK) abort();
    fprintf(stderr, "%s allocations=%u polls=%u peak_slab_bytes=%u live=%u owners=%u\n",
            label, info.allocations, info.polls, info.peak_slab_bytes, info.live, info.owners);
}
#endif
""" + WORD_HELPERS + r"""
static int numeric(unsigned t) { return t >= 4 && t <= 7; }
/* The returned object is still owned by register a. Read Direct.shape
   and Direct.slots in the Windows x64 ABI while no other code runs. */
static int has_slots(const void *regs, uint32_t index) {
    uintptr_t handle, view, shape, slots;
    if (tag(regs, index) != 16) return 0;
    memcpy(&handle, (const char *)regs + (size_t)index * 16 + 8, 8);
    memcpy(&view, (const char *)handle + 8, 8);
    if (!view || (view & 1)) return 0;
    memcpy(&shape, (const char *)view + 32, 8);
    memcpy(&slots, (const char *)view + 40, 8);
    return shape && !(shape & 1) && slots;
}
/* SHORT stores up to seven bytes in the low bytes and len | mode << 4
   in the high byte. Only use this for the two one-byte axis names. */
static int axis(const void *regs, uint32_t index, char name) {
    uint64_t bits;
    if (tag(regs, index) != 9) return 0;
    memcpy(&bits, (const char *)regs + (size_t)index * 16 + 8, sizeof(bits));
    return ((bits >> 56) & 15) == 1 && (bits & 255) == (unsigned char)name;
}
static void count(const char *group, unsigned index, uint64_t hits) {
    if (hits) fprintf(stderr, "LST %s %u %llu\n", group, index, (unsigned long long)hits);
}
"""
    fields = max(names, default=0) + 1
    declarations += f"enum {{ FIELD_COUNT = {fields} }};\n"
    declarations += f"static uint64_t hits[{len(services)}], fields[FIELD_COUNT], cached[FIELD_COUNT], methods[FIELD_COUNT], hinted[FIELD_COUNT], nil_fields[FIELD_COUNT], units[12];\n"
    declarations += "static uint64_t slots_nil[FIELD_COUNT], slots_num[FIELD_COUNT], index_slots[FIELD_COUNT], index_nil[FIELD_COUNT], index_nums[FIELD_COUNT], field_slots_before[FIELD_COUNT];\n"
    clock = next(k for k, v in intrinsic_names().items() if v == "ClockEpoch")
    declarations += f"enum {{ CLOCK_EPOCH = {clock} }}; static unsigned clocks;\n"
    declarations += f"static uint64_t phase[6][{len(services)}];\n"
    # Anchor return addresses to the one contiguous .text contribution.
    # A wrapper reached by a tail jump has its caller's return address.
    # Match the actual relocation and service as well, or leave it unattributed.
    declarations += f"""
static uint64_t sites[{text_size}];
static unsigned char ids[{text_size}];
static void site(uintptr_t pc, unsigned id) {{
    uintptr_t offset = pc - (uintptr_t)counted_lumen_program_main + {entry};
    if (offset >= {text_size}) return;
    ++sites[offset];
    if (!ids[offset]) ids[offset] = id + 1;
    else if (ids[offset] != id + 1) ids[offset] = 255;
}}
"""
    signatures = "Context *ctx, void *r, uint32_t a, uint32_t b, uint32_t c, uint32_t imm"
    wrappers = []
    for i, name in enumerate(services):
        extra = ""
        after = ""
        if name in ("lumen_d1_get_field", "lumen_d1_get_index"):
            field = name == "lumen_d1_get_field"
            group = "field_reads" if field else "index_reads"
            extra = "unsigned old = tag(r, a);"
            if field:
                extra += f"\n    if (imm < {fields}) ++fields[imm];"
                extra += """
    if (imm < FIELD_COUNT && has_slots(r, b)) ++field_slots_before[imm];
    uint32_t field_id = 0;
    if (c >> 1) {
        const char *request = (const char *)r + (size_t)(c >> 1) * 16;
        uint64_t marker;
        memcpy(&field_id, request + 4, 4);
        memcpy(&marker, request + 8, 8);
        if (marker != ~((uint64_t)field_id << 1)) field_id = 0;
    }"""
            else:
                extra += """
    uint32_t constant = 0;
    int shaped = 0;
    unsigned key_tag = tag(r, c);
    if (key_tag < 32) ++keys[key_tag];
    if (key_tag == 9 || key_tag == 17) {
        uint32_t aux;
        memcpy(&aux, (const char *)r + (size_t)c * 16 + 4, 4);
        uint32_t name = aux >> 4;
        if (name && name <= FIELD_COUNT) {
            constant = name;
            ++hinted[name - 1];
            shaped = has_slots(r, b);
            if (shaped) ++index_slots[name - 1];
        }
    }"""
            after = f"""
    if (status == LUMEN_OK) {{
        unsigned value = tag(r, a);
        unsigned key = (old >= 16) * 32 + value;
        if (value < 32) ++{group}[key];
"""
            if field:
                # Legacy replies use the scratch word. Current replies
                # use CallStack.methods[site - 1]. Both layouts here are x64.
                after += """
        if (value == 0 && imm < FIELD_COUNT) ++nil_fields[imm];
        if (value < 32 && (c >> 1)) {
            const char *site = (const char *)r + (size_t)(c >> 1) * 16;
            uint32_t slot;
            uint64_t shape;
            memcpy(&slot, site + 4, sizeof(slot));
            memcpy(&shape, site + 8, sizeof(shape));
            if (field_id) {
                uintptr_t stack, methods, count;
                memcpy(&stack, ctx, 8);
                memcpy(&methods, (const void *)(stack + 88), 8);
                memcpy(&count, (const void *)(stack + 96), 8);
                if (field_id <= count) {
                    const char *entry = (const char *)methods + (size_t)(field_id - 1) * 64;
                    memcpy(&shape, entry, 8);
                    memcpy(&slot, entry + 56, 4);
                    if (!slot) shape = 0;
                }
            }
            if (shape && !(shape & 1) && slot != UINT32_MAX) {
                ++site_reads[key];
                if (imm < FIELD_COUNT) ++cached[imm];
                layout_read(field_id, imm, shape);
            } else {
                layout_read(field_id, imm, 0);
            }
        }
"""
            else:
                after += """
        if (constant) {
            if (value == 0) ++index_nil[constant - 1];
            if (numeric(value)) ++index_nums[constant - 1];
            if (shaped && value == 0) ++slots_nil[constant - 1];
            if (shaped && numeric(value)) ++slots_num[constant - 1];
        }
"""
            after += "    }"
        elif name == "lumen_d1_get_called":
            extra = """
    if (imm < FIELD_COUNT) ++methods[imm];
    if (tag(r, b) < 32) ++receivers[tag(r, b)];"""
        elif name == "lumen_d1_call_native":
            extra = """
    uint64_t word = payload(r, a);
    unsigned id = (unsigned)word;
    if (word == CLOCK_EPOCH) {
#ifdef PROFILE_METRICS
        snapshot(ctx, "HEAP_CLOCK");
#endif
        ++clocks;
    }
    /* Classify the original arguments before the native service runs.
       Only the owned, counted-text case has a StrCore header. */
    if (word == ((UINT64_C(1) << 32) | 96)) {
        unsigned n = 0;
        if (a && b == 2 && c == (512 | 2)) {
            const char *on = (const char *)r + (size_t)(a - 1) * 16;
            unsigned type = tag(r, a - 1);
            n = type == 9 ? 1 : 2;
            if (type == 17) {
                uint32_t aux, cap;
                uintptr_t text;
                memcpy(&aux, on + 4, 4);
                memcpy(&text, on + 8, 8);
                memcpy(&cap, (const void *)(text + 8), 4);
                if ((aux & 7) != 1) n = 3;
                else if (cap & (1u << 28)) n = 4;
                else if (cap & (1u << 30)) n = (cap >> 31) ? 5 : 6;
                else if (!(cap >> 31)) n = 7;
                else {
                    unsigned t = tag(r, a + 1);
                    n = t == 5 ? 8 : t == 4 ? 9 : t == 6 ? 10 : 11;
                }
            }
        }
        ++units[n];
    }
    ++native_calls[native_bucket(word)];"""
        elif name == "lumen_d1_test":
            extra = "if (tag(r, b) < 32) ++tests[tag(r, b)];"
        elif name == "lumen_d1_get_cell":
            extra = "unsigned old = tag(r, a);"
            after = "if (status == LUMEN_OK && tag(r, a) < 32) ++cells[(old >= 16) * 32 + tag(r, a)];"
        elif name == "lumen_d1_arith":
            extra = """
    unsigned lhs = tag(r, b), rhs = (imm & 256) ? 31 : tag(r, c);
    if ((imm & 255) < 32) ++arithmetic_ops[imm & 255];
    if (lhs < 32 && rhs < 32) ++arithmetic[lhs * 32 + rhs];"""
        elif name == "lumen_d1_compare":
            extra = """
    unsigned lhs = tag(r, b), rhs = tag(r, c);
    if (imm < 32) ++ops[imm];
    if (imm < 32 && ((lhs == 4 && rhs == 5) || (lhs == 5 && rhs == 4))) ++mixed_ops[imm];
    if (lhs < 32 && rhs < 32) ++comparisons[32 * lhs + rhs];"""
        elif name == "lumen_d1_clear":
            extra = """
    for (uint32_t j = 0; j <= b; ++j) {
        unsigned t = tag(r, a + j);
        ++clears[t == 0 ? 0 : t < 16 ? 1 : 2];
    }"""
        elif name == "lumen_d1_new":
            extra = """
    int point = 0;
    if (imm == 4) {
        ++records[0];
        if (c == 2) {
            ++records[1];
            int numbers = numeric(tag(r, b + 1)) && numeric(tag(r, b + 3));
            if (numbers) ++records[2];
            if (axis(r, b, 'x') && axis(r, b + 2, 'y')) {
                ++records[3];
                if (numbers) { ++records[4]; point = 1; }
            }
            if (numbers && axis(r, b, 'y') && axis(r, b + 2, 'x')) ++records[5];
        }
    }"""
            after = """
    if (status == LUMEN_OK && imm == 4 && c && has_slots(r, a)) {
        ++records[6];
        if (point) ++records[7];
    }"""
        result, types, args = "Status", signatures, "ctx, r, a, b, c, imm"
        if name in (IDENTITY_PROBE, NAME_PROBE):
            result = "const void *"
            types, args = "const Context *ctx, const void *map, const void *key", "ctx, map, key"
            after = "++probes[status != NULL];" if name == IDENTITY_PROBE else "++named_probes[status != NULL];"
        wrappers.append(f"""
extern {result} {name}({types});
{result} counted_{name}({types}) {{
    site((uintptr_t)__builtin_return_address(0), {i});
    ++hits[{i}];
    ++phase[(clocks & 1) && clocks < 10 ? 1 + clocks / 2 : 0][{i}];
    {extra}
    {result} status = {name}({args});
    {after}
    return status;
}}
""")
    report = f"""
static void report(void) {{
    fprintf(stderr, "EPOCH %u\\n", clocks);
    for (unsigned p = 0; p < 6; ++p) {{
        for (unsigned i = 0; i < {len(services)}; ++i) {{
            if (phase[p][i]) fprintf(stderr, "PHASE %u %u %llu\\n", p, i, (unsigned long long)phase[p][i]);
        }}
    }}
    for (unsigned i = 0; i < {len(services)}; ++i) count("service", i, hits[i]);
    for (unsigned i = 0; i < {fields}; ++i) count("field", i, fields[i]);
    for (unsigned i = 0; i < {fields}; ++i) count("field_cached", i, cached[i]);
    for (unsigned i = 0; i < {fields}; ++i) count("method", i, methods[i]);
    for (unsigned i = 0; i < 12; ++i) count("text_unit", i, units[i]);
    for (unsigned i = 0; i < {fields}; ++i) count("field_nil", i, nil_fields[i]);
    for (unsigned i = 0; i < {fields}; ++i) {{
        count("index_hints", i, hinted[i]);
        count("index_shaped", i, index_slots[i]);
        count("index_shaped_nil", i, slots_nil[i]);
        count("index_shaped_numbers", i, slots_num[i]);
        count("index_nil", i, index_nil[i]);
        count("index_numbers", i, index_nums[i]);
        count("field_shaped", i, field_slots_before[i]);
    }}
    for (unsigned i = 1; i < 32768; ++i) {{
        const FieldLayouts *e = layouts + i;
        if (!e->used && !e->slow) continue;
        fprintf(stderr, "LAYOUT %u %u %llu %llu", i, e->name, (unsigned long long)e->slow, (unsigned long long)e->other);
        for (unsigned j = 0; j < e->used; ++j) fprintf(stderr, " %llu", (unsigned long long)e->hits[j]);
        fputc('\\n', stderr);
    }}
    for (unsigned i = 0; i < 2; ++i) count("identity", i, probes[i]);
    for (unsigned i = 0; i < 2; ++i) count("named_probe", i, named_probes[i]);
    for (unsigned i = 0; i < 3; ++i) count("clear", i, clears[i]);
    for (unsigned i = 0; i < 8; ++i) count("object", i, records[i]);
    for (unsigned i = 0; i < 4097; ++i) count("native", i, native_calls[i]);
    for (unsigned i = 0; i < 32 * 32; ++i) {{
        count("compare", i, comparisons[i]);
        count("arithmetic", i, arithmetic[i]);
    }}
    for (unsigned i = 0; i < 32; ++i) {{
        count("truth", i, tests[i]);
        count("arithmetic_ops", i, arithmetic_ops[i]);
        count("compare_ops", i, ops[i]);
        count("mixed_ops", i, mixed_ops[i]);
        count("index_keys", i, keys[i]);
        count("receivers", i, receivers[i]);
    }}
    for (unsigned i = 0; i < {text_size}; ++i) {{
        if (sites[i] && ids[i] != 255)
            fprintf(stderr, "SITE %u %u %llu\\n", i, ids[i]-1, (unsigned long long)sites[i]);
    }}
    for (unsigned i = 0; i < 2 * 32; ++i) {{
        count("field_values", i, field_reads[i]);
        count("index_values", i, index_reads[i]);
        count("cell_values", i, cells[i]);
        count("field_slots", i, site_reads[i]);
    }}
}}
Status lumen_program_main(Context *ctx) {{
    if (atexit(report)) abort();
    Status status = counted_lumen_program_main(ctx);
#ifdef PROFILE_METRICS
    snapshot(ctx, "HEAP");
#endif
    return status;
}}
"""
    return declarations + "".join(wrappers) + report


def program_text(obj, data):
    """The sole program text section and all its local and public COFF symbols."""
    _, sections, _, _, _, optional, _ = struct.unpack_from("<HHIIIHH", data)
    headers = [struct.unpack_from("<8s8xII", data, 20 + optional + i * 40) for i in range(sections)]
    [(size, start)] = [(size, pos) for name, size, pos in headers if name.rstrip(b"\0") == b".text"]
    text = data[start:start + size]
    symbols = subprocess.check_output(["llvm-nm", "-n", obj], text=True)
    by_address = {int(pc, 16): name for pc, name in re.findall(r"^([0-9A-Fa-f]+) [tT] (\w+)$", symbols, re.M)}
    return text, by_address


def guest_name(symbol, functions):
    if symbol.startswith("lumen_local_"):
        index = int(symbol.removeprefix("lumen_local_")) - ((1 << 27) + 0x10_0000)
        if 0 <= index < len(functions):
            return functions[index]
    return None


def code_map(obj, data, functions):
    """Map return addresses to symbols only for calls with a matching COFF relocation."""
    text, by_address = program_text(obj, data)
    addresses = sorted(by_address)
    relocations = subprocess.check_output(["llvm-objdump", "-r", obj], text=True)
    records = relocations.split("RELOCATION RECORDS FOR [.text]:")[1].split("RELOCATION RECORDS FOR")[0]
    sites = {}
    for addr, service in re.findall(rf"^([0-9A-Fa-f]+) IMAGE_REL_AMD64_REL32\s+({RUNTIME_CALL})$", records, re.M):
        offset = int(addr, 16)
        if not offset or text[offset - 1] != 0xE8:
            continue
        begin = addresses[bisect_right(addresses, offset) - 1]
        symbol = by_address[begin]
        name = guest_name(symbol, functions)
        sites[offset + 4] = (service, symbol, name, offset - 1 - begin)
    entry = next(pc for pc, name in by_address.items() if name == "lumen_program_main")
    return len(text), entry, sites


def heap_windows(phases, snapshots, final):
    """Split cumulative observations without counting the outside group twice."""
    if len(snapshots) != 2 * len(phases) or not final:
        raise RuntimeError("missing observation at a clock boundary")
    groups = {
        name: dict(allocations=end["allocations"] - start["allocations"],
                   polls=end["polls"] - start["polls"],
                   start_live=start["live"], end_live=end["live"],
                   cumulative_peak_bytes=end["peak_slab_bytes"])
        for name, start, end in zip(phases, snapshots[::2], snapshots[1::2])
    }
    groups["outside"] = {
        field: final[field] - sum(data[field] for data in groups.values())
        for field in ("allocations", "polls")
    }
    return groups


def profile(obj, runtime, reference, output, driver=None, metrics=False):
    clang = shutil.which("clang")
    if not clang:
        raise RuntimeError("clang is required")
    data = obj.read_bytes()
    header = b"LMD1\x02\0\0\0"
    if data.count(header) != 1 or data[:2] != b"\x64\x86":
        raise ValueError("expected an x64 Windows COFF object with one LMD1 v2 module")
    names, functions = image_names(data[data.index(header):])
    text_size, entry, sites = code_map(obj, data, functions)
    symbols = subprocess.check_output(["llvm-nm", "--undefined-only", "--format=just-symbols", obj], text=True)
    services = sorted(s for s in symbols.splitlines() if re.fullmatch(RUNTIME_CALL, s))
    if not 0 < len(services) < 255:
        raise ValueError("unexpected managed service count")
    output.mkdir(parents=True, exist_ok=True)
    mapping = output / "symbols.txt"
    mapping.write_text("".join(f"{s} counted_{s}\n" for s in [*services, "lumen_program_main"]), encoding="ascii")
    renamed = output / "renamed.obj"
    if obj.resolve() == renamed.resolve():
        raise ValueError("use a separate output directory")
    subprocess.run(["llvm-objcopy", f"--redefine-syms={mapping}", obj, renamed], check=True)
    wrappers = output / "counters.c"
    wrappers.write_text(source(services, names, text_size, entry), encoding="ascii")
    exe = output / "counted.exe"
    flags = ["-DPROFILE_METRICS"] if metrics else []
    subprocess.run([clang, "-O2", "-fuse-ld=lld", "-I", CONSOLE / "programs", *flags,
                    wrappers, driver or driver_object(output, clang), renamed, runtime,
                    "-Wl,/STACK:16777216", "-o", exe], check=True)
    stdout, stderr = output / "run.out", output / "run.err"
    with stdout.open("wb") as out, stderr.open("wb") as err:
        subprocess.run([exe.resolve()], stdout=out, stderr=err, timeout=1800, check=True)
    summarize(reference, output, names, sites, services, metrics)


def layout_counts(line, names):
    _, site, name, slow, other, *hits = line.split()
    if len(hits) > 8:
        raise ValueError("unexpected number of sampled layouts")
    return dict(site=int(site), name=names.get(int(name), "#" + name),
                without_slot=int(slow), overflow_hits=int(other),
                slot_hits=list(map(int, hits)),
                calls=int(slow) + int(other) + sum(map(int, hits)))


def summarize(reference, output, names, sites, services, metrics):
    stdout, stderr = output / "run.out", output / "run.err"
    subprocess.run(["node", HERE / "check-state.mjs", reference, stdout], check=True)
    tags = {0: "nil", 1: "null", 2: "hole", 3: "bool", 4: "int", 5: "num", 6: "int32",
            7: "float32", 8: "native", 9: "short", 10: "big_uint", 16: "ref", 17: "text"}
    lookup = dict(service=[s.removeprefix("lumen_d1_") for s in services], field=names,
                  compare=[f"{tags.get(x, x)}/{tags.get(y, y)}" for x in range(32) for y in range(32)],
                  identity=["miss", "hit"], named_probe=["retry", "resolved"], clear=["nil", "other_plain", "reference"],
                  object=["all", "two_fields", "two_numeric_fields", "xy", "numeric_xy", "numeric_yx",
                          "nonempty_with_slots", "numeric_xy_with_slots"], field_cached=names, index_hints=names)
    reads = [f"{old}_dst/{tags.get(tag, tag)}" for old in ("plain", "reference") for tag in range(32)]
    lookup.update(field_values=reads, index_values=reads, field_slots=reads)
    operands = [tags.get(t, str(t)) for t in range(32)]
    ops = ["eq", "ne", "lt", "le", "gt", "ge", "same", "strict", *map(str, range(8, 32))]
    lookup.update(index_keys=operands, receivers=operands, compare_ops=ops, mixed_ops=ops, method=names)
    native = native_labels()
    arithmetic_ops = ["add", "sub", "mul", "div", "idiv", "mod", "pow", "and", "or", "xor",
                      "shl", "shr", "ushr", *map(str, range(13, 32))]
    lookup.update(index_shaped=names, index_shaped_nil=names, index_shaped_numbers=names, index_nil=names, index_numbers=names, field_shaped=names)
    lookup.update(field_nil=names, text_unit=[
        "other_call", "short", "other_receiver", "other_units", "cons", "ascii_view", "view",
        "other_bytes", "ascii_num", "ascii_int", "ascii_int32", "ascii_other"])
    lookup.update(native=native, truth=operands, cell_values=reads, arithmetic_ops=arithmetic_ops,
                  arithmetic=[v.removesuffix("/31") + "/constant" if v.endswith("/31") else v
                              for v in lookup["compare"]])
    counts = {key: Counter() for key in lookup}
    calls, heap, snapshots, layouts = [], {}, [], []
    phases = ["outside", *phase_names(reference)]
    windows = [Counter() for _ in range(6)]
    epochs = 0
    for line in stderr.read_text(encoding="utf-8", errors="replace").splitlines():
        if line.startswith("LST "):
            _, group, index, value = line.split()
            key = names.get(int(index), f"#{index}") if lookup[group] is names else lookup[group][int(index)]
            counts[group][key] += int(value)
        elif line.startswith("LAYOUT "):
            layouts.append(layout_counts(line, names))
        elif line.startswith("EPOCH "):
            epochs = int(line.split()[1])
        elif line.startswith("PHASE "):
            _, at, index, value = line.split()
            windows[int(at)][lookup["service"][int(index)]] += int(value)
        elif line.startswith("SITE "):
            _, pc, service, value = line.split()
            where = sites.get(int(pc))
            if where and where[0] == services[int(service)]:
                _, symbol, name, offset = where
                calls.append(dict(service=lookup["service"][int(service)], symbol=symbol,
                                  function=name, offset=offset, hits=int(value)))
        elif line.startswith("HEAP_CLOCK "):
            snapshots.append({k: int(v) for k, v in re.findall(r"(\w+)=(\d+)", line)})
        elif line.startswith("HEAP "):
            heap = {k: int(v) for k, v in re.findall(r"(\w+)=(\d+)", line)}
    if not counts["service"]:
        raise RuntimeError("no counters were recorded")
    if sum(windows, Counter()) != counts["service"]:
        raise RuntimeError("phase counters do not account for all recorded services")
    # Each window includes its closing clock call. Outside includes setup,
    # warmup, JSON serialization and the opening calls.
    by_phase = {"wall_clock_calls": epochs}
    if epochs == 2 * (len(phases) - 1):
        by_phase["services"] = {name: dict(w.most_common()) for name, w in zip(phases, windows)}
        if metrics:
            by_phase["heap"] = heap_windows(phases[1:], snapshots, heap)
    else:
        by_phase["warning"] = "clock sequence changed, phase attribution unavailable"
    (output / "phases.json").write_text(json.dumps(by_phase, indent=2) + "\n", encoding="utf-8")
    result = {"total_calls": sum(counts["service"].values()),
              "mapped_calls": sum(call["hits"] for call in calls),
              "heap": heap,
              **{name: dict(values.most_common()) for name, values in counts.items()}}
    layouts.sort(key=lambda c: -c["calls"])
    (output / "layouts.json").write_text(json.dumps(layouts, indent=2) + "\n", encoding="utf-8")
    calls.sort(key=lambda c: -c["hits"])
    (output / "sites.json").write_text(json.dumps(calls, indent=2) + "\n", encoding="utf-8")
    (output / "counts.json").write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
    print(output, result["total_calls"], counts["service"].most_common(10))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("object", "runtime", "reference", "output"):
        parser.add_argument(name, type=Path)
    parser.add_argument("--driver", type=Path, help="hosted driver object with the desired context budgets")
    parser.add_argument("--metrics", action="store_true", help="runtime includes lumen-vm/aot-observe")
    args = parser.parse_args()
    profile(args.object, args.runtime, args.reference, args.output, args.driver, args.metrics)
