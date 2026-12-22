"""Cross the C ABI, exercise libm and terminate through the runtime trap hook."""
import argparse
import json
import re
from pathlib import Path
import shutil
import subprocess

import cases

HERE = Path(__file__).resolve().parent
CHECKS = ["abi/pointers", "abi/status", "abi/packed-double", "math/intrinsics",
          "math/functions", "abi/trap"]
EXPECTED_TRAP = 0x4C00010F


# Only the fixed bridge, explicit math service and compiler builtins for
# double addition and comparison can be referenced by this particular test.
ALLOWED = {
    "cases.o": {"test_context", "test_forward", "test_array_get_f64", "lumen_trap",
                "__adddf3", "__aeabi_dadd",
                *("lumen_math_" + k for k in ("floor", "sqrt", "roundeven", "fmod", "pow", "sin", "cos"))},
    "driver.o": {"test_read", "test_fields", "test_sqrt", "test_floor", "test_even",
                 "test_fmod", "test_pow", "test_sin", "test_cos", "test_trap",
                 "lumen_set_trap_reporter", "__gedf2", "__ledf2", "__nedf2",
                 "__aeabi_dcmpeq", "__aeabi_dcmpge", "__aeabi_dcmple"},
}


def audit(folder, symbols):
    from elftools.elf.elffile import ELFFile

    for name, imports in symbols.items():
        missing = set(imports) - ALLOWED[name]
        if missing:
            raise ValueError(f"{folder.name}/{name}: unexpected undefined symbols {sorted(missing)}")
    if not {"test_context", "test_forward", "test_array_get_f64", "lumen_trap"} <= set(symbols["cases.o"]):
        raise ValueError("the ABI probe must call the actual C and runtime symbols")
    with (folder / "cases.o").open("rb") as f:
        elf = ELFFile(f)
        for name in ALLOWED["driver.o"]:
            if name.startswith("test_") and not elf.get_section_by_name(".text." + name):
                raise ValueError(f"{folder.name}: no dedicated section for {name}")
    if folder.name == "ds":
        disasm = subprocess.check_output(
            ["llvm-objdump", "-d", "--section=.text.test_fields", folder / "cases.o"],
            text=True, timeout=60)
        (folder / "fields.s").write_text(disasm, encoding="utf-8")
        if not re.search(r"\b(ldm\w*|ldr|ldrd)\s", disasm) or re.search(r"\b(ldr|str)[bh]\s", disasm):
            raise ValueError(f"DS packed-double accesses should use word instructions\n{disasm}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--compiler", type=Path, required=True)
    parser.add_argument("--only", choices=cases.TARGETS, nargs="+", default=cases.TARGETS)
    args = parser.parse_args()
    from native import undefined

    out = args.out.resolve()
    out.mkdir(parents=True, exist_ok=True)
    subprocess.run([args.compiler.resolve(), out], check=True, timeout=60)
    shutil.copyfile(out / "contract.bc", out / "cases.bc")
    # Use the same version of LLVM as the compiler, before llvmlite
    # upgrades the module or the object emitter redirects math libcalls.
    subprocess.run(["clang", "-Wno-override-module", "-O2", out / "cases.bc",
                    HERE / "contract_host.c", "-lm", "-o", out / "host"], check=True, timeout=60)
    reference = subprocess.check_output([out / "host"], text=True, timeout=30)
    if json.loads(reference) != {"passed": len(CHECKS), "trap": EXPECTED_TRAP}:
        raise ValueError(f"unexpected host result: {reference!r}")
    (out / "host.json").write_text(reference, encoding="utf-8")
    shutil.copyfile(HERE / "contract.c", out / "driver.c")
    (out / "unsupported.json").write_text("[]\n", encoding="utf-8")
    cases.write_manifest(out, CHECKS, cases.INPUTS, checks=len(CHECKS), expected_trap=EXPECTED_TRAP)
    for platform in args.only:
        cases.emit(out, platform)
        folder = out / platform
        symbols = {name: sorted(undefined(folder / name)) for name in ("cases.o", "driver.o")}
        (folder / "symbols.json").write_text(json.dumps(symbols, indent=2) + "\n", encoding="utf-8")
        audit(folder, symbols)
        print(platform, symbols)


if __name__ == "__main__":
    main()
