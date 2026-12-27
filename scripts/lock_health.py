"""Summarize advisories and resolve targeted Cargo updates without building dependencies."""
import importlib.util
import json
import os
from pathlib import Path
import re
import subprocess
import tomllib

CRATES = "registry+https://github.com/rust-lang/crates.io-index"
BRANCH = r"maintenance/yanked-[0-9a-f]{40}"


def yanked(lock, index):
    pending = {(p["name"], p["version"]) for p in lock["package"] if p.get("source") == CRATES}
    affected = []
    for path in index.glob("index.crates.io-*/.cache/**/*"):
        if not path.is_file():
            continue
        for part in path.read_bytes().split(b"\0"):
            if not part.startswith(b"{"):
                continue
            record = json.loads(part)
            key = (record["name"], record["vers"])
            if key in pending:
                pending.remove(key)
                if record["yanked"]:
                    affected.append("@".join(key))
    if pending:
        raise ValueError("Registry cache is incomplete or its format changed")
    return sorted(affected)


def scan():
    home = Path(os.environ["CARGO_HOME"])
    lock = tomllib.loads(Path("Cargo.lock").read_text(encoding="utf-8"))
    return yanked(lock, home / "registry/index")


def findings(reports):
    by_id = {}
    for owner, report in reports.items():
        vulnerabilities = report["vulnerabilities"]
        rows = vulnerabilities["list"]
        if len(rows) != vulnerabilities["count"]:
            raise ValueError("Incomplete Cargo audit report")
        for row in rows:
            package = row["package"]
            key = row["advisory"]["id"]
            if not re.fullmatch(r"RUSTSEC-[0-9]{4}-[0-9]+", key):
                raise ValueError("Unexpected advisory identifier")
            affected = f"{owner} {package['name']}@{package['version']}"
            by_id.setdefault(key, set()).add(affected)
    return by_id


def audit():
    reports = {}
    temp = Path(os.environ["RUNNER_TEMP"])
    failed = False
    for name, lock in (("core", Path("Cargo.lock")), ("protun-openwrt", temp / "protun-openwrt.lock"),
                       ("tailscale-rs", temp / "tailscale-rs.lock")):
        command = ["cargo", "audit", "--json", "-f", str(lock)]
        if reports:
            command.append("--no-fetch")
        result = subprocess.run(command, stdout=subprocess.PIPE, timeout=180)
        if result.returncode not in (0, 1):
            raise RuntimeError(f"Audit unavailable for {name}")
        failed |= result.returncode != 0
        reports[name] = json.loads(result.stdout)
    issues = findings(reports)
    (temp / "advisories.json").write_text(json.dumps(reports))
    with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as out:
        print(f"### {len(issues)} distinct RustSec advisories", file=out)
        for key, affected in sorted(issues.items()):
            print(f"- [{key}](https://rustsec.org/advisories/{key}.html) " +
                  ", ".join(sorted(affected)), file=out)
    if issues or failed:
        raise SystemExit(1)


def audit_core(offline=False):
    command = ["cargo", "audit", "--json"]
    if offline:
        command.append("--no-fetch")
    result = subprocess.run(command, capture_output=True, timeout=180)
    report = json.loads(result.stdout)
    findings({"core": report})
    entries = set()
    for row in report["vulnerabilities"]["list"]:
        package = row["package"]
        if package["source"] == CRATES:
            entries.add((row["advisory"]["id"], package["name"], package["version"]))
    if result.returncode != int(bool(report["vulnerabilities"]["count"])):
        raise ValueError("Cargo audit did not finish normally")
    return entries


def improvement(before, after):
    def risks(entries):
        return {(key, name) for key, name, _ in entries}

    if not risks(after) <= risks(before):
        raise ValueError("Dependency refresh introduced a new advisory")
    if len(after) > len(before):
        raise ValueError("Dependency refresh increased the number of affected versions")
    return len(after) < len(before)


def prepare():
    subprocess.run(["cargo", "fetch", "--locked"], check=True, timeout=360)
    withdrawn = scan()
    before = audit_core()
    affected = sorted(set(withdrawn) | {f"{name}@{version}" for _, name, version in before})
    if not affected:
        print("No affected crates.io versions found.")
        return
    command = ["cargo", "update"]
    for dependency in affected:
        command.extend(["-p", dependency])
    subprocess.run(command, check=True, timeout=300)
    subprocess.run(["cargo", "fetch", "--locked"], check=True, timeout=360)
    if scan():
        raise ValueError("Targeted update still includes withdrawn releases")
    after = audit_core(offline=True)
    if not improvement(before, after) and not withdrawn:
        print("No compatible advisory reduction. Retaining the current lock.")
        return
    if subprocess.check_output(["git", "diff", "--name-only"]).splitlines() != [b"Cargo.lock"]:
        raise ValueError("Unexpected changes to the dependency proposal")
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as output:
        print("changed=true", file=output)


def publish():
    spec = importlib.util.spec_from_file_location("finish", Path(__file__).with_name("finish-automation.py"))
    gate = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(gate)
    base = gate.git("rev-parse", "HEAD")
    if base != gate.main_sha() or base != os.environ["GITHUB_SHA"]:
        raise ValueError("Stale dependency baseline")
    branch = "maintenance/yanked-" + base
    if not re.fullmatch(BRANCH, branch):
        raise ValueError("Invalid maintenance branch")
    gate.git("add", "Cargo.lock")
    tree = gate.git("write-tree")
    if gate.git("diff", "--cached", "--name-only") != "Cargo.lock":
        raise ValueError("Expected a lockfile-only update")
    ref = "refs/heads/" + branch
    if not gate.git("ls-remote", "--heads", "origin", ref):
        commit = gate.git("-c", "user.name=github-actions[bot]", "-c",
                          "user.email=41898282+github-actions[bot]@users.noreply.github.com",
                          "commit-tree", tree, "-p", base, "-m", "Refresh affected Cargo dependencies")
        gate.git("push", "origin", f"{commit}:{ref}")
    head = gate.fetch(branch)
    if gate.git("rev-parse", head + "^{tree}") != tree or gate.git("rev-parse", head + "^") != base:
        raise ValueError("Remote lockfile differs from the verified proposal")
    owner = os.environ["GITHUB_REPOSITORY"].split("/")[0]
    prs = list(gate.open_pulls(head=f"{owner}:{branch}", base="main"))
    if not prs:
        prs.append(gate.api("pulls", {"title": "Refresh affected Cargo dependencies",
                                      "head": branch, "base": "main", "draft": True,
                                      "body": "Targeted registry refresh for offline consumers."}, "POST"))
    pr, = prs
    if not gate.owned(pr, BRANCH) or pr["head"]["sha"] != head:
        raise ValueError("Unexpected lockfile proposal identity")
    gate.merge(pr, base, BRANCH)


if __name__ == "__main__":
    import sys
    {"prepare": prepare, "publish": publish, "audit": audit}[sys.argv[1]]()
