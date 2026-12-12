"""Run the trusted paired harness on a reviewed upstream candidate without write permissions."""
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile

import maintenance as m


def main():
    head = os.environ["REVIEWED_HEAD"]
    base = os.environ["GITHUB_SHA"]
    if not re.fullmatch("[0-9a-f]{40}", head):
        raise ValueError("Missing reviewed commit")
    m.hosted.git("fetch", "--no-tags", "origin", head)
    if m.hosted.git("merge-base", "HEAD", head).decode().strip() != base:
        raise ValueError("Stale review")
    result = {"base": base, "head": head, "decision": "no runtime changes"}
    if m.hosted.git("diff", "--name-only", base, head, "--", "src", "Cargo.toml", "Cargo.lock"):
        with tempfile.TemporaryDirectory(dir=os.environ["RUNNER_TEMP"]) as folder:
            temp = Path(folder)
            binaries, downloads = [], []
            for name, rev in (("baseline", base), ("candidate", head)):
                work = temp / name
                subprocess.run(["git", "clone", "--quiet", "--local", "--no-checkout", ".", work], check=True)
                m.hosted.git("checkout", "--quiet", "--detach", rev, cwd=work)
                subprocess.run(["cargo", "fetch", "--locked"], cwd=work, check=True, timeout=300)
                binary, _ = m.framing.build_executable(work, work / "target")
                binaries.append(binary)
                downloads.append(m.download.build(work, work / "target"))
            result["framing"] = m.measure_pair(*binaries)
            result["downloads"] = m.measure_tunnels(*downloads)
            result["decision"] = m.qualification_decision(
                result["framing"], result["downloads"], "linux-x64", None)
    m.data_dir("upstream-performance.json").write_text(json.dumps(result), encoding="utf-8")
    if result["decision"] == "regression":
        with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as output:
            print("regression=true", file=output)
    if result["decision"] not in {"passed", "no runtime changes"}:
        raise SystemExit("Paired measurement did not qualify this candidate")


if __name__ == "__main__":
    main()
