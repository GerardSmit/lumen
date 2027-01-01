"""The cross-language console catalog. Keep SDK-specific logic in sdk.py."""
import json
import re
from pathlib import Path

HERE = Path(__file__).resolve().parent
CATALOG = json.loads((HERE / "targets.json").read_text(encoding="utf-8"))


def validate(name, target):
    if target["slab_bytes"] not in (8192, 32768) or target["float_abi"] not in ("soft", "single", "hard"):
        raise ValueError(f"{name}: unsupported archive ABI")
    if target["emitter"] not in ("llc-24", "llvmlite"):
        raise ValueError(f"{name}: unknown object emitter")
    # Rust custom targets must also describe registers, relocations and
    # atomics. Reject any disagreement with the LLVM/C side before building.
    if "rust_spec" in target:
        path = HERE / target["rust_spec"]
        spec = json.loads(path.read_text(encoding="utf-8"))
        if (path.stem != target["rust"] or spec["llvm-target"] != target["triple"]
                or spec["cpu"] != target["cpu"] or spec.get("features", "") != target["features"]
                or spec["target-pointer-width"] != 32 or spec["panic-strategy"] != "abort"):
            raise ValueError(f"{name}: Rust and C target descriptions disagree")
        # On MIPS I, filling a call's delay slot with a load can leave
        # the previous register value visible in the callee's first instruction.
        if (target["cpu"] == "mips1") != ("-disable-mips-delay-filler" in spec.get("llvm-args", ())):
            raise ValueError(f"{name}: delay-slot policy differs between Rust and LLVM")
        # LLVM 22's shrink wrapping crashes on 64-bit division under O32.
        if spec["llvm-target"].startswith("mipsel") != ("-enable-shrink-wrap=false" in spec.get("llvm-args", ())):
            raise ValueError(f"{name}: shrink-wrap policy differs")
    return target


for key, value in CATALOG.items():
    validate(key, value)

# The console-gc service that provides each optional runtime feature the compiler reports
# (`runtime features:` on the error channel of `lumen compile --llvm-dynamic`).
RUNTIME_SERVICES = {
    "aot-json": "dynamic-codecs", "aot-regex": "dynamic-codecs", "aot-buffer": "dynamic-codecs",
    "aot-bigint": "dynamic-codecs", "aot-compress": "dynamic-compress", "aot-digest": "dynamic-digest", "aot-decimal": "dynamic-decimal",
    "aot-normalize": "dynamic-normalize",
}


def runtime_features(stderr):
    """The individual VM features a compile asked for."""
    return sorted({f for line in stderr.splitlines() if line.startswith("runtime features:")
                   for f in line.split(":", 1)[1].split()})


def runtime_services(stderr):
    """The sorted console-gc services a compile asked for."""
    return sorted({RUNTIME_SERVICES[f] for f in runtime_features(stderr) if f in RUNTIME_SERVICES})


def missing_services(needed, included):
    """The services a program needs that an archive with these options leaves out."""
    included = set(included)
    if included & {"dynamic-codecs", "dynamic-compress", "dynamic-digest", "dynamic-decimal"}:
        included.update({"dynamic-codecs", "dynamic-normalize"})
    return sorted(set(needed) - included)


def service_options(parser):
    """Additive archive features. Choose only the services under test."""
    for name, description in [
        ("packet", "the parser-free bytecode fixture"),
        ("reload", "safe-point replacement of numeric bytecode"),
        ("device-metrics", "allocator counters for hardware measurements"),
        ("managed", "managed arrays and observer"),
        ("storage", "bounded array, text, table and record storage"),
        ("number-map", "ordered tables with binary64 keys"),
        ("array-sum", "ordered binary64 reduction over a vector prefix"),
        ("calls", "closures, dispatch and explicit exceptions"),
        ("suspension", "counted resume state and host-polled jobs"),
        ("dynamic", "the general tagged-register tier and its fibers"),
        ("dynamic-codecs", "the dynamic tier with JSON, patterns, buffers, big integers and Unicode normalization"),
        ("dynamic-compress", "the dynamic codecs with zlib, deflate and gzip"),
        ("dynamic-digest", "the dynamic codecs with message digests and HMAC"),
        ("dynamic-decimal", "the dynamic codecs with decimal arithmetic"),
        ("dynamic-normalize", "the dynamic tier with Unicode normalization"),
    ]:
        parser.add_argument("--" + name, dest="services", action="append_const", const=name, default=[],
                            help="include " + description)


def machine(llvm, triple, cpu, features):
    return llvm.Target.from_triple(triple).create_target_machine(
        cpu=cpu, features=features, reloc="static")


def n32_abi(text):
    """Apply the C word-extension convention to target-neutral Lumen bitcode.

    Even an unsigned int is sign-extended to the full 64-bit N32 register.
    The opaque pointer ABI and the low 32 bits of the word do not change.
    Only the outer signature of direct C calls and functions is affected.
    """
    lines = text.splitlines()
    boundary = re.compile(r"^(?:(?:define|declare) |  (?:%[-\w.]+ = )?(?:tail |musttail |notail )?call )"
                          r"[^@]*@([-\w.$]+)\(")
    for index, line in enumerate(lines):
        match = boundary.match(line)
        if not match or match[1].startswith("llvm."):
            continue
        header = line[:match.end()]
        if re.search(r"\b(?:fastcc|coldcc)\b", header):
            continue
        if re.search(r"(?<!signext )\bi32 @", header):
            if "zeroext" in header:
                raise ValueError(f"unexpected N32 return extension: {header}")
            header = header.replace("i32 @", "signext i32 @")
        # A constant expression argument can itself contain a comma and
        # an i32 index. Do not edit that index or attributes such as range.
        start, depth = match.end(), 0
        parts = [header]
        for pos in range(start, len(line)):
            c = line[pos]
            if depth == 0 and c in ",)":
                arg = line[start:pos]
                if re.match(r"\s*i32\b", arg) and not re.search(r"\bsignext\b", arg):
                    if "zeroext" in arg:
                        raise ValueError(f"unexpected N32 parameter extension: {arg}")
                    arg = arg.replace("i32", "i32 signext", 1)
                parts.extend([arg, c])
                if c == ")":
                    parts.append(line[pos+1:])
                    lines[index] = "".join(parts)
                    break
                start = pos + 1
            elif c in "([{<":
                depth += 1
            elif c in ")]}>":
                depth -= 1
        else:
            raise ValueError(f"unsupported N32 signature: {line}")
    return "\n".join(lines) + "\n"


def cemu_unsupported(words):
    """Report CR NAND (opcode 19, XO 225) in big-endian Wii U test code."""
    for i, word in enumerate(words):
        if word & 0xfc0007ff == (19 << 26) | (225 << 1):
            yield i * 4


def mips1_calls(words):
    """Report a load in a control transfer's delay slot, in MIPS I text."""
    for i, (op, slot) in enumerate(zip(words, words[1:])):
        major = op >> 26
        if (1 <= major <= 7 or (major == 0 and op & 63 in (8, 9))) and 32 <= slot >> 26 <= 38:
            yield i * 4


if __name__ == "__main__":
    # LLVM's command-line options are global. Apply this one in a private
    # emitter so a PSX job cannot alter subsequent PSP or N64 output.
    import sys
    from llvmlite import binding as llvm

    target = CATALOG[sys.argv[1]]
    if target["cpu"] != "mips1":
        raise ValueError("the isolated emitter is only needed on MIPS I")
    llvm.initialize_all_targets()
    llvm.initialize_all_asmprinters()
    llvm.set_option("console", "-disable-mips-delay-filler")
    code = llvm.parse_bitcode(sys.stdin.buffer.read())
    code.verify()
    sys.stdout.buffer.write(machine(llvm, code.triple, target["cpu"], target["features"]).emit_object(code))
