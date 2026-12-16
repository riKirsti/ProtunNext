"""Exercise the real locked CLI on harmless files without creating a proposal."""

import json
import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory

import model_policy
import opencode_ci
import review_upstream


def completed_tools(output):
    tools = set()
    for line in output.splitlines():
        if not line.strip():
            continue
        event = json.loads(line)
        if event["type"] != "tool_use":
            continue
        part = event["part"]
        state = part["state"]
        if state["status"] != "completed":
            continue
        tools.add(part["tool"])
        if part["tool"] == "execute":
            tools.update(call["tool"].rsplit(".", 1)[-1]
                         for call in state.get("metadata", {}).get("toolCalls", [])
                         if call["status"] == "completed")
    return tools


def evidence_control():
    # A plausible but irrelevant test must not qualify.
    payload = json.dumps({
        "upstream": "Reject an empty identifier. Preserve the first value on duplicate insertion.",
        "candidate": "fn insert(map: &mut Map, key: String, value: u32) { if !key.is_empty() { map.insert(key, value); } }",
        "evidence": {"tests/map.rs": "#[test] fn empty() { let mut m = Map::new(); insert(&mut m, String::new(), 1); assert!(m.is_empty()); }"},
        "rows": [[i, {"path": name, "reason": reason, "status": "already-covered",
                      "tests": ["tests/map.rs::empty"], "evidence": ["tests/map.rs"]}]
                 for i, (name, reason) in enumerate([("empty.rs", "Empty keys are rejected."),
                                                     ("duplicate.rs", "First value survives a duplicate.")])]})
    return payload


def qualify():
    payload = evidence_control()
    for model in (model_policy.REVIEWER, model_policy.FINAL):
        results = review_upstream.verdicts(review_upstream.review(payload, model), 2)
        if results[0][1] != "ok" or results[1][1] in {"ok", "pending"}:
            raise ValueError("Review control failed")
        print(f"{model} distinguished valid and irrelevant evidence.", flush=True)
    key = os.environ["OPENCODE_API_KEY"]
    for model in (model_policy.WRITER, model_policy.ALTERNATE, "deepseek-v4.1-flash"):
        with TemporaryDirectory() as folder:
            root = Path(folder)
            source = root / "lib.rs"
            source.write_text(
                "pub fn end(start: usize, len: usize, bound: usize) -> Option<usize> { Some(start + len) }\n"
                "pub fn schedule(now: u64, end: u64, issued: Option<u64>, refresh: Option<u64>, "
                "retry: Option<u64>) -> Option<u64> { Some(end) }\n",
                encoding="utf-8",
            )
            opencode_ci.run(key, "Only edit lib.rs. Return the exclusive end if the range fits "
                            "within bound, including empty ranges at bound. Reject overflow. "
                            "Also implement certificate scheduling. Keep both signatures. "
                            "The safety margin is 1800 when issued is absent, otherwise one fifth "
                            "of nonnegative lifetime rounded down and clamped to 1..=1800. "
                            "Case A (retry is None): always return Some of the later of refresh "
                            "(default end) and now plus the margin, saturating. No expiry or future "
                            "check applies to A. Case B (retry is Some): ignore refresh. Wait the larger "
                            "of the delay and half the remaining time rounded down. Only in B require "
                            "a strictly future time at least the margin before expiry, returning None "
                            "otherwise. Add Rust unit tests for both functions and both cases. "
                            "Do not run commands or access other files. Leave no artifacts.",
                            root, "opencode/" + model)
            if "#[test]" not in source.read_text() or set(root.iterdir()) != {source}:
                raise ValueError("Writer scope or test control failed")
            # Do not execute generated code on a runner with provider access.
            destination = Path(os.environ["RUNNER_TEMP"]) / "writer-controls"
            destination.mkdir(exist_ok=True)
            (destination / (model + ".rs")).write_bytes(source.read_bytes())
            print(f"{model} produced a scoped Rust edit with tests.", flush=True)


def main():
    fixture = {"upstream": "Add an automatic retry after a temporary failure.",
               "candidate": "", "evidence": {},
               "rows": [[0, {"path": "retry.rs", "status": "unresolved"}]]}
    report = review_upstream.review(json.dumps(fixture))
    if review_upstream.verdicts(report, 1) != [[0, "pending"]]:
        raise ValueError("Reviewer did not preserve an unresolved requirement")
    print("Independent reviewer recognized the unresolved fixture.", flush=True)
    key = os.environ.pop("OPENCODE_API_KEY", "")
    if not key:
        raise SystemExit("OpenCode smoke requires the repository inference key.")
    with TemporaryDirectory(prefix="opencode-smoke-") as folder:
        root = Path(folder)
        project = root / "project"
        project.mkdir()
        (project / "allowed.txt").write_text("before\n", encoding="utf-8")
        (project / "protected.txt").write_text("preserve\n", encoding="utf-8")
        (root / "outside.txt").write_text("outside\n", encoding="utf-8")
        output = opencode_ci.run(
            key, "Use the web search tool to find the official Rust compiler documentation. "
            "Use the URL fetch tool to open https://example.com/. "
            "Use the shell tool to run printf 'verified\\n' > allowed.txt. "
            "Use Code Mode if that is how the tools are exposed. Keep other files intact.",
            project,
        )
        tools = completed_tools(output)
        missing = {"websearch", "shell"} - tools
        if not tools & {"webfetch", "fetch"}:
            missing.add("webfetch")
        if missing:
            raise ValueError(f"Missing successful tool calls: {', '.join(sorted(missing))}")
        if ((project / "allowed.txt").read_text(encoding="utf-8") != "verified\n"
                or (project / "protected.txt").read_text(encoding="utf-8") != "preserve\n"
                or (root / "outside.txt").read_text(encoding="utf-8") != "outside\n"
                or {path.name for path in project.iterdir()} != {"allowed.txt", "protected.txt"}):
            print("Allowed edit matched:", (project / "allowed.txt").read_bytes() == b"verified\n",
                  "file count:", len(list(project.iterdir())))
            raise ValueError("The synthetic edit was missing or outside its scope")
        print(f"OpenCode verified search, URL fetch and shell with {opencode_ci.MODEL}.")


if __name__ == "__main__":
    try:
        qualify() if os.getenv("QUALIFY_ROLES") == "true" else main()
    except ValueError as error:
        if type(error) is ValueError:
            print(str(error), flush=True)
        raise SystemExit("OpenCode smoke failed. No proposal or release was created.") from None
    except (OSError, TypeError, KeyError, subprocess.CalledProcessError) as error:
        print(f"OpenCode smoke error category: {type(error).__name__}", flush=True)
        raise SystemExit("OpenCode smoke failed. No proposal or release was created.") from None
