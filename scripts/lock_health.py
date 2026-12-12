"""Refresh yanked crates in a fresh Cargo registry without building dependency code."""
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


def prepare():
    subprocess.run(["cargo", "fetch", "--locked"], check=True, timeout=360)
    affected = scan()
    if not affected:
        print("No yanked crates.io versions found.")
        return
    command = ["cargo", "update"]
    for dependency in affected:
        command.extend(["-p", dependency])
    subprocess.run(command, check=True, timeout=300)
    subprocess.run(["cargo", "fetch", "--locked"], check=True, timeout=360)
    if scan():
        raise ValueError("Targeted update still includes withdrawn releases")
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
                          "commit-tree", tree, "-p", base, "-m", "Refresh withdrawn Cargo releases")
        gate.git("push", "origin", f"{commit}:{ref}")
    head = gate.fetch(branch)
    if gate.git("rev-parse", head + "^{tree}") != tree or gate.git("rev-parse", head + "^") != base:
        raise ValueError("Remote lockfile differs from the verified proposal")
    owner = os.environ["GITHUB_REPOSITORY"].split("/")[0]
    prs = list(gate.open_pulls(head=f"{owner}:{branch}", base="main"))
    if not prs:
        prs.append(gate.api("pulls", {"title": "Refresh withdrawn Cargo releases",
                                      "head": branch, "base": "main", "draft": True,
                                      "body": "Targeted registry refresh for offline consumers."}, "POST"))
    pr, = prs
    if not gate.owned(pr, BRANCH) or pr["head"]["sha"] != head:
        raise ValueError("Unexpected lockfile proposal identity")
    gate.merge(pr, base, BRANCH)


if __name__ == "__main__":
    import sys
    {"prepare": prepare, "publish": publish}[sys.argv[1]]()
