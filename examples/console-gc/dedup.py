"""Measure duplicate code in Lumen exports. No SDK, workspace build or ROM needed."""
import argparse
import json
import os
from pathlib import Path
import shutil
import struct
import subprocess
import tempfile

from elftools.elf.elffile import ELFFile
from llvmlite import binding as llvm

import check
from interop import BYTES

FIX = Path(__file__).with_suffix("")
DS = check.descriptor("ds")
MASK = 0x13579BDF
ROOTS = {
    "twice": "Twice", "again": "Again", "copy_twice": "Twice",
    "different": "Different", "mask": "Mask", "bias": "Bias",
    "echo_cs": "Echo", "echo_pas": "echo_pas",
}


def run(*cmd, **kwargs):
    p = subprocess.run(cmd, capture_output=True, text=True, timeout=90, **kwargs)
    if p.returncode:
        raise RuntimeError(f"{cmd[0]} exited {p.returncode}: {p.stderr[-1200:]} {p.stdout[-500:]}")
    return p.stdout


def require(ok, message):
    if not ok:
        raise ValueError(message)


def build_fixture(work):
    # Use the installed SDK directly. No restore or persistent build server.
    sdk, root = run("dotnet", "--list-sdks").strip().splitlines()[-1].split(" [")
    root = Path(root.rstrip("]"))
    refs = root.parent / "packs/Microsoft.NETCore.App.Ref"
    major = sdk.split(".")[0]
    runtimes = root.parent / "shared/Microsoft.NETCore.App"
    versions = [v for v in runtimes.glob(f"{major}.*") if (v / "System.Private.CoreLib.dll").exists()]
    if "LUMEN_CIL_FRAMEWORK" not in os.environ:
        require(versions, "set LUMEN_CIL_FRAMEWORK to the matching .NET runtime directory")
        os.environ["LUMEN_CIL_FRAMEWORK"] = str(sorted(versions)[-1])
    ref = sorted(refs.glob(f"{major}.*/ref/net{major}.0/System.Runtime.dll"))[-1]
    dll = work / "Probe.dll"
    run("dotnet", root / sdk / "Roslyn/bincore/csc.dll", "-nologo", "-target:library",
        "-optimize+", "-deterministic", f"-reference:{ref}", f"-out:{dll}", FIX / "Probe.cs")
    (work / "copy").mkdir()
    shutil.copyfile(dll, work / "copy/Probe.dll")
    data = dll.read_bytes()
    require(b"UnreachableMetadataMarker" in data and "unused-string-82739".encode("utf-16le") in data,
            "missing metadata controls in input DLL")
    return dll


def compile_module(args, work, name, exports, profile, **extra):
    spec = work / (name + ".json")
    bc = work / (name + ".bc")
    spec.write_text(json.dumps(dict(version=1, exports=exports, **extra)), encoding="utf-8")
    env = dict(os.environ, LUMEN_OPT_LEVEL=profile)
    run(args.lumen, "compile", "--backend", "llvm", "--llvm-exports", spec,
        "--llvm-console", "portable", "--llvm-opt", "size" if profile == "size" else "speed",
        "--emit", "llvm-bc", "-o", bc, env=env)
    report = json.loads(Path(str(bc) + ".json").read_text())
    require({e["symbol"] for e in report["exports"]} == {e["symbol"] for e in exports},
            "compiler changed requested exports")
    module = llvm.parse_bitcode(bc.read_bytes())
    module.verify()
    return bc, module, report


def export(source, entry, symbol, closed=False):
    return dict(source=str(source), entry=entry, symbol=symbol, closed=closed)


def image(path):
    with path.open("rb") as f:
        elf = ELFFile(f)
        sym = {s.name: s["st_value"] for s in elf.get_section_by_name(".symtab").iter_symbols()
               if s["st_shndx"] != "SHN_UNDEF" and s["st_info"]["type"] == "STT_FUNC"}
        sections = [(s["sh_addr"], s.data()) for s in elf.iter_sections()
                    if s["sh_flags"] & 2 and s["sh_type"] != "SHT_NOBITS"]
        return sym, sections


def execute(sym, sections, roots, scripts, integer_result=None):
    cpu, regs, result, sp, lr, pc = check.machine(DS, sym[next(iter(roots))])
    cpu.mem_map(0, 0x200000)
    for addr, data in sections:
        require(addr + len(data) < check.RETURN, "unexpected DS fixture layout")
        cpu.mem_write(addr, data)
    inputs = (0.0, -0.0, 7.25, -13.5, float("inf"), -float("inf")) if scripts else (0, 7, -13, 0x7fffffff)
    for name in roots:
        for x in inputs:
            bits = struct.unpack("<Q", struct.pack("<d", float(x)))[0]
            double = scripts or name.startswith("echo")
            arg = bits if double else x
            cpu.reg_write(regs[0], arg & 0xffffffff)
            cpu.reg_write(regs[1], (arg >> 32) & 0xffffffff)
            cpu.reg_write(sp, check.INITIAL_SP)
            cpu.reg_write(lr, check.RETURN)
            cpu.emu_start(sym[name], check.RETURN, count=1000)
            require(cpu.reg_read(pc) == check.RETURN, f"{name} did not return")
            value = cpu.reg_read(result)
            if double:
                value |= cpu.reg_read(regs[1]) << 32
                expected = bits ^ (1 << 63) if scripts and roots[name] != "unchanged" else bits
            elif integer_result:
                expected = integer_result(name, x) & 0xffffffff
            else:
                expected = {"different": 2*x+1, "mask": x ^ MASK, "bias": x+MASK}.get(name, 2*x)
                expected &= 0xffffffff
            require(value == expected, f"{name}({x}) returned {value} instead of {expected}")
    return len(inputs) * len(roots)


def fixture_exports(work, dll):
    if dll is None:
        roots = {f"{lang}_{fn}": fn for lang in ("js", "ts") for fn in ("flip", "other", "unchanged")}
        dead = {"js_unused": "unused", "ts_unused": "unused"}
        exports = [dict(export(FIX / ("functions." + k[:2]), v, k), params=["f64"])
                   for k, v in (roots | dead).items()]
    else:
        roots = ROOTS
        dead = {"drop_me": "DropMe"}
        exports = [export(FIX / "identity.pas" if k == "echo_pas" else
                          work / "copy/Probe.dll" if k == "copy_twice" else dll, v, k)
                   for k, v in (roots | dead).items()]
    return roots, dead, exports


def profile(args, work, dll, level):
    scripts = dll is None
    roots, dead, exports = fixture_exports(work, dll)
    folder = work / level
    folder.mkdir()
    bc, module, report = compile_module(args, folder, "cases", exports, level)
    obj = folder / "cases.o"
    check.emit_object(DS, bc, obj)
    original, _ = image(obj)
    require(dead.keys() <= original.keys(), "dead-section control missing from object")
    results = {"llvm": report["llvm"], "ir_definitions": sum(not f.is_declaration for f in module.functions)}
    for mode in ("default", "safe", "all"):
        elf = folder / (mode + ".elf")
        # 'all' is a diagnostic upper bound. These fixtures never observe addresses.
        flags = [] if mode == "default" else ["--icf=" + mode]
        run(args.linker, "-Ttext=0x10000", "--gc-sections", "-e", next(iter(roots)),
            *["-u" + k for k in roots], *flags, obj, "-o", elf)
        sym, sections = image(elf)
        require(roots.keys() <= sym.keys(), "lost live export")
        calls = execute(sym, sections, roots, scripts)
        require(dead.keys().isdisjoint(sym), "linker left an unused fixture export live")
        payload = b"".join(data for _, data in sections)
        results[mode] = {
            "allocated_file_bytes": len(payload),
            "calls_passed": calls,
            "unused_exports_removed": list(dead),
        }
        if scripts:
            results[mode].update(
                js_folded=sym["js_flip"] == sym["js_other"],
                ts_folded=sym["ts_flip"] == sym["ts_other"],
                js_ts_flip_folded=sym["js_flip"] == sym["ts_flip"],
                js_ts_identity_folded=sym["js_unchanged"] == sym["ts_unchanged"],
                distinct_addresses=len({sym[k] for k in roots}),
            )
            continue
        require(sym["twice"] != sym["different"], "merged unequal controls")
        results[mode].update({
            "same_method_copy_folded": sym["twice"] == sym["copy_twice"],
            "equal_methods_folded": sym["twice"] == sym["again"],
            "cross_language_folded": sym["echo_cs"] == sym["echo_pas"],
            "unused_export_removed": "drop_me" not in sym,
            "literal_copies": sum(data.count(struct.pack("<I", MASK)) for _, data in sections),
            "unused_metadata_absent": b"UnreachableMetadataMarker" not in payload and
                                      "unused-string-82739".encode("utf-16le") not in payload,
        })
    results["icf_all_bytes_saved"] = (results["default"]["allocated_file_bytes"]
                                     - results["all"]["allocated_file_bytes"])
    return results


def extra_probes(args, work, dll):
    """Keep unsupported frontend operations distinct from unsuccessful folding."""
    out = {}
    for name, entries, closed in [
        ("numeric_generic", ["Control"], True),
        ("reference_generics", ["First", "Second"], True),
        ("tables", ["Lookup"], False),
        ("reflection", ["Describe"], False),
    ]:
        exports = [export(dll, entry, "probe_" + entry.lower(), closed) for entry in entries]
        try:
            bc, module, _ = compile_module(args, work, name, exports, "size")
        except RuntimeError as err:
            reason = str(err).split("): ", 1)[-1].strip()
            expected = {"reference_generics": "only a closed method instantiation over double",
                        "tables": "needs the runtime", "reflection": "read of unbound register"}
            if ("exited 1:" not in str(err) or "(export " not in str(err)
                    or name not in expected or expected[name] not in reason or "panicked" in str(err)):
                raise
            out[name] = {"status": "rejected", "diagnostic": reason}
            continue
        obj = bc.with_suffix(".o")
        check.emit_object(DS, bc, obj)
        _, sections = image(obj)
        out[name] = {"status": "compiled", "definitions": [
            f.name for f in module.functions if not f.is_declaration
        ]}
        if name == "tables":
            pattern = struct.pack("<4I", 17, 128, 293, 4104)
            out[name]["table_patterns"] = sum(data.count(pattern) for _, data in sections)
    require(out["numeric_generic"]["status"] == "compiled", "generic control failed")
    out["borrowed_utf8"] = literals(args, work, "js")
    return out


def literals(args, work, lang):
    source = FIX / "literals.js"
    if lang == "ts":
        typed = work / "literals.ts"
        typed.write_text(source.read_text().replace("total(x)", "total(x: number): number"))
        source = typed
    root = export(source, "total", "probe_total", True)
    root["params"] = ["f64"]
    bc, module, report = compile_module(args, work, "literals", [root], "size",
                                        imports=[BYTES], start="probe_start")
    require("host_bytes" in report["imports"], "missing live byte import")
    calls = sum(i.opcode == "call" and list(i.operands)[-1].name == "host_bytes"
                for f in module.functions for b in f.blocks for i in b.instructions)
    require(calls == 3, f"expected three observable host calls, got {calls}")
    obj = bc.with_suffix(".o")
    check.emit_object(DS, bc, obj)
    _, sections = image(obj)

    def copies(marker):
        return sum(data.count(marker) for _, data in sections)

    require(copies(b"unique-literal-59341") == 1, "string control missing or duplicated")
    repeated = copies(b"shared-literal-94182")
    require(repeated in (1, 2), "unexpected string representation")
    return {"calls": calls, "repeated_literal_copies": repeated}


def gaps(results):
    if "assembly" in results and not results["assembly"]["duplicate_buffer_released"]:
        yield "host loader retained the duplicate image buffer"
    for level in ("fast", "balanced", "speed", "size"):
        base = results[level]["default"]
        missing = [key for key, value in base.items() if value is False]
        if base.get("literal_copies", 0) > 1:
            missing.append("shared integer literal")
        if missing:
            yield f"{level} default link lacks: {', '.join(missing)}"
    if "scripts" in results:
        for lang, probe in results["scripts"].items():
            if probe["repeated_literal_copies"] != 1:
                yield f"{lang}: repeated UTF-8 bytes were not pooled"
        return
    if results["extra"]["borrowed_utf8"]["repeated_literal_copies"] != 1:
        yield "repeated UTF-8 bytes were not pooled"
    for name in ("reference_generics", "tables", "reflection"):
        probe = results["extra"][name]
        if probe["status"] == "rejected":
            yield f"{name}: exporter rejected input, sharing unverified"
        elif name == "tables" and probe["table_patterns"] > 1:
            yield "duplicate table patterns in the object"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--lumen", required=True, type=Path)
    parser.add_argument("--scripts-only", action="store_true", help="probe JS and TS without CIL or Rust")
    parser.add_argument("--cil-rlib", type=Path)
    parser.add_argument("--linker", default="ld.lld")
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--strict", action="store_true", help="fail on missing or unverified capabilities")
    args = parser.parse_args()
    if not args.scripts_only and not args.cil_rlib:
        parser.error("--cil-rlib is required unless using --scripts-only")
    args.out.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=args.out) as temp:
        work = Path(temp).resolve()
        dll = None
        results = {"cli": str(args.lumen), "target": DS.cpu,
                   "linker": run(args.linker, "--version").strip(),
                   "llvm_emitter": llvm.llvm_version_info}
        if not args.scripts_only:
            dll = build_fixture(work)
            loader = work / "assembly"
            run("rustc", "--edition=2021", FIX / "assembly.rs", "-L", f"dependency={args.cil_rlib.parent}",
                "--extern", f"lumen_cil={args.cil_rlib}", "-o", loader)
            results.update(assembly=json.loads(run(loader, dll)), cil_rlib=str(args.cil_rlib))
        for level in ("fast", "balanced", "speed", "size"):
            results[level] = profile(args, work, dll, level)
        if args.scripts_only:
            results["scripts"] = {lang: literals(args, work, lang) for lang in ("js", "ts")}
        else:
            results["extra"] = extra_probes(args, work, dll)
        results["gaps"] = list(gaps(results))
        print(json.dumps(results, indent=2))
        filename = "scripts.json" if args.scripts_only else "report.json"
        (args.out / filename).write_text(json.dumps(results, indent=2) + "\n")
        if args.strict and results["gaps"]:
            raise SystemExit(1)


if __name__ == "__main__":
    main()
