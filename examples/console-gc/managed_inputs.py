"""Build a language's managed exports once, then verify them before each native link."""
from dataclasses import dataclass
import json
import subprocess

import cases
import features
import managed
from feature_sources import LANGUAGES, INPUTS, expected
from suite_inventory import digest, read

ERRORS = (OSError, KeyError, TypeError, AttributeError, IndexError, ValueError, RuntimeError,
          subprocess.SubprocessError)


@dataclass(frozen=True)
class Suite:
    name: str
    tests: dict
    checks: tuple
    adapter: object

    def probes(self, language):
        for name in self.tests.get(language, ()):
            if self.name == "suspension":
                service, param, source = self.tests[language][name]
            else:
                service = self.adapter.service(language, name)
                param = source = None
            yield Probe(language, name, service, param, source, self)

    def verify_controls(self, folder, lumen, sources, language):
        dll = sources / features.DLL
        if self.name == "suspension":
            self.adapter.negative(folder, lumen, dll, language)
        elif self.name == "calls":
            if language == "javascript":
                self.adapter.prepare_controls(folder, lumen)
                self.adapter.controls(folder)
            self.adapter.rejections(folder, lumen, dll, sources, language)
            self.adapter.extra_rejections(folder, lumen, language)
        else:
            self.adapter.negative(folder, lumen, dll, sources, language)


@dataclass(frozen=True)
class Probe:
    language: str
    name: str
    service: str
    param: str | None
    script: str | None
    suite: Suite

    @property
    def label(self):
        return f"{self.language}/{self.name}"

    @property
    def symbol(self):
        group = "pause" if self.param else self.suite.name
        return f"{group}_{self.language}_{self.name}"

    def source(self, folder, sources):
        if self.language == "cil":
            return sources / features.DLL
        root = folder if self.param else sources
        return root / (self.name + "." + LANGUAGES[self.language])

    def compile(self, folder, lumen, sources):
        path = self.source(folder, sources)
        options = dict(entry=self.name if self.language == "cil" else "probe",
                       symbol=self.symbol, managed=True, params=["f64", "f64"])
        if self.param:
            if self.script is not None:
                path.write_bytes((self.script + "\n").encode())
            self.suite.adapter.hosted(folder, lumen, self.language, self.name, self.script or path)
            options.update(resume=self.service, params=[self.param])
        managed.compile_program(folder, lumen, path, "size", self.symbol, [options])

    def verify(self, folder, sources):
        """Recheck the source, service set, public function and oracle from the plan."""
        from llvmlite import binding as llvm

        source = self.source(folder, sources).read_bytes()
        if self.script is not None and source != (self.script + "\n").encode():
            raise ValueError(f"{self.label}: changed suspension input")
        abi = read(folder / (self.symbol + ".bc.json"))
        bitcode = (folder / (self.symbol + ".bc")).read_bytes()
        code = llvm.parse_bitcode(bitcode)
        code.verify()
        row = dict(status="exported", service=self.service, requires=sorted(abi["imports"]),
                   source_sha256=digest(source), bitcode_sha256=digest(bitcode))
        if self.param:
            header = self.suite.adapter.contract(abi, self.symbol, self.service, self.param)
            _, row["hosted"] = self.suite.adapter.host_driver(self.language, self.name, self.script)
        else:
            header = self.suite.adapter.contract(abi, self.symbol, self.service)
            row.update(inputs=list(map(list, INPUTS)), expected=expected(self.language, self.name))
        entry, = abi["exports"]
        cases.verify_signature(code, self.symbol, self.label, entry["params"], entry["result"])
        return row, header, code


def inventory(folder, suite, language, build, rows, error):
    jobs = list(suite.probes(language))
    if not build or set(rows) != {job.label for job in jobs}:
        raise ValueError(f"{language}: incomplete {suite.name} inventory")
    paths = ["features.json", *(p.name for p in sorted(folder.glob("*.txt")))]
    if not error and suite.name == "calls" and language == "javascript":
        paths.extend(("controls.bc", "controls.bc.json", "hosted.json"))
    for job in jobs:
        row = rows[job.label]
        if row["status"] == "exported":
            paths.extend((job.symbol + ".bc", job.symbol + ".bc.json"))
        elif row["status"] != "error" or not row.get("reason"):
            raise ValueError(f"{job.label}: invalid managed status")
    files = cases.hashes(folder, paths)
    if suite.name == "calls" and language == "javascript":
        files["calls.js"] = digest((managed.HERE / "calls.js").read_bytes())
    return dict(build=build, suite=suite.name, language=language, controls_error=error, files=files)


def prepare(folder, lumen, sources, suite, language, build):
    """Preserve accepted witnesses even when a sibling or rejection check fails."""
    folder.mkdir(parents=True, exist_ok=True)
    stamp = folder / "prepared.json"
    stamp.unlink(missing_ok=True)
    rows = {}
    for job in suite.probes(language):
        try:
            job.compile(folder, lumen, sources)
            rows[job.label], _, _ = job.verify(folder, sources)
            print(job.label, job.service, rows[job.label].get("hosted", ""), flush=True)
        except ERRORS as exc:
            print(job.label, "ERROR", exc, flush=True)
            rows[job.label] = dict(status="error", reason=str(exc) or type(exc).__name__)
    (folder / "features.json").write_text(json.dumps(rows, indent=2) + "\n", encoding="utf-8")
    error = None
    try:
        suite.verify_controls(folder, lumen, sources, language)
    except ERRORS as exc:
        error = str(exc) or type(exc).__name__
        print(language, "controls ERROR", error, flush=True)
    record = inventory(folder, suite, language, build, rows, error)
    stamp.write_text(json.dumps(record, indent=2) + "\n", encoding="utf-8")
    return not error and all(row["status"] == "exported" for row in rows.values())


def load(folder, sources, suite, language, build):
    rows = read(folder / "features.json")
    stamp = read(folder / "prepared.json")
    error = stamp["controls_error"]
    if stamp != inventory(folder, suite, language, build, rows, error):
        raise ValueError(f"{language}: stale {suite.name} build, ABI or bitcode")
    if suite.name != "suspension" or language == "cil":
        # Reuse the scalar job's source and assembly identity checks.
        selected = {job.name for job in suite.probes(language) if rows[job.label]["status"] == "exported"}
        if selected:
            list(features.fixtures(sources, language, fresh=False, only=selected))
    accepted = []
    for job in suite.probes(language):
        if rows[job.label]["status"] == "error":
            continue
        row, header, code = job.verify(folder, sources)
        if rows[job.label] != row:
            raise ValueError(f"{job.label}: stale managed proof")
        accepted.append((job, header, code))
    return rows, accepted, error


def collect(folder, suite, *, lumen, sources, prepared, build):
    """A missing or stale language marks only its own assignments as errors."""
    report, accepted, failures = {}, [], {}
    for language in suite.tests:
        if prepared:
            witness = prepared / suite.name / language
            src = prepared / "features" / language / "sources"
        else:
            witness = folder / "witnesses" / language
            src = sources
        try:
            if not prepared:
                prepare(witness, lumen, src, suite, language, build)
            rows, programs, error = load(witness, src, suite, language, build)
            if error:
                failures[language] = error
        except ERRORS as exc:
            print(language, "ERROR", exc, flush=True)
            failures[language] = str(exc)
            rows = {job.label: dict(status="error", reason=str(exc)) for job in suite.probes(language)}
            programs = []
        report.update(rows)
        accepted.extend(programs)
    controls = None
    if suite.name == "calls" and not failures and len(accepted) == len(report):
        root = prepared / suite.name if prepared else folder / "witnesses"
        try:
            controls = suite.adapter.controls(root / "javascript")
        except ERRORS as exc:
            failures["javascript"] = str(exc) or type(exc).__name__
            print("calls controls ERROR", exc, flush=True)
    (folder / "errors.json").write_text(json.dumps(failures, indent=2) + "\n", encoding="utf-8")
    return report, accepted, not failures and len(accepted) == len(report), controls
