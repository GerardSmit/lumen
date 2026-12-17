"""Build the native probes, link the host hooks, and execute on CPU models.

No console firmware or SDK is needed. See README.md for the dependencies.
"""
import argparse
import json
import os
import shutil
import struct
import sys
import console_targets
import subprocess
from dataclasses import dataclass
from pathlib import Path

import unicorn as u
from elftools.elf.elffile import ELFFile
from unicorn import arm_const as arm, m68k_const as m68k, mips_const as mips, ppc_const as ppc

from console_targets import CATALOG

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
    name: str
    chunk: int

    @property
    def minimal(self):
        return self.chunk == 8192


@dataclass(frozen=True)
class Probe:
    path: Path
    calls: int | None  # None counts the game's own exports instead of lumen_move
    host_hooks: bool


def descriptor(name):
    config = CATALOG[name]
    cpu = config["model"]
    models = (arm, ppc, mips, m68k)
    model = next(getattr(lib, cpu) for lib in models if hasattr(lib, cpu)) if cpu else None
    return Target(config["rust"], config["triple"], config["cpu"], config["features"],
                  model, name, config["slab_bytes"])


TARGETS = {name: descriptor(name) for name, cfg in CATALOG.items() if cfg["emitter"] == "llvmlite"}


def run(*args):
    subprocess.run(args, check=True, timeout=600)


def kernel_object(target, lumen, source, out):
    base = [lumen, "compile", source, "--backend", "llvm",
            "--llvm-function", "lumen_move", "--llvm-params", "f64,f64", "--llvm-opt", "size"]
    args = [*base, "--emit", "obj", "--llvm-console", target.name, "-o", out]
    signature = "C ABI lumen_move(F64, F64) -> F64"
    # The PSX object step needs a process-local LLVM option. Preserve the
    # normal frontend, then use the same emitter as for all other PSX objects.
    direct = None if target.cpu == "mips1" else subprocess.run(
        args, capture_output=True, text=True, timeout=60)
    if direct is not None and direct.returncode == 0:
        if signature not in direct.stdout:
            raise RuntimeError(f"expected {signature}, got {direct.stdout}")
        return
    # Some desktop LLVM packages omit PowerPC or MIPS. Only use the neutral
    # IR path for a missing backend. Surface any other compilation failures.
    if direct is not None:
        if "No available targets are compatible with triple" not in direct.stderr:
            raise RuntimeError(direct.stderr)
        print(f"{target.triple} absent from host LLVM, using llvmlite for object emission")
    ir = out.with_suffix(".bc")
    export = subprocess.run([*base, "--llvm-console", "portable", "--emit", "llvm-bc", "-o", ir], stdout=subprocess.PIPE,
                            check=True, text=True, timeout=60)
    if signature not in export.stdout:
        raise RuntimeError(f"expected {signature}, got {export.stdout}")
    emit_object(target, ir, out)


def emit_object(target, ir, out, *, lower=None, optimize=True):
    from llvmlite import binding as llvm

    llvm.initialize_all_targets()
    llvm.initialize_all_asmprinters()
    # shifts.ll is a checked-in, handwritten test of MIPS compiler builtins.
    module = (llvm.parse_assembly(ir.read_text(encoding="utf-8")) if ir == HERE / "shifts.ll"
              else llvm.parse_bitcode(ir.read_bytes()))
    # Clang selects the exact ABI, including Thumb entry points on Vita.
    # Lumen's standalone scalar export has a target-neutral module.
    triple = module.triple or target.triple
    # Preserve the selected fixture options, including the Wii U CR-bit
    # restriction. Reloading the base catalog here drops those overrides.
    machine = console_targets.machine(llvm, triple, target.cpu, target.features)
    if not module.triple:
        if CATALOG[target.name]["bridge"] == "o64-n32":
            # Clang and Rust inputs already carry the N32 ABI attributes.
            module = llvm.parse_assembly(console_targets.n32_abi(str(module)))
        module.triple = triple
        module.data_layout = str(machine.target_data)
    module.verify()
    if optimize and ir.stem in ("cases", "game", "move"):
        # Optimize for the actual CPU and data layout. Per-function optsize
        # and minsize annotations from the frontend are retained.
        options = llvm.create_pipeline_tuning_options(speed_level=2)
        with llvm.create_pass_builder(machine, options) as builder:
            with builder.getModulePassManager() as pipeline:
                pipeline.run(module, builder)
    if lower:
        module = lower(module)
    module.verify()
    if target.cpu == "mips1":
        result = subprocess.run([sys.executable, "-B", console_targets.__file__, target.name],
                                input=module.as_bitcode(), stdout=subprocess.PIPE, timeout=90, check=True)
        out.write_bytes(result.stdout)
    else:
        out.write_bytes(machine.emit_object(module))
    if target.cpu == "mips1":
        endian, hazards, description = "<", console_targets.mips1_calls, "MIPS I load in delay slot"
    elif target.name == "wiiu":
        endian, hazards, description = ">", console_targets.cemu_unsupported, "unsupported Cemu crnand"
    else:
        return
    with out.open("rb") as stream:
        for section in ELFFile(stream).iter_sections():
            if section["sh_flags"] & 4:  # SHF_EXECINSTR
                data = section.data()
                words = struct.unpack(f"{endian}{len(data) // 4}I", data)
                bad = next(hazards(words), None)
                if bad is not None:
                    offset = bad + 4 if target.cpu == "mips1" else bad
                    raise ValueError(f"{description} at {out}:{section.name}+{offset:#x}")


def client_object(target, out, *, source=None, extra=()):
    # Clang can lower C to LLVM IR even when its native build omits a CPU.
    # The N64 ABI must reserve GP even during a call. A libdragon IRQ
    # handler may dereference it at any instruction.
    flags = CATALOG[target.name]["c_flags"]
    ir = out.with_suffix(".bc")
    run("clang", f"--target={target.triple}", f"-mcpu={target.cpu}",
        *flags, "-Oz", "-std=c99", "-ffreestanding", "-fno-pic",
        f"-DLUMEN_SLAB_BYTES={target.chunk}", *extra, "-c", "-emit-llvm",
        source or HERE / f"{out.stem}.c", "-o", ir)
    emit_object(target, ir, out)


def link_probe(target, linker, elf, entry, calls, *inputs, host_hooks=True, link_map=False):
    # Vita's calls to the external hooks are Thumb calls.
    thumb = int(target.rust.startswith("armv7"))
    definitions = [f"--defsym={k}={v | thumb:#x}" for k, v in HOOKS.items()] if host_hooks else []
    run(linker, "-e", entry, "--nmagic", "--image-base=0", "-Ttext=0x10000",
        "--gc-sections", *([f"-Map={elf.with_suffix('.map')}"] if link_map else []), *definitions, "-o", elf, *inputs)
    return Probe(elf, calls, host_hooks)


def build(target, dest, lumen, linker, client, source, *, services=()):
    spec = CATALOG[target.name].get("rust_spec")
    toolchain = "+" + os.environ.get("LUMEN_CONSOLE_RUST", "nightly")
    args = ["cargo", toolchain, "build", "--release", "--locked", "--manifest-path",
            HERE / "Cargo.toml", "--target-dir", dest, "-Zbuild-std=core,alloc,compiler_builtins",
            "-Zbuild-std-features=compiler-builtins-mem", "--features", "fallible-init,portable"]
    if spec:
        args.extend(["-Zjson-target-spec", "--target", HERE / spec])
    else:
        args.extend(["--target", target.rust])
    if services:
        args.extend(["--features", ",".join(services)])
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
        return link_probe(target, linker, base / f"{name}.elf", entry, calls, *inputs, host_hooks=host_hooks)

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


def game_probe(name, target, dest, linker, game, lumen):
    """Run the same freestanding client as a console image, without an SDK."""
    import results

    base = dest / target.rust
    out = base / name
    out.mkdir(exist_ok=True)
    _, objects = results.prepare(out, name, game, False)
    if {obj.name for obj in objects} != {"driver.o", "game.o"}:
        raise ValueError("--game requires a library.py build with --test")
    if lumen:
        objects.append(base / "move.o")
    objects.append(base / "release" / "liblumen_console_gc.a")
    return link_probe(target, linker, out / "game.elf", "lumen_check_game", None, *objects)


def machine(target, entry):
    if target.cpu == "M68000":
        cpu = u.Uc(u.UC_ARCH_M68K, u.UC_MODE_BIG_ENDIAN)
        cpu.ctl_set_cpu_model(target.model)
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


def check_shifts(target, base, linker):
    obj = base / "shifts.o"
    emit_object(target, HERE / "shifts.ll", obj)
    probe = link_probe(target, linker, base / "shifts.elf", "check_shifts", 0, obj,
                       host_hooks=False)
    with probe.path.open("rb") as stream:
        elf = ELFFile(stream)
        entry = elf.header.e_entry
        cpu, args, _, sp, lr, pc = machine(target, entry)
        cpu.mem_map(0x10000, 0x10000)
        code = elf.get_section_by_name(".text")
        cpu.mem_write(code["sh_addr"], code.data())
    cpu.mem_map(STACK, 0x10000)
    for x in (1, 0x0123456789ABCDEF, 0xFEDCBA9876543210, 0x8000000040000000):
        signed = x if x < 1 << 63 else x - (1 << 64)
        low = x & 0xFFFFFFFF
        for n in range(64):
            # Little-endian O32 passes x in a0:a1, count in a2 and out in a3.
            for reg, value in zip(args, (low, x >> 32, n)):
                cpu.reg_write(reg, value)
            cpu.reg_write(mips.UC_MIPS_REG_A3, STACK)
            cpu.reg_write(sp, INITIAL_SP)
            cpu.reg_write(lr, RETURN)
            cpu.mem_write(STACK, b"\xa5" * 32)
            cpu.emu_start(entry, RETURN, count=1000)
            if cpu.reg_read(pc) != RETURN:
                raise RuntimeError(f"{target.cpu} shift probe did not return")
            actual = struct.unpack("<4Q", cpu.mem_read(STACK, 32))
            expected = (x << n, x >> n, signed >> n, low << (64 - low.bit_length()))
            for op, got, want in zip(("shl", "lshr", "ashr", "normalize"), actual, expected):
                want &= (1 << 64) - 1
                if got != want:
                    raise RuntimeError(f"{target.cpu} {op} x={x:#x} n={n}: {got:#x} != {want:#x}")


def check(target, probe, fail_at=0, *, refusal_status=None, measure=False, trace=()):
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
        symbols = elf.get_section_by_name(".symtab")
        counters = []
        for name in ("lumen_test_live_bytes", "lumen_test_peak_bytes"):
            matches = symbols.get_symbol_by_name(name) or []
            if matches:
                if len(matches) != 1 or matches[0]["st_size"] != 4:
                    raise RuntimeError(f"incorrect allocator counter layout for {name}")
                counters.append(matches[0]["st_value"])
        if len(set(counters)) != len(counters) or len(counters) == 1:
            raise RuntimeError("expected separate live and peak allocator counters")
        endian = "little" if elf.little_endian else "big"
        if not probe.host_hooks:
            # The allocator and panic function must be defined by the guest.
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
            if pool["st_value"] % target.chunk or bss > target.chunk + METADATA + 12 + 4 * len(counters):
                raise RuntimeError(f"misaligned or oversized arena at {pool['st_value']:#x}, bss={bss}")
        events = []
        for name in sorted(trace):
            symbols = elf.get_section_by_name(".symtab").get_symbol_by_name(name) or []
            if len(symbols) != 1 or symbols[0]["st_shndx"] == "SHN_UNDEF":
                raise ValueError(f"{probe.path}: missing or duplicate watched symbol {name}")
            pos = symbols[0]["st_value"] & ~1
            cpu.hook_add(u.UC_HOOK_CODE, lambda *_, n=name: events.append(n), begin=pos, end=pos)
        kernels = set()
        if expected_calls is None:
            kernels = {s["st_value"] & ~1 for s in elf.get_section_by_name(".symtab").iter_symbols()
                       if s.name.startswith("lumen_game_") and s["st_info"]["type"] == "STT_FUNC"
                       and s["st_shndx"] != "SHN_UNDEF"}
            if not kernels:
                raise RuntimeError("game client does not reference any native game exports")
        elif expected_calls:
            move = elf.get_section_by_name(".symtab").get_symbol_by_name("lumen_move")[0]
            kernels.add(move["st_value"] & ~1)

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
    for move_at in kernels:
        cpu.hook_add(u.UC_HOOK_CODE, moved, begin=move_at, end=move_at)
    if measure:
        from time import perf_counter_ns
        start = perf_counter_ns()
    cpu.emu_start(entry, RETURN, timeout=5_000_000, count=15_000_000)
    if measure:
        elapsed = perf_counter_ns() - start
    # Four initial allocations (workspace, counters, queue, box), followed
    # by the chunk directory and first slab. Only the probe reacquires it.
    expected_status = 0
    if fail_at:
        if allocations != fail_at:
            raise RuntimeError(f"allocation {fail_at} refused, observed {allocations} requests")
        expected_status = refusal_status if refusal_status is not None else (1 if fail_at <= 4 else 2)
        if fail_at <= 6:
            expected_calls = 0
    if cpu.reg_read(pc) != RETURN or cpu.reg_read(ret) != expected_status or used:
        raise RuntimeError(f"pc={cpu.reg_read(pc):#x} result={cpu.reg_read(ret)} "
                           f"expected={expected_status} outstanding={len(used)} denied={fail_at}")
    if counters:
        live, recorded = (int.from_bytes(cpu.mem_read(at, 4), endian) for at in counters)
        if live or probe.host_hooks and recorded != peak:
            raise RuntimeError(f"allocator counters live={live} peak={recorded}, expected 0/{peak}")
    if expected_calls is None and not calls:
        raise RuntimeError("game client returned without calling a native game export")
    if expected_calls is not None and calls != expected_calls:
        raise RuntimeError(f"expected {expected_calls} kernel calls, observed {calls}")
    stack = len(bytes(cpu.mem_read(STACK, INITIAL_SP - STACK)).lstrip(b"\xa5"))
    result = {"text": code, "arena": chunk + METADATA, "stack_touched": stack, "kernel_calls": calls}
    if trace:
        result["call_trace"] = events
    if measure:
        result["emulation_host_ns"] = elapsed
    if probe.host_hooks:
        result.update(peak_requested=peak, allocation_requests=allocations)
    else:
        result["bss"] = bss
    return result


def verify(name, target, probes):
    dest = probes[0].path.parent / f"{name}-cpu.json"
    dest.unlink(missing_ok=True)
    counters = {}
    for probe in probes:
        result = check(target, probe)
        if probe.host_hooks:
            failures = 7 if probe.path.stem == "probe" else 6
            for fail in range(1, failures + 1):
                check(target, probe, fail)
            result["oom_sites_verified"] = failures
        counters[probe.path.stem] = result
        print(f"{name:4} {probe.path.stem}", *(f"{k}={v}" for k, v in result.items()), flush=True)
    dest.write_text(json.dumps({"platform": name, "target": vars(target), "probes": counters},
                               indent=2) + "\n", encoding="utf-8")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target-dir", type=Path, default=HERE / "target")
    parser.add_argument("--lumen", type=Path, help="lumen-cli with LLVM support")
    parser.add_argument("--kernel", type=Path, help="source or managed DLL exporting the move.luau ABI")
    console_targets.service_options(parser)
    parser.add_argument("--client", action="store_true", help="also compile and run the C game loop")
    parser.add_argument("--game", type=Path, help="also run a library.py --test output directory")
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
            built[target.rust] = build(target, dest, lumen, linker, options.client, source, services=options.services)
        verify(name, target, built[target.rust])
        if options.client and name in ("psp", "psx"):
            check_shifts(target, dest / target.rust, linker)
            print(f"{name:4} i64 shifts passed", flush=True)
        if options.game:
            probe = game_probe(name, target, dest, linker, options.game, lumen)
            print(f"{name:4} game {check(target, probe)}", flush=True)


if __name__ == "__main__":
    main()
