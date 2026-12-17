"""Stateful standalone modules, initialization order and a typed native call."""
import argparse
import json
from pathlib import Path
import subprocess

import cases

HERE = Path(__file__).resolve().parent / "interop"
CHECKS = ["init/once", "module/shared-state", "native/typed-f64", "init/failed-once",
          "init/retry", "init/cyclic-read", "module/isolation", "native/utf8-bytes", "init/dependency-order",
          "module/live-imports", "init/cyclic-failure", "cil/constructor-once",
          "cil/beforefieldinit", "cil/constructor-sticky-failure", "sdk/borrowed-bytes"]
BINDING = {"binding": "nativeSum", "symbol": "host_sum", "params": ["f64", "f64"],
           "result": "f64", "nounwind": True}
ORDER = {"binding": "nativeOrder", "symbol": "host_order", "params": ["f64"],
         "result": "f64", "nounwind": True}
BYTES = {"binding": "nativeBytes", "symbol": "host_bytes", "params": ["bytes"],
         "result": "u32", "nounwind": True}


def run(*args, **kwargs):
    proc = subprocess.run(args, text=True, capture_output=True, timeout=90, **kwargs)
    if proc.returncode:
        raise ValueError(f"{args}: {proc.stdout}\n{proc.stderr}")
    return proc.stdout.splitlines()


def reference(out, lumen):
    counter = (HERE / "counter.js").read_text(encoding="utf-8")
    failed = (HERE / "failed.js").read_text(encoding="utf-8")
    files = {
        "counter.mjs": "let calls = 0; function nativeSum(a,b) { calls++; return a*2+b; }\n"
                      + 'function nativeBytes(s) { return s === "A\\0é" ? 4294967295 : s.length; }\n'
                      + counter + "\nconsole.log(read(0),add(3),read(1),add(-2),calls,read(1),add(1),bytes(0),lengthResult(0));",
        "failed.mjs": 'function nativeSum(a,b) { console.log("called"); return a*2+b; }\n' + failed,
        "failure.mjs": """for (let i=0;i<2;++i) {
    try { await import("./failed.mjs"); }
    catch (e) { console.log(e.name); }
}""",
        "graph-test.mjs": """let order = 0;
globalThis.nativeOrder = n => { order = 10 * order + n; return n; };
const graph = await import("./graph.mjs");
const shared = await import("./shared.mjs");
console.log(order, graph.read(0), graph.update(7), graph.read(1), shared.advance(2), graph.read(0));
for (let i=0;i<2;++i) {
    try { await import("./cycle.mjs"); }
    catch (e) { console.log(e.name, order); }
}""",
        "attempts.py": "count = 0",
        "lazy.py": """import attempts
attempts.count += 1
if attempts.count == 1:
    raise RuntimeError("fail")""",
        "retry.py": """import attempts
print(attempts.count)
for i in range(3):
    try:
        import lazy
        print("ready", attempts.count)
    except RuntimeError:
        print("failed", attempts.count)""",
    }
    for module in HERE.glob("*.mjs"):
        files[module.name] = module.read_text(encoding="utf-8")
    for name, source in files.items():
        (out / name).write_text(source + "\n", encoding="utf-8")
    observed = {name: run(lumen, name, cwd=out) for name in ("counter.mjs", "failure.mjs", "retry.py", "graph-test.mjs")}
    if observed != {"counter.mjs": ["4 11 12 20 3 21 41 4294967297 3"],
                    "failure.mjs": ["called", "ReferenceError", "ReferenceError"],
                    "graph-test.mjs": ["1234 11 8 20 10 20", "ReferenceError 12345", "ReferenceError 12345"],
                    "retry.py": ["0", "failed 1", "ready 2", "ready 2"]}:
        raise ValueError(f"unexpected hosted initialization: {observed}")
    (out / "reference.json").write_text(json.dumps(observed, indent=2) + "\n", encoding="utf-8")


def compile_module(out, lumen, name, entries):
    from llvmlite import binding as llvm
    desc = {"version": 1, "start": name + "_start", "imports": [BINDING, BYTES, ORDER],
            "exports": [{"source": str(HERE / (name + (".mjs" if name in {"graph", "cycle"} else ".js"))), "entry": entry,
                         "symbol": f"{name}_{entry}", "closed": True, "params": ["f64"]}
                        for entry in entries]}
    if name == "graph":
        desc["exports"].append({"source": str(HERE / "shared.mjs"), "entry": "advance",
                                "symbol": "graph_shared", "closed": True, "params": ["f64"]})
    spec = out / (name + ".json")
    spec.write_text(json.dumps(desc, indent=2) + "\n", encoding="utf-8")
    bc = out / (name + ".bc")
    run(lumen, "compile", "--backend", "llvm", "--llvm-exports", spec,
        "--llvm-console", "portable", "--llvm-opt", "size", "--emit", "llvm-bc", "-o", bc)
    report = json.loads(bc.with_suffix(".bc.json").read_text(encoding="utf-8"))
    required = {"host_sum": "double host_sum(double, double);"}
    if name in {"graph", "cycle"}:
        required = {"host_order": "double host_order(double);"}
    if name == "graph" and len(report["initialization_order"]) != 4:
        raise ValueError(f"shared dependencies must be evaluated once: {report}")
    if name == "counter":
        required["host_bytes"] = "uint32_t host_bytes(const uint8_t *, uint32_t);"
    if (report["start"] != desc["start"] or report["imports"] != sorted([*required, "lumen_v1_initialize"])
            or {d["symbol"]: d["declaration"] for d in report["native"]} != required
            or any(d["unwind"] or d["callback"] or d["may_poll"] or
                   d["ownership"] != ("borrowed" if d["symbol"] == "host_bytes" else "value")
                   for d in report["native"])):
        raise ValueError(f"unexpected link requirements: {report}")
    return llvm.parse_bitcode(bc.read_bytes()), [item["declaration"] for item in report["native"]]


def guarded_module(out, lumen, assembly):
    from llvmlite import binding as llvm
    entries = [("GuardAdd", "guard_add"), ("GuardRead", "guard_read"), ("GuardBroken", "guard_broken"),
               ("GuardField", "guard_field"), ("BeforeField", "before_field")]
    exports = [dict(source=str(assembly), entry=entry, symbol=symbol, closed=True, guarded=entry != "BeforeField")
               for entry, symbol in entries]
    spec = out / "guarded.json"
    spec.write_text(json.dumps({"version": 1, "exports": exports}, indent=2) + "\n", encoding="utf-8")
    bc = out / "guarded.bc"
    run(lumen, "compile", "--backend", "llvm", "--llvm-exports", spec,
        "--llvm-console", "portable", "--llvm-opt", "size", "--emit", "llvm-bc", "-o", bc)
    report = json.loads(bc.with_suffix(".bc.json").read_text(encoding="utf-8"))
    if report["start"] or report["imports"] != ["lumen_v1_initialize"]:
        raise ValueError(f"static initialization must remain lazy: {report}")
    for item in report["exports"]:
        guarded = item["symbol"] != "before_field"
        if (item["params"] != (["F64", "F64*"] if guarded else ["F64"])
                or item["result"] != ("I32" if guarded else "F64")
                or item["requires"] != (["lumen_v1_initialize"] if guarded else [])):
            raise ValueError(f"incorrect static initialization ABI: {item}")
    return llvm.parse_bitcode(bc.read_bytes())


def prepare(out, lumen, assembly=None, *, device=False):
    out.mkdir(parents=True, exist_ok=True)
    reference(out, lumen)
    counter, signatures = compile_module(out, lumen, "counter", ["add", "read", "bytes", "lengthResult"])
    failed, other = compile_module(out, lumen, "failed", ["read"])
    if not set(other).issubset(signatures):
        raise ValueError("the two callers disagree on the native signature")
    # Deliberately link separately compiled programs into one fixture to
    # check that module-local state and initialization guards cannot alias.
    counter.link_in(failed)
    for name, entries in (("graph", ["read", "update"]), ("cycle", ["read"])):
        module, declarations = compile_module(out, lumen, name, entries)
        counter.link_in(module)
        signatures.extend(d for d in declarations if d not in signatures)
    if assembly is None:
        from features import build_probes
        assembly = build_probes(out / "sources")
    counter.link_in(guarded_module(out, lumen, assembly.resolve()))
    counter.verify()
    cases.save_module(out, "cases", counter)
    driver = "#include <stdint.h>\n" + "\n".join(signatures) + "\n" + (HERE / "driver.c").read_text(encoding="utf-8")
    if device:
        driver = "#define LUMEN_TEST_DEVICE 1\n" + driver
    (out / "driver.c").write_text(driver, encoding="utf-8")
    (out / "unsupported.json").write_text("[]\n", encoding="utf-8")
    cases.write_manifest(out, CHECKS, ("cases.bc", "driver.c", "unsupported.json"), checks=len(CHECKS), sdk_probe=True, device=device)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--lumen", type=Path, required=True)
    parser.add_argument("--assembly", type=Path, help="reuse Probes.dll from features.py")
    parser.add_argument("--only", choices=cases.TARGETS, nargs="+", default=cases.TARGETS)
    parser.add_argument("--device", action="store_true", help="enable device clocks, stack and heap measurements")
    args = parser.parse_args()
    out = args.out.resolve()
    prepare(out, args.lumen.resolve(), args.assembly, device=args.device)
    for platform in args.only:
        cases.emit(out, platform)


if __name__ == "__main__":
    main()
