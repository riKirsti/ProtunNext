"""Measure a historical review offline. No verdict is issued and no candidate code runs."""

import argparse
import json
import re

import model_policy
import review_upstream as review
import upstream_coverage as coverage


def revision(ref):
    return coverage.git("rev-parse", "--verify", "--end-of-options", ref + "^{commit}").decode().strip()


def replay(base, head):
    record = coverage.read_record(head)
    if not record:
        return {"record": False}
    previous, upstream = record["from"], record["to"]
    if not all(re.fullmatch("[0-9a-f]{40}", ref) for ref in (previous, upstream)):
        raise ValueError("Invalid upstream comparison")
    expected = coverage.changes(previous, upstream)
    issues = coverage.problems(previous, upstream, expected, base, head)
    sizes = []
    seen = []

    def measure(payload):
        batch = json.loads(payload)
        size = len(review.request_bytes(payload, model_policy.FINAL))
        if size > model_policy.MAX_REVIEW_BYTES:
            raise ValueError("Oversize review")
        sizes.append(size)
        for _, row in batch["rows"]:
            seen.append(row["path"])
            refs = set(row.get("evidence", []))
            refs.update(t.split("::")[0] for t in row.get("tests", []))
            required = (refs & review.tree_paths(head)) - coverage.METADATA
            if not required <= batch["evidence"].keys():
                raise ValueError("Missing review evidence")
        return json.dumps([[i, "pending"] for i, _ in batch["rows"]])

    rows = record["files"]
    results = review.audit({"base": previous, "commit": upstream}, base, head, rows, measure)
    attempted = [rows[i]["path"] for i, verdict in results
                 if verdict != "split-evidence" and rows[i]["status"] != "unresolved"]
    if sorted(seen) != sorted(attempted) or [i for i, _ in results] != list(range(len(rows))):
        raise ValueError("Review inventory mismatch")
    return dict(structural_issues=len(issues), requests=len(sizes), request_bytes=sum(sizes),
                reviewed_rows=len(seen), oversized_rows=sum(v == "split-evidence" for _, v in results))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("base", help="Local main revision used to prepare the candidate")
    parser.add_argument("head", help="Local candidate revision with upstream objects already fetched")
    args = parser.parse_args()
    print(json.dumps(replay(revision(args.base), revision(args.head))))
