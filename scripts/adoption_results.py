"""Collect only passed test identities and verify the exact adoption's citations."""
import json
from pathlib import Path
import re
import sys
import xml.etree.ElementTree as ET

from upstream_coverage import read_record


def rust_passes(lines):
    target = ""
    for line in lines:
        # Cargo can force SGR colors even when stdout is piped through tee.
        line = re.sub(r"\x1b\[[0-9;]*m", "", line)
        start = re.match(r"\s*Running (?:unittests )?(\S+\.rs) \(", line)
        if start:
            target = start[1].replace("\\", "/")
        passed = re.fullmatch(r"test ([\w:]+) \.\.\. ok", line.strip())
        if passed and target:
            yield [target, passed[1]]


def android_passes(reports):
    for report in reports:
        for case in ET.parse(report).iter("testcase"):
            if not any(case.find(tag) is not None for tag in ("skipped", "failure", "error")):
                yield [case.attrib["classname"].split(".")[-1] + ".kt", case.attrib["name"]]


def matches(citation, target, test):
    path, _, name = citation.partition("::")
    if path.startswith("android/src/test/"):
        return target == Path(path).name and name == test
    if not path.endswith(".rs") or name != test.split("::")[-1]:
        return False
    if target == path:
        return True
    if target != "src/lib.rs" or not path.startswith("src/"):
        return False
    module = path[4:-3].removesuffix("/mod").replace("/", "::")
    return test.startswith(module + "::")


def missing(rows, passed):
    citations = {test for row in rows for test in row.get("tests", [])}
    return sorted(c for c in citations if not any(matches(c, *result) for result in passed))


def main(mode, folder):
    root = Path(folder)
    if mode == "check":
        files = list(root.glob("*.json"))
        if len(files) != 5:
            raise ValueError("Missing host or Android test reports")
        passed = [pair for path in files for pair in json.loads(path.read_text())]
        absent = missing(read_record()["files"], passed)
        if absent:
            raise ValueError("No passing result for " + ", ".join(absent))
        print("All cited tests ran successfully on at least one qualifying target.")
        return
    if mode == "android":
        results = list(android_passes(Path("android/build/test-results/testDebugUnitTest").glob("TEST-*.xml")))
    else:
        results = list(rust_passes((root / "cargo.log").read_text(encoding="utf-8").splitlines()))
    if not results:
        raise ValueError(f"No passing test identities collected on {mode}")
    (root / (mode + ".json")).write_text(json.dumps(results))


if __name__ == "__main__":
    main(*sys.argv[1:])
