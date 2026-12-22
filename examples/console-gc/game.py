"""Drive one compiled script per language from a C game loop, frame by frame.

game/actor.* hold the same actor in every language. game/check.c loads each script, calls its
functions with `--llvm-dynamic-export` wrappers and compares the motion with a C model. Without
--only every script runs on this machine. With --only the scripts that fit share one console image.
"""
import argparse
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import sys

import cases
from feature_sources import LANGUAGES
import programs

HERE = Path(__file__).resolve().parent / "game"
EXPORTS = ("place/2", "step/1", "say/1", "fail/1")
SYMBOLS = tuple(export.partition("/")[0] for export in EXPORTS)
CHECKS = ("load", "place", "second context", "frames", "output", "error", "after the error", "close")


def render(rows):
    """The C client for rows of (open, main, place, step, say, fail) symbols."""
    text = (HERE / "check.c").read_text(encoding="utf-8")
    markers = ('#include "dynamic.h"', "/* DECLARATIONS */", "/* SCRIPTS */")
    if any(text.count(m) != 1 for m in markers):
        raise ValueError("check.c lost a template marker")
    arguments = ("", "", ", double, double, double *", *[", double, double *"] * 3)
    declarations = [f"extern Status {symbol}(Context *{args});" for row in rows for symbol, args in zip(row, arguments, strict=True)]
    text = text.replace(markers[0], (programs.PROGRAMS / "dynamic.h").read_text(encoding="utf-8"))
    text = text.replace(markers[1], "\n".join(declarations))
    return text.replace(markers[2], "\n    ".join("{" + ", ".join(row) + "}," for row in rows))


def compile_script(tools, folder, language, emit):
    suffix = "bc" if emit == "llvm-bc" else "o"
    out = folder / f"{language}.{suffix}"
    out.unlink(missing_ok=True)
    source = HERE / ("actor." + LANGUAGES[language])
    built = programs.run_process(programs.compile_command(tools.lumen, source, out, emit, console=emit == "llvm-bc", exports=EXPORTS),
                                 tools.timeouts["compile"])
    if built.status != 0 or not out.is_file():
        raise ValueError(f"game/{language}: {programs.diagnostic(built.stderr, built.status)}")
    return out, programs.runtime_services(built.stderr)


def hosted(tools, folder, language):
    """0, or a line that says which check failed on this machine."""
    obj, services = compile_script(tools, folder, language, "obj")
    exe = folder / (language + ".exe")
    exe.unlink(missing_ok=True)
    command = [part for part in tools.link_command(obj, exe, tools.archive_for(services)) if part != tools.driver]
    linked = programs.run_process([command[0], "-O2", "-DLUMEN_HOSTED", "-I", programs.PROGRAMS, folder / "client.c", *command[1:]],
                                  tools.timeouts["link"])
    if linked.status != 0:
        return "link: " + programs.first_line(linked.stderr, ("undefined", "error"))
    run = programs.run_process([exe], tools.timeouts["run"])
    code = run.stdout.decode("ascii", "replace").strip()
    if run.status == 0 and code == "0":
        return ""
    return CHECKS[int(code) - 1] if code.isdecimal() and 0 < int(code) <= len(CHECKS) else f"exit {run.status}: {run.stderr[-300:]}"


def console(tools, folder, languages):
    """One image with every script that fits. The first languages of the list go first."""
    from llvmlite import binding as llvm

    cases.clear_batches(folder)
    merged, rows, names, used = llvm.parse_assembly(""), [], [], 0
    for language in languages:
        path, needed = compile_script(tools, folder, language, "llvm-bc")
        missing = programs.missing_services(needed, tools.services)
        if missing:
            print(f"game/{language}: needs an archive with --{' --'.join(missing)}")
            continue
        size = path.stat().st_size
        if used + size > tools.budget:
            print(f"game/{language}: {size} bytes of bitcode do not fit beside the other scripts")
            continue
        used += size
        module = llvm.parse_bitcode(path.read_bytes())
        rows.append(programs.isolate(module, len(rows), SYMBOLS))
        merged.link_in(module)
        names.append("game/" + language)
    if not rows:
        raise ValueError("no game script runs with these archives")
    merged.verify()
    cases.save_module(folder, "cases", merged)
    (folder / "driver.c").write_text(render(rows), encoding="utf-8")
    (folder / "unsupported.json").write_text("[]\n", encoding="utf-8")
    cases.write_manifest(folder, names, cases.INPUTS, checks=len(names), heap=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--lumen", type=Path, help="lumen-cli with the LLVM backend and every frontend")
    parser.add_argument("--target-dir", type=Path, default=programs.HERE / "target" / "programs")
    parser.add_argument("--language", choices=sorted(LANGUAGES), nargs="+", default=list(LANGUAGES))
    parser.add_argument("--only", choices=programs.CONSOLES, nargs="+", default=[])
    parser.add_argument("--out", type=Path, help="console batch folder (required with --only)")
    parser.add_argument("--services", nargs="+", choices=sorted(set(programs.RUNTIME_SERVICES.values())), default=[],
                        help="optional services of the console archives")
    parser.add_argument("--timeout", type=int, default=30)
    parser.add_argument("--compile-timeout", type=int, default=180)
    parser.set_defaults(rebuild=False, wasm=False)
    args = parser.parse_args()
    if bool(args.only) != bool(args.out):
        parser.error("--only and --out go together")
    tools = programs.build_tools(args)
    folder = args.out.resolve() if args.out else tools.work / "game"
    folder.mkdir(parents=True, exist_ok=True)
    if args.only:
        console(tools, folder, args.language)
        cases.emit_batches([folder], args.only)
        return 0
    (folder / "client.c").write_text(render([(*programs.ENTRY_SYMBOLS, *SYMBOLS)]), encoding="utf-8")
    with ThreadPoolExecutor(4) as pool:
        results = list(pool.map(lambda language: hosted(tools, folder, language), args.language))
    for language, wrong in zip(args.language, results):
        print(f"game/{language}: {wrong or 'pass'}")
    return int(any(results))


if __name__ == "__main__":
    sys.exit(main())
