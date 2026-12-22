"""Sample Node on the exact headless benchmark, separately from all timing rounds."""

import argparse
from collections import Counter
import hashlib
import json
from pathlib import Path
import subprocess
from urllib.parse import unquote, urlparse
from urllib.request import url2pathname


def summarize(bundle, folder):
    profile = json.loads((folder / "node.cpuprofile").read_text(encoding="utf-8"))
    nodes = {n["id"]: n for n in profile["nodes"]}
    labels = {}
    sections = Counter()
    hits = Counter()
    parents = {child: n["id"] for n in nodes.values() for child in n.get("children", [])}
    inclusive = Counter()
    for node_id, node in nodes.items():
        frame = node["callFrame"]
        name = frame["functionName"] or "(anonymous)"
        location = urlparse(frame.get("url", ""))
        path = Path(url2pathname(location.path)) if location.scheme == "file" else None
        if path and path.resolve() == bundle.resolve():
            labels[node_id] = "bundle", f'{name} line {frame["lineNumber"] + 1}'
        elif name in ("(garbage collector)", "(idle)", "(program)"):
            labels[node_id] = "engine", name
        else:
            labels[node_id] = "other", name + (" " + unquote(frame["url"]) if frame["url"] else "")
    for node_id in profile["samples"]:
        section, name = labels[node_id]
        hits[name] += 1
        sections[section] += 1
        # A recursive function or repeated anonymous source location is
        # counted once per sample in the inclusive ranking.
        stack = set()
        while node_id is not None:
            group, frame = labels[node_id]
            if group == "bundle":
                stack.add(frame)
            node_id = parents.get(node_id)
        inclusive.update(stack)
    if not sections["bundle"]:
        raise ValueError("no samples resolved to the input program")
    report = {
        "bundle_sha256": hashlib.sha256(bundle.read_bytes()).hexdigest(),
        "samples": sum(sections.values()), "sections": dict(sections),
        "symbols": [{"count": n, "name": name} for name, n in hits.most_common()],
        "inclusive": [{"count": n, "name": name} for name, n in inclusive.most_common()],
    }
    (folder / "self.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(folder, report["samples"], sections, hits.most_common(10))
    return report


def sample(bundle, reference, folder):
    folder.mkdir(exist_ok=True, parents=True)
    out = folder / "run.out"
    with out.open("wb") as stream:
        subprocess.run(["node", "--cpu-prof", "--cpu-prof-interval=250", f"--cpu-prof-dir={folder}",
                        "--cpu-prof-name=node.cpuprofile", bundle],
                       check=True, stdout=stream, timeout=600)
    checker = Path(__file__).with_name("check-state.mjs")
    subprocess.run(["node", checker, reference, out], check=True)
    return summarize(bundle, folder)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("bundle", "reference", "folder"):
        parser.add_argument(name, type=Path)
    args = parser.parse_args()
    sample(**{key: path.resolve() for key, path in vars(args).items()})
