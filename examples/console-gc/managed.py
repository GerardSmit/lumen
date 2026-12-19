"""Shared helpers of the private managed C ABI suites: contract headers and compiler refusals."""
from pathlib import Path
import subprocess

import cases
from feature_sources import LANGUAGES

HERE = Path(__file__).resolve().parent / "managed"


def header(report, expected=("aot-managed", "aot-array", "aot-observe")):
    abi = report["managed"]
    services = abi["services"]
    if (abi["abi"] != 1 or len(services) != len(report["imports"])
            or {s["symbol"] for s in services} != set(report["imports"])
            or set(abi["features"]) != set(expected)):
        raise ValueError(f"unsupported or incomplete managed contract: {abi}")
    names = []
    for group in ("statuses", "errors", "indexing", "units", "signatures", "suspension"):
        names.extend(f"{key} = {value}" for key, value in abi.get(group, {}).items())
    return "\n".join([*(s["declaration"] for s in services), "enum { " + ", ".join(names) + " };", ""])


def compile_program(folder, lumen, source, mode, name, entries, *, reject=None):
    exports = [{"source": str(source), **entry} for entry in entries]
    return cases.compile_program(folder, lumen, mode, name, exports, reject=reject)


def reject_managed(folder, lumen, source, name, reason, *, entry="probe", text=None):
    if text is not None:
        source = folder / (name + source.suffix)
        source.write_text(text, encoding="utf-8")
    compile_program(folder, lumen, source, "size", name,
                    [dict(entry=entry, symbol="negative", managed=True, params=["f64", "f64"])],
                    reject=reason)


def reject_edit(folder, lumen, source, name, old, new, reason):
    original = source.read_text(encoding="utf-8")
    if original.count(old) != 1 or old == new:
        raise ValueError(f"{name} no longer mutates the positive example")
    reject_managed(folder, lumen, source, name, reason, text=original.replace(old, new))


def rejection_group(folder, lumen, sources, changes, *, language=None):
    """Report each diagnostic mismatch even when an earlier witness fails."""
    errors = []

    def verify(check, *args, **kwargs):
        try:
            check(folder, lumen, *args, **kwargs)
        except (ValueError, RuntimeError, subprocess.TimeoutExpired) as error:
            errors.append(str(error))

    for filename, test, old, new, reason in changes:
        if not language or filename.endswith("." + LANGUAGES[language]):
            verify(reject_edit, sources / filename, test, old, new, reason)
    if errors:
        raise ValueError("\n".join(errors))
