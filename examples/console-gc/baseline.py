"""Measure the linked test images of one console and compare them with another build."""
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
import results

HERE = Path(__file__).resolve().parent
SCHEMA = 2
# Folders under --root. Each holds the images and the reports of one ci.py run.
SUITES = ("consoles", "contract", "trap", "interop", "services", "programs", "game")
# These need the tier for whole programs, which only runs in the workflow on two consoles.
WHOLE_PROGRAMS = ("packet", "programs", "game")
WHOLE_PROGRAM_CONSOLES = ("ds", "gc")


def suites(platform):
    return [s for s in SUITES if s not in WHOLE_PROGRAMS or platform in WHOLE_PROGRAM_CONSOLES]


def read(path):
    return json.loads(path.read_text(encoding="utf-8"))


def digest(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def command(*args):
    return subprocess.run(args, check=True, capture_output=True, timeout=120, text=True)


def sections(path, *, linked=False):
    from elftools.elf.elffile import ELFFile

    with path.open("rb") as f:
        elf = ELFFile(f)
        if linked and elf["e_type"] != "ET_EXEC":
            raise ValueError(f"expected a linked executable: {path}")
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
                        and name.startswith("lumen_")):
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


def tool_versions(name):
    from llvmlite import binding as llvm
    import unicorn
    from m68000 import TOOLCHAIN

    nightly = TOOLCHAIN if name == "md" else "+" + os.environ.get("LUMEN_CONSOLE_RUST", "nightly")
    versions = {"python": platform.python_version(), "system": platform.platform(),
                "targets_sha256": digest(HERE / "targets.json"), "llvm_emitter": list(llvm.llvm_version_info),
                "unicorn": unicorn.__version__, "sdk_pins": [digest(HERE / s) for s in ("setup_linux.py", "setup_extra.py")]}
    if os.environ.get("LUMEN_SDK_FETCHED"):
        versions["sdk_files"] = Path(os.environ["LUMEN_SDK_FETCHED"]).read_text(encoding="utf-8").splitlines()
    if os.environ.get("LUMEN_LLVM_LIB"):
        versions["host_llvm"] = Path(os.environ["LUMEN_LLVM_LIB"]).name
    for cmd in (["rustc", nightly, "-V"], ["rustc", "-V"],
                ["clang-24" if name == "md" else "clang", "--version"],
                ["llc-24" if name == "md" else "ld.lld", "--version"]):
        versions[" ".join(cmd[:-1])] = command(*cmd).stdout.splitlines()[0]
    return versions


def measure(root, name):
    files = list((root / "consoles").glob(f"*/{name}-cpu.json"))
    if len(files) != 1:
        raise ValueError(f"expected one CPU probe report for {name}, got {files}")
    cpu = read(files[0])
    if cpu["platform"] != name or set(cpu["probes"]) != {"probe", "scene", "arena"}:
        raise ValueError("incomplete CPU probes")
    linked = {suite: images(root / suite, name) for suite in suites(name)}
    return {"schema": SCHEMA, "platform": name, "tools": tool_versions(name), "cpu_model": cpu, "images": linked}


def compare(current, previous):
    """Compare memory demand, excluding random run IDs, packaging and wall time."""
    if (previous["schema"] != SCHEMA or current["platform"] != previous["platform"]
            or previous["cpu_model"]["target"] != current["cpu_model"]["target"]):
        raise ValueError("cannot compare different targets or schemas")
    differences = {}
    if current["cpu_model"] != previous["cpu_model"]:
        differences["cpu_model"] = {"previous": previous["cpu_model"], "current": current["cpu_model"]}
    for suite in sorted(set(previous["images"]) | set(current["images"])):
        def sizes(report):
            return {k: v["sizes"] for k, v in report["images"].get(suite, {}).items()}
        if sizes(previous) != sizes(current):
            differences[suite] = {"previous": sizes(previous), "current": sizes(current)}
    return differences


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, required=True, help="contains a folder for every suite")
    parser.add_argument("--only", required=True, choices=cases.TARGETS)
    parser.add_argument("--compare", type=Path, help="independent build's baseline JSON")
    args = parser.parse_args()
    dest = args.root / "baseline" / (args.only + ".json")
    dest.parent.mkdir(parents=True, exist_ok=True)
    dest.unlink(missing_ok=True)
    report = measure(args.root, args.only)
    if args.compare:
        report["differences"] = compare(report, read(args.compare))
    dest.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(dest)
    if report.get("differences"):
        print(json.dumps(report["differences"], indent=2), file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
