"""Check the scheduled monitor and its published consumers without invoking inference."""

import datetime as dt
import json
import os
import re
import subprocess

from compatibility import adopted_release
import model_policy


def inspect(now, workflow, runs, pulls, release, tag, adapter):
    def age(timestamp):
        return now - dt.datetime.fromisoformat(timestamp)

    if workflow["state"] != "active":
        yield "Upstream monitor is disabled"
    scheduled = [run for run in runs if run["event"] == "schedule"]
    if not scheduled or age(scheduled[0]["created_at"]) > dt.timedelta(days=9):
        yield "No scheduled upstream check in nine days"
    if scheduled and scheduled[0]["status"] == "completed" and scheduled[0]["conclusion"] != "success":
        yield "Latest scheduled upstream monitor run did not succeed"
    for pr in pulls:
        if (pr["head"]["ref"].startswith("upstream/") and pr["user"]["login"] == "github-actions[bot]"
                and age(pr.get("created_at", pr["updated_at"])) > dt.timedelta(days=14)):
            yield f"Upstream draft #{int(pr['number'])} has not completed within two weeks"
    if not release or release["draft"] or release["prerelease"] or release["tag_name"] != tag:
        yield "Adopted revision has no matching stable source release"
    elif age(release["published_at"]) > dt.timedelta(days=9):
        match = re.search(r"^PKG_VERSION:=(\d+\.\d+\.\d+)$", adapter, re.M)
        if not match or "v" + match[1] != tag:
            yield "OpenWrt package version differs after a full update interval"


def consumer_ready(adapter, tag, source, tree):
    fields = dict(re.findall(r"^PKG_(VERSION|RELEASE|SOURCE_COMMIT):=(.+)$", adapter, re.M))
    version, revision = fields.get("VERSION"), fields.get("RELEASE", "")
    return (version == tag.removeprefix("v") and fields.get("SOURCE_COMMIT") == source
            and bool(re.fullmatch("[1-9][0-9]*", revision))
            and any(item["name"] == f"protun-openwrt-{version}-r{revision}.apk"
                    and item["type"] == "file" and item["size"] > 0 for item in tree))


def main():
    repo = os.environ["GITHUB_REPOSITORY"]

    def read(path):
        return json.loads(subprocess.check_output(["gh", "api", f"repos/{repo}/{path}"]))

    workflow = "actions/workflows/upstream.yml"
    runs = read(workflow + "/runs?branch=main&per_page=100")["workflow_runs"]
    pulls = json.loads(subprocess.check_output([
        "gh", "api", "--paginate", "--slurp", f"repos/{repo}/pulls?state=open&base=main&per_page=100"]))
    tag = adopted_release()["tag"]
    releases = read("releases?per_page=100")
    release = next((r for r in releases if r["tag_name"] == tag), None)
    consumer = "repos/riKirsti/openwrt-tools"
    head = json.loads(subprocess.check_output(["gh", "api", f"{consumer}/commits/main"]))["sha"]
    adapter = subprocess.check_output([
        "gh", "api", f"{consumer}/contents/package/protun-openwrt/Makefile?ref={head}",
        "-H", "Accept: application/vnd.github.raw+json"], text=True)
    errors = list(inspect(dt.datetime.now(dt.timezone.utc), read(workflow), runs,
                          (pr for page in pulls for pr in page), release, tag, adapter))
    if release and not errors:
        source = read("git/ref/tags/" + tag)["object"]["sha"]
        tree = json.loads(subprocess.check_output(["gh", "api", f"{consumer}/contents/build?ref={head}"]))
        complete = consumer_ready(adapter, tag, source, tree)
        print("COMPLETE" if complete else "DOWNSTREAM_PENDING")
        if not complete and dt.datetime.now(dt.timezone.utc) - dt.datetime.fromisoformat(
                release["published_at"]) > dt.timedelta(days=9):
            errors.append("Published package identity or APK missing after the update interval")
    catalog = model_policy.catalog()
    try:
        model_policy.writer_for(0, catalog)
    except ValueError:
        errors.append("No qualified writer available")
    for model in (model_policy.REVIEWER, model_policy.FINAL):
        try:
            model_policy.validate(model, catalog)
        except (KeyError, TypeError, ValueError):
            errors.append(f"Required model or tariff unavailable for {model}")
    for error in errors:
        print(f"::error::{error}")
    if errors:
        raise SystemExit(1)
    print("Monitor, source release, package and catalog checks passed.")


if __name__ == "__main__":
    main()
