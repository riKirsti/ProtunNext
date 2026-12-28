"""Offline, fixed-revision replay. Never execute code from an archive or evaluate a live branch."""

import argparse
from collections import Counter
import hashlib
import io
import json
from pathlib import Path
import re
import subprocess
import tarfile
import tempfile

import adoption_results
import evaluation_metrics
import upstream_coverage

UPSTREAM = "afc66f64f6c8d977b7ca247a18554484f960a591"
PREVIOUS = "4bdad7ae99b4f9247e944744857d7192f4abeebf"
RELEASE = "f36abba5db06ba27fa4fa6e741048f1856d2dbc8"
PUBLISHED = "dc50b15432571e4e94947f7e2fc7ea440d85cbc2"
CANDIDATE = "46a76e2057c6148e1b424c9f52c12ae2dceb8a9b"
STARTS = {
    "clean": "a71a67a5abea59a97822e499ca1e1537e7588e9a",
    "resume": "da14d9792649b52fdec3371f330a101727d6bd23",
    "handoff": "9a1346f7da95d6f1f632237c7ac52fdbd28761fd",
}
PLATFORMS = {"android", "macos-26", "ubuntu-latest", "windows-latest", "xcode-27"}
EVIDENCE = "52194339505"
RECORD = "tests/fixtures/upstream-adoption.json"


def verify(root, digest):
    index = (root / "SHA256SUMS").read_bytes()
    if hashlib.sha256(index).hexdigest() != digest:
        raise ValueError("Untrusted archive index")
    expected = set()
    for line in index.decode().splitlines():
        checksum, name = line.split("  ", 1)
        if not re.fullmatch(r"[a-zA-Z0-9_./-]+", name) or name in expected:
            raise ValueError("Invalid archive entry")
        path = root / name
        if not path.resolve().is_relative_to(root.resolve()) or path.is_symlink():
            raise ValueError("External archive entry")
        with path.open("rb") as stream:
            if hashlib.file_digest(stream, "sha256").hexdigest() != checksum:
                raise ValueError(f"Archive mismatch for {name}")
        expected.add(name)
    actual = {f.relative_to(root).as_posix() for f in root.rglob("*") if f.is_file()}
    if actual != expected | {"SHA256SUMS"}:
        raise ValueError("Unexpected archive contents")


def repository(root, folder, name):
    target = folder / name
    subprocess.run(["git", "init", "-q", "--bare", str(target)], check=True)

    def git(*args):
        return subprocess.check_output(["git", "-C", str(target), *args], timeout=180)

    git("fetch", "--quiet", "--no-tags", str((root / (name + ".bundle")).resolve()),
        "refs/heads/*:refs/heads/*")
    return git


def export(git, rev, dest):
    dest.mkdir()
    with tarfile.open(fileobj=io.BytesIO(git("archive", "--format=tar", rev))) as archive:
        for entry in archive:
            if not (entry.isfile() or entry.isdir()) or ".git" in Path(entry.name).parts:
                raise ValueError("Unexpected link or metadata in task")
            archive.extract(entry, dest, filter="data")


def prepare(core, upstream, case, dest):
    dest.mkdir()
    export(core, STARTS[case], dest / "project")
    export(upstream, PREVIOUS, dest / "before")
    export(upstream, UPSTREAM, dest / "after")


def dispositions(record, expected):
    rows = record["files"]
    if ((record["from"], record["to"]) != (PREVIOUS, UPSTREAM)
            or len(rows) != len(expected) or {r["path"] for r in rows} != expected):
        raise ValueError("Incomplete or duplicate historical inventory")
    counts = Counter(row["status"] for row in rows)
    if set(counts) - {"unresolved", "ported", "already-covered", "not-applicable"}:
        raise ValueError("Unknown disposition")
    return dict(counts)


def evidence(folder, record):
    run = json.loads((folder / "run.json").read_bytes())
    if (str(run["id"]) != EVIDENCE or run["head_sha"] != CANDIDATE or run["conclusion"] != "success"):
        raise ValueError("Wrong verification run")
    counts = {}
    citations = {t for row in record["files"] for t in row.get("tests", [])}
    if not citations:
        raise ValueError("No test citations")
    for platform in sorted(PLATFORMS):
        results = json.loads((folder / ("passed-" + platform) / (platform + ".json")).read_bytes())
        if not isinstance(results, list) or not results or not all(
                isinstance(pair, list) and len(pair) == 2 and all(isinstance(s, str) and s for s in pair)
                for pair in results):
            raise ValueError("Invalid results for " + platform)
        counts[platform] = len(results)
        required = [t for t in citations if t.startswith("android/") == (platform == "android")
                    and not (platform == "windows-latest" and t.startswith(
                        ("tests/api_connection.rs::", "tests/captive_portal.rs::")))]
        absent = adoption_results.missing([{"tests": required}], results)
        if not required or absent:
            raise ValueError(f"Missing historical test results on {platform}: {absent}")
    return counts


def reference_vectors(upstream):
    source = upstream("show", UPSTREAM + ":src/connection/tests/local_agent_handler_tests.rs").decode()
    cases = source.split("fn remote_real_is_split_into_ip_and_port()", 1)[1].split("];", 1)[0]
    rows = re.findall(r'\("([^"]+)", (?:Some\("([^"]+)"\)|None), (?:Some\((\d+)\)|None)\)', cases)
    fixture = Path(__file__).resolve().parents[1] / "tests/fixtures/endpoint-v5.txt"
    if len(rows) != 5 or fixture.read_text().splitlines() != [
        f"{raw} {ip or '-'} {port or '-'}" for raw, ip, port in rows
    ]:
        raise ValueError("Endpoint expectations differ from the historical reference")
    return len(rows)


def inventory(record, expected, before, after, modified):
    counts = dispositions(record, expected)
    issues = upstream_coverage.validate(record, PREVIOUS, UPSTREAM, expected, before, after, modified)
    return {"counts": counts, "inventory_issues": issues,
            "unresolved_paths": sorted(r["path"] for r in record["files"] if r["status"] == "unresolved")}


def submission(folder, temp, core, upstream):
    def files(directory):
        result = {}
        for path in directory.rglob("*"):
            if path.is_symlink() or not path.resolve().is_relative_to(directory.resolve()):
                raise ValueError("Unexpected external path")
            if path.is_file():
                with path.open("rb") as stream:
                    result[path.relative_to(directory).as_posix()] = hashlib.file_digest(stream, "sha256").digest()
        return result

    base = temp / "baseline"
    export(core, STARTS["clean"], base)
    before, after = files(base), files(folder)
    changed = {p for p in before.keys() | after.keys() if before.get(p) != after.get(p)}
    expected = set(upstream("diff", "--name-only", "--no-renames", PREVIOUS, UPSTREAM).decode().splitlines())
    return inventory(json.loads((folder / RECORD).read_bytes()), expected, set(before), set(after), changed)


def assess(record, expected, core, sha):
    base = STARTS["clean"]
    before, after = (set(core("ls-tree", "-r", "--name-only", ref).decode().splitlines())
                     for ref in (base, sha))
    modified = set(core("diff", "--no-renames", "--name-only", base, sha).decode().splitlines())
    return inventory(record, expected, before, after, modified)


def replay(root, temp, core, upstream):
    expected = set(upstream("diff", "--name-only", "--no-renames", PREVIOUS, UPSTREAM).decode().splitlines())
    if len(expected) != 22 or core("diff", "--name-only", CANDIDATE, RELEASE):
        raise ValueError("Unexpected reference trees")
    snapshots = {}
    for name, sha in [("first", STARTS["resume"]), ("second", STARTS["handoff"]), ("final", RELEASE)]:
        record = json.loads(core("show", sha + ":" + RECORD))
        snapshots[name] = assess(record, expected, core, sha)
    if [snapshots[name]["counts"].get("unresolved", 0) for name in snapshots] != [13, 4, 0]:
        raise ValueError("Unexpected historical progress")
    if snapshots["final"]["inventory_issues"]:
        raise ValueError("Invalid release evidence")
    metrics = json.loads((root / "paired.json").read_bytes())["metrics"]
    if set(metrics) != {"framing_payload_mbps", "cpu_ns_per_payload_byte", "peak_rss_bytes"}:
        raise ValueError("Incomplete paired benchmark")
    package = repository(root, temp, "packages")
    recipe = package("show", PUBLISHED + ":package/protun-openwrt/Makefile").decode().splitlines()
    if not {"PKG_VERSION:=5.0.0", "PKG_RELEASE:=1", "PKG_SOURCE_COMMIT:=" + RELEASE} <= set(recipe):
        raise ValueError("Mismatched package source")
    apk = "protun-openwrt-5.0.0-r1.apk"
    checksum = hashlib.sha256(package("show", PUBLISHED + ":build/" + apk)).hexdigest()
    if package("show", PUBLISHED + ":build/SHA256SUMS").decode().splitlines().count(checksum + "  " + apk) != 1:
        raise ValueError("Mismatched published package")
    return {"case": "4.0.1-to-5.0.0", "snapshots": snapshots,
            "endpoint_vectors": reference_vectors(upstream), "paired_metrics": metrics,
            "passing_tests": evidence(root / EVIDENCE, record), "apk_sha256": checksum,
            "runs": evaluation_metrics.summarize(root)}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path)
    parser.add_argument("--digest", required=True, help="Trusted SHA-256 of the archive index")
    action = parser.add_mutually_exclusive_group()
    action.add_argument("--case", choices=STARTS)
    action.add_argument("--submission", type=Path)
    parser.add_argument("--destination", type=Path)
    args = parser.parse_args()
    if bool(args.case) != bool(args.destination):
        parser.error("case and destination must be supplied together")
    verify(args.archive, args.digest)
    with tempfile.TemporaryDirectory() as folder:
        temp = Path(folder)
        core = repository(args.archive, temp, "core")
        upstream = repository(args.archive, temp, "upstream")
        if args.case:
            prepare(core, upstream, args.case, args.destination)
        elif args.submission:
            print(json.dumps(submission(args.submission, temp, core, upstream), indent=2))
        else:
            print(json.dumps(replay(args.archive, temp, core, upstream), indent=2))


if __name__ == "__main__":
    main()
