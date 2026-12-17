"""Measure actual console builds and compare independent clean feature builds."""
import argparse
from collections import Counter
import hashlib
import json
import os
from pathlib import Path
import platform
import subprocess
import sys

import cases
import features
from feature_sources import CALLS, LANGUAGES, STORAGE
import results

HERE = Path(__file__).resolve().parent
SCHEMA = 1
SUITES = ("consoles", "features", "game", "contract", "trap", "interop", "storage",
          "calls", "suspension", "managed", "conformance")


def read(path):
    return json.loads(path.read_text(encoding="utf-8"))


def digest(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def command(*args):
    return subprocess.run(args, check=True, capture_output=True, timeout=120, text=True)


def host(lumen):
    # This fixture checks the hosted path separately from standalone code.
    path = HERE / "cases/host-counter.js"
    reference = command(lumen, path)
    native = command(lumen, "--llvm-stats", "--llvm", path)
    if reference.stdout.strip() != "6112" or native.stdout != reference.stdout:
        raise ValueError(f"host reference mismatch: {reference.stdout!r} / {native.stdout!r}")
    lines = [line for line in native.stderr.splitlines() if line.startswith("[llvm-stats] ")]
    if len(lines) != 1:
        raise ValueError(f"expected one LLVM counter report: {native.stderr}")
    counts = {k: int(v) for k, v in (pair.split("=") for pair in lines[0].split()[1:])}
    exits = sum(counts[k] for k in ("completed", "resumed", "guard_failures", "exceptions", "suspended"))
    if not counts["completed"] or counts["vm_entries"] != exits:
        raise ValueError(f"missing or inconsistent hosted LLVM execution: {counts}")
    return {"fixture": path.name, "sha256": digest(path), "output": native.stdout.strip(), "counters": counts}


def sections(path):
    from elftools.elf.elffile import ELFFile

    with path.open("rb") as f:
        elf = ELFFile(f)
        sizes = Counter()
        entries = []
        for s in elf.iter_sections():
            flags = s["sh_flags"]
            if not (flags & 2) or not s.data_size:  # SHF_ALLOC
                continue
            kind = "bss" if s["sh_type"] == "SHT_NOBITS" else "data" if flags & 1 else "text"
            sizes[kind] += s.data_size
            entries.append({"name": s.name, "address": s["sh_addr"], "bytes": s.data_size,
                            "alignment": s["sh_addralign"], "group": kind})
        if not sizes["text"] or elf.elfclass != 32:
            raise ValueError(f"unexpected console ELF {path}")
        # Charge a native entry point only its own body. Helpers and
        # shared literals stay visible in the whole-image measurement.
        # Linkers may fold functions, so do not sum these lengths.
        table = elf.get_section_by_name(".symtab")
        bodies = {}
        if table is not None:
            for symbol in table.iter_symbols():
                name = symbol.name
                if (symbol["st_info"]["type"] == "STT_FUNC"
                        and symbol["st_shndx"] != "SHN_UNDEF" and symbol["st_size"]
                        and name.startswith(("probe_", "storage_", "calls_", "pause_", "original_", "lumen_v1_", "lumen_packet_"))):
                    bodies[name] = {"bytes": symbol["st_size"], "address": symbol["st_value"]}
        return {"machine": elf["e_machine"], "bits": elf.elfclass, "bodies": bodies,
                "byte_order": "little" if elf.little_endian else "big",
                "sizes": {name: sizes[name] for name in ("text", "data", "bss")}, "sections": entries}


def images(base, name):
    runs = read(base / "reports/summary.json")["runs"]
    measured = {}
    for key, run in runs.items():
        if key.split("/")[-1] != name:
            continue
        manifest, image, verdict = results.linked(base, key, name, run)
        folder = image.parent
        measured[key] = dict(sections(folder / "lumen.elf"), image_bytes=image.stat().st_size,
                             sdk_compiler=(folder / "sdk-compiler.txt").read_text(encoding="utf-8").strip(),
                             image_sha256=manifest["sha256"], map_sha256=digest(folder / "lumen.map"),
                             trap=verdict.get("trap"), batch=manifest["batch"], cases=verdict["cases"], channel=run["channel"],
                             emulator_seconds=run["seconds"])
    if not measured:
        raise ValueError(f"no {name} guest reports in {base}")
    return measured


def assigned(suite):
    controls = set()
    if suite == "features":
        required = {f"{lang}/{feature}" for lang in LANGUAGES for feature in features.required(lang)}
    else:
        import calls
        import storage
        import suspension
        probes, checks = {"storage": (STORAGE, storage.CONTROLS), "calls": (CALLS, calls.CHECKS),
                          "suspension": (suspension.PROBES, suspension.CHECKS)}[suite]
        required = {f"{lang}/{feature}" for lang, names in probes.items() for feature in names}
        controls = {f"{suite}/{name}" for name in checks}
    return required, controls


def inventory(outcomes, linked, suite="features"):
    required, controls = assigned(suite)
    actual = [case for run in linked.values() for case in run["cases"] if not case.startswith("gc/")]
    exported = {k for k, v in outcomes.items() if v["status"] == "exported"}
    if not required <= exported:
        raise ValueError(f"lost baseline exports: {sorted(required - exported)}")
    if len(actual) != len(set(actual)) or set(actual) != exported | controls:
        raise ValueError("feature inventory differs from guest cases")
    if any(v["status"] not in ("exported", "unsupported") for v in outcomes.values()):
        raise ValueError("unexpected compiler error in feature inventory")
    if any(not all(run["cases"].values()) for run in linked.values()):
        raise ValueError("feature cases failed")
    return {"required": sorted(required), "exported": sorted(exported),
            "unsupported": sorted(set(outcomes) - exported)}


def tool_versions(name, lumen):
    from llvmlite import binding as llvm
    import unicorn
    from m68000 import TOOLCHAIN

    nightly = TOOLCHAIN if name == "md" else "+" + os.environ.get("LUMEN_CONSOLE_RUST", "nightly")
    versions = {"python": platform.python_version(), "system": platform.platform(),
                "lumen_sha256": digest(lumen), "targets_sha256": digest(HERE / "targets.json"), "llvm_emitter": list(llvm.llvm_version_info),
                "unicorn": unicorn.__version__, "sdk_pins": digest(HERE / "ds-linux.sha256") if name == "ds"
                else [digest(HERE / s) for s in ("setup_linux.py", "setup_extra.py")]}
    if os.environ.get("LUMEN_LLVM_LIB"):
        versions["host_llvm"] = Path(os.environ["LUMEN_LLVM_LIB"]).name
    for cmd in (["rustc", nightly, "-V"], ["rustc", "-V"], ["dotnet", "--version"],
                ["clang-24" if name == "md" else "clang", "--version"],
                ["llc-24" if name == "md" else "ld.lld", "--version"]):
        versions[" ".join(cmd[:-1])] = command(*cmd).stdout.splitlines()[0]
    return versions


def compare_scalar(root, name):
    """Compare object code before link addresses change branch immediates."""
    from elftools.elf.elffile import ELFFile
    import native
    import symbolize

    def inspect(path, symbol):
        link = native.requirements(path)
        with path.open("rb") as stream:
            elf = ELFFile(stream)
            proc = symbolize.symbol(elf.get_section_by_name(".symtab"), symbol)
            section = elf.get_section(proc["st_shndx"])
            start = (proc["st_value"] & ~1) - section["sh_addr"]
            raw = section.data()[start:start + proc["st_size"]]
            if not raw or len(raw) != proc["st_size"]:
                raise ValueError(f"{path}: missing machine code for {symbol}")
            return {"bytes": len(raw), "sha256": hashlib.sha256(raw).hexdigest(),
                    "software_double": link["software_double_relocations"].get(symbol, {})}

    scalar = inspect(root / "managed/exports/size" / name / "scalar.o", "scalar_sum")
    direct = inspect(root / "calls/exports" / name / "cases.o", "control_scalar")
    if direct != scalar:
        raise ValueError(f"direct add changed with managed calls enabled: {scalar} vs {direct}")
    return direct


def measure(root, name, lumen, suites):
    files = list((root / "consoles").glob(f"*/{name}-cpu.json"))
    if len(files) != 1:
        raise ValueError(f"expected one CPU probe report for {name}, got {files}")
    cpu = read(files[0])
    if cpu["platform"] != name or set(cpu["probes"]) != {"probe", "scene", "arena"}:
        raise ValueError("incomplete CPU probes")
    linked = {suite: images(root / suite, name) for suite in suites}
    fixtures = inventory(read(root / "features/features.json"), linked["features"])
    for group in ("storage", "calls", "suspension"):
        if group in linked:
            fixtures[group] = inventory(read(root / group / "exports/features.json"), linked[group], group)
    if "calls" in linked and "managed" in linked:
        fixtures["direct_scalar"] = compare_scalar(root, name)
    return {"schema": SCHEMA, "platform": name, "tools": tool_versions(name, lumen),
            "cpu_model": cpu, "hosted": host(lumen), "inventory": fixtures, "images": linked}


def compare(current, previous):
    """Compare memory demand, excluding random run IDs, packaging and wall time."""
    if (previous["schema"] != SCHEMA or current["platform"] != previous["platform"]
            or previous["cpu_model"]["target"] != current["cpu_model"]["target"]):
        raise ValueError("cannot compare different targets or schemas")
    differences = {}
    for name in ("inventory", "cpu_model"):
        if current[name] != previous[name]:
            differences[name] = {"previous": previous[name], "current": current[name]}
    for suite in sorted(set(previous["images"]) | set(current["images"])):
        def sizes(report):
            return {k: v["sizes"] for k, v in report["images"].get(suite, {}).items()}
        if sizes(previous) != sizes(current):
            differences[suite] = {"previous": sizes(previous), "current": sizes(current)}
    return differences


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, required=True, help="contains consoles, features and optionally game")
    parser.add_argument("--only", required=True, choices=cases.TARGETS)
    parser.add_argument("--lumen", type=Path, required=True)
    parser.add_argument("--suites", nargs="+", default=["features"], choices=SUITES)
    parser.add_argument("--compare", type=Path, help="independent build's baseline JSON")
    args = parser.parse_args()
    if "features" not in args.suites:
        parser.error("--suites requires features")
    dest = args.root / "baseline" / (args.only + ".json")
    dest.parent.mkdir(parents=True, exist_ok=True)
    dest.unlink(missing_ok=True)
    report = measure(args.root, args.only, args.lumen.resolve(), args.suites)
    if args.compare:
        report["differences"] = compare(report, read(args.compare))
    dest.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(dest, len(report["inventory"]["exported"]), "exports")
    if report.get("differences"):
        print(json.dumps(report["differences"], indent=2), file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
