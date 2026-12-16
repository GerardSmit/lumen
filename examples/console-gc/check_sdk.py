"""Execute the GC entry points from the actual SDK-linked benchmark ELFs.

This verifies the final library selection, calling convention and allocator.
It skips system startup, hardware input and graphics. The injected timer
always returns zero. Run the SDK applications for real timing measurements.
"""
import argparse
from pathlib import Path
import struct

from elftools.elf.elffile import ELFFile
import unicorn as u
from unicorn import mips_const as mips, ppc_const as ppc

from check import HERE, TARGETS, Target, machine

PLATFORMS = ("ds", "gc", "wii", "wiiu", "3ds", "vita", "gba", "psp", "psx", "n64", "md")
AUX = 0x1F000000
STOP, TICKS, STATS = AUX, AUX + 0x1000, AUX + 0x2000


def load(cpu, elf, mask):
    pages = set()

    def reserve(start, count):
        for page in range(start & ~4095, start + count, 4096):
            if page not in pages:
                cpu.mem_map(page, 4096)
                pages.add(page)

    for seg in elf.iter_segments():
        if seg["p_type"] == "PT_LOAD" and seg["p_memsz"]:
            addr = seg["p_vaddr"] & mask
            reserve(addr, seg["p_memsz"])
            if seg["p_filesz"]:
                cpu.mem_write(addr, seg.data())
    # BlocksDS zeroes BSS in startup code outside the loadable segments.
    for section in elf.iter_sections():
        if section["sh_type"] == "SHT_NOBITS" and section["sh_flags"] & 2:
            reserve(section["sh_addr"] & mask, section["sh_size"])
    cpu.mem_map(AUX, 0x20000)


def verify(name, path):
    target = (Target("m68k-unknown-none-elf", "m68k", "M68000", "", None, True)
              if name == "md" else TARGETS[name])
    with path.open("rb") as stream:
        elf = ELFFile(stream)
        cpu, args, ret, sp, lr, pc = machine(target, elf.header.e_entry)
        # MIPS KSEG0 accesses alias physical RAM. Unicorn's API takes
        # physical addresses for data and virtual addresses for PC hooks.
        mask = 0x1FFFFFFF if name in ("psx", "n64") else 0xFFFFFFFF
        load(cpu, elf, mask)
        table = elf.get_section_by_name(".symtab")
        symbols = {s.name: s["st_value"] for s in table.iter_symbols() if s.name}
        pool = symbols["lumen_pool"]
        size = table.get_symbol_by_name("lumen_pool")[0]["st_size"]
        endian = "<" if elf.little_endian else ">"

    def virtual(address):
        if name == "n64" and address & 0x80000000:
            return address | 0xFFFFFFFF00000000  # sign-extended N32 pointer
        return address

    padding = target.chunk if name in ("psp", "vita", "wiiu") else 0
    if size != target.chunk + padding + 4096 + 12 or (not padding and pool % target.chunk):
        raise RuntimeError(f"invalid pool at {pool:#x}, size {size}")
    if name == "md":
        clock = (0x70004E75, 0)  # moveq #0,d0 / rts
    elif target.cpu == "750":
        if name != "wiiu":  # wut uses -msdata=none
            cpu.reg_write(ppc.UC_PPC_REG_2, symbols["__SDATA2_START__"] + 0x8000)
            cpu.reg_write(ppc.UC_PPC_REG_13, symbols["__SDATA_START__"] + 0x8000)
        clock = (0x38600000, 0x4E800020)  # li r3, 0 / blr
    elif name in ("psp", "psx", "n64"):
        if "_gp" in symbols:
            cpu.reg_write(mips.UC_MIPS_REG_GP, virtual(symbols["_gp"]))
        clock = (0x03E00008, 0x24020000)  # jr ra / li v0, 0
    else:
        clock = (0xE3A00000, 0xE12FFF1E)  # mov r0, 0 / bx lr
    cpu.mem_write(TICKS, struct.pack(endian + "II", *clock))

    calls = 0

    def moved(*_):
        nonlocal calls
        calls += 1

    move = virtual(symbols["lumen_move"] & ~1)
    cpu.hook_add(u.UC_HOOK_CODE, moved, begin=move, end=move)

    def invoke(function, expected_calls):
        nonlocal calls
        calls = 0
        # Exercise the actual SDK-facing bridges, including stack alignment.
        prefix = name if name in ("psp", "n64") else "lumen"
        entry = virtual(symbols[prefix + "_" + function])
        initial_sp = AUX + (0x1FF78 if name == "n64" else 0x1FF80)
        if name == "md":
            # 68000 C ABI stacks the return address and both arguments.
            cpu.reg_write(sp, initial_sp - 4)
            cpu.mem_write(initial_sp - 4, struct.pack(">III", STOP, STATS, TICKS))
        else:
            cpu.reg_write(sp, initial_sp)
            cpu.reg_write(lr, STOP)
            cpu.reg_write(args[0], STATS)
            cpu.reg_write(args[1], TICKS)
        if name in ("psp", "psx", "n64"):
            cpu.reg_write(mips.UC_MIPS_REG_T9, entry)
        cpu.emu_start(entry, STOP, timeout=10_000_000, count=65_000_000)
        if cpu.reg_read(pc) != STOP or cpu.reg_read(ret) or cpu.reg_read(sp) != initial_sp:
            raise RuntimeError(f"{function} pc={cpu.reg_read(pc):#x} result={cpu.reg_read(ret)}")
        if calls != expected_calls:
            raise RuntimeError(f"{function} expected {expected_calls} updates, saw {calls}")
        if any(cpu.mem_read((pool & mask) + size - 12, 12)):
            raise RuntimeError(f"{function} left the scene arena occupied")

    invoke("gc_probe", 1026)
    invoke("arena_example", 128)
    workloads = [("benchmark", 96, 136, 45)]
    if name == "gba":
        workloads.append(("benchmark_small", 32, 48, 60))
    elif name == "md":
        workloads.append(("benchmark_small", 4, 6, 90))
    for function, actors, peak, passes in workloads:
        invoke(function, 180 * actors)
        actual = struct.unpack(endian + "6I", cpu.mem_read(STATS, 24))
        if actual != (peak, passes, 0, 0, 0, 0):
            raise RuntimeError(f"{function} unexpected benchmark results {actual}")
        print(f"{name:4} {function} actors={actors} frames=180 peak_live={peak} "
              f"passes={passes} kernel_calls={calls} pool={size} teardown=ok")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target-dir", type=Path, default=HERE / "target")
    parser.add_argument("--only", choices=PLATFORMS, nargs="+", default=PLATFORMS)
    options = parser.parse_args()
    for name in options.only:
        folder = "nds" if name == "ds" else name
        verify(name, options.target_dir / folder / "lumen.elf")


if __name__ == "__main__":
    main()
