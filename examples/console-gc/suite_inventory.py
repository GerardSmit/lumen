"""Pin source inventories independently of the compiler and emulator results.

Print a review candidate into a new directory. No test gets reclassified by
refreshing a source tree. Normal audits never change a checked-in file.
"""
import argparse
import gzip
import hashlib
import json
from pathlib import Path
import subprocess

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
DATA = HERE / "conformance"
# Keep immutable revisions in one place. Git lists the tree without building
# the suites, checking out their contents, or running any upstream scripts.
SOURCES = {
    "test262": ("tc39/test262", "be13516fb6441b950ba8a3df97eb34062c186972"),
    "cpython": ("python/cpython", "8e6e75d9102e39bed2a2b279203a396741180f12"),
    "runtime": ("dotnet/runtime", "062afa530d5376213bd017b25414d9bdaf324308"),
}
LUAU = "d87dca357ec377579c12e68651356f7d08fbedfb"
LOCAL = {
    "python": ("py/tests/py", ".py"),
    "gdscript": ("gdscript/tests/conformance", ".gd"),
    "cil": ("cil/tests/cs", ".cs"),
    "pascal": ("pascal/tests/scripts", ".pas"),
    "luau": ("luau/tests/conformance", ".luau"),
    "typescript": ("js/tests/ts_fixtures", (".ts", ".js", ".tsx")),
}
EXTERNAL = {"test262", "cpython", "runtime-jit", "runtime-vectors"}


def unique(items):
    values = {}
    for key, value in items:
        if key in values:
            raise ValueError(f"duplicate key {key!r}")
        values[key] = value
    return values


def read(path):
    return json.loads(path.read_text(encoding="utf-8"), object_pairs_hook=unique)


def digest(data):
    return hashlib.sha256(data).hexdigest()


def encode(names):
    return "".join(name + "\n" for name in sorted(names)).encode("utf-8")


def identities(lines):
    names = sorted(lines)
    if not names or len(set(names)) != len(names):
        raise ValueError("empty or duplicate test identities")
    for name in names:
        if (not name or name != name.strip() or "\\" in name or not name.isprintable()
                or name.startswith("/") or any(s in {"", ".", ".."} for s in name.split("/"))):
            raise ValueError(f"invalid test identity {name!r}")
    return names


def local_root(name):
    return ROOT / "crates" / ("lumen-" + LOCAL[name][0])


def local(name):
    """Match the Rust runners, including OS-specific and known-failing cases."""
    _, suffixes = LOCAL[name]
    root = local_root(name)
    files = sorted(path.relative_to(root).as_posix() for path in root.rglob("*")
                   if path.is_file() and not any(p.startswith(".") or p == "__pycache__"
                                                for p in path.relative_to(root).parts)
                   and path.suffix not in {".pyc", ".pyo"})
    names = []
    content = hashlib.sha256()
    for path in files:
        # Include expected output, helper modules and fixtures in the pin.
        # Windows checkouts can materialize text files with CRLF.
        data = (root / path).read_bytes().replace(b"\r\n", b"\n")
        content.update((path + "\0" + digest(data) + "\n").encode())
        if not path.endswith(suffixes):
            continue
        if name == "python" and any(part.startswith("_") for part in path.split("/")):
            continue
        if name == "gdscript" and not (root / path).with_suffix(".out").is_file():
            continue
        if name in {"luau", "pascal"} and "/" in path:
            continue
        names.append(path)
    return identities(names), content.hexdigest()


def git(path, *args):
    return subprocess.check_output(["git", "-C", str(path), *args], timeout=180)


def fetch(name, cache):
    project, commit = SOURCES[name]
    repo = cache / f"{name}-{commit}.git"
    if not (repo / "HEAD").exists():
        repo.mkdir(parents=True, exist_ok=True)
        git(repo, "init", "--bare", "--quiet")
    if subprocess.run(["git", "-C", str(repo), "cat-file", "-e", commit + "^{commit}"],
                      stderr=subprocess.DEVNULL).returncode:
        git(repo, "fetch", "--quiet", "--no-tags", "--filter=blob:none", "--depth=1",
            f"https://github.com/{project}.git", commit)
    return repo


def tree(name, repo, root):
    _, commit = SOURCES[name]
    return git(repo, "ls-tree", "-r", "--name-only", "-z", commit + ":" + root).decode().split("\0")[:-1]


def external(name, repo, calls=None):
    if name == "test262":
        return identities(p for p in tree(name, repo, "test")
                          if p.endswith(".js") and not p.endswith("_FIXTURE.js"))
    if name == "cpython":
        # cpython-test-runner dispatches a top-level module or package.
        files = tree(name, repo, "Lib/test")
        return identities(p.split("/")[0].removesuffix(".py") for p in files
                          if p.startswith("test_") and
                          ("/" not in p and p.endswith(".py")
                           or p.count("/") == 1 and p.endswith("/__init__.py")))
    if name == "runtime-jit":
        return identities(p for p in tree("runtime", repo, "src/tests/JIT")
                          if p.endswith((".csproj", ".ilproj")))
    if name != "runtime-vectors" or not calls:
        raise ValueError("vector discovery requires the unfiltered calls.tsv from numerics.py")
    # Keep one identity per xUnit invocation and hash its generated arguments.
    # A row index alone would silently follow a theory data reorder.
    rows = []
    for line in calls.read_text(encoding="utf-8-sig").splitlines():
        fixture, method, row, expression = line.split("\t")
        if not row.isdecimal() or not expression:
            raise ValueError("invalid vector theory row")
        rows.append(f"{fixture}/{method}/{row}@{digest(expression.encode())}")
    return identities(rows)


def owner(suite):
    return "runtime" if suite.startswith("runtime-") else suite


def inventory_file(folder, suite):
    suffix = ".txt.gz" if suite in {"test262", "runtime-jit", "runtime-vectors"} else ".txt"
    return folder / (suite + suffix)


def propose(out, repos, calls):
    out.mkdir(parents=True, exist_ok=False)
    pins = {}
    for suite in sorted(set(LOCAL) | EXTERNAL):
        if suite in LOCAL:
            names, content = local(suite)
            pin = {"content": content}
            if suite == "luau":
                pin["commit"] = LUAU
        else:
            repo = owner(suite)
            names = external(suite, repos[repo], calls)
            pin = {"commit": SOURCES[repo][1]}
        path = inventory_file(out, suite)
        raw = encode(names)
        path.write_bytes(gzip.compress(raw, compresslevel=9, mtime=0) if path.suffix == ".gz" else raw)
        pins[suite] = {**pin, "count": len(names), "sha256": digest(raw)}
        print(suite, len(names))
    (out / "suites.json").write_text(json.dumps(pins, indent=2) + "\n", encoding="utf-8")


def load(folder=DATA):
    pins = read(folder / "suites.json")
    if set(pins) != set(LOCAL) | EXTERNAL:
        raise ValueError("missing or unrecognized suite")
    inventories = {}
    for suite, pin in pins.items():
        path = inventory_file(folder, suite)
        data = gzip.decompress(path.read_bytes()) if path.suffix == ".gz" else path.read_bytes()
        raw = data.replace(b"\r\n", b"\n")
        names = identities(raw.decode().splitlines())
        if (len(names) != pin["count"] or digest(raw) != pin["sha256"] or encode(names) != raw):
            raise ValueError(f"{suite}: inventory changed, review all renamed, added and removed tests")
        if suite in EXTERNAL and pin.get("commit") != SOURCES[owner(suite)][1]:
            raise ValueError(f"{suite}: unexpected upstream revision")
        if suite == "luau" and pin.get("commit") != LUAU:
            raise ValueError("Luau revision changed")
        inventories[suite] = frozenset(names)
    return pins, inventories


def audit(repos, calls=None):
    pins, inventories = load()
    for suite, pinned in inventories.items():
        if suite in LOCAL:
            names, content = local(suite)
            if pins[suite]["content"] != content:
                raise ValueError(f"{suite}: local corpus or expected outputs changed, review the pin")
        elif suite == "runtime-vectors" and not calls:
            print("runtime-vectors: pinned rows only, discovery was not repeated")
            continue
        elif owner(suite) not in repos:
            print(f"{suite}: checked-in inventory only")
            continue
        else:
            names = external(suite, repos[owner(suite)], calls)
        actual = set(names)
        if pinned != actual:
            raise ValueError(f"{suite}: removed {sorted(pinned-actual)[:5]}, added {sorted(actual-pinned)[:5]}")
        print(suite, len(pinned), "matched")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--propose", type=Path, help="write new inventories for review")
    parser.add_argument("--fetch", type=Path, help="cache missing upstream trees as bare Git repositories")
    parser.add_argument("--calls", type=Path, help="unfiltered System.Numerics.Vectors discovery TSV")
    parser.add_argument("--revision", choices=SOURCES, help="print the revision used by CI")
    for name in SOURCES:
        parser.add_argument("--" + name, type=Path, help="existing local Git repository")
    args = parser.parse_args()
    if args.revision:
        print(SOURCES[args.revision][1])
        return
    repos = {name: getattr(args, name) for name in SOURCES if getattr(args, name)}
    if args.fetch:
        for name in sorted(SOURCES.keys() - repos.keys()):
            repos[name] = fetch(name, args.fetch)
    if args.propose:
        if repos.keys() != SOURCES.keys() or not args.calls:
            parser.error("proposal needs all pinned sources and --calls")
        propose(args.propose, repos, args.calls)
    else:
        audit(repos, args.calls)


if __name__ == "__main__":
    main()
