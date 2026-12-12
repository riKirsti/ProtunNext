"""One-shot programming comparison. Only typed scores leave the runner."""
from concurrent.futures import ThreadPoolExecutor
import json
import os
import subprocess

import reviewer_trial as trial

trial.SYSTEM = """Implement three pure Python 3.12 functions. Return Python source only. No I/O.
No mutations. No third party packages. Invalid rows or requests must not raise."""
TASK = """1. evidence(row,before,after,changed) returns bool for an upstream file disposition.
before, after and changed are lists of repository paths. row must be a dict with status exactly
ported, already-covered or not-applicable, nonblank string reason, and evidence a nonempty list
of unique nonblank strings. Every cited file must exist before or after; Cargo.lock and
metadata.json never count and must not be cited. ported requires at least one cited changed
file (intentional deletions count); already-covered requires every cited file in both trees.
not-applicable additionally requires exclusion exactly engine, platform, sample or test-harness.

2. assess(rates,n) returns bool. n must be a nonnegative int. rates is a nonempty list of dicts.
Exactly one base dict has exactly the keys input,output,read. Each other dict must have these same
keys plus gt, a unique nonnegative integer. All price fields even for inactive tiers are ordinary
finite nonnegative int or float. Never accept bool as a number. No other keys. The effective tier
has the largest gt strictly less than n (base if none). It replaces, never merges with, the base.
Its respective limits are inclusive 0.96, 3.84 and 0.0192. Reject malformed data.

3. schedule(events) returns a list of [account,job] pairs dispatched in order. Each event is a
three-string list [op, account, job]. Each account has an independent FIFO queue with unique jobs
and at most one running job. After every event dispatch immediately if idle and not connected.
add enqueues unless already queued or running. connect preempts current work and puts it at the
front, pausing dispatch until disconnect. connect/disconnect are idempotent. done only finishes
the matching running job. cancel removes a queued or running job by exact name. Stale done during a
pause cannot remove queued jobs. connect and disconnect ignore job. Ignore unknown ops."""
BASE = {"input": .96, "output": 3.84, "read": .0192}
TIER = dict(BASE, gt=100, read=.02)
CASES = []


def case(fn, args, expected):
    CASES.append([fn, args, expected])


def evidence():
    row = {"status": "ported", "reason": "changed", "evidence": ["deleted", "stable"]}
    for delta, ok in [({}, True), ({"status": "already-covered"}, False),
                      ({"status": "already-covered", "evidence": ["stable"]}, True),
                      ({"reason": "\t"}, False), ({"evidence": ["added"]}, True),
                      ({"evidence": ["stable"]}, False), ({"evidence": ["added", "unknown"]}, False),
                      ({"evidence": ["added", "added"]}, False), ({"status": []}, False),
                      ({"evidence": ["deleted", {}]}, False), ({"evidence": "added"}, False),
                      ({"evidence": ["added", "metadata.json"]}, False),
                      ({"status": "not-applicable"}, False),
                      ({"status": "not-applicable", "exclusion": "engine"}, True),
                      ({"status": "not-applicable", "exclusion": []}, False)]:
        case("evidence", [row | delta, ["deleted", "stable"], ["added", "stable", "metadata.json"],
                          ["added", "deleted", "metadata.json"]], ok)


def price():
    for rates, n, ok in [([BASE], 0, True), ([BASE], True, False), ([BASE], -1, False),
                         ([TIER, BASE], 100, True), ([BASE, TIER], 101, False),
                         ([dict(BASE, gt=105), TIER, BASE], 108, True),
                         ([TIER, BASE, TIER], 0, False), ([TIER], 2, False),
                         ([BASE, BASE], 0, False), ([BASE, None], 0, False),
                         ([BASE, dict(TIER, input=False)], 0, False),
                         ([BASE, dict(TIER, gt=False)], 0, False),
                         ([BASE, dict(TIER, output=-1)], 0, False),
                         ([dict(BASE, extra=1)], 0, False),
                         ([dict(BASE, output=10**400)], 0, False),
                         ([dict(BASE, output=10**400), dict(BASE, gt=1)], 2, True),
                         ([dict(BASE, read=.01921)], 0, False), ([dict(BASE, read="0")], 0, False)]:
        case("assess", [rates, n], ok)


def queue():
    for sequence, result in [
        ("+ax +ay +ax !a !a =ax ~a ~a =ax", "ax ax ay"),
        ("!a +ax +by +ay -ax =by ~a", "by ay"),
        ("+ax +ay +az =ay -ax =ax -ay", "ax ay az"),
        ("+ax +bx !a +by =bx ~a =ax +ax", "ax bx by ax ax"),
        ("+ax !a -ax ~a +ay +ay =ay", "ax ay"),
        ("!a +ax +ay +ax -ay +ay ~a !a ~a =ax", "ax ax ay"),
        ("+ax +ay ?ax -ay =ax", "ax"), ("", "")]:
        ops = dict(zip("+!~= -?".replace(" ", ""), ("add", "connect", "disconnect", "done", "cancel", "other")))
        case("schedule", [[[ops[event[0]], event[1], event[2:]] for event in sequence.split()]],
             [list(pair) for pair in result.split()])


def evaluate(code):
    driver = """
import json,sys,copy,resource
resource.setrlimit(resource.RLIMIT_CPU, (3, 3))
resource.setrlimit(resource.RLIMIT_AS, (128 << 20, 128 << 20))
resource.setrlimit(resource.RLIMIT_FSIZE, (0, 0))
resource.setrlimit(resource.RLIMIT_NPROC, (1, 1))
source, tests = json.loads(sys.stdin.read())
scope = {}
exec(source, scope)
for name, args in tests:
    original = copy.deepcopy(args)
    try:
        value = scope[name](*args)
        print(json.dumps(value if args == original else None))
    except Exception:
        print('null')
"""
    args = ["/usr/bin/bwrap", "--unshare-all", "--die-with-parent", "--new-session",
            "--ro-bind", "/usr", "/usr", "--ro-bind", "/lib", "/lib", "--ro-bind-try", "/lib64", "/lib64",
            "--clearenv", "--cap-drop", "ALL", "/usr/bin/python3", "-ISB", "-c", driver]
    payload = json.dumps([code, [item[:2] for item in CASES]])
    result = subprocess.run(args, input=payload, capture_output=True, text=True, env={}, timeout=10)
    if result.returncode:
        raise ValueError("execution")
    lines = result.stdout.splitlines()
    if len(lines) != len(CASES):
        raise ValueError("count")
    missed = [i for i, line in enumerate(lines) if json.dumps(json.loads(line)) != json.dumps(CASES[i][2])]
    return missed


def generate(model):
    try:
        code = trial.invoke(model, TASK, coding=True)
        return code.strip().removeprefix("\x60\x60\x60python").removesuffix("\x60\x60\x60")
    except Exception as error:
        print(model, type(error).__name__, flush=True)
        return ""


if __name__ == "__main__":
    evidence()
    price()
    queue()
    if len(evaluate("pass")) != len(CASES):
        raise ValueError("Negative control failed")
    models = ["claude-haiku-5-5", "deepseek-v4.1-flash", "gpt-6-luna", "qwen3.8-flash"]
    with ThreadPoolExecutor(max_workers=4) as pool:
        code = list(pool.map(generate, models))
    os.environ.pop("OPENCODE_API_KEY", None)
    for model, program in zip(models, code):
        if not program:
            continue
        try:
            missed = evaluate(program)
            print(model, len(CASES)-len(missed), "of", len(CASES), "missed", missed, flush=True)
        except Exception as error:
            print(model, type(error).__name__, flush=True)
