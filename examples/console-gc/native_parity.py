"""Check Twine TypeScript ports and compare their LLVM assembly with Twine's C programs."""

import argparse
from collections import Counter
import json
import os
from pathlib import Path
import platform
import re
import shutil

from console_targets import runtime_services
from programs import (
    REPO,
    Toolchain,
    classify_compile,
    compile_command,
    driver_object,
    run_process,
    short_diff,
)

PORTS = REPO / "tests" / "native-parity"
CALL = re.compile(r"^[ \t]*[0-9a-f]+:[ \t]+callq?\b", re.MULTILINE)
TEXT = re.compile(r"^\s*\.text(?:[$.][^\s]+)?\s+(\d+)\s", re.MULTILINE)
RUNTIME_CALL = re.compile(r"^[ \t]*[0-9a-f]+:[ \t]+callq?\b[^\n]*\n[^\n]*\b(lumen_(?:d1|v1)_\w+)",
                          re.MULTILINE)


def check_output(run, expected):
    if run.timed_out:
        return "timeout"
    if run.status == 77:
        return f"runtime refused: {run.stderr.strip()[:400]}"
    if run.status != 0:
        return f"exit {run.status}: {run.stderr.strip()[:400]}"
    if run.stdout.replace(b"\r\n", b"\n") != expected.replace(b"\r\n", b"\n"):
        return short_diff(expected, run.stdout) or "output differs in trailing whitespace or encoding"
    return "pass"


def inspect_object(obj, directory, suffix, timeout):
    disassembly = run_process(
        ["llvm-objdump", "-dr", "--no-show-raw-insn", obj], timeout
    )
    sections = run_process(["llvm-size", "--format=sysv", obj], timeout)
    for result in (disassembly, sections):
        if result.status != 0:
            raise RuntimeError(result.stderr.strip() or "object inspection failed")
    assembly = disassembly.stdout.decode("utf-8", errors="replace")
    (directory / f"{suffix}.asm").write_text(assembly, encoding="utf-8")
    return {
        "text_bytes": sum(int(size) for size in TEXT.findall(sections.stdout.decode("utf-8"))),
        "call_sites": len(CALL.findall(assembly)),
        "runtime_calls": dict(Counter(RUNTIME_CALL.findall(assembly)).most_common()),
    }


def check_case(case, port, args, linker):
    output = args.out / case.name
    output.mkdir(parents=True, exist_ok=True)
    expected = (case / "expected.txt").read_bytes()
    row = {"case": case.name}
    row["node"] = check_output(run_process(["node", port], args.reference_timeout), expected)

    c_obj = output / "baseline.o"
    c_exe = output / "baseline.exe"
    compile_c = run_process(
        [linker.clang, "-O3", "-march=x86-64-v2", "-ffp-contract=off",
         "-c", case / "main.c", "-o", c_obj], args.compile_timeout
    )
    if compile_c.status == 0:
        row["c"] = inspect_object(c_obj, output, "baseline", args.compile_timeout)
        c_link = [linker.clang, c_obj, "-o", c_exe]
        if os.name != "nt":
            c_link.append("-lm")
        linked_c = run_process(c_link, args.compile_timeout)
        row["c_run"] = check_output(
            run_process([c_exe], args.reference_timeout) if linked_c.status == 0 else linked_c, expected
        )
    else:
        row["c_run"] = check_output(compile_c, expected)

    ts_obj = output / "program.o"
    ts_exe = output / "program.exe"
    ts_obj.unlink(missing_ok=True)
    command = compile_command(linker.lumen, port, ts_obj, "obj")
    command.extend(["--llvm-opt", args.llvm_opt])
    compile_ts = run_process(command, args.compile_timeout)
    (output / "compile.log").write_text(compile_ts.stderr, encoding="utf-8")
    verdict = classify_compile(compile_ts)
    if verdict or not ts_obj.exists():
        row["native"] = f"{verdict[0]}: {verdict[1]}" if verdict else "no object emitted"
        return row
    row["typescript"] = inspect_object(ts_obj, output, "program", args.compile_timeout)
    row["services"] = list(runtime_services(compile_ts.stderr))
    linked_ts = run_process(linker.link_command(ts_obj, ts_exe), args.compile_timeout)
    if linked_ts.status != 0:
        row["native"] = f"link error: {linked_ts.stderr.strip()[:500]}"
    else:
        row["native"] = check_output(run_process([ts_exe], args.timeout), expected)
    return row


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("corpus", type=Path, help="Twine's tests/native-parity directory")
    parser.add_argument("--lumen", type=Path, required=True, help="LLVM-enabled lumen-cli")
    parser.add_argument("--archive", type=Path, required=True, help="matching hosted runtime archive")
    parser.add_argument("--out", type=Path, default=REPO / "target" / "native-parity")
    parser.add_argument("--timeout", type=int, default=120, help="seconds per native program run")
    parser.add_argument("--reference-timeout", type=int, default=120, help="seconds per Node or C run")
    parser.add_argument("--compile-timeout", type=int, default=180, help="seconds per tool invocation")
    parser.add_argument("--llvm-opt", choices=("speed", "size", "none"), default="speed")
    parser.add_argument("--slab-chunks", type=int, help="override the hosted driver's slab limit in chunks")
    parser.add_argument("--filter", nargs="+", default=[], help="case names or prefixes")
    args = parser.parse_args()
    if args.slab_chunks is not None and not 0 < args.slab_chunks < 2**32:
        parser.error("--slab-chunks must be a positive uint32")
    cases = sorted(path.parent for path in args.corpus.resolve().glob("*/Program.cs"))
    cases = [case for case in cases if not args.filter or case.name.startswith(tuple(args.filter))]
    if not cases:
        parser.error("no Twine cases match")
    ports = {path.stem: path for path in PORTS.glob("*.ts")}
    available = [case for case in cases if case.name in ports]
    missing = [case.name for case in cases if case.name not in ports]
    args.out = args.out.resolve()
    args.out.mkdir(parents=True, exist_ok=True)
    rows = []
    if available:
        if platform.machine().lower() not in ("amd64", "x86_64"):
            parser.error("this comparison requires an x86-64 host")
        clang = shutil.which("clang")
        for tool in ("clang", "node", "llvm-objdump", "llvm-size"):
            if not shutil.which(tool):
                parser.error(f"{tool} is required")
        if not args.lumen.is_file() or not args.archive.is_file():
            parser.error("--lumen and --archive must be files")
        defines = () if args.slab_chunks is None else (f"-DLUMEN_PROGRAM_CHUNKS={args.slab_chunks}u",)
        linker = Toolchain(args.lumen.resolve(), clang, args.archive.resolve(),
                           driver_object(args.out, clang, defines=defines), args.out, None, "", {})
        for case in available:
            try:
                row = check_case(case, ports[case.name], args, linker)
            except (OSError, RuntimeError) as error:
                row = {"case": case.name, "harness_error": str(error)}
            rows.append(row)
            detail = row.get("harness_error")
            if detail is None:
                detail = f"Node {row['node']}, C {row['c_run']}, native {row['native']}"
            print(f"{case.name}  {detail}", flush=True)

    report = {
        "lumen": str(args.lumen.resolve()),
        "archive": str(args.archive.resolve()),
        "llvm_opt": args.llvm_opt,
        "run_timeout_seconds": args.timeout,
        "reference_timeout_seconds": args.reference_timeout,
        "slab_chunks": args.slab_chunks,
        "cases": rows,
        "unported": missing,
    }
    (args.out / "report.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    counts = Counter(row.get("native") == "pass" for row in rows)
    print(f"{counts[True]} native passes, {counts[False]} native failures, {len(missing)} unported")
    return int(bool(missing) or any(row.get(key) != "pass" for row in rows
                                    for key in ("node", "c_run", "native")))


if __name__ == "__main__":
    raise SystemExit(main())
