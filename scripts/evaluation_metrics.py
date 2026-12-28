"""Offline GitHub Actions timing and model-cost accounting. Never infer billing from elapsed time."""

from collections import Counter
from datetime import datetime
from decimal import Decimal
import json
from pathlib import Path


def elapsed(start, end):
    seconds = (datetime.fromisoformat(end) - datetime.fromisoformat(start)).total_seconds()
    if seconds < 0:
        raise ValueError("Inverted time interval")
    return int(seconds)


def timing(run):
    if run["status"] != "completed" or not run["jobs"]:
        raise ValueError("Incomplete run")
    seen = {}
    totals = Counter()
    for job in sorted(run["jobs"], key=lambda row: row["attempt"]):
        if job["head_sha"] != run["head_sha"]:
            raise ValueError("Mixed job revisions")
        if job["conclusion"] == "skipped":
            continue
        # GitHub copies successful jobs into later attempts with fresh IDs and
        # creation times, but the same original execution interval.
        interval = (job["name"], job["started_at"], job["completed_at"], job["conclusion"])
        if interval in seen and seen[interval] < job["attempt"]:
            totals["inherited_jobs"] += 1
            continue
        seen[interval] = job["attempt"]
        if not job["assigned"] and job["steps"] == 0:
            totals["unassigned_jobs"] += 1
            totals["unassigned_seconds"] += elapsed(job["created_at"], job["completed_at"])
            continue
        totals["queue_seconds"] += elapsed(job["created_at"], job["started_at"])
        totals["execution_seconds"] += elapsed(job["started_at"], job["completed_at"])
        totals["executed_jobs"] += 1
    return {"attempts": run["run_attempt"], "conclusion": run["conclusion"],
            "elapsed_seconds": elapsed(run["created_at"], run["updated_at"]), **totals}


def estimates(rows):
    amounts = Counter()
    unknown = 0
    seen = set()
    for row in rows:
        if row["job"] in seen or row["stage"] not in {"review", "propose"}:
            raise ValueError("Invalid usage job")
        seen.add(row["job"])
        if not row["estimates"]:
            unknown += 1
        for kind, value in row["estimates"]:
            if kind not in {"Session export USD estimate", "Review standard USD before cache discounts"}:
                raise ValueError("Unknown pricing source")
            amount = Decimal(value)
            if not amount.is_finite() or amount < 0:
                raise ValueError("Invalid estimate")
            amounts[kind] += amount
    return {"observed_usd_by_source": {k: str(v) for k, v in amounts.items()},
            "jobs_without_estimate": unknown, "billed_usd": None}


def summarize(directory):
    reports = {}
    for path in sorted(Path(directory).glob("*/run.json")):
        run = json.loads(path.read_bytes())
        key = str(run["id"])
        if key in reports or key != path.parent.name:
            raise ValueError("Ambiguous run identity")
        reports[key] = timing(run)
        usage = path.with_name("usage.json")
        if usage.exists():
            rows = json.loads(usage.read_bytes())
            if not rows or not {row["job"] for row in rows} <= {job["id"] for job in run["jobs"]}:
                raise ValueError("Missing or unrelated usage")
            reports[key]["cost"] = estimates(rows)
    return reports


if __name__ == "__main__":
    import argparse

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    results = summarize(parser.parse_args().directory)
    if not results:
        parser.error("no completed run records")
    print(json.dumps(results, indent=2))
