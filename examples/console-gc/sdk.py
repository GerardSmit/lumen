"""Link --client archives with a homebrew SDK to build hardware benchmarks."""
import argparse
import os
from pathlib import Path
import re
import struct
import subprocess

from console_targets import CATALOG

HERE = Path(__file__).resolve().parent
FLAGS = ["-O2", "-Wall", "-Wextra", "-Werror", "-fdata-sections", "-ffunction-sections"]


def run(out, *args):
    subprocess.run(args, cwd=out, check=True, timeout=120)
    if Path(args[0]).stem.endswith("gcc"):
        version = subprocess.check_output([args[0], "--version"], cwd=out, text=True, timeout=30)
        (out / "sdk-compiler.txt").write_text(version.splitlines()[0] + "\n", encoding="utf-8")


def ds(base, out, objects):
    wf = Path(os.environ.get("WONDERFUL_TOOLCHAIN", "/opt/wonderful")).resolve()
    sdk = Path(os.environ.get("BLOCKSDS", wf / "thirdparty/blocksds/core")).resolve()
    os.environ["BLOCKSDS"] = sdk.as_posix()
    os.environ["WONDERFUL_TOOLCHAIN"] = wf.as_posix()
    os.environ["PATH"] = os.pathsep.join([str(wf / "bin"), str(wf / "toolchain/gcc-arm-none-eabi/bin"),
                                         os.environ["PATH"]])
    lib = sdk / "libs/libnds"
    archive = base / CATALOG["ds"]["rust"] / "liblumen_scene.a"
    run(out, "arm-none-eabi-gcc", *FLAGS, "-mthumb", "-mcpu=arm946e-s+nofp",
        "-I" + str(lib / "include"), "-specs=" + str(sdk / "sys/crts/ds_arm9.specs"),
        HERE / "nds.c", HERE / "benchmark.c", *objects, "-L" + str(lib / "lib"), "-Wl,-Map,lumen.map",
        "-Wl,--start-group", archive, "-lnds9", "-lc", "-Wl,--end-group", "-o", "lumen.elf")
    run(out, "arm-none-eabi-size", "lumen.elf")
    tool = "ndstool.exe" if os.name == "nt" else "ndstool"
    run(out, sdk / "tools/ndstool" / tool, "-c", "lumen.nds",
        "-7", sdk / "sys/arm7/main_core/arm7_minimal.elf", "-9", "lumen.elf",
        "-b", sdk / "sys/icon.bmp", "Lumen GC;Native benchmark;Lumen")


def devkit_ppc():
    root = Path(os.environ.get("DEVKITPRO", "/opt/devkitpro")).resolve()
    ppc = Path(os.environ.get("DEVKITPPC", root / "devkitPPC")).resolve()
    os.environ["PATH"] = os.pathsep.join([str(ppc / "bin"), str(root / "tools/bin"), os.environ["PATH"]])
    os.environ["DEVKITPRO"] = root.as_posix()
    return root


def ogc(base, out, wii, objects):
    lib = devkit_ppc() / "libogc"
    archive = base / CATALOG["wii" if wii else "gc"]["rust"] / "liblumen_scene.a"
    libs = ["-lwiiuse", "-lbte"] if wii else []
    # libogc startup uses libc before the application runs. Resolve its
    # memory routines before the freestanding Rust archive's weak builtins.
    run(out, "powerpc-eabi-gcc", *FLAGS, "-DGEKKO", "-mrvl" if wii else "-mogc",
        "-mcpu=750", "-meabi", "-mhard-float", "-I" + str(lib / "include"),
        HERE / "ogc.c", HERE / "benchmark.c", *objects, "-L" + str(lib / "lib" / ("wii" if wii else "cube")),
        "-Wl,--gc-sections,-z,noexecstack,-Map,lumen.map", "-Wl,--start-group",
        *libs, "-logc", "-lm", "-lc", archive, "-Wl,--end-group", "-o", "lumen.elf")
    run(out, "powerpc-eabi-size", "lumen.elf")
    run(out, "elf2dol", "lumen.elf", "lumen.dol")


def wiiu(base, out, objects):
    root = devkit_ppc()
    wut = Path(os.environ.get("WUT_ROOT", root / "wut")).resolve()
    archive = base / CATALOG["wiiu"]["rust"] / "liblumen_scene.a"
    run(out, "powerpc-eabi-gcc", *FLAGS, "-DESPRESSO", "-mcpu=750", "-meabi", "-mhard-float",
        "-msdata=none", "-specs=" + str(wut / "share/wut.specs"), "-I" + str(wut / "include"),
        "-DLUMEN_SLAB_BYTES=" + str(CATALOG[out.name]["slab_bytes"]), "-DLUMEN_RELOCATABLE", HERE / "arena.c",
        HERE / "wiiu.c", HERE / "benchmark.c", *objects, "-L" + str(wut / "lib"),
        "-Wl,-Map,lumen.map,-z,noexecstack,--start-group", "-lwut", "-lm", "-lc",
        archive, "-Wl,--end-group", "-o", "lumen.elf")
    run(out, "powerpc-eabi-size", "lumen.elf")
    # elf2rpl rejects this ELF-only note. Keep the original ELF for check_sdk.py.
    run(out, "powerpc-eabi-objcopy", "--remove-section=.note.GNU-stack", "lumen.elf", "package.elf")
    run(out, "elf2rpl", "package.elf", "lumen.rpx")


def arm(base, out, gba, objects):
    root = Path(os.environ.get("DEVKITPRO", "/opt/devkitpro")).resolve()
    sdk = Path(os.environ.get("DEVKITARM", root / "devkitARM")).resolve()
    os.environ["PATH"] = os.pathsep.join([str(sdk / "bin"), str(root / "tools/bin"), os.environ["PATH"]])
    if gba:
        lib = root / "libgba"
        archive = base / CATALOG["gba"]["rust"] / "liblumen_scene.a"
        opts = ["-DLUMEN_GBA", "-mthumb", "-mthumb-interwork", "-specs=gba.specs"]
    else:
        lib = root / "libctru"
        archive = base / CATALOG["3ds"]["rust"] / "liblumen_scene.a"
        opts = ["-DLUMEN_3DS", "-D__3DS__", "-march=armv6k", "-mtune=mpcore", "-mfloat-abi=hard",
                "-mtp=soft", "-mword-relocations", "-specs=3dsx.specs"]
    # Resolve GCC's ABI-specific divmod routines before the freestanding
    # archive. GBA's iprintf uses the register-pair quotient and remainder.
    run(out, "arm-none-eabi-gcc", *FLAGS, *opts, "-I" + str(lib / "include"),
        HERE / "handheld.c", HERE / "benchmark.c", *objects, "-L" + str(lib / "lib"),
        "-Wl,-z,noexecstack,-Map,lumen.map",
        "-Wl,--start-group", "-lgba" if gba else "-lctru", "-lm", "-lc", "-lgcc", archive,
        "-Wl,--end-group", "-o", "lumen.elf")
    run(out, "arm-none-eabi-size", "lumen.elf")
    if gba:
        run(out, "arm-none-eabi-objcopy", "-O", "binary", "lumen.elf", "lumen.gba")
        run(out, "gbafix", "lumen.gba", "-tLUMEN GC")
    else:
        run(out, "3dsxtool", "lumen.elf", "lumen.3dsx")


def native_module(out, module, linker, nm, objects, *, machine=(), pool=(), small=False):
    # First link the entire LLVM module with normal ABI checking. No libc
    # or compiler builtin may resolve against an incompatible SDK version.
    extra = ["-u", "lumen_benchmark_small"] if small else []
    if objects:
        extra += ["-u", "lumen_test_cases", *objects]
    run(out, linker, *machine, "-r", "--gc-sections",
        "-u", "lumen_gc_probe", "-u", "lumen_arena_example", "-u", "lumen_benchmark", *extra,
        module / "benchmark.o", *pool, module / "liblumen_scene.a", "-o", "native.o")
    missing = subprocess.check_output([nm, "-u", "native.o"], cwd=out, timeout=30)
    if missing.strip():
        raise RuntimeError(f"unresolved references in {module.name}: {missing.decode()}")


def mips_module(out, module, platform, objects):
    n64 = platform == "n64"
    tool = "mips64-elf-" if n64 else "psp-"
    machine = "-melf32bmipn32" if n64 else "-melf32elmip"
    bridge_flags = ["-mabi=o64", "-march=vr4300"] if n64 else []
    pool = [] if n64 else [module / "pool.o"]
    native_module(out, module, tool + "ld", tool + "nm", objects, machine=[machine], pool=pool)
    if n64:
        # The VR4300 cannot handle all binary64 inputs. Refuse stale
        # hard-float archives before the mixed-ABI link drops these flags.
        abi = subprocess.check_output([tool + "readelf", "-A", "native.o"], cwd=out,
                                      env=dict(os.environ, LC_ALL="C"), timeout=30)
        if not re.search(rb"FP ABI:\s+Soft float", abi):
            raise RuntimeError("rebuild the N64 module with software floating point")
        # Even callee-saved use of gp as a temporary would break an
        # asynchronous libdragon interrupt. This module has no small data.
        assembly = subprocess.check_output([tool + "objdump", "-d", "native.o"], cwd=out, timeout=30)
        if re.search(rb"\bgp\b", assembly):
            raise RuntimeError("N64 native module must leave the SDK global pointer untouched")
    # The only mixed-ABI link is the assembly bridge. Localize everything
    # except the SDK's wrappers, then restore normal linker checks.
    if objects:
        bridge_flags.append("-DLUMEN_EXTRA_CASES")
    sdk_probe = (n64 and bool(objects) and
                 "#define LUMEN_TEST_SDK 1" in (out / "test_config.h").read_text(encoding="ascii"))
    if sdk_probe:
        bridge_flags.append("-DLUMEN_SDK_PROBE")
    run(out, tool + "gcc", *bridge_flags, "-G0", "-c", HERE / f"{platform}_bridge.S", "-o", "bridge.o")
    run(out, tool + "ld", "-r", "--no-warn-mismatch", "bridge.o", "native.o", "-o", "combined.o")
    extra = ["-G", f"{platform}_test_cases"] if objects else []
    if sdk_probe:
        extra += ["-G", "n64_sdk_query"]
    run(out, tool + "objcopy", *extra, "-G", f"{platform}_benchmark", "-G", f"{platform}_gc_probe",
        "-G", f"{platform}_arena_example", "combined.o", "sdk.o")


def psp(base, out, objects):
    root = Path(os.environ.get("PSPDEV", "/usr/local/pspdev")).resolve()
    sdk = root / "psp/sdk"
    os.environ["PATH"] = str(root / "bin") + os.pathsep + os.environ["PATH"]
    mips_module(out, base / CATALOG["psp"]["rust"], "psp", objects)
    run(out, "psp-gcc", *FLAGS, "-DLUMEN_PSP", "-G0", "-D_PSP_FW_VERSION=600",
        "-I" + str(sdk / "include"), "-L" + str(sdk / "lib"),
        "-specs=" + str(sdk / "lib/prxspecs"), "-Wl,-q,-T" + str(sdk / "lib/linkfile.prx"),
        "-Wl,-zmax-page-size=128,-Map,lumen.map", HERE / "handheld.c", "sdk.o",
        sdk / "lib/prxexports.o", "-Wl,--start-group", "-lpspdebug", "-lpspdisplay", "-lpspge",
        "-lpspctrl", "-lpspnet", "-lpspnet_apctl", "-Wl,--end-group", "-o", "lumen.elf")
    run(out, "psp-fixup-imports", "lumen.elf")
    run(out, "psp-size", "lumen.elf")
    run(out, "psp-prxgen", "lumen.elf", "lumen.prx")
    run(out, "mksfoex", "Lumen GC", "PARAM.SFO")
    run(out, "pack-pbp", "EBOOT.PBP", "PARAM.SFO", *(["NULL"] * 5), "lumen.prx", "NULL")


def vita(base, out, objects):
    sdk = Path(os.environ.get("VITASDK", "/usr/local/vitasdk")).resolve()
    common = Path(os.environ["VITA_SAMPLES"]).resolve() / "common"
    os.environ["PATH"] = str(sdk / "bin") + os.pathsep + os.environ["PATH"]
    archive = base / CATALOG["vita"]["rust"] / "liblumen_scene.a"
    run(out, "arm-vita-eabi-gcc", "-O2", "-I" + str(common),
        "-c", common / "debugScreen.c", "-o", "screen.o")
    run(out, "arm-vita-eabi-gcc", *FLAGS, "-DLUMEN_VITA", "-I" + str(common),
        "-DLUMEN_SLAB_BYTES=" + str(CATALOG[out.name]["slab_bytes"]), "-DLUMEN_RELOCATABLE", HERE / "arena.c",
        "-Wl,--gc-sections,-q,-z,noexecstack,-Map,lumen.map", "-T", HERE / "vita-layout.ld",
        HERE / "handheld.c", HERE / "benchmark.c", "screen.o", *objects,
        "-Wl,--start-group", "-lSceDisplay_stub", "-lSceCtrl_stub", "-lSceLibKernel_stub",
        archive, "-Wl,--end-group", "-o", "lumen.elf")
    run(out, "arm-vita-eabi-size", "lumen.elf")
    run(out, "vita-elf-create", "lumen.elf", "lumen.velf")
    run(out, "vita-make-fself", "lumen.velf", "eboot.bin")
    run(out, "vita-mksfoex", "-s", "TITLE_ID=LUMG00001", "-s", "APP_VER=01.00", "Lumen GC", "param.sfo")
    run(out, "vita-pack-vpk", "-s", "param.sfo", "-b", "eboot.bin", "lumen.vpk")


def psx_exe(out):
    # PSn00bSDK 0.24's elf2x treats the GNU_STACK marker from LLVM
    # as a segment at address zero. Give it only initialized PT_LOADs,
    # leaving the actual linked ELF intact for inspection and tests.
    image = bytearray((out / "lumen.elf").read_bytes())
    if not image.startswith(b"\x7fELF\x01\x01"):
        raise ValueError("expected a little-endian 32-bit ELF")
    phoff, = struct.unpack_from("<I", image, 28)
    stride, count = struct.unpack_from("<HH", image, 42)
    segments = []
    for i in range(count):
        offset = phoff + i * stride
        kind, _, addr, _, size, mem, flags, _ = struct.unpack_from("<8I", image, offset)
        if kind != 1 or not size:
            continue
        if not (0x80010000 <= addr < addr + mem <= 0x80200000) or size > mem or flags == 4:
            raise ValueError("unexpected PS-X load segment")
        segments.append(image[offset:offset + stride])
    if not segments:
        raise ValueError("no PS-X program data")
    struct.pack_into("<H", image, 44, len(segments))
    image[phoff:phoff + stride * len(segments)] = b"".join(segments)
    (out / "load.elf").write_bytes(image)
    run(out, "elf2x", "load.elf", "lumen.exe")


def psx(base, out, objects):
    root = Path(os.environ["PSN00BSDK"]).resolve()
    lib = root / "lib/libpsn00b"
    os.environ["PATH"] = str(root / "bin") + os.pathsep + os.environ["PATH"]
    archive = base / CATALOG["psx"]["rust"] / "liblumen_scene.a"
    run(out, "mipsel-none-elf-gcc", *FLAGS, "-DLUMEN_PSX", "-ffreestanding", "-fno-builtin",
        "-fsigned-char", "-msoft-float", "-march=r3000", "-mtune=r3000", "-mabi=32",
        "-mno-mt", "-mno-llsc", "-G0", "-fno-pic", "-mno-abicalls", "-mno-gpopt", "-nostdlib",
        "-I" + str(root / "include/libpsn00b"), "-T" + str(lib / "ldscripts/exe.ld"),
        "-L" + str(lib / "release"), "-Wl,--gc-sections,-Map,lumen.map",
        HERE / "mips.c", HERE / "benchmark.c", *objects, "-Wl,--start-group",
        "-lpsxgpu_exe_nogprel", "-lpsxgte_exe_nogprel", "-lpsxetc_exe_nogprel",
        "-lpsxapi_exe_nogprel", "-lc_exe_nogprel", "-lgcc", archive, "-Wl,--end-group",
        "-o", "lumen.elf")
    run(out, "mipsel-none-elf-size", "lumen.elf")
    psx_exe(out)


def n64(base, out, objects):
    root = Path(os.environ.get("N64_INST", "/opt/libdragon")).resolve()
    os.environ["PATH"] = str(root / "bin") + os.pathsep + os.environ["PATH"]
    mips_module(out, base / CATALOG["n64"]["rust"], "n64", objects)
    run(out, "mips64-elf-gcc", *FLAGS, "-march=vr4300", "-mtune=vr4300", "-mabi=o64",
        "-G0", "-I" + str(root / "mips64-elf/include"), "-c", HERE / "mips.c", "-o", "main.o")
    run(out, "mips64-elf-g++", "-o", "lumen.elf", "main.o", "sdk.o", "-lc", "-mabi=o64",
        "-L" + str(root / "mips64-elf/lib"),
        "-Wl,-ldragon,-lm,-ldragonsys,-Tn64.ld,--gc-sections,--wrap,__do_global_ctors,-Map,lumen.map")
    run(out, "mips64-elf-size", "lumen.elf")
    run(out, "mips64-elf-strip", "-s", "-o", "lumen.stripped", "lumen.elf")
    run(out, "n64tool", "--title", "Lumen GC", "--output", "lumen.z64", "--align", "256", "lumen.stripped")


def md(base, out, objects):
    root = Path(os.environ["SGDK"]).resolve()
    tools = root / "bin"
    prefix = os.environ.get("M68K_PREFIX")

    def tool(name):
        return prefix + name if prefix else tools / name

    module = base / CATALOG["md"]["rust"]
    # The SGDK archive uses nonstandard memory routines with 16-bit lengths.
    # Resolve all LLVM helpers internally and hide them from the SDK.
    native_module(out, module, tool("ld"), tool("nm"), objects, small=True)
    extra = ["-G", "lumen_test_cases"] if objects else []
    run(out, tool("objcopy"), *extra, "-G", "lumen_gc_probe", "-G", "lumen_arena_example",
        "-G", "lumen_benchmark", "-G", "lumen_benchmark_small", "native.o", "sdk.o")
    flags = ["-m68000", "-mstrict-align", "-DSGDK_GCC", "-DLUMEN_MD", "-fno-builtin", "-fms-extensions",
             "-I" + str(root / "inc"), "-I" + str(root / "res")]
    if prefix:
        # Cross GCC 13 can merge adjacent byte stores at odd addresses, even
        # with -mstrict-align. These word stores trap on a real 68000.
        flags.extend(["-ffreestanding", "-fno-stack-protector", "-fno-pic", "-fno-pie",
                      "-fno-asynchronous-unwind-tables", "-fno-store-merging"])
    else:
        flags.append("-B" + str(tools) + "/")
    boot = root / "src/boot"
    (out / "out").mkdir(exist_ok=True)
    run(out, tool("gcc"), *flags, "-c", boot / "rom_head.c", "-o", "header.o")
    run(out, tool("objcopy"), "-O", "binary", "header.o", "out/rom_head.bin")
    run(out, tool("gcc"), *flags, "-x", "assembler-with-cpp",
        "-Wa,--register-prefix-optional,--bitwise-or", "-c", boot / "sega.s", "-o", "sega.o")
    run(out, tool("gcc"), *flags, *FLAGS, "-Wno-main", "-c", HERE / "md.c", "-o", "main.o")
    run(out, tool("ld"), "-n", "-T", root / "md.ld", "sega.o",
        "main.o", "sdk.o", root / "lib/libmd.a", root / "lib/libgcc.a",
        "--gc-sections", "-z", "noexecstack", "-Map=lumen.map", "-o", "lumen.elf")
    run(out, tool("size"), "lumen.elf")
    run(out, tool("objcopy"), "-O", "binary", "lumen.elf", "lumen.bin")
    run(out, "java", "-jar", tools / "sizebnd.jar", "lumen.bin", "-sizealign", "131072", "-checksum")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target-dir", type=Path, default=HERE / "target")
    parser.add_argument("--archive-dir", type=Path, help="directory of existing --client archives")
    filenames = {k: v["image"] for k, v in CATALOG.items()}
    parser.add_argument("--tests", action="store_true", help="build a machine-readable test image")
    parser.add_argument("--cases", type=Path, help="directory of native test objects from cases.py")
    parser.add_argument("--batch", type=int, help="place this test image under tests/batch-N")
    parser.add_argument("--negative-control", action="store_true",
                        help="force a failed probe to test the reporting path")
    parser.add_argument("platform", choices=filenames)
    options = parser.parse_args()
    target = options.target_dir.resolve()
    base = options.archive_dir.resolve() if options.archive_dir else target
    if (options.cases or options.negative_control) and not options.tests:
        parser.error("--cases and --negative-control require --tests")
    if options.batch is not None and (not options.tests or options.batch < 1):
        parser.error("--batch requires --tests and a positive number")
    out = target / ("nds" if options.platform == "ds" else options.platform)
    objects = []
    if options.tests:
        import results
        tests = target / "tests"
        if options.batch is not None:
            tests /= f"batch-{options.batch}"
        else:
            (tests / "index.json").unlink(missing_ok=True)
        out = tests / options.platform
        out.mkdir(parents=True, exist_ok=True)
        # Failed rebuilds must not leave the previous result eligible for replay.
        (out / "manifest.json").unlink(missing_ok=True)
        manifest, objects = results.prepare(out, options.platform, options.cases, options.negative_control)
        FLAGS.extend(["-DLUMEN_TESTS", "-I."])
    out.mkdir(parents=True, exist_ok=True)
    if options.platform == "ds":
        ds(base, out, objects)
    elif options.platform in ("gc", "wii"):
        ogc(base, out, options.platform == "wii", objects)
    elif options.platform == "wiiu":
        wiiu(base, out, objects)
    elif options.platform in ("gba", "3ds"):
        arm(base, out, options.platform == "gba", objects)
    elif options.platform == "psp":
        psp(base, out, objects)
    elif options.platform == "n64":
        n64(base, out, objects)
    elif options.platform == "psx":
        if "PSN00BSDK" not in os.environ:
            parser.error("set PSN00BSDK to the root of your PSn00bSDK installation")
        psx(base, out, objects)
    elif options.platform == "md":
        if "SGDK" not in os.environ:
            parser.error("set SGDK to the root of your SGDK installation")
        md(base, out, objects)
    else:
        if "VITA_SAMPLES" not in os.environ:
            parser.error("set VITA_SAMPLES to your vitasdk/samples checkout")
        vita(base, out, objects)
    image = out / filenames[options.platform]
    if options.tests:
        results.save(image, manifest)
    print("Built", image)


if __name__ == "__main__":
    main()
