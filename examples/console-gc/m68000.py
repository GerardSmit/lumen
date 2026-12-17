"""Experimental M68000 build. Run the three phases separately if the
cross tools and the desktop Lumen compiler are on different systems.
"""

import argparse
import console_targets
import os
import re
import shutil
import subprocess
from pathlib import Path

from console_targets import CATALOG

HERE = Path(__file__).resolve().parent
MD = CATALOG["md"]
RUST = MD["rust"]
TOOLCHAIN = "+nightly-2026-12-16"
LLC = [MD["emitter"], "-mtriple=" + MD["triple"], "-mcpu=" + MD["cpu"], *MD["llc_flags"]]


def run(*args, **kwargs):
    return subprocess.run(args, timeout=600, check=True, **kwargs)


def prepare(base, lumen, kernel, *, services=()):
    # Recompile the freestanding Rust IR and compiler builtins with the same
    # backend. Older LLVM releases can clobber the 68000 condition codes.
    env = os.environ.copy()
    env["CARGO_TARGET_M68K_UNKNOWN_NONE_ELF_RUSTFLAGS"] = "-Ctarget-cpu=M68000 --emit=llvm-bc"
    rust = base / "rust"
    features = ["minimal", "luau-kernel", "fallible-init", "portable", *services]
    run("cargo", TOOLCHAIN, "build", "--release", "--locked", "--target", RUST,
        "--manifest-path", HERE / "Cargo.toml", "--target-dir", rust,
        "-Zbuild-std=core,alloc,compiler_builtins", "-Zbuild-std-features=compiler-builtins-mem",
        "--features", ",".join(features), env=env)
    for crate, output in [("lumen_console_gc", "heap.bc"), ("compiler_builtins", "builtins.bc")]:
        files = list((rust / RUST / "release").rglob(crate + "-*.bc"))
        if len(files) != 1:
            raise RuntimeError(f"Expected one IR file for {crate}, use a clean --target-dir")
        shutil.copyfile(files[0], base / output)
    result = run(lumen, "compile", kernel, "--backend", "llvm",
                 "--llvm-function", "lumen_move", "--llvm-params", "f64,f64", "--llvm-opt", "size",
                 "--llvm-console", "portable", "--emit", "llvm-bc", "-o", base / "move.bc", text=True, stdout=subprocess.PIPE)
    if "C ABI lumen_move(F64, F64) -> F64" not in result.stdout:
        raise RuntimeError(result.stdout)


def expand_products(text):
    """Legalize checked word products after optimization, before instruction selection."""
    # The LLVM 24 M68000 backend can select MULU.L for the combined
    # product/overflow node. That instruction first exists on the 68020.
    # Ask the compiler runtime for a full-width product and expose both
    # halves in IR. Extending 32-bit operands makes the 64-bit result exact.
    for sign, extend, word in (("u", "zext", "unsigned"), ("s", "sext", "signed")):
        name = f"llvm.{sign}mul.with.overflow.i32"
        if "@" + name not in text:
            continue
        decl = rf"^declare \{{ i32, i1 \}} @{re.escape(name)}\(i32, i32\)[^\n]*$"
        helper = f"__lumen_checked_{word}_product"
        # Calling the existing compiler builtin also prevents the DAG
        # combiner from reconstructing the unsupported node.
        body = f"""define internal {{ i32, i1 }} @{helper}(i32 %a, i32 %b) {{
  %x = {extend} i32 %a to i64
  %y = {extend} i32 %b to i64
  %product = call i64 @__muldi3(i64 %x, i64 %y)
  %low = trunc i64 %product to i32
  %expanded = {extend} i32 %low to i64
  %overflow = icmp ne i64 %expanded, %product
  %first = insertvalue {{ i32, i1 }} poison, i32 %low, 0
  %result = insertvalue {{ i32, i1 }} %first, i1 %overflow, 1
  ret {{ i32, i1 }} %result
}}"""
        if "@__muldi3(" not in text:
            body = "declare i64 @__muldi3(i64, i64)\n" + body
        text, count = re.subn(decl, body, text, flags=re.MULTILINE)
        if count != 1:
            raise ValueError(f"unrecognized {name} declaration")
        text = text.replace("@" + name + "(", "@" + helper + "(")
    return text


def protect_frame_indices(text):
    """Keep dynamic offsets when LLVM selects a 68000 stack operand.

    The pinned selector can turn (frame + index + offset) into (SP + offset)
    and lose the index. Tie just the affected frame bases to an address
    register. The empty instruction preserves its operand, emits no call and
    does not expose a pointer as an integer.
    """
    local = r'%(?:[-a-zA-Z$._0-9]+|"[^"]+")'
    slot = re.compile(rf"^  ({local}) = alloca ")
    address = re.compile(rf"^  ({local}) = getelementptr [^;\n]+?, ptr ({local})(?=,)(.*)$")
    variable = re.compile(r", i[0-9]+ %")

    def rewrite(match):
        if " = alloca " not in match[0] or " = getelementptr " not in match[0]:
            return match[0]
        lines = match[0].split("\n")
        slots, pointers, indexed = {}, {}, []
        for n, line in enumerate(lines):
            if found := slot.match(line):
                slots[found[1]] = n
            elif found := address.match(line):
                pointers[found[1]] = (n, found)
                if variable.search(found[3]):
                    indexed.append(found[2])
        needed = set()
        for base in indexed:
            seen = set()
            while base in pointers:
                if base in seen:
                    raise ValueError("cyclic indexed frame expression")
                seen.add(base)
                base = pointers[base][1][2]
            if base in slots:
                needed.add(base)
        names = {}
        for base in sorted(needed):
            name = "%lumen.frame." + str(slots[base])
            if name in match[0]:
                raise ValueError(f"reserved frame base name {name}")
            names[base] = name
            lines[slots[base]] += f'\n  {name} = call ptr asm "", "=a,0"(ptr {base})'
        for n, found in pointers.values():
            if found[2] in names:
                lines[n] = lines[n][:found.start(2)] + names[found[2]] + lines[n][found.end(2):]
        return "\n".join(lines)

    return re.sub(r"^define [^\n]*\n.*?^}", rewrite, text, flags=re.MULTILINE | re.DOTALL)


def legalize(ir):
    # Use the disassembler beside the pinned compiler. The host LLVM may
    # not know how to read the bitcode written by this Rust toolchain.
    tool = Path(shutil.which(LLC[0])).resolve().with_name("llvm-dis")
    text = run(tool, ir, "-o", "-", stdout=subprocess.PIPE, text=True).stdout
    lowered = ir.with_suffix(".m68000.ll")
    fixed = protect_frame_indices(expand_products(text))
    if fixed == text:
        return ir
    lowered.write_text(fixed, encoding="utf-8")
    return lowered


def require_68000(path):
    # Decode just generated machine code with the ISA that would accept
    # these opcodes. Do not scan unrelated ROM bytes as instructions.
    code = run("m68k-linux-gnu-objdump", "-d", "-m", "m68k:68020", path,
               stdout=subprocess.PIPE, text=True).stdout
    for line in code.splitlines():
        if re.search(r"\b(?:mul|div)[su]l\s", line):
            raise ValueError(f"{path}: 68020-only instruction: {line}")


def widen_address_moves(mir):
    """MOVEA.W sign-extends. Keep positive 0x8000..0xffff as MOVEA.L."""
    def widen(match):
        if 32768 <= int(match["word"]) <= 65535:
            return f"$a{match['reg']} = MOV32ri {match['word']}"
        return match[0]

    return re.sub(r"\$wa(?P<reg>[0-7]) = MOV16ai (?P<word>\d+)\b", widen, mir)


def emit_68000(ir, obj, *flags):
    # The pinned backend can merge unrelated saves at different offsets.
    # Preserve the allocator's offsets and repair narrowed address constants
    # once, at the same post-allocation boundary, for all input languages.
    opts = [*LLC, *flags]
    mir = obj.with_suffix(".mir")
    run(*opts, "-stop-before=m68k-collapse-movem", legalize(ir), "-o", mir)
    source = mir.read_text(encoding="utf-8")
    fixed = widen_address_moves(source)
    if fixed != source:
        mir.write_text(fixed, encoding="utf-8")
    run(*opts, "-start-after=m68k-collapse-movem", "-filetype=obj", mir, "-o", obj)
    require_68000(obj)


def client_object(base, source):
    ir = source.with_suffix(".bc").name
    run("clang-24", "-Oz", "-std=c99", "-ffreestanding", "-fno-pic",
        *MD["c_flags"], "--target=" + RUST, "-mcpu=" + MD["cpu"],
        "-DLUMEN_SLAB_BYTES=" + str(MD["slab_bytes"]), "-DLUMEN_MD", "-I", HERE, "-c", "-emit-llvm", source,
        "-o", ir, cwd=base)
    obj = base / source.with_suffix(".o").name
    emit_68000(base / ir, obj)


def emit_object(ir, obj):
    # LLVM 24's M68k backend aborts on both returnaddress and frameaddress.
    # A LINK frame saves A6 at 0(A6) and the caller's PC at 4(A6). Only
    # force frames for modules that actually inspect a return address.
    from llvmlite import binding as llvm
    flags = []
    data = ir.read_bytes()
    if b"llvm.returnaddress" in data:
        text = str(llvm.parse_bitcode(data))
        text, count = re.subn(r"(?:tail )?call ptr @llvm\.returnaddress\(i32 0\)",
                              'call ptr asm sideeffect "move.l (4,%a6), $0", "=d"()', text)
        if "call ptr @llvm.returnaddress" in text:
            raise ValueError("unsupported m68k return address depth")
        if count:
            module = llvm.parse_assembly(text)
            module.verify()
            ir = obj.with_suffix(".framed.bc")
            ir.write_bytes(module.as_bitcode())
            flags = ["-frame-pointer=all"]
    optimized = obj.with_suffix(".opt.bc")
    run("clang-24", "--target=" + MD["triple"], "-mcpu=" + MD["cpu"], "-Oz", "-ffreestanding",
        *MD["c_flags"], "-Wno-override-module", "-c", "-emit-llvm", ir, "-o", optimized)
    emit_68000(optimized, obj, *flags)


def link(base):
    def tool(*args):
        run(*args, cwd=base)

    for name in ("heap", "builtins"):
        emit_68000(base / (name + ".bc"), base / (name + ".o"))
    emit_object(base / "move.bc", base / "move.o")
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

    target = check.descriptor("md")
    probes = [check.Probe(base / "probe.elf", 1026, True),
              check.Probe(base / "scene.elf", 64, True),
              check.Probe(base / "arena.elf", 128, False)]
    check.verify("md", target, probes)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target-dir", type=Path, default=HERE / "target")
    parser.add_argument("--lumen", type=Path)
    console_targets.service_options(parser)
    parser.add_argument("--kernel", type=Path, default=HERE / "move.luau",
                        help="source or managed DLL exporting the move.luau ABI")
    parser.add_argument("--stage", choices=("all", "prepare", "link", "check"), default="all")
    args = parser.parse_args()
    base = args.target_dir.resolve() / RUST
    if args.stage in ("prepare", "all"):
        if not args.lumen:
            parser.error("--lumen is required to prepare the LLVM IR")
        prepare(base, args.lumen.resolve(), args.kernel.resolve(), services=args.services)
    if args.stage in ("link", "all"):
        link(base)
    if args.stage in ("check", "all"):
        verify(base)


if __name__ == "__main__":
    main()
