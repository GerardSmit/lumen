"""Summarize static call sites in Lumen's textual LLVM output. No LLVM bindings required."""

import argparse
from collections import Counter
import gzip
import hashlib
import json
from pathlib import Path
import re
import struct


def open_ir(path):
    """Read the exact IR bytes, including locally archived .ll.gz files."""
    if path.suffix == ".ll" and not path.exists():
        path = path.with_suffix(".ll.gz")
    return gzip.open(path, "rb") if path.suffix == ".gz" else path.open("rb")


SERVICE = re.compile(rb"\bcall\b[^@\n]*@lumen_d1_(\w+)\(")
DEFINITION = re.compile(rb"^define\b[^@]*@([^ (]+)\(")
REGISTRATION = re.compile(rb"@lumen_v1_module_code\([^,]+, i32 (\d+), ptr (?:nonnull )?@(\w+)\)")
# See dynamic/body/literals.rs. This local helper contains one dynamic
# service call and receives immutable pool indices for a range of registers.
LOADER = f"lumen_local_{(1 << 27) + 0x50_0000}"
LOADER_CALL = b"@" + LOADER.encode() + b"("


def module_names(line):
    """Read only the constant and function sections of the LMD1 v2 image."""
    literal = re.search(rb'\[(\d+) x i8\] c"(LMD1.*)"', line)
    if not literal:
        raise ValueError("expected an LLVM byte-string module image")
    data = re.sub(rb"\\(\\|[\da-fA-F]{2})",
                  lambda m: b"\\" if m[1] == b"\\" else bytes([int(m[1], 16)]), literal[2])
    if len(data) != int(literal[1]):
        raise ValueError("incorrect LLVM module image length")
    return image_names(data)


def image_names(data):
    """Read an LMD1 prefix from a byte literal or a compiled object."""
    if not data.startswith(b"LMD1"):
        raise ValueError("expected an LMD1 image")
    offset = 4

    def take(n):
        nonlocal offset
        offset += n
        if offset > len(data):
            raise ValueError("truncated LMD1 module metadata")
        return data[offset - n:offset]

    def word():
        return int.from_bytes(take(4), "little")

    version = word()
    if version != 2:
        raise ValueError(f"unsupported LMD1 image version {version}, expected 2")
    take(16)  # Module rules. Tags and section layouts are in lumen-vm/src/aot_abi/dynamic.rs.
    texts, names = {}, []
    for i in range(word()):
        tag = take(1)[0]
        if tag <= 8:
            take((0, 0, 0, 1, 8, 8, 4, 4, 4)[tag])
        elif tag == 16:
            texts[i] = take(word()).decode(errors="backslashreplace")
        elif tag in (0x40, 0x41, 0x47):  # Big integer, bytes, symbol
            if tag == 0x40:
                take(1)
            take(word())
        elif 0x42 <= tag <= 0x46:  # Composite constants, two indices per map entry
            take(word() * (8 if tag == 0x46 else 4))
        else:
            raise ValueError(f"unsupported LMD1 constant tag {tag}")
    for _ in range(word()):
        name, _, _, _, _, _, named, _, _, defaults = struct.unpack("<II8H", take(24))
        names.append(texts.get(name))
        take(4 * (named + defaults))
    return texts, names


def relate_samples(blocks, samples):
    """Match CPU self samples to symbols in the pre-optimization module."""
    hits = []
    for row in samples["symbols"]:
        key, _, name = row["symbol"].partition(" ")
        if key in blocks:
            hits.append(dict(symbol=key, name=name, samples=row["count"], blocks=blocks[key]))
    if not hits:
        raise ValueError("no sampled functions match this IR")
    hits.sort(key=lambda hit: -hit["samples"])
    return dict(
        object_sha256=samples["object_sha256"],
        matched_samples=sum(hit["samples"] for hit in hits),
        total_samples=samples["samples"],
        above={cut: dict(functions=sum(n > cut for n in blocks.values()),
                         samples=sum(hit["samples"] for hit in hits if hit["blocks"] > cut))
               for cut in (1000, 1500, 3000, 5000, 10000, 15000)},
        functions=hits,
    )


def inspect(path, *, records=False, samples=None):
    digest = hashlib.sha256()
    services = Counter()
    functions = Counter()
    definitions = branches = floats = 0
    instructions = Counter()
    literal_runs = literal_slots = 0
    large = 0
    blocks = 0
    current = None
    sizes = {}
    metadata = None
    registration, bodies = {}, {}
    widths, pairs = Counter(), Counter()
    with open_ir(path) as source:
        for lineno, line in enumerate(source, 1):
            digest.update(line)
            if line.startswith(b"define "):
                current = DEFINITION.match(line)[1].decode()
                blocks = 1  # LLVM's unnamed entry block has no printed label.
                definitions += 1
                if records:
                    loads, bodies[current] = {}, Counter(line=lineno)
            elif current and line.startswith(b"}"):
                sizes[current] = blocks
                large += blocks > 1500
                current = None
            elif current and line[:1].isdigit() and b":" in line:
                blocks += 1
            elif records and line.startswith(b"@") and b'c"LMD1' in line:
                if metadata is not None:
                    raise ValueError("expected a single LMD1 module image")
                metadata = module_names(line)
            elif current and line.startswith(b"  "):
                branches += line.startswith(b"  br i1 ")
                floats += b" = fcmp " in line
                if b" = load " in line:
                    instructions["load"] += 1
                elif line.startswith(b"  store "):
                    instructions["store"] += 1
                elif b" = phi double " in line:
                    instructions["phi_double"] += 1
                elif line.startswith(b"  switch "):
                    instructions["switch"] += 1
                if LOADER_CALL in line and b"call " in line:
                    literal_runs += 1
                    args = re.findall(rb"\bi32 (-?\d+)\b", line.split(LOADER_CALL, 1)[1])
                    if len(args) == 2:
                        first, count = map(int, args)
                        literal_slots += count
                        if records:
                            bodies[current]["literal_runs"] += 1
                            bodies[current]["literal_slots"] += count
                            # The helper's data may replace a last-seen name.
                            for reg in range(first, first + count):
                                loads.pop(reg, None)
                    elif records:
                        raise ValueError(f"expected constant run operands at line {lineno}")
                if b"@lumen_d1_" in line and (match := SERVICE.search(line)):
                    op = match[1].decode()
                    services[op] += 1
                    functions[current] += 1
                    if not records:
                        continue
                    body = bodies[current]
                    body[op] += 1
                    if op not in ("new", "load") or current == LOADER:
                        continue
                    args = re.findall(rb"\bi32 (-?\d+)\b", line)
                    if len(args) != 4:
                        raise ValueError(f"expected constant service operands at line {lineno}")
                    dst, first, count, imm = map(int, args)
                    if op == "load":
                        loads[dst] = imm
                    elif imm == 4:  # OBJECT, consecutive key/value pairs
                        widths[count] += 1
                        body["objects"] += 1
                        if count == 2:
                            # Textual predecessors only. No path or alias analysis.
                            pairs[loads.get(first), loads.get(first + 2)] += 1
                    elif imm == 0:
                        body["lists"] += 1
                elif records and b"@lumen_v1_module_code" in line and (match := REGISTRATION.search(line)):
                    registration[match[2].decode()] = int(match[1])
        size = source.tell()
    if not definitions or current:
        raise ValueError(f"{path} has no definitions or an incomplete function")
    result = dict(bytes=size, sha256=digest.hexdigest(),
                  definitions=definitions, conditional_branches=branches, fcmp=floats,
                  instructions=dict(instructions), definitions_over_1500_numbered_blocks=large,
                  literal_runs=literal_runs, literal_slots=literal_slots,
                  service_calls=sum(services.values()), by_service=dict(services.most_common()),
                  most_service_sites=functions.most_common(10))
    if records:
        if metadata is None:
            raise ValueError(f"{path} has no supported LMD1 module image")
        texts, names = metadata
        if sorted(registration.values()) != list(range(len(names))) or registration.keys() - bodies.keys():
            raise ValueError("module registrations do not match function metadata and LLVM definitions")
        result["records"] = dict(
            objects=sum(widths.values()),
            object_widths=dict(sorted(widths.items())),
            lists=sum(b["lists"] for b in bodies.values()),
            two_field_key_candidates=[(texts.get(x), texts.get(y), n) for (x, y), n in pairs.most_common()],
            functions={s: dict(index=i, name=names[i], **bodies[s]) for s, i in registration.items()})
    if samples is not None:
        result["sampled_functions"] = relate_samples(sizes, samples)
    return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--records", action="store_true", help="decode LMD1 v2 function names and record sites")
    parser.add_argument("--samples", type=Path, help="sample_cpu.py self.json from the same compiler and source")
    parser.add_argument("--object", type=Path, help="sampled .obj, required with --samples")
    parser.add_argument("files", nargs="+", type=Path)
    args = parser.parse_args()
    try:
        if bool(args.samples) != bool(args.object):
            parser.error("--samples and --object must be passed together")
        samples = None
        if args.samples:
            if len(args.files) != 1:
                parser.error("--samples requires one unoptimized .ll file")
            samples = json.loads(args.samples.read_bytes())
            with args.object.open("rb") as obj:
                if hashlib.file_digest(obj, "sha256").hexdigest() != samples["object_sha256"]:
                    parser.error("sampled object checksum mismatch")
        print(json.dumps({str(path): inspect(path, records=args.records, samples=samples)
                          for path in args.files}, indent=2))
    except (OSError, ValueError) as error:
        parser.error(str(error))
