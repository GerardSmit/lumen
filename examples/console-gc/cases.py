"""Turn a language-independent suite into native case objects for sdk.py --tests.

Prepare once on a host with lumen-cli. Object generation can run separately
on a cross build machine. Every call and result comparison runs in the guest.
"""
import argparse
from collections import Counter
from dataclasses import replace
import hashlib
import itertools
import json
from pathlib import Path
import struct
import subprocess
import tempfile

from console_targets import CATALOG

HERE = Path(__file__).resolve().parent
TYPES = {"F64": "double", "F32": "float", "I32": "int", "I64": "long long"}
RECORD = (["F64*"], "F64")
TARGETS = tuple(CATALOG)


def word(kind, value):
    """Use a native union of matching width on both big and little endian CPUs."""
    width = int(kind[1:])
    if isinstance(value, str) and value.startswith("0x"):
        bits = int(value, 16)
    elif kind.startswith("F"):
        bits = int.from_bytes(struct.pack(">d" if width == 64 else ">f", value), "big")
    elif type(value) is int and -(1 << (width - 1)) <= value < (1 << (width - 1)):
        bits = value % (1 << width)
    else:
        raise ValueError(f"{value} is outside {kind}")
    if not 0 <= bits < (1 << width):
        raise ValueError(f"bit pattern outside {kind}")
    return f"{{.U{width}=0x{bits:x}ULL}}"


def driver(functions, cases):
    lines = ['#include "console_gc.h"', (HERE / "cases/driver.h").read_text(encoding="utf-8")]
    for name, (_, _, params, result) in functions.items():
        args = "double *" if (params, result) == RECORD else ", ".join(TYPES[t] for t in params) or "void"
        lines.append(f"extern {TYPES[result]} {name}({args});")
    lines.append("unsigned lumen_test_cases(unsigned char *codes) {")
    for index, case in enumerate(cases):
        if "record" in case:
            fn = case["record"]
            if functions[fn][2:] != RECORD or "checks" in case or "scene" in case:
                raise ValueError(f"{case['name']}: expected a single record update (F64*) -> F64")
            lines.append(f"  codes[{index}] = (unsigned char)lumen_run_record({fn});")
            continue
        if "scene" in case:
            fn = case["scene"]
            if functions[fn][2:] != (["F64", "F64"], "F64") or "checks" in case:
                raise ValueError(f"{case['name']}: expected a single scene update (F64,F64) -> F64")
            lines.append(f"  codes[{index}] = (unsigned char)lumen_run_scene({fn});")
            continue
        if not case["checks"]:
            raise ValueError(f"{case['name']}: no checks")
        lines.append(f"  codes[{index}] = 0;")
        at = 0
        # Identical calls share a loop and a read-only table in ROM, including
        # large operator suites. Keep every input out of the function's IR.
        for key, group in itertools.groupby(case["checks"], key=lambda item: (item[0], *item[3:])):
            fn, *mode = key
            if mode not in ([], ["same"], ["strict"]):
                raise ValueError(f"invalid comparison {mode}")
            _, _, params, result = functions[fn]
            if (params, result) == RECORD:
                raise ValueError("record pointers can only be supplied by a managed record case")
            vectors = list(group)
            lines.append(f"  {{ static const Word rows[][{len(params) + 1}] = {{")
            for _, inputs, expected, *_ in vectors:
                values = [word(t, v) for t, v in zip(params, inputs, strict=True)]
                values.append(word(result, expected))
                lines.append("    {" + ",".join(values) + "},")
            lines.append(f"  }}; for (unsigned j = 0; j < {len(vectors)}; ++j) {{")
            args = ", ".join(f"rows[j][{i}].{t}" for i, t in enumerate(params))
            lines.append(f"    Word got = {{.{result}={fn}({args})}};")
            expected = f"rows[j][{len(params)}]"
            if result.startswith("F"):
                good = f"equal_{result}(got,{expected},{int(mode == ['strict'])})"
            else:
                good = f"got.{result} == {expected}.{result}"
            lines.append(f"    if (!({good}) && !codes[{index}]) {{")
            lines.append(f"      unsigned n = {at + 1} + j; codes[{index}] = n < 253 ? n : 253;")
            lines.append("    }\n  } }")
            at += len(vectors)
    lines.append(f"  return {len(cases)};\n}}")
    return "\n".join(lines) + "\n"


def value_fields(kind):
    """Dense native aggregate descriptors emitted by the standalone compiler."""
    if not isinstance(kind, str):
        return None
    body = kind[6:] if kind.startswith("const ") else kind.removeprefix("out ")
    if not (body.startswith("{") and body.endswith("}*")):
        return None
    lanes = body[1:-2].split(",")
    if len(lanes) > 64 or not all(t in TYPES for t in lanes):
        return None
    return lanes


def record_count(entry, params, fields):
    """Leading record pointers use named doubles. Typed values have their own layout."""
    count = params.count("F64*")
    if count and not fields:
        raise ValueError(f"{entry} requires record_fields")
    if len(params) > 255 or params[:count] != ["F64*"] * count or not all(
            isinstance(t, str) and (t in TYPES or (not count and value_fields(t))) for t in params[count:]):
        raise ValueError(f"invalid parameter list for {entry}")
    return count


def run_exports(lumen, spec, output, exports, *, imports=(), mode="size", check=False, stderr=subprocess.PIPE):
    request = {"version": 1, "exports": exports, "imports": imports}
    spec.write_text(json.dumps(request, indent=2) + "\n", encoding="utf-8")
    output.unlink(missing_ok=True)
    output.with_suffix(".bc.json").unlink(missing_ok=True)
    return subprocess.run([lumen, "compile", "--backend", "llvm", "--llvm-exports", spec,
                           "--llvm-console", "portable", "--llvm-opt", mode,
                           "--emit", "llvm-bc", "-o", output],
                          check=check, stdout=subprocess.PIPE, stderr=stderr, timeout=120, text=True)


def compile_program(folder, lumen, mode, name, exports, *, imports=(), reject=None):
    bc = folder / (name + ".bc")
    proc = run_exports(lumen, folder / (name + ".json"), bc, exports, imports=imports, mode=mode)
    if reject:
        if not proc.returncode or reject not in proc.stderr or bc.exists():
            raise ValueError(f"{name}: expected rejection containing {reject!r}, got {proc.stderr}")
        (folder / (name + ".txt")).write_text(proc.stderr, encoding="utf-8")
        return
    if proc.returncode:
        raise ValueError(f"cannot compile {name} ({mode}): {proc.stderr}")
    from llvmlite import binding as llvm
    module = llvm.parse_bitcode(bc.read_bytes())
    module.verify()
    (folder / (name + ".ll")).write_text(str(module), encoding="utf-8")
    return json.loads(bc.with_suffix(".bc.json").read_text(encoding="utf-8"))


def compile_functions(lumen, functions, explicit, fields, *, stderr=None, closed=False, depth=None):
    """Submit one compiler module, then verify its public ABI independently."""
    from llvmlite import binding as llvm

    exports = []
    for symbol, (source, entry, params, result) in functions.items():
        count = record_count(entry, params, fields)
        numeric = [t for t in params[count:] if t in TYPES]
        if result not in TYPES and result != "void":
            raise ValueError(f"unsupported C signature for {entry}")
        if symbol in explicit and not numeric:
            raise ValueError(f"{entry} has no numeric inputs to specialize")
        spec = {"source": str(Path(source).resolve()), "entry": entry, "symbol": symbol,
                "closed": closed, "depth": depth}
        if count:
            spec.update(fields=fields, records=count)
        if symbol in explicit:
            spec.update(params=[t.lower() for t in numeric])
        exports.append(spec)
    if not exports:
        return llvm.parse_assembly("")
    with tempfile.TemporaryDirectory() as work:
        request, ir = Path(work) / "module.json", Path(work) / "module.bc"
        run_exports(lumen, request, ir, exports, check=True, stderr=stderr)
        report = json.loads(ir.with_suffix(".bc.json").read_text(encoding="utf-8"))
        if report["version"] != 1 or report["llvm"][0] > llvm.llvm_version_info[0]:
            raise ValueError(f"LLVM producer {report['llvm']} incompatible with {llvm.llvm_version_info}")
        module = llvm.parse_bitcode(ir.read_bytes())
        abi = {export["symbol"]: export for export in report["exports"]}
        if abi.keys() != functions.keys():
            raise ValueError("the module exported different names than requested")
        for symbol, (_, entry, params, result) in functions.items():
            item = abi[symbol]
            if item["params"] != list(params) or item["result"] != result:
                raise ValueError(f"expected {symbol}({', '.join(params)}) -> {result}, got {item}")
            verify_signature(module, symbol, entry, params, result)
    module.verify()
    return module


def verify_signature(module, symbol, entry, params, result):
    """The symbol must be defined with the requested public ABI."""
    try:
        fn = module.get_function(symbol)
    except NameError as exc:
        raise ValueError(f"no LLVM function for {entry}: {symbol}") from exc
    types = {"F64": "double", "F32": "float", "I32": "i32", "I64": "i64", "void": "void",
             "F64*": "ptr", "LumenContext*": "ptr", "LumenHandle**": "ptr"}
    types.update((t, "ptr") for t in params if value_fields(t))
    expected = f"{types[result]} ({', '.join(types[t] for t in params)})"
    if fn.is_declaration or str(fn.global_value_type) != expected:
        raise ValueError(f"LLVM type for {entry} does not match {expected}")


def save_module(folder, stem, module):
    """Only bitcode crosses LLVM versions. Text is a human-readable listing."""
    (folder / (stem + ".bc")).write_bytes(module.as_bitcode())
    (folder / (stem + ".ll")).write_text(str(module), encoding="utf-8")


def read_manifest(path):
    def unique_keys(pairs):
        obj = dict(pairs)
        if len(obj) != len(pairs):
            raise ValueError(f"{path}: duplicate manifest key")
        return obj

    return json.loads(path.read_text(encoding="utf-8"), object_pairs_hook=unique_keys)


def prepare(out, lumen, paths, shard):
    out.mkdir(parents=True, exist_ok=True)
    (out / "batch.json").unlink(missing_ok=True)
    functions, cases, skipped, explicit = {}, [], [], set()
    for path in paths:
        suite = read_manifest(path)
        if "record_fields" in suite and suite["record_fields"] != ["speed", "x"]:
            raise ValueError("use library.py with a custom client for other field layouts")
        # No source text from a suite is pasted into a C program or passed to
        # a shell. Assign private C names even to duplicate source symbols.
        identifiers = {}
        for key, (src, entry, params, result) in suite["functions"].items():
            symbol = f"lumen_case_{len(functions)}"
            identifiers[key] = symbol
            functions[symbol] = ((path.parent / src).resolve(), entry, params, result)
        explicit.update(identifiers[key] for key in suite.get("explicit_params", []))
        for case in suite["cases"]:
            for kind in ("scene", "record"):
                if kind in case:
                    case[kind] = identifiers[case[kind]]
            for item in case.get("checks", []):
                item[0] = identifiers[item[0]]
            cases.append(case)
        skipped.extend(suite.get("skipped", []))
    if (not cases or any(not isinstance(c["name"], str) or not c["name"] or not c["name"].isprintable()
                         for c in cases) or len({c["name"] for c in cases}) != len(cases)):
        raise ValueError("expected distinct, nonempty console cases")
    parts = (len(cases) + 59) // 60
    if shard is None and parts > 1:
        raise ValueError(f"{len(cases)} cases need {parts} batches, select --shard 1 through {parts}")
    if shard is not None and not 1 <= shard <= parts:
        raise ValueError(f"expected a shard in 1..{parts}")
    shard = shard or 1
    cases = cases[(shard - 1) * 60:shard * 60]
    used = {c[0] for case in cases for c in case.get("checks", [])}
    used.update(case[k] for case in cases for k in ("scene", "record") if k in case)
    functions = {k: v for k, v in functions.items() if k in used}
    (out / "driver.c").write_text(driver(functions, cases), encoding="utf-8")
    ir = compile_functions(lumen, functions, explicit, ["speed", "x"])
    save_module(out, "cases", ir)
    # Keep the complete unsupported inventory once, outside the per-platform
    # images. A large suite can have tens of thousands of unsupported files.
    if shard > 1:
        skipped = []
    (out / "unsupported.json").write_text(json.dumps(skipped, indent=2) + "\n", encoding="utf-8")
    checks = sum(len(c.get("checks", [])) for c in cases)
    scenes = sum("scene" in c or "record" in c for c in cases)
    write_manifest(out, [c["name"] for c in cases], ("cases.bc", "driver.c", "unsupported.json"),
                   checks, scenes, shard, parts, dict(Counter(item["reason"] for item in skipped)))
    print(f"Batch {shard}/{parts}: {len(cases)} cases, {checks} checks, {scenes} scenes, {len(skipped)} unsupported")


def hashes(folder, names):
    return {name: hashlib.sha256((folder / name).read_bytes()).hexdigest() for name in names}


def write_manifest(out, names, inputs, checks=0, scenes=0, shard=1, parts=1, unsupported=None, expected_trap=None,
                   expected_site=None, sdk_probe=False, device=False, heap=False):
    meta = {"cases": names, "checks": checks, "scenes": scenes,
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


def objects(out, platform, program, with_driver, *, optimize=True):
    folder = out / platform
    folder.mkdir(exist_ok=True)
    obj = folder / (program + ".o")
    ir = out / (program + ".bc")
    if CATALOG[platform]["emitter"] == "llc-24":
        import m68000
        if with_driver:
            m68000.client_object(folder, out / "driver.c")
        m68000.emit_object(ir, obj)
    else:
        import check
        target = check.TARGETS[platform]
        lower = None
        if platform == "wiiu":
            # Cemu 2.6 lacks crnand, generated for some JS shift masks.
            target = replace(target, features=CATALOG[platform]["game_features"])
            lower = wiiu_arithmetic
        if with_driver:
            check.client_object(target, folder / "driver.o", source=out / "driver.c", extra=("-I", HERE))
        check.emit_object(target, ir, obj, lower=lower, optimize=optimize)
    from native import requirements, rewrite_math
    rewrite_math(obj)
    requirements(obj)
    return obj


def emit(out, platform, program="cases", *, optimize=True):
    (out / platform / "cases.json").unlink(missing_ok=True)
    meta = json.loads((out / "batch.json").read_text(encoding="utf-8"))
    inputs = ("cases.bc", "driver.c", "unsupported.json") if program == "cases" else ("game.bc", "game.h", "driver.c")
    if hashes(out, inputs) != meta["inputs"]:
        raise ValueError(f"stale {program} inputs")
    obj = objects(out, platform, program, True, optimize=optimize)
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


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--stage", choices=("all", "prepare", "emit", "objects"), default="all")
    parser.add_argument("--lumen", type=Path)
    parser.add_argument("--suite", action="append", type=Path, help="repeat to combine suites")
    parser.add_argument("--shard", type=int, help="one-based batch of at most 60 native cases")
    parser.add_argument("--only", choices=TARGETS, nargs="+", default=TARGETS)
    args = parser.parse_args()
    out = args.out.resolve()
    if args.stage == "objects":
        # Original-language jobs publish only after all surviving batches
        # are known. A backend abort here cannot terminate the coordinator.
        for platform in args.only:
            (out / platform / "cases.json").unlink(missing_ok=True)
            objects(out, platform, "cases", True)
        return
    if args.stage != "emit":
        if not args.lumen:
            parser.error("--lumen is required to prepare a suite")
        prepare(out, args.lumen.resolve(), args.suite or [HERE / "cases/suite.json"], args.shard)
    if args.stage != "prepare":
        for platform in args.only:
            emit(out, platform)


if __name__ == "__main__":
    main()
