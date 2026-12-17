"""Freestanding ELF checks shared by the console object emitters."""
from pathlib import Path
import shutil
import subprocess

from elftools.elf.elffile import ELFFile

MATH = frozenset(name + suffix for suffix in ("", "f") for name in (
    "floor", "ceil", "roundeven", "round", "trunc", "sqrt", "fabs", "fmod", "remainder",
    "pow", "sin", "cos", "tan", "asin", "acos", "atan", "atan2", "exp", "log", "log2",
    "log10", "copysign", "fmin", "fmax"))


def undefined(obj):
    with Path(obj).open("rb") as f:
        symtab = ELFFile(f).get_section_by_name(".symtab")
        if not symtab:
            raise ValueError(f"{obj}: missing ELF symbols")
        return {s.name for s in symtab.iter_symbols() if s.name and s["st_shndx"] == "SHN_UNDEF"}


def rewrite_math(obj):
    # LLVM can introduce libcalls after all IR passes have finished. Resolve
    # them within the archive. Never interpose on the SDK's own math calls.
    names = sorted(undefined(obj) & MATH)
    if names:
        tool = shutil.which("llvm-objcopy")
        if not tool:
            raise ValueError("the math ABI requires llvm-objcopy on PATH")
        subprocess.run([tool, *[f"--redefine-sym={n}=lumen_math_{n}" for n in names], obj],
                       timeout=60, check=True)
        if undefined(obj) & MATH:
            raise ValueError(f"unresolved SDK math reference in {obj}")

def requirements(obj):
    """Report real native relocations after the target backend has run."""
    from collections import Counter
    from elftools.elf.relocation import RelocationSection
    import json
    import re

    calls = {}
    builtin = re.compile(r"^(?:__aeabi_.*d|__.*df[234]?|__.*df[siudf]+[234]?)")
    with obj.open("rb") as stream:
        elf = ELFFile(stream)
        table = elf.get_section_by_name(".symtab")
        funcs = [s for s in table.iter_symbols() if s["st_info"]["type"] == "STT_FUNC"
                 and isinstance(s["st_shndx"], int)]
        for section in elf.iter_sections():
            if not isinstance(section, RelocationSection):
                continue
            index = section["sh_info"]
            if not elf.get_section(index)["sh_flags"] & 4:
                continue
            symbols = elf.get_section(section["sh_link"])
            for rel in section.iter_relocations():
                sym = symbols.get_symbol(rel["r_info_sym"])
                if sym["st_shndx"] != "SHN_UNDEF" or not builtin.match(sym.name):
                    continue
                at = rel["r_offset"]
                owner = next((f.name for f in funcs if f["st_shndx"] == index and
                              (f["st_value"] & ~1) <= at < (f["st_value"] & ~1) + f["st_size"]), None)
                calls.setdefault(owner or elf.get_section(index).name, Counter())[sym.name] += 1
        report = {"machine": elf["e_machine"], "little_endian": elf.little_endian,
                  "imports": sorted(undefined(obj)), "software_double_relocations": calls,
                  "functions": {s.name: s["st_size"] for s in funcs}}
    obj.with_suffix(".link.json").write_text(json.dumps(report, indent=2, sort_keys=True) + "\n",
                                            encoding="utf-8")
    return report
