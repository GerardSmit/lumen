"""Audit the editor fixtures against the syntax enums of each frontend."""

import argparse
import csv
import json
import re
from collections import defaultdict
from pathlib import Path

HERE = Path(__file__).resolve().parent
CRATES = HERE.parents[1] / "crates"
# Two pairs share a crate. Each mode must meet its own coverage requirements.
LANGUAGES = {
    "javascript": ("js", "class.decorator method.decorator"),
    "typescript": ("js", "class.decorator method.decorator function.annotation"),
    "python": ("py", "function.decorator method.decorator class.decorator function.annotation"),
    "lua": ("luau", "function.attribute function.annotation"),
    "luau": ("luau", "function.attribute function.annotation"),
    "gdscript": ("gdscript", "function.annotation"),
    "pascal": ("pascal", "function.attribute function.annotation"),
}
BRANCHES = "if.condition if.then if.else if.nested if.branch-edit if.in-loop loop.in-if nesting.ordered-triples".split()
FILES = "edits boundaries sequences statements expressions".split()
MODES = {"javascript": ("script", "module", "jsx"), "typescript": ("ts", "jsdoc")}
EXCLUDED = {
    "javascript": {
        "FnSource": "Function storage, not a syntax form.",
        "HoistOp": "Hoisting instructions are generated after parsing.",
        "Expr::Data": "The editor lexer disables large literal packing to keep individual tokens.",
    },
    "typescript": {"Lang": "Input mode. Both TS and JSDoc are required separately."},
}


def syntax(path):
    # Match the top-level enums and their variants, skipping fields in struct variants.
    text = path.read_text(encoding="utf-8")
    enums = re.findall(r"^pub enum (\w+)\b[^\n]*?\{(.*?)^\}", text, re.M | re.S)
    if not enums or len(enums) != len(re.findall(r"^pub enum ", text, re.M)):
        raise ValueError(f"{path}: check the enum format")
    for name, body in enums:
        variants = re.findall(r"^    ([A-Z]\w*)\b", body, re.M)
        if not variants:
            raise ValueError(f"{path}: no variants in {name}")
        for variant in variants:
            yield f"{name}::{variant}"


def inventory(lang, crate, required):
    src = CRATES / f"lumen-{crate}" / "src"
    if lang == "typescript":
        src /= "typescript"
    variants = set(syntax(src / "ast.rs"))
    reasons = EXCLUDED.get(lang, {})
    excepted = {v: reasons.get(v, reasons.get(v.split("::")[0])) for v in variants}
    excluded = {v for v in variants if excepted[v]}
    stale = reasons.keys() - variants - {v.split("::")[0] for v in variants}
    modes = MODES.get(lang)
    labels = defaultdict(list)
    for group in FILES:
        path = HERE / lang / f"{group}.json"
        for case in json.loads(path.read_text(encoding="utf-8")):
            tags = list(case.get("covers", []))
            if modes:
                tags.append("mode." + case.get("mode", modes[0]))
            for tag in tags:
                labels[tag].append((path.name, case["name"]))

    needed = (variants - excluded) | set(required.split()) | set(BRANCHES)
    if modes:
        needed.update("mode." + mode for mode in modes)
    unknown = {t for t in labels if "::" in t or t.startswith("mode.")} - needed
    missing = needed - labels.keys()
    if missing or stale or unknown:
        raise ValueError(f"{lang}: missing {sorted(missing)}, unknown {sorted(unknown)}, "
                         f"stale exclusions {sorted(stale)}")
    print(f"{lang:11} {len(variants - excluded):3} syntax variants, "
          f"{len(excluded):2} excluded, {len(labels.keys() - variants):3} other labels")
    for tag in sorted(variants | labels.keys()):
        if tag in excluded:
            yield lang, tag, "", "", "excluded", excepted[tag]
        else:
            for file, case in labels[tag]:
                yield lang, tag, file, case, "syntax" if tag in variants else "scenario", ""


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--csv", type=Path, help="write the feature-to-case index")
    args = parser.parse_args()
    rows = [row for lang, config in LANGUAGES.items() for row in inventory(lang, *config)]
    if args.csv:
        with args.csv.open("w", encoding="utf-8", newline="") as out:
            writer = csv.writer(out)
            writer.writerow(("language", "feature", "file", "case", "kind", "reason"))
            writer.writerows(rows)


if __name__ == "__main__":
    main()
