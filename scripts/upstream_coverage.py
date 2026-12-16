"""Check the per-file record for a proposed upstream release adoption."""

from functools import lru_cache
import json
from pathlib import Path
import re
import subprocess

from compatibility import UPSTREAM

REPORT = Path("tests/fixtures/upstream-adoption.json")
METADATA = {REPORT.as_posix(), "tests/fixtures/compatibility.json", "src/requirements.json",
            "Cargo.toml", "Cargo.lock"}
COMPLETE_STATUSES = {"ported", "already-covered", "not-applicable"}


def git(*args):
    return subprocess.check_output(["git", *args])


def names(*args):
    return set(git(*args).decode("utf-8").split("\0")) - {""}


def upstream_files(previous, upstream):
    if any(not re.fullmatch(r"[0-9a-f]{40}", commit) for commit in (previous, upstream)):
        raise ValueError("invalid upstream commit in adoption record")
    subprocess.run(["git", "fetch", "--no-tags", f"{UPSTREAM}.git", previous, upstream],
                   check=True, timeout=120)
    return changes(previous, upstream)


def changes(base, head=None):
    refs = ["--cached", base] if head is None else [base, head]
    return names("diff", "--name-only", "--no-renames", "-z", *refs)


def tracked(ref=None):
    if ref is None:
        return names("ls-files", "-z")
    return names("ls-tree", "-r", "--name-only", "-z", ref)


def validate(record, previous, upstream, expected, before, after, modified):
    if not isinstance(record, dict) or (record.get("from"), record.get("to")) != (previous, upstream):
        return ["adoption record does not identify the expected upstream comparison"]
    rows = record.get("files")
    if not isinstance(rows, list):
        return ["adoption record must contain a file list"]
    issues = []
    seen = set()
    for row in rows:
        path = row.get("path") if isinstance(row, dict) else None
        if not isinstance(path, str) or path not in expected or path in seen:
            issues.append("unknown or duplicate upstream path")
            continue
        seen.add(path)
        status = row.get("status")
        if not isinstance(status, str) or status not in COMPLETE_STATUSES:
            issues.append(f"{path} has no completed disposition")
            continue
        reason, refs = row.get("reason"), row.get("evidence")
        if not isinstance(reason, str) or not reason.strip() or not isinstance(refs, list) or not refs:
            issues.append("completed entry requires a reason and evidence paths")
            continue
        if any(not isinstance(ref, str) for ref in refs):
            issues.append("evidence paths must be strings")
            continue
        if path.endswith((".rs", ".kt", ".swift")):
            if status == "not-applicable":
                if row.get("exclusion") not in ("sample", "platform", "engine", "test-harness"):
                    issues.append(f"{path} needs an explicit exclusion category")
            elif not row.get("tests"):
                issues.append(f"{path} needs named test evidence")
        evidence = set(refs)
        # Removed files can be evidence for an intentional downstream deletion.
        if not evidence <= (before | after) - METADATA:
            issues.append("evidence must refer to downstream files rather than version metadata")
        elif status == "ported" and not evidence & modified:
            issues.append("ported entry does not reference a downstream change")
        elif status == "already-covered" and not evidence <= before & after:
            issues.append("already-covered evidence must exist before and after adoption")
    if missing := expected - seen:
        issues.append(f"{len(missing)} upstream files are missing from the record")
    return issues


def read_record(ref=None):
    try:
        if ref is None:
            return json.loads(REPORT.read_text(encoding="utf-8"))
        payload = subprocess.run(["git", "show", f"{ref}:{REPORT.as_posix()}"],
                                 capture_output=True, check=False)
        if payload.returncode == 0:
            return json.loads(payload.stdout)
    except (OSError, ValueError):
        pass
    return None


def seed(previous, upstream, expected):
    record = read_record()
    if isinstance(record, dict) and (record.get("from"), record.get("to")) == (previous, upstream):
        return
    template = {"from": previous, "to": upstream,
                "files": [{"path": path, "status": "unresolved", "evidence": [], "reason": ""}
                          for path in sorted(expected)]}
    REPORT.write_text(json.dumps(template, indent=2) + "\n", encoding="utf-8")


def advanced(update, prior, head):
    """A scheduling signal only. Never use this instead of release qualification."""
    def implemented(ref):
        record = read_record(ref) or {}
        if (record.get("from"), record.get("to")) != (update["base"], update["commit"]):
            return {}
        return {row["path"]: row for row in record["files"] if row.get("status") == "ported"}

    old, new = implemented(prior), implemented(head)
    if len(new) <= len(old):
        return False
    modified = changes(prior, head)
    runtime = {p for p in modified if p.startswith(("src/", "android/src/main/", "apple/Sources/"))
               and p.endswith((".rs", ".kt", ".swift")) and "/test_utils/" not in p}
    if not runtime:
        return False
    paths = tracked(head)
    for path in new.keys() - old.keys():
        row = new[path]
        if (runtime.intersection(row.get("evidence", []))
                and any(t.split("::")[0] in modified for t in row.get("tests", []))
                and not list(test_evidence([row], head, paths))):
            return True
    return False


def problems(previous, upstream, expected, base, head=None):
    record = read_record(head)
    paths = tracked(head)
    issues = validate(record, previous, upstream, expected, tracked(base), paths, changes(base, head))
    if isinstance(record, dict) and isinstance(record.get("files"), list):
        rows = record["files"]
        issues.extend(test_evidence(rows, head, paths))
        issues.extend(behavior_issues(rows, added_tests(previous, upstream, tuple(sorted(expected)))))
    return issues


def test_evidence(rows, head, paths):
    """Resolve test citations in the proposed Git tree, without executing it."""
    files = {}
    for row in rows:
        if not isinstance(row, dict) or row.get("status") not in COMPLETE_STATUSES:
            continue
        tests = row.get("tests", [])
        if not isinstance(tests, list):
            yield "invalid test list"
            continue
        for citation in tests:
            path, _, name = str(citation).partition("::")
            if (path not in paths or not ((path.startswith(("src/", "tests/")) and path.endswith(".rs"))
                                     or (path.startswith("android/src/test/") and path.endswith(".kt")))
                    or not re.fullmatch(r"[A-Za-z_][A-Za-z_0-9]*", name)):
                yield "untracked or malformed test citation"
                continue
            if path not in files:
                files[path] = git("show", f"{head or ''}:{path}").decode("utf-8")
            if not re.search(r"(?m)^\s*(?:#\[(?:tokio::)?test(?:\([^\n]*\))?\]|@Test)"
                             r"\s*(?:async\s+)?(?:fn|fun)\s+" + re.escape(name) + r"\s*\(",
                             files[path]):
                yield f"{path} lacks cited test {name}"

@lru_cache(maxsize=4)
def added_tests(previous, upstream, paths):
    """Extract obligations from trusted Git objects, never from the proposal."""
    result = {}
    for path in paths:
        if not path.endswith((".rs", ".kt", ".swift")):
            continue
        diff = git("--literal-pathspecs", "diff", "--no-renames", "-U0", previous, upstream, "--", path)
        if not diff or b"deleted file mode" in diff[:180]:
            continue
        lines = None
        tests = {}
        for line in diff.decode().splitlines():
            if line.startswith("@@ "):
                number = int(re.search(r"\+(\d+)", line)[1])
            elif line.startswith("+") and not line.startswith("+++ "):
                if re.match(r"\+\s*(?:#\[(?:\w+::)*test(?:\(.*\))?\]|@Test\b|func test\w+\()", line):
                    if lines is None:
                        lines = git("show", f"{upstream}:{path}").decode().splitlines()
                    match = re.search(r"\b(?:fn|fun|func)\s+([^\n(]+)\(", "\n".join(lines[number-1:number+12]))
                    name = match[1].strip().strip(chr(96)) if match else "test"
                    tests[f"L{number}"] = name
                number += 1
        if tests:
            result[path] = tests
    return result


def behavior_issues(rows, required):
    reasons = set()
    for row in rows:
        if not isinstance(row, dict) or not isinstance(row.get("path"), str):
            continue
        path = row["path"]
        expected = required.get(path, {})
        decisions = row.get("behaviors", {})
        if not isinstance(decisions, dict) or set(decisions) != set(expected):
            yield f"{path} requires exact decisions for {len(expected)} added tests"
            continue
        if row.get("status") == "unresolved":
            continue
        rationale = row.get("reason")
        if isinstance(rationale, str):
            signature = " ".join(rationale.lower().split())
            if signature in reasons:
                yield f"{path} repeats another disposition rationale"
            reasons.add(signature)
        for key, name in expected.items():
            item = decisions[key]
            label = f"{path}:{key} {name}"
            if not isinstance(item, dict) or not isinstance(item.get("reason"), str):
                yield f"{label} needs a reason"
                continue
            reason = " ".join(item["reason"].lower().split())
            if not reason or reason in reasons:
                yield f"{label} needs a distinct behavior rationale"
            reasons.add(reason)
            if set(item) == {"reason", "exclusion"}:
                if item["exclusion"] not in ("engine", "platform", "test-harness", "sample"):
                    yield f"{label} has invalid exclusion"
            elif (set(item) != {"reason", "test"} or row.get("status") == "not-applicable"
                  or not isinstance(row.get("tests"), list) or item["test"] not in row["tests"]):
                yield f"{label} needs a cited test or explicit exclusion"
