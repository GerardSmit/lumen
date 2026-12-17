"""Compare LLVM MergeFunctions before and after section assignment on the DS CPU."""
import argparse
import json
import re
import tempfile
from pathlib import Path

from elftools.elf.elffile import ELFFile
from llvmlite import binding as llvm

import check
from dedup import DS, build_fixture, compile_module, execute, export, fixture_exports, image, require, run


def mix(name, x):
    return (((x ^ 123) * 31 + (20 if name == "mix_c" else 19)) ^ (x >> 3))


def private_control():
    # Distinct live callers must still work when two private leaves become one.
    return "\n".join(f"""
define internal i32 @leaf_{key}(i32 %x) noinline {{
  %a = xor i32 %x, 123
  %b = mul i32 %a, 31
  %c = add i32 %b, 19
  ret i32 %c
}}
define i32 @caller_{key}(i32 %x) {{
  %v = call i32 @leaf_{key}(i32 %x)
  %out = add i32 %v, {n}
  ret i32 %out
}}""" for n, key in enumerate("ab"))


def private_result(name, x):
    return (x ^ 123) * 31 + 19 + int(name == "caller_b")


def transform(ir, roots, late, merge, apply_pass, restore_sections):
    # Only manipulate generated function sections in these controlled inputs.
    pattern = r'(?m)^(define [^\n]*?@(\w+)\([^\n]*?) (section "\.text\.[^"]+")'
    names = {m[2]: m[3] for m in re.finditer(pattern, ir)}
    if late:
        require(roots.keys() <= names.keys(), "missing explicit sections in input")
        ir = re.sub(pattern, r'\1', ir)
    text = apply_pass(ir) if merge else ir
    if late and restore_sections:
        def restore(match):
            return match[1] + " " + names[match[2]]

        text = re.sub(r'(?m)^(define [^\n]*?@(\w+)\([^\n)]*\)(?: (?:local_)?unnamed_addr)?(?: #\d+)?)', restore, text)
        require(names == {m[2]: m[3] for m in re.finditer(pattern, text)}, "section mismatch")
    return text


def target_merge(ir):
    machine = llvm.Target.from_triple(DS.triple).create_target_machine(
        cpu=DS.cpu, features=DS.features, reloc="static")
    module = llvm.parse_assembly(ir)
    module.verify()
    with llvm.create_pass_builder(machine, llvm.create_pipeline_tuning_options()) as builder:
        with llvm.create_new_module_pass_manager() as manager:
            manager.add_merge_functions_pass()
            manager.run(module, builder)
    module.verify()
    return str(module)


def variant(args, folder, ir, roots, dead, scripts, expected, late, merge):
    def opt_merge(src):
        return run(args.opt, "-S", "-passes=mergefunc,verify", "-o", "-", "-", input=src)

    text = ir if args.after_target else transform(ir, roots, late, merge, opt_merge, args.console_emitter)
    obj = folder / "test.o"
    if args.console_emitter or args.after_target:
        def after_target(module):
            nonlocal text
            text = transform(str(module), roots, late, merge, target_merge, True)
            return llvm.parse_assembly(text)

        bc = folder / "cases.bc"
        run(args.opt, "-passes=verify", "-o", bc, "-", input=text)
        check.emit_object(DS, bc, obj, lower=after_target if args.after_target else None)
    else:
        run(args.llc, "-filetype=obj", "-function-sections", "-mtriple=" + DS.triple,
            "-mcpu=" + DS.cpu, "-mattr=" + DS.features, "-relocation-model=static",
            "-o", obj, "-", input=text)
    require(dead.keys() <= image(obj)[0].keys(), "missing dead control before link")
    elf = folder / "test.elf"
    run(args.linker, "--gc-sections", "-Ttext=0x10000", "-e", next(iter(roots)),
        *["-u" + k for k in roots], obj, "-o", elf)
    sym, sections = image(elf)
    require(roots.keys() <= sym.keys() and dead.keys().isdisjoint(sym), "wrong live set")
    require(len({sym[k] for k in roots}) == len(roots), "public symbols lost distinct addresses")
    calls = execute(sym, sections, roots, scripts, expected)
    with obj.open("rb") as f:
        addrsig = ELFFile(f).get_section_by_name(".llvm_addrsig") is not None
    with elf.open("rb") as f:
        symbols = ELFFile(f).get_section_by_name(".symtab")
        sizes = {s.name: s["st_size"] for s in symbols.iter_symbols()
                 if s.name in roots or s.name.startswith("leaf_")}
    return {
        "bytes": sum(len(data) for _, data in sections), "calls": calls,
        "function_bytes": sizes, "addrsig": addrsig,
        "ir_calls": re.findall(r"\bcall\b[^\n@]*@([^(]+)\(", text),
        "ir_definitions": len(re.findall(r"^define ", text, re.M)),
        "explicit_sections": text.count('section ".text.'),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--lumen", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--opt", default="opt")
    parser.add_argument("--llc", default="llc")
    parser.add_argument("--linker", default="ld.lld")
    stage = parser.add_mutually_exclusive_group()
    stage.add_argument("--console-emitter", action="store_true", help="merge before the console optimizer")
    stage.add_argument("--after-target", action="store_true", help="merge after the console optimizer")
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)
    report = {k: run(getattr(args, k), "--version").splitlines()[0]
              for k in ("opt", "linker")}
    report["stage"] = "after-target" if args.after_target else "before-target" if args.console_emitter else "llc"
    report["emitter"] = (llvm.llvm_version_info if args.console_emitter or args.after_target
                         else run(args.llc, "--version").splitlines()[0])
    report["default_pipelines"] = {}
    for level in ("O3", "Oz"):
        passes = run(args.opt, f"-passes=default<{level}>", "-print-pipeline-passes",
                     "-disable-output", "-", input=private_control())
        require("verify" in passes or "function" in passes, "missing pass pipeline")
        report["default_pipelines"][level] = {"mergefunc": "mergefunc" in passes}
    with tempfile.TemporaryDirectory(dir=args.out) as temp:
        work = Path(temp).resolve()
        dll = build_fixture(work)
        for case in ("scripts", "cil_pascal", "mix", "private"):
            expected = None
            if case == "private":
                roots, dead = {"caller_a": "", "caller_b": ""}, {}
                ir, expected = private_control(), private_result
            else:
                if case == "mix":
                    roots = {"mix_a": "MixA", "mix_b": "MixB", "mix_c": "MixC"}
                    dead = {"drop_me": "DropMe"}
                    exports = [export(dll, entry, name) for name, entry in (roots | dead).items()]
                    expected = mix
                else:
                    roots, dead, exports = fixture_exports(work, None if case == "scripts" else dll)
                bc, _, info = compile_module(args, work, case, exports, "size")
                report["producer"] = info["llvm"]
                ir = run(args.opt, "-S", "-o", "-", bc)
            report[case] = {}
            for late in ([False] if case == "private" else [False, True]):
                for merge in (False, True):
                    key = ("late" if late else "original") + ("_merge" if merge else "_base")
                    report[case][key] = variant(args, work, ir, roots, dead, case == "scripts",
                                                expected, late, merge)
        private = report["private"]
        require(private["original_base"]["ir_definitions"] == 4 and
                private["original_merge"]["ir_definitions"] == 3 and
                len(set(private["original_merge"]["ir_calls"])) == 1,
                "MergeFunctions did not share the private control")
    (args.out / "mergefunc.json").write_text(json.dumps(report, indent=2) + "\n")
    for case in ("scripts", "cil_pascal", "mix", "private"):
        print(case, {k: v["bytes"] for k, v in report[case].items()})


if __name__ == "__main__":
    main()
