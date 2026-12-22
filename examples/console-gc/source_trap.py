"""Trap in generated code on a console, then resolve the address against the line table of its ELF."""
import argparse
from pathlib import Path
import shutil
import subprocess

import cases

# checked_sum in crates/lumen-llvm/examples/console_contract.rs
SITE = {"file": "trap.script", "line": 7, "anchor": "checked_sum"}
TRAP = 0x4C000201
CHECKS = ["trap/within-bound", "trap/source-line"]
DRIVER = """
extern double checked_sum(double, double);
typedef void (*reporter)(unsigned, const void *, const void *, const void *);
static reporter notify;
extern void lumen_set_site_reporter(void (*report)(unsigned, const void *, const void *));

static void capture(unsigned code, const void *pc, const void *ra) {
    notify(code, pc, ra, (const void *)&checked_sum);
}

unsigned lumen_test_cases(unsigned char *codes, reporter report) {
    notify = report;
    lumen_set_site_reporter(capture);
    codes[0] = checked_sum(24, 8) == 32 ? 0 : 1;
    (void)checked_sum(24, 8.5);
    return 0;
}
"""


def prepare(out, compiler):
    out.mkdir(parents=True, exist_ok=True)
    subprocess.run([compiler, out], check=True, timeout=60)
    shutil.copyfile(out / "trap.bc", out / "cases.bc")
    (out / "driver.c").write_text(DRIVER, encoding="utf-8")
    (out / "unsupported.json").write_text("[]\n", encoding="utf-8")
    cases.write_manifest(out, CHECKS, cases.INPUTS, checks=len(CHECKS), expected_trap=TRAP, expected_site=SITE)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--compiler", type=Path, required=True, help="the console_contract example")
    parser.add_argument("--only", choices=cases.TARGETS, nargs="+", default=cases.TARGETS)
    args = parser.parse_args()
    out = args.out.resolve()
    prepare(out, args.compiler.resolve())
    for platform in args.only:
        cases.emit(out, platform)


if __name__ == "__main__":
    main()
