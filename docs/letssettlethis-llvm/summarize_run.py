"""Verify a saved Lumen profiling run and export a portable JSON receipt.

Use the directory layout in validation.md. Timings in these receipts are
single runs. Use measure.mjs to compare elapsed time across versions.
"""
import argparse
from collections import Counter
from hashlib import file_digest, sha256
import json
from pathlib import Path
import re
import subprocess

from inspect_ir import open_ir

HERE = Path(__file__).resolve().parent


def digest(path):
    with (open_ir(path) if path.suffix in (".ll", ".gz") else path.open("rb")) as source:
        return file_digest(source, "sha256").hexdigest()


def verified(path, sha):
    if digest(path) != sha:
        raise ValueError(f"{path} does not match the recorded hash")


def rust_result(path):
    match = re.search(r"test result: ok\. (\d+) passed; 0 failed; (\d+) ignored; \d+ measured; (\d+) filtered out",
                      path.read_text(encoding="utf-8", errors="replace"))
    if not match:
        raise ValueError(f"no passing test result in {path}")
    return dict(zip(("passed", "ignored", "filtered"), map(int, match.groups())))


def read(path):
    return json.loads(path.read_bytes())


def compact(sample, limit):
    return [{k: row[k] for k in ("name", "count")} for row in sample["symbols"][:limit]]


def workload(folder, case, replay_only=False):
    reference = folder.parent / (case + ".out")
    ordinary = folder / (case + ".out")
    logs = {"ordinary": ordinary}
    for category in (() if replay_only else ("counters", "samples", "twins")):
        logs[category] = folder / (case + "-" + category) / "run.out"
    subprocess.run(["node", HERE / "check-state.mjs", reference, *logs.values()],
                   check=True, stdout=subprocess.DEVNULL)
    timing, state = ordinary.read_bytes().strip().splitlines()
    if state != reference.read_bytes().strip().splitlines()[-1]:
        raise ValueError(f"unexpected serialized state for {ordinary}")
    object_path = folder / (case + ".obj")
    coff = folder / (case + ".coff.json")
    if replay_only and not coff.exists():
        obj = {"object": object_path.stat().st_size, "hash": digest(object_path)}
    else:
        obj = read(coff)
        verified(object_path, obj["hash"])
    result = dict(
        source_sha256=digest(folder.parent / (case + ".js")),
        speed_object=obj,
        executable_sha256=digest(folder / (case + ".exe")),
        matched=list(logs),
        state_bytes=len(state), state_sha256=sha256(state).hexdigest(),
        single_run_ms=json.loads(timing),
    )
    if not replay_only:
        samples = read(logs["samples"].with_name("self.json"))
        service = read(logs["counters"].with_name("counts.json"))
        windows = read(logs["counters"].with_name("phases.json"))["services"]
        twins = read(logs["twins"].with_name("calls.json"))
        if samples["object_sha256"] != obj["hash"]:
            raise ValueError("the sampled object differs from the saved one")
        verified(folder / (case + ".none.ll"), twins["ir_sha256"])
        if sum(sum(x.values()) for x in windows.values()) != service["total_calls"]:
            raise ValueError("phase counters do not sum to the total")
        result.update(
            unoptimized_ir_sha256=twins["ir_sha256"],
            service_calls=service["total_calls"],
            services_by_phase=windows,
            literal_objects=service["object"],
            top_methods=dict(list(service["native"].items())[:12]),
            cpu_sections=samples["sections"],
            cpu_by_phase={k: dict(samples=v["samples"], top=compact(v, 5))
                          for k, v in samples["phases"].items()},
            diagnostic_calls={k: sum(row[k] for row in twins["all"]) for k in ("body", "success", "bail")},
            most_frequent_units=twins["all"][:12],
            bailouts=sorted((t for t in twins["all"] if t["bail"]), key=lambda x: -x["bail"])[:10],
        )
        if "direct_targets" in twins:
            direct = {phase: Counter() for phase in twins["phases"]}
            for row in twins["direct_targets"]:
                direct[row["phase"]][row["target"]] += row["count"]
            result["direct_targets"] = {name: dict(values.most_common()) for name, values in direct.items()}
            result["frequent_direct_targets"] = twins["direct_targets"][:16]
        if twins.get("ownership"):
            counts = {phase: Counter() for phase in twins["phases"]}
            for row in twins["ownership"]:
                counts[row["phase"]][row["operation"] + " " + row["category"]] += row["count"]
            result["ownership"] = {name: dict(values.most_common()) for name, values in counts.items()}
            result["frequent_ownership"] = twins["ownership"][:16]
        if twins.get("flow"):
            events = {phase: Counter() for phase in twins["phases"]}
            for row in twins["flow"]:
                for phase, count in row["windows"].items():
                    events[phase][row["edge"]] += count
            result["loop_events"] = {name: dict(values.most_common()) for name, values in events.items()}
            slow = [row for row in twins["flow"] if row["edge"] in {"bail", "refused"} and row["windows"]]
            result["frequent_exits"] = sorted(slow, key=lambda x: -sum(x["windows"].values()))[:16]
        if "guest_attribution" in samples:
            result["sample_runs"] = samples["runs"]
            result["guest_attribution"] = {
                label: dict(row, ranked=dict(list(row["ranked"].items())[:18]))
                for label, row in samples["guest_attribution"].items()
            }
        if service.get("identity"):
            result["identity_lookups"] = service["identity"]
        if "named_probe" in service:
            result["named_probe"] = service["named_probe"]
        layouts = logs["counters"].with_name("layouts.json")
        if layouts.is_file():
            result["field_site_layouts"] = read(layouts)[:12]
            result["indexed_constant_hints"] = dict(list(service["index_hints"].items())[:12])
        if "index_shaped" in service:
            result["index_service_reads"] = {
                k: sum(service[k].values()) for k in (
                    "index_hints", "index_shaped", "index_nil", "index_numbers",
                    "index_shaped_nil", "index_shaped_numbers",
                ) if k in service
            }
            result["index_by_key"] = {
                key: {k: service[k].get(key, 0) for k in result["index_service_reads"]}
                for key in list(service["index_hints"])[:16]
            }
            result["fields_before_lookup"] = {
                key: {k: service[k].get(key, 0) for k in ("field", "field_shaped", "field_cached", "field_nil")}
                for key in list(service["field"])[:16]
            }
    cp_name = case + "checkpoints"
    cp = folder / (cp_name + ".out")
    replay_count = 770 if case == "scene" else 700
    replay_name = f"{case}replay{replay_count}"
    replay_summary = folder / (replay_name + "-summary.json")
    if replay_only and not replay_summary.exists():
        raise ValueError(f"{case} has no full replay")
    if replay_summary.exists():
        replay = read(replay_summary)
        node = read(folder.parent / (replay_name + "-node") / "updates.json")
        native = read(folder / (replay_name + "-updates.json"))
        if (native != node or node["changed"] or node["scope"] != case or
                node["count"] != replay_count or len(node["updates"]) != replay_count or
                sum(update["bytes"] for update in node["updates"]) != node["bytes"]):
            raise ValueError(f"{case} replay update mismatch")
        node.pop("updates")
        if node != replay["node"] or node != replay["lumen"]:
            raise ValueError(f"{case} replay does not match the saved update stream")
        result["updates"] = node
        result["diagnostic_source_sha256"] = digest(folder.parent / (replay_name + ".js"))
        result["diagnostic_object_sha256"] = digest(folder / (replay_name + ".obj"))
        if case == "scene":
            draws = replay["draws"]
            if draws["differences"] or draws["lumen"] != draws["node"]:
                raise ValueError("renderer command mismatch")
            result["draws"] = draws["node"]
        if not cp.is_file():
            raise ValueError(f"{case} replay checkpoints missing")
    if cp.exists():
        checked = subprocess.run(["node", HERE / "checkpoints.mjs", "check", reference,
                                 folder.parent / cp.name, cp], capture_output=True)
        if checked.returncode == 0:
            result["checkpoints"] = json.loads(checked.stdout)
            if replay_summary.exists():
                if result["checkpoints"] != replay["checkpoints"]:
                    raise ValueError(f"{case} replay checkpoint summary mismatch")
            else:
                result["diagnostic_source_sha256"] = digest(folder.parent / (cp_name + ".js"))
        else:
            result["checkpoint_error"] = checked.stderr.decode("utf-8", errors="replace")[:320]
    blocks = folder / (case + "-blocks.json")
    if blocks.exists():
        counts = read(blocks)
        if counts["object_sha256"] != obj["hash"]:
            raise ValueError("the block profile refers to a different object")
        result["unoptimized_block_profile"] = {k: v for k, v in counts.items() if k != "functions"}
        result["unoptimized_block_profile"]["functions"] = counts["functions"][:12]
    return result


def replays(folder):
    """Check experiments and game snapshots without claiming extra test coverage."""
    manifest = folder.parent / "sources.json"
    result = dict(version=folder.name, compiler_sha256=digest(folder / "lumen-cli.exe"),
                  runtime_sha256=digest(folder / "lumen_console_gc.lib"))
    if manifest.exists():
        result["sources"] = read(manifest)
    for case in ("village", "scene"):
        data = workload(folder, case, replay_only=True)
        if "checkpoints" not in data:
            raise ValueError(f"{case} checkpoint validation failed")
        if "sources" in result:
            expected = result["sources"]["files"][f".ember/perf/{case}.js"]
            if data["source_sha256"] != expected["sha256"]:
                raise ValueError(f"{case} input has changed")
        result[case] = data
    return result


def summarize(folder, probes):
    out = {}
    for case in probes:
        name = case + ".out"
        actual, expected = folder / name, folder.parent / name
        if not actual.exists() or not expected.exists():
            out[case] = "missing"
        elif actual.read_bytes() != expected.read_bytes():
            out[case] = "different"
        else:
            out[case] = "matched"
    vector = read(folder / "vecmath.out")
    if json.dumps(vector) != json.dumps([512, 640, 768, 1, True]):
        raise ValueError("unexpected native vector result")
    return dict(
        version=folder.name,
        compiler_sha256=digest(folder / "lumen-cli.exe"),
        runtime_sha256=digest(folder / "lumen_console_gc.lib"),
        tests=rust_result(folder / "combined.log"),
        probes=out,
        vector=dict(
            registration=rust_result(folder / "vectors-test.log"), output=vector,
            module_only_ir_sha256=digest(folder / "vecmath.none.ll"),
            signature_ir_sha256=digest(folder / "vecmath.signature.ll"),
        ),
        village=workload(folder, "village"),
        scene=workload(folder, "scene"),
    )


def binding(folder, base):
    """Check one fixed guest object against two native runtime archives."""
    import statistics
    old = folder.parent / base
    new = folder.parent / (base + "-on-" + folder.name)
    timing = read(folder / "vecmath-cost.json")
    verified(HERE / "vecmath-cost.mjs", timing["input"])
    verified(folder / "vecmath-cost.obj", timing["object"])
    for version in (old, folder):
        verified(version / "vecmath.signature", timing["signature"])
        verified(version / "vecmath-runtime.lib", timing["archives"][version.name])
        rows = timing["samples"][version.name]
        if len(rows) < 3 or len(rows) != len(timing["samples"][base]):
            raise ValueError("unbalanced native timing samples")
        medians = {k: statistics.median(r[k] for r in rows) for k in rows[0]}
        if medians != timing["medians"][version.name]:
            raise ValueError("inconsistent medians")
        if read(version / "vecmath.out") != [512, 640, 768, 1, True]:
            raise ValueError("the vector regression failed")
    verified(folder / "lumen_console_gc.lib", timing["archives"][folder.name])
    result = dict(version=folder.name, guest=base, tests=rust_result(folder / "combined.log"),
                  native_test=rust_result(folder / "vectors-test.log"), binding_ms=timing)
    for case in ("village", "scene"):
        source, previous, current = [p / (case + ".out") for p in (folder.parent, old, new)]
        subprocess.run(["node", HERE / "check-state.mjs", source, previous, current],
                       check=True, stdout=subprocess.DEVNULL)
        clock, state = current.read_bytes().strip().splitlines()
        result[case] = dict(input_sha256=digest(folder.parent / (case + ".js")),
                            object_sha256=digest(old / (case + ".obj")),
                            executable_sha256=digest(new / (case + ".exe")),
                            state_sha256=sha256(state).hexdigest(), single_run_ms=json.loads(clock))
    return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("folder", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("probes", nargs="*")
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--replays", action="store_true", help="require both full replays without profiling or Rust tests")
    modes.add_argument("--binding", metavar="BASE", help="use the same object with two vecmath archives")
    args = parser.parse_args()
    if args.replays:
        summary = replays(args.folder)
    else:
        summary = binding(args.folder, args.binding) if args.binding else summarize(args.folder, args.probes)
    args.output.write_text(json.dumps(summary, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    if args.replays:
        print(args.folder.name, {case: summary[case]["updates"]["count"] for case in ("village", "scene")})
    elif args.binding:
        print(args.folder.name, summary["tests"], summary["binding_ms"]["medians"])
    else:
        print(args.folder.name, summary["tests"], {k: v for k, v in summary["probes"].items() if v != "matched"})
        for case in ("village", "scene"):
            if "checkpoint_error" in summary[case]:
                raise ValueError(f"{case} checkpoint validation failed")
