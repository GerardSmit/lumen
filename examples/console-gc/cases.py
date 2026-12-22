"""The case batches that sdk.py links into console images: bitcode, a C driver and a manifest.

A builder writes cases.bc, driver.c and unsupported.json once. emit() then makes the objects of one
console. Every call and comparison runs in the guest.
"""
from dataclasses import replace
import hashlib
import json
from pathlib import Path

from console_targets import CATALOG

HERE = Path(__file__).resolve().parent
TARGETS = tuple(CATALOG)
INPUTS = ("cases.bc", "driver.c", "unsupported.json")


def save_module(folder, stem, module):
    """Only bitcode crosses LLVM versions. Text is a human-readable listing."""
    (folder / (stem + ".bc")).write_bytes(module.as_bitcode())
    (folder / (stem + ".ll")).write_text(str(module), encoding="utf-8")


def hashes(folder, names):
    return {name: hashlib.sha256((folder / name).read_bytes()).hexdigest() for name in names}


def write_manifest(out, names, inputs, checks=0, shard=1, parts=1, unsupported=None, expected_trap=None,
                   expected_site=None, sdk_probe=False, device=False, heap=False):
    meta = {"cases": names, "checks": checks,
            "shard": shard, "shards": parts, "inputs": hashes(out, inputs),
            "unsupported": unsupported or {}}
    if expected_trap is not None:
        meta["expected_trap"] = expected_trap
    if expected_site:
        meta["expected_site"] = expected_site
    if sdk_probe:
        meta["sdk_probe"] = True
    if device:
        if not sdk_probe:
            raise ValueError("device measurements require the SDK probe")
        meta["device"] = True
    if heap:
        meta["heap"] = True
    meta["suite_id"] = hashlib.sha256(json.dumps(meta, sort_keys=True).encode()).hexdigest()
    (out / "batch.json").write_text(json.dumps(meta, indent=2) + "\n", encoding="utf-8")


def wiiu_arithmetic(module):
    """Keep the SDK float ABI while preserving subnormals under Cemu 2.6.

    Espresso supports IEEE mode. Cemu does not honor the FPSCR write and
    flushes tiny results to zero. Use the archive's compiler-builtins for
    scalar arithmetic. -hard-float would also change the calling convention
    for the SDK and the shared PowerPC objects.
    """
    from llvmlite import binding as llvm

    # llvmlite's binding layer exposes instructions read-only. Transform
    # only the canonical scalar operations we recognize, then verify the
    # new module. Never edit unrelated functions, attributes or constants.
    edits, declarations = {}, set()
    expected = 0
    for function in module.functions:
        for block in function.blocks:
            for inst in block.instructions:
                op = inst.opcode
                if op not in ("fadd", "fsub", "fmul", "fdiv"):
                    continue
                ty = str(inst.type)
                width = {"double": "df", "float": "sf"}.get(ty)
                source = str(inst)
                dest, sep, operands = source.partition(f" = {op} {ty} ")
                # Metadata belongs on the replacement call, not on either operand.
                pair, separator, metadata = operands.partition(", !dbg !")
                if separator and not metadata.isdecimal():
                    raise ValueError(f"unexpected metadata in Wii U arithmetic: {source}")
                args = pair.split(", ")
                if not width or not sep or len(args) != 2:
                    raise ValueError(f"unsupported Wii U arithmetic: {source}")
                name = f"__{op[1:]}{width}3"
                # Printing individual instructions can number !dbg nodes
                # differently from printing the whole module. Match just the
                # instruction, then use the module's actual metadata suffix.
                edits[source.partition(", !dbg !")[0]] = (
                    f"{dest} = call {ty} @{name}({ty} {args[0]}, {ty} {args[1]})")
                expected += 1
                declarations.add(f"declare {ty} @{name}({ty}, {ty})")
    if not edits:
        return module
    lines = str(module).splitlines()
    for index, line in enumerate(lines):
        instruction, separator, metadata = line.partition(", !dbg !")
        if instruction in edits:
            lines[index] = edits[instruction] + separator + metadata
            expected -= 1
    if expected:
        raise ValueError("unexpected LLVM formatting for Wii U arithmetic")
    text = "\n".join([*lines, *sorted(declarations)])
    rewritten = llvm.parse_assembly(text)
    rewritten.verify()
    return rewritten


def objects(out, platform, *, optimize=True):
    folder = out / platform
    folder.mkdir(exist_ok=True)
    obj = folder / "cases.o"
    ir = out / "cases.bc"
    if CATALOG[platform]["emitter"] == "llc-24":
        import m68000
        m68000.client_object(folder, out / "driver.c")
        m68000.emit_object(ir, obj)
    else:
        import check
        target = check.TARGETS[platform]
        lower = None
        if platform == "wiiu":
            # Cemu 2.6 lacks crnand, generated for some shift masks.
            target = replace(target, features=CATALOG[platform]["test_features"])
            lower = wiiu_arithmetic
        check.client_object(target, folder / "driver.o", source=out / "driver.c", extra=("-I", HERE))
        check.emit_object(target, ir, obj, lower=lower, optimize=optimize)
    from native import requirements, rewrite_math
    rewrite_math(obj)
    requirements(obj)
    return obj


def emit(out, platform, *, optimize=True):
    (out / platform / "cases.json").unlink(missing_ok=True)
    meta = json.loads((out / "batch.json").read_text(encoding="utf-8"))
    if hashes(out, INPUTS) != meta["inputs"]:
        raise ValueError("stale case inputs")
    obj = objects(out, platform, optimize=optimize)
    publish(out, platform, obj, meta)


def clear_batches(folder):
    """Never replay a previous successful image after a compiler failure."""
    for path in [folder, *folder.glob("part-*")]:
        (path / "batch.json").unlink(missing_ok=True)
        for platform in TARGETS:
            (path / platform / "cases.json").unlink(missing_ok=True)


def emit_batches(batches, platforms):
    flags = []
    for folder in batches:
        for platform in platforms:
            emit(folder, platform)
        flags.extend(["--cases", folder])
    return flags


def publish(out, platform, obj, meta):
    """Bind the final batch order to the two object files that will be linked."""
    meta.update(platform=platform, objects=hashes(obj.parent, ("driver.o", obj.name)))
    (obj.parent / "cases.json").write_text(json.dumps(meta, indent=2) + "\n", encoding="utf-8")
    print("Built", platform, obj.parent)
