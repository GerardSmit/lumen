"""Compile programs to WebAssembly modules: wasm.py app.ts [more.py ...] --out DIR

Each entry becomes DIR/<name>.wasm, linked with the runtime archive for the services it uses. Load
it with programs/wasm.mjs, in a browser or with `node programs/wasm.mjs DIR/<name>.wasm`.
"""
import argparse
from concurrent.futures import ThreadPoolExecutor
import os
from pathlib import Path
import sys
from types import SimpleNamespace

from console_targets import runtime_services
import programs


def build(tools, entry, out):
    obj, module = out / (entry.name + ".o"), out / (entry.stem + ".wasm")
    compiled = programs.run_process(programs.compile_command(tools.lumen, entry, obj, "obj", wasm=True),
                                    tools.timeouts["compile"])
    if compiled.status != 0:
        return entry, compiled.stderr
    archive = tools.archive_for(runtime_services(compiled.stderr))
    linked = programs.run_process(tools.link_command(obj, module, archive), tools.timeouts["link"])
    obj.unlink()
    return (entry, linked.stderr) if linked.status != 0 else (module, None)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("entries", type=Path, nargs="+")
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--lumen", type=Path, help="lumen-cli with the LLVM dynamic backend")
    parser.add_argument("--target-dir", type=Path, default=programs.HERE / "target" / "programs")
    args = parser.parse_args(argv)
    tools = programs.build_tools(SimpleNamespace(lumen=args.lumen, target_dir=args.target_dir, wasm=True, only=[],
                                                 rebuild=False, timeout=60, compile_timeout=300,
                                                 services=[]))
    args.out.mkdir(parents=True, exist_ok=True)
    failed = False
    with ThreadPoolExecutor(max_workers=max(1, (os.cpu_count() or 2) // 4)) as pool:
        for path, error in pool.map(lambda entry: build(tools, entry, args.out), args.entries):
            failed |= error is not None
            print(f"{path}: {error}" if error else f"{path} ({path.stat().st_size} bytes)")
    return int(failed)


if __name__ == "__main__":
    sys.exit(main())
