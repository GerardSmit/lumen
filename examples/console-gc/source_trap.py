"""Check the depth boundary, then resolve an actual guest trap against its ELF."""
import argparse
from pathlib import Path

import cases
from feature_sources import programs

SOURCE = "recursion.py"
CHECKS = ["numeric/depth-boundary", "debug/trap-line"]
DRIVER = """
extern double depth_probe(double, double);
typedef void (*reporter)(unsigned, const void *, const void *, const void *);
static reporter notify;
extern void lumen_set_site_reporter(void (*report)(unsigned, const void *, const void *));

static void capture(unsigned code, const void *pc, const void *ra) {
    notify(code, pc, ra, (const void *)&depth_probe);
}

unsigned lumen_test_cases(unsigned char *codes, reporter report) {
    notify = report;
    lumen_set_site_reporter(capture);
    codes[0] = depth_probe(4, 7) == 32 ? 0 : 1;
    (void)depth_probe(4, 8);
    return 0;
}
"""


def prepare(out, lumen):
    out.mkdir(parents=True, exist_ok=True)
    source = out / SOURCE
    source.write_text(programs()["python"]["recursion"], encoding="utf-8")
    line = next(i for i, s in enumerate(source.read_text(encoding="utf-8").splitlines(), 1)
                if "return" in s and "probe(" in s)
    fn = {"depth_probe": (source, "probe", ["F64", "F64"], "F64")}
    module = cases.compile_functions(lumen, fn, set(fn), [], closed=True, depth=8)
    cases.save_module(out, "cases", module)
    (out / "driver.c").write_text(DRIVER, encoding="utf-8")
    (out / "unsupported.json").write_text("[]\n", encoding="utf-8")
    cases.write_manifest(out, CHECKS, ("cases.bc", "driver.c", "unsupported.json"),
                         checks=len(CHECKS), expected_trap=0x4C000201,
                         expected_site={"file": SOURCE, "line": line, "anchor": "depth_probe"})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--lumen", type=Path, required=True)
    parser.add_argument("--only", choices=cases.TARGETS, nargs="+", default=cases.TARGETS)
    args = parser.parse_args()
    out = args.out.resolve()
    prepare(out, args.lumen.resolve())
    for platform in args.only:
        cases.emit(out, platform)


if __name__ == "__main__":
    main()
