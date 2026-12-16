"""Experimental M68000 build. Run the three phases separately if the
cross tools and the desktop Lumen compiler are on different systems.
"""

import argparse
import os
import shutil
import subprocess
from pathlib import Path

HERE = Path(__file__).resolve().parent
RUST = "m68k-unknown-none-elf"
TOOLCHAIN = "+nightly-2026-12-16"
LLC = ["llc-24", "-mtriple=m68k", "-mcpu=M68000", "-O2",
       "-function-sections", "-data-sections", "-disable-tail-calls", "-code-model=medium"]


def run(*args, **kwargs):
    return subprocess.run(args, timeout=600, check=True, **kwargs)


def prepare(base, lumen, kernel):
    # Recompile the freestanding Rust IR and compiler builtins with the same
    # backend. Older LLVM releases can clobber the 68000 condition codes.
    env = os.environ.copy()
    env["CARGO_TARGET_M68K_UNKNOWN_NONE_ELF_RUSTFLAGS"] = "-Ctarget-cpu=M68000 --emit=llvm-ir"
    rust = base / "rust"
    run("cargo", TOOLCHAIN, "build", "--release", "--locked", "--target", RUST,
        "--manifest-path", HERE / "Cargo.toml", "--target-dir", rust,
        "-Zbuild-std=core,alloc,compiler_builtins", "-Zbuild-std-features=compiler-builtins-mem",
        "--features", "minimal,luau-kernel,fallible-init", env=env)
    for crate, output in [("lumen_console_gc", "heap.ll"), ("compiler_builtins", "builtins.ll")]:
        files = list((rust / RUST / "release").rglob(crate + "-*.ll"))
        if len(files) != 1:
            raise RuntimeError(f"Expected one IR file for {crate}, use a clean --target-dir")
        shutil.copyfile(files[0], base / output)
    result = run(lumen, "compile", kernel, "--backend", "llvm",
                 "--llvm-function", "lumen_move", "--llvm-params", "f64,f64", "--llvm-opt", "size",
                 "--emit", "llvm-ir", "-o", base / "move.ll", text=True, stdout=subprocess.PIPE)
    if "C ABI lumen_move(F64, F64) -> F64" not in result.stdout:
        raise RuntimeError(result.stdout)


def client_object(base, source):
    ir = source.with_suffix(".ll").name
    run("clang-24", "-Oz", "-std=c99", "-ffreestanding", "-fno-pic",
        "-fno-optimize-sibling-calls", "--target=" + RUST, "-mcpu=M68000",
        "-DLUMEN_SLAB_BYTES=8192", "-DLUMEN_MD", "-I", HERE, "-S", "-emit-llvm", source,
        "-o", ir, cwd=base)
    run(*LLC, "-filetype=obj", ir, "-o", source.with_suffix(".o").name, cwd=base)


def link(base):
    def tool(*args):
        run(*args, cwd=base)

    opts = LLC
    # LLVM 24 snapshot. Unconditional long tail branches require a later
    # CPU. The MOVEM combining pass can reorder saved probe fields, so skip
    # just that pass, keeping each stack offset emitted by register allocation.
    tool(*opts, "-stop-before=m68k-collapse-movem", "heap.ll", "-o", "heap.mir")
    tool(*opts, "-start-after=m68k-collapse-movem", "-filetype=obj", "heap.mir", "-o", "heap.o")
    for name in ("builtins", "move"):
        tool(*opts, "-filetype=obj", name + ".ll", "-o", name + ".o")
    # The Mega Drive maps RAM far from cartridge ROM. Use the medium code
    # model for absolute data addresses, including the aligned arena.
    for name in ("scene", "arena", "memory", "benchmark"):
        client_object(base, HERE / f"{name}.c")

    hooks = ["--defsym=console_alloc=0x80000", "--defsym=console_free=0x80020",
             "--defsym=console_panic=0x80040"]
    linker = ["m68k-linux-gnu-ld", "-Ttext=0x10000", "--gc-sections"]
    parts = ["heap.o", "memory.o", "builtins.o"]
    tool("m68k-linux-gnu-ar", "rcs", "liblumen_console_gc.a", *parts)
    tool("m68k-linux-gnu-ar", "rcs", "liblumen_scene.a", *parts, "move.o", "arena.o", "scene.o")
    tool(*linker, *hooks, "-e", "lumen_gc_probe", "-o", "probe.elf",
         "move.o", "liblumen_console_gc.a")
    tool(*linker, *hooks, "-e", "lumen_scene_example", "-o", "scene.elf",
         "scene.o", "move.o", "liblumen_console_gc.a")
    tool(*linker, "-e", "lumen_arena_example", "-o", "arena.elf", "liblumen_scene.a")


def verify(base):
    import check

    target = check.Target(RUST, RUST, "M68000", "", None, True)
    probes = [check.Probe(base / "probe.elf", 1026, True),
              check.Probe(base / "scene.elf", 64, True),
              check.Probe(base / "arena.elf", 128, False)]
    check.verify("m68k", target, probes)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target-dir", type=Path, default=HERE / "target")
    parser.add_argument("--lumen", type=Path)
    parser.add_argument("--kernel", type=Path, default=HERE / "move.luau",
                        help="source or managed DLL exporting the move.luau ABI")
    parser.add_argument("--stage", choices=("all", "prepare", "link", "check"), default="all")
    args = parser.parse_args()
    base = args.target_dir.resolve() / RUST
    if args.stage in ("prepare", "all"):
        if not args.lumen:
            parser.error("--lumen is required to prepare the LLVM IR")
        prepare(base, args.lumen.resolve(), args.kernel.resolve())
    if args.stage in ("link", "all"):
        link(base)
    if args.stage in ("check", "all"):
        verify(base)


if __name__ == "__main__":
    main()
