"""Build the native probes, link the host hooks, and execute on CPU models.

No console firmware or SDK is needed. See README.md for the dependencies.
"""
import argparse
import os
import shutil
import struct
import subprocess
from dataclasses import dataclass
from pathlib import Path

import unicorn as u
from elftools.elf.elffile import ELFFile
from unicorn import arm_const as arm, m68k_const as m68k, mips_const as mips, ppc_const as ppc

HERE = Path(__file__).resolve().parent
HOOKS = {"console_alloc": 0x80000, "console_free": 0x80020, "console_panic": 0x80040}
RETURN = 0x80100
ARENA = 0x100000
METADATA = 4096
STACK = 0x1F0000
INITIAL_SP = 0x1FFF80


@dataclass(frozen=True)
class Target:
    rust: str
    triple: str
    cpu: str
    features: str
    model: int | None
    minimal: bool = False

    @property
    def chunk(self):
        return 8192 if self.minimal else 32768


@dataclass(frozen=True)
class Probe:
    path: Path
    calls: int
    host_hooks: bool


TARGETS = {
    "gba": Target("armv4t-none-eabi", "armv4t-unknown-none-eabi", "arm7tdmi",
                  "+soft-float", arm.UC_CPU_ARM_TI925T, True),
    "ds": Target("armv5te-none-eabi", "armv5te-unknown-none-eabi", "arm946e-s",
                 "+soft-float", arm.UC_CPU_ARM_946, True),
    "3ds": Target("armv6k-nintendo-3ds", "armv6k-unknown-none-eabihf", "mpcore",
                  "+vfp2", arm.UC_CPU_ARM_11MPCORE),
    "vita": Target("armv7-sony-vita-newlibeabihf", "armv7-unknown-none-eabihf",
                   "cortex-a9", "+vfp3", arm.UC_CPU_ARM_CORTEX_A9),
    "gc": Target("powerpc750-none-eabi", "powerpc-unknown-none", "750", "",
                 ppc.UC_CPU_PPC32_750CXE_V3_1),
    "wii": Target("powerpc750-none-eabi", "powerpc-unknown-none", "750", "",
                  ppc.UC_CPU_PPC32_750CL_V2_0),
    # Unicorn has no Espresso model. Test the common 750 ISA here and
    # boot the actual Wii U RPX in Cemu via run_tests.py.
    "wiiu": Target("powerpc750-none-eabi", "powerpc-unknown-none", "750", "",
                   ppc.UC_CPU_PPC32_750CL_V2_0),
    "psp": Target("mipsel-sony-psp", "mipsel-sony-psp", "mips2", "+single-float,+noabicalls", None),
    "psx": Target("mipsel-sony-psx", "mipsel-sony-psx", "mips1", "+soft-float,+noabicalls", None, True),
    # The VR4300 traps on subnormal operands even with IEEE exception
    # enables cleared. Use the same software ABI across C, Rust and LLVM.
    "n64": Target("mips3-none-n32", "mips64-unknown-none-gnuabin32", "mips3",
                  "+mips3,-ptr64,+noabicalls,+soft-float", mips.UC_CPU_MIPS64_R4000, True),
}


def run(*args):
    subprocess.run(args, check=True, timeout=600)


def kernel_object(target, lumen, source, out):
    base = [lumen, "compile", source, "--backend", "llvm",
            "--llvm-function", "lumen_move", "--llvm-params", "f64,f64", "--llvm-opt", "size"]
    args = [*base, "--emit", "obj", "--target", target.triple, "--llvm-cpu",
            target.cpu, "-o", out]
    if target.features:
        args.extend(["--llvm-features", target.features])
    signature = "C ABI lumen_move(F64, F64) -> F64"
    direct = subprocess.run(args, capture_output=True, text=True, timeout=60)
    if direct.returncode == 0:
        if signature not in direct.stdout:
            raise RuntimeError(f"expected {signature}, got {direct.stdout}")
        return
    # Some desktop LLVM packages omit PowerPC or MIPS. Only use the neutral
    # IR path for a missing backend. Surface any other compilation failures.
    if "No available targets are compatible with triple" not in direct.stderr:
        raise RuntimeError(direct.stderr)
    print(f"{target.triple} absent from host LLVM, using llvmlite for object emission")
    ir = out.with_suffix(".ll")
    export = subprocess.run([*base, "--emit", "llvm-ir", "-o", ir], stdout=subprocess.PIPE,
                            check=True, text=True, timeout=60)
    if signature not in export.stdout:
        raise RuntimeError(f"expected {signature}, got {export.stdout}")
    emit_object(target, ir, out)


def emit_object(target, ir, out, *, lower=None):
    from llvmlite import binding as llvm

    llvm.initialize_all_targets()
    llvm.initialize_all_asmprinters()
    module = llvm.parse_assembly(ir.read_text())
    if lower:
        module = lower(module)
    # Clang selects the exact ABI, including Thumb entry points on Vita.
    # Lumen's standalone scalar export has a target-neutral module.
    triple = module.triple or target.triple
    machine = llvm.Target.from_triple(triple).create_target_machine(
        cpu=target.cpu, features=target.features, reloc="static")
    if not module.triple:
        module.triple = triple
        module.data_layout = str(machine.target_data)
    module.verify()
    out.write_bytes(machine.emit_object(module))


def client_object(target, out, *, source=None, extra=()):
    # Clang can lower C to LLVM IR even when its native build omits a CPU.
    abi = {
        # Match the enum ABI used by the handheld SDKs.
        "arm7tdmi": ["-fshort-enums"],
        "arm946e-s": ["-fshort-enums"],
        "mpcore": ["-mfpu=vfpv2", "-fshort-enums"],
        "cortex-a9": ["-mthumb", "-mfpu=vfpv3", "-fshort-enums"],
        # Clang's per-function attributes override the LLVM target machine.
        # Keep gp reserved even during a call. libdragon's IRQ handler
        # can dereference it at any instruction, including inside the GC.
        "mips1": ["-msoft-float", "-mno-abicalls", "-mno-gpopt"],
        "mips2": ["-msingle-float", "-mno-abicalls", "-mno-gpopt"],
        "mips3": ["-mabi=n32", "-msoft-float", "-mno-abicalls", "-mno-gpopt"],
    }
    ir = out.with_suffix(".ll")
    run("clang", f"--target={target.triple}", f"-mcpu={target.cpu}",
        *abi.get(target.cpu, []), "-Oz", "-std=c99", "-ffreestanding", "-fno-pic",
        f"-DLUMEN_SLAB_BYTES={target.chunk}", *extra, "-S", "-emit-llvm",
        source or HERE / f"{out.stem}.c", "-o", ir)
    emit_object(target, ir, out)


def build(target, dest, lumen, linker, client, source):
    spec = HERE / (target.rust + ".json")
    toolchain = "+" + os.environ.get("LUMEN_CONSOLE_RUST", "nightly")
    args = ["cargo", toolchain, "build", "--release", "--locked", "--manifest-path",
            HERE / "Cargo.toml", "--target-dir", dest, "-Zbuild-std=core,alloc,compiler_builtins",
            "-Zbuild-std-features=compiler-builtins-mem", "--features", "fallible-init"]
    if spec.exists():
        args.extend(["-Zjson-target-spec", "--target", spec])
    else:
        args.extend(["--target", target.rust])
    if target.minimal:
        args.extend(["--features", "minimal"])
    if lumen:
        args.extend(["--features", "luau-kernel"])
    run(*args)
    base = dest / target.rust
    objects = [base / "release" / "liblumen_console_gc.a"]
    if lumen:
        obj = base / "move.o"
        kernel_object(target, lumen, source, obj)
        objects.insert(0, obj)

    def link(name, entry, calls, *inputs, host_hooks=True):
        elf = base / f"{name}.elf"
        # Vita's calls to the external hooks are Thumb calls.
        thumb = int(target.rust.startswith("armv7"))
        definitions = [f"--defsym={k}={v | thumb:#x}" for k, v in HOOKS.items()] if host_hooks else []
        run(linker, "-e", entry, "--nmagic", "--image-base=0", "-Ttext=0x10000",
            "--gc-sections", *definitions, "-o", elf, *inputs)
        return Probe(elf, calls, host_hooks)

    probes = [link("probe", "lumen_gc_probe", 2 + 4 * 256 if lumen else 0, *objects)]
    if client:
        scene, arena = base / "scene.o", base / "arena.o"
        client_object(target, scene)
        client_object(target, arena)
        if target.cpu in ("mips2", "mips3"):
            # Keep the floating-point benchmark calls inside the LLVM
            # module. The SDK-facing wrappers take word arguments only.
            client_object(target, base / "benchmark.o")
        if target.rust == "mipsel-sony-psp":
            client_object(target, base / "pool.o", source=HERE / "arena.c",
                          extra=("-DLUMEN_RELOCATABLE",))
        probes.append(link("scene", "lumen_scene_example", 64, scene, *objects))
        # Supply one SDK-linkable archive as well as the separate objects.
        # Link the last test exclusively from the archive to verify its index.
        library = base / "liblumen_scene.a"
        shutil.copyfile(objects[-1], library)
        run("llvm-ar", "rcs", library, scene, arena, *objects[:-1])
        probes.append(link("arena", "lumen_arena_example", 128, library, host_hooks=False))
    return probes


def machine(target, entry):
    if target.cpu == "M68000":
        cpu = u.Uc(u.UC_ARCH_M68K, u.UC_MODE_BIG_ENDIAN)
        cpu.ctl_set_cpu_model(m68k.UC_CPU_M68K_M68000)
        # C arguments and the return address are stacked. Pointer results
        # use A0 while the final integer status is returned in D0.
        return cpu, None, m68k.UC_M68K_REG_D0, m68k.UC_M68K_REG_A7, None, m68k.UC_M68K_REG_PC
    if target.rust.startswith("arm"):
        cpu = u.Uc(u.UC_ARCH_ARM, u.UC_MODE_ARM)
        cpu.ctl_set_cpu_model(target.model)
        args = (arm.UC_ARM_REG_R0, arm.UC_ARM_REG_R1, arm.UC_ARM_REG_R2)
        if target.features.startswith("+vfp"):
            cpu.reg_write(arm.UC_ARM_REG_C1_C0_2, 0xF << 20)
            cpu.reg_write(arm.UC_ARM_REG_FPEXC, 1 << 30)
        return cpu, args, args[0], arm.UC_ARM_REG_SP, arm.UC_ARM_REG_LR, arm.UC_ARM_REG_PC
    if target.rust.startswith("powerpc"):
        cpu = u.Uc(u.UC_ARCH_PPC, u.UC_MODE_PPC32 | u.UC_MODE_BIG_ENDIAN)
        cpu.ctl_set_cpu_model(target.model)
        cpu.reg_write(ppc.UC_PPC_REG_MSR, 1 << 13)
        args = (ppc.UC_PPC_REG_3, ppc.UC_PPC_REG_4, ppc.UC_PPC_REG_5)
        return cpu, args, args[0], ppc.UC_PPC_REG_1, ppc.UC_PPC_REG_LR, ppc.UC_PPC_REG_PC
    if target.cpu == "mips3":
        cpu = u.Uc(u.UC_ARCH_MIPS, u.UC_MODE_MIPS64 | u.UC_MODE_BIG_ENDIAN)
        cpu.ctl_set_cpu_model(target.model)
        # N32 uses 64-bit FPU registers, including odd-numbered ones.
        status = mips.UC_MIPS_REG_CP0_STATUS
        cpu.reg_write(status, cpu.reg_read(status) | (1 << 26) | (1 << 29))
    else:
        cpu = u.Uc(u.UC_ARCH_MIPS, u.UC_MODE_MIPS32 | u.UC_MODE_LITTLE_ENDIAN)
    cpu.reg_write(mips.UC_MIPS_REG_T9, entry)
    args = (mips.UC_MIPS_REG_A0, mips.UC_MIPS_REG_A1, mips.UC_MIPS_REG_A2)
    return cpu, args, mips.UC_MIPS_REG_V0, mips.UC_MIPS_REG_SP, mips.UC_MIPS_REG_RA, mips.UC_MIPS_REG_PC


def check(target, probe, fail_at=0):
    expected_calls = probe.calls
    with probe.path.open("rb") as stream:
        elf = ELFFile(stream)
        entry = elf.header.e_entry
        cpu, args, ret, sp, lr, pc = machine(target, entry)
        # GNU ld can place the file header in a page before .text.
        cpu.mem_map(0x8000, 0x88000)
        for seg in elf.iter_segments():
            if seg["p_type"] == "PT_LOAD" and seg["p_vaddr"] >= 0x8000:
                if seg["p_filesz"]:
                    cpu.mem_write(seg["p_vaddr"], seg.data())
        code = elf.get_section_by_name(".text").data_size
        if not probe.host_hooks:
            # The allocator and panic function must be defined by the guest.
            symbols = elf.get_section_by_name(".symtab")
            undefined = [s.name for s in symbols.iter_symbols()
                         if s.name and s["st_shndx"] == "SHN_UNDEF"]
            if undefined or any(s["p_type"] in ("PT_DYNAMIC", "PT_INTERP") for s in elf.iter_segments()):
                raise RuntimeError(f"expected a freestanding ELF, unresolved symbols: {undefined}")
            for name in HOOKS:
                symbol = symbols.get_symbol_by_name(name)[0]
                if not isinstance(symbol["st_shndx"], int):
                    raise RuntimeError(f"unresolved platform hook {name}")
            bss = sum(s.data_size for s in elf.iter_sections() if s["sh_type"] == "SHT_NOBITS")
            pool = symbols.get_symbol_by_name("lumen_pool")[0]
            if pool["st_value"] % target.chunk or bss > target.chunk + METADATA + 12:
                raise RuntimeError(f"misaligned or oversized arena at {pool['st_value']:#x}, bss={bss}")
        if expected_calls:
            move = elf.get_section_by_name(".symtab").get_symbol_by_name("lumen_move")[0]
            move_at = move["st_value"] & ~1

    # One aligned slab, plus one page for metadata and the preallocated
    # workspace. A second simultaneous slab must fail even in the emulator.
    chunk = target.chunk
    if probe.host_hooks:
        cpu.mem_map(ARENA, chunk + METADATA)
    cpu.mem_map(STACK, 0x10000)
    cpu.mem_write(STACK, b"\xa5" * 0x10000)
    if lr is None:
        cpu.reg_write(sp, INITIAL_SP - 4)
        cpu.mem_write(INITIAL_SP - 4, struct.pack(">I", RETURN))
    else:
        cpu.reg_write(sp, INITIAL_SP)
        cpu.reg_write(lr, RETURN)
    used = {}
    peak = calls = allocations = 0
    started = False

    def reserve(size, align):
        if size == align == chunk:
            return ARENA if ARENA not in used else 0
        ptr = ARENA + chunk
        for start, (length, _) in sorted(used.items()):
            if start == ARENA:
                continue
            ptr = (ptr + align - 1) & -align
            if ptr + size <= start:
                return ptr
            ptr = start + length
        ptr = (ptr + align - 1) & -align
        return ptr if ptr + size <= ARENA + chunk + METADATA else 0

    def host(cpu, addr, size, data):
        nonlocal peak, started, allocations
        if lr is None:
            back, x, y, z = struct.unpack(">4I", cpu.mem_read(cpu.reg_read(sp), 16))
            pointer = m68k.UC_M68K_REG_A0
        else:
            back = cpu.reg_read(lr)
            x, y, z = map(cpu.reg_read, args)
            pointer = ret
        if addr == HOOKS["console_alloc"]:
            allocations += 1
            if not y or y & (y - 1):
                raise ValueError(f"invalid alignment {y}")
            # After the first slab, only that same slab may be reacquired.
            # There is no temporary storage for GC, drops or scene unload.
            if x == y == chunk:
                started = True
            elif started:
                raise RuntimeError(f"unexpected allocation after startup: {x} bytes")
            if allocations == fail_at:
                cpu.reg_write(pointer, 0)
            else:
                ptr = reserve(x, y)
                if ptr:
                    used[ptr] = (x, y)
                    cpu.mem_write(ptr, b"\xcd" * x)
                    peak = max(peak, sum(n for n, _ in used.values()))
                cpu.reg_write(pointer, ptr)
        elif addr == HOOKS["console_free"]:
            if used.pop(x) != (y, z):
                raise ValueError(f"incorrect layout on free at {x:#x}")
            cpu.mem_write(x, b"\xdd" * y)
        else:
            raise RuntimeError(f"panic or invalid hook {addr:#x} from {back:#x}")
        if lr is None:
            cpu.reg_write(sp, cpu.reg_read(sp) + 4)
        cpu.reg_write(pc, back)

    def moved(*_):
        nonlocal calls
        calls += 1

    if probe.host_hooks:
        cpu.hook_add(u.UC_HOOK_CODE, host, begin=min(HOOKS.values()), end=max(HOOKS.values()))
    if expected_calls:
        cpu.hook_add(u.UC_HOOK_CODE, moved, begin=move_at, end=move_at)
    cpu.emu_start(entry, RETURN, timeout=5_000_000, count=15_000_000)
    # Four initial allocations (workspace, counters, queue, box), followed
    # by the chunk directory and first slab. Only the probe reacquires it.
    expected_status = 0
    if fail_at:
        if allocations != fail_at:
            raise RuntimeError(f"allocation {fail_at} refused, observed {allocations} requests")
        expected_status = 1 if fail_at <= 4 else 2
        if fail_at <= 6:
            expected_calls = 0
    if cpu.reg_read(pc) != RETURN or cpu.reg_read(ret) != expected_status or used:
        raise RuntimeError(f"pc={cpu.reg_read(pc):#x} result={cpu.reg_read(ret)} "
                           f"expected={expected_status} outstanding={len(used)} denied={fail_at}")
    if calls != expected_calls:
        raise RuntimeError(f"expected {expected_calls} kernel calls, observed {calls}")
    stack = len(bytes(cpu.mem_read(STACK, INITIAL_SP - STACK)).lstrip(b"\xa5"))
    memory = f"peak_requested={peak}" if probe.host_hooks else f"bss={bss}"
    return (f"text={code} {memory} arena={chunk + METADATA} "
            f"stack_touched={stack} kernel_calls={calls}")


def verify(name, target, probes):
    for probe in probes:
        result = check(target, probe)
        if probe.host_hooks:
            failures = 7 if probe.path.stem == "probe" else 6
            for fail in range(1, failures + 1):
                check(target, probe, fail)
            result += f" OOM=ok ({failures} sites)"
        print(f"{name:4} {probe.path.stem} {result}", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target-dir", type=Path, default=HERE / "target")
    parser.add_argument("--lumen", type=Path, help="lumen-cli with LLVM support")
    parser.add_argument("--kernel", type=Path, help="source or managed DLL exporting the move.luau ABI")
    parser.add_argument("--client", action="store_true", help="also compile and run the C game loop")
    parser.add_argument("--only", choices=TARGETS, nargs="+", default=list(TARGETS))
    options = parser.parse_args()
    linker = shutil.which("ld.lld") or shutil.which("ld.lld.exe")
    if not linker:
        parser.error("put LLVM ld.lld on PATH")
    if options.client and not (options.lumen and shutil.which("clang") and shutil.which("llvm-ar")):
        parser.error("--client requires --lumen, clang and llvm-ar on PATH")
    if options.kernel and not options.lumen:
        parser.error("--kernel requires --lumen")
    source = options.kernel.resolve() if options.kernel else HERE / "move.luau"
    if options.lumen:
        print(f"Compiling lumen_move from {source}", flush=True)
    dest = options.target_dir.resolve()
    dest.mkdir(parents=True, exist_ok=True)
    lumen = options.lumen.resolve() if options.lumen else None
    built = {}
    for name in options.only:
        target = TARGETS[name]
        if target.rust not in built:
            built[target.rust] = build(target, dest, lumen, linker, options.client, source)
        verify(name, target, built[target.rust])


if __name__ == "__main__":
    main()
