"""Check the managed runtime services from C, without any compiled language.

managed/services.c calls bounded storage, closures, exceptions, suspended frames and the job queue.
Without --only the checks run on this machine.
"""
import argparse
from pathlib import Path
import sys

import cases
import programs

HERE = Path(__file__).resolve().parent / "managed"
# The archive features the checks call.
SERVICES = ("storage", "number-map", "array-sum", "calls", "suspension")
CHECKS = tuple("services/" + name for name in (
    "record-cycle", "table", "number-keys", "prefix-sum", "utf16", "code-points", "bytes", "encoding", "indexing",
    "closure-lifetime", "closure-refusal", "dispatch", "owned-throw",
    "generator", "delegate", "early-close", "reentry", "await", "reject", "cancel-job", "throw",
    "unhandled", "drop-job", "fifo", "frame-limit", "job-limit", "wait", "wait-reject"))
HOST = """
#include <stdio.h>
#include "hosted.h"
int main(void) {
    unsigned char codes[64] = {0};
    unsigned count = lumen_test_cases(codes);
    for (unsigned i = 0; i < count; ++i) printf("%u\\n", codes[i]);
    return 0;
}
"""


def driver():
    text = (HERE / "services.c").read_text(encoding="utf-8")
    if text.count("/* SERVICES */") != 1:
        raise ValueError("services.c lost its template marker")
    return text.replace("/* SERVICES */", (HERE / "services.h").read_text(encoding="utf-8"))


def console(folder, platforms):
    from llvmlite import binding as llvm

    cases.clear_batches(folder)
    # The checks are all in the driver. A batch still links one bitcode module.
    cases.save_module(folder, "cases", llvm.parse_assembly("@lumen_services_fixture = constant i32 1"))
    (folder / "driver.c").write_text(driver(), encoding="utf-8")
    (folder / "unsupported.json").write_text("[]\n", encoding="utf-8")
    cases.write_manifest(folder, list(CHECKS), cases.INPUTS, checks=len(CHECKS))
    cases.emit_batches([folder], platforms)


def hosted(target):
    clang = programs.shutil.which("clang")
    if not clang:
        raise ValueError("clang is required")
    folder = target / "work" / "services"
    folder.mkdir(parents=True, exist_ok=True)
    source, exe = folder / "services.c", folder / "services.exe"
    source.write_text(driver() + HOST, encoding="utf-8")
    exe.unlink(missing_ok=True)
    archive = programs.runtime_archive(target, services=SERVICES)
    system = [] if programs.os.name == "nt" else ["-lm"]
    linked = programs.run_process([clang, "-O2", "-I", programs.PROGRAMS, source, archive, *system, "-o", exe], 300)
    if linked.status != 0:
        raise ValueError("cannot link the service checks:\n" + linked.stderr[-2000:])
    run = programs.run_process([exe], 60)
    codes = run.stdout.split()
    if run.status != 0 or len(codes) != len(CHECKS):
        raise ValueError(f"{len(codes)} of {len(CHECKS)} checks ran, exit {run.status}: {run.stderr}")
    failed = [name for name, code in zip(CHECKS, codes) if code != b"0"]
    print(f"{len(CHECKS) - len(failed)} of {len(CHECKS)} service checks passed", *failed, sep="\n")
    return int(bool(failed))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--only", choices=cases.TARGETS, nargs="+", default=[])
    parser.add_argument("--out", type=Path, help="console batch folder (required with --only)")
    parser.add_argument("--target-dir", type=Path, default=programs.HERE / "target" / "programs")
    args = parser.parse_args()
    if bool(args.only) != bool(args.out):
        parser.error("--only and --out go together")
    if not args.only:
        return hosted(args.target_dir.resolve())
    folder = args.out.resolve()
    folder.mkdir(parents=True, exist_ok=True)
    console(folder, args.only)
    return 0


if __name__ == "__main__":
    sys.exit(main())
