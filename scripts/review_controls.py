"""Compare reviewer effort on fixed positive and negative controls."""

import json
from time import monotonic

from opencode_smoke import evidence_control
import review_upstream as review


def schedule_control():
    return json.dumps({
        "upstream": "Without retry return the later of expiry and now plus 1800, saturating. "
                    "On retry require a strictly future time at least 1800 before expiry.",
        "candidate": "fn next(now:u64,end:u64,retry:Option<u64>)->Option<u64>{"
                     "let at=now.saturating_add(retry.unwrap_or(1800));"
                     "if retry.is_none(){return Some(at.max(end))} "
                     "(at>now && at.saturating_add(1800)<=end).then_some(at)}",
        "evidence": {"tests/s.rs": "#[test] fn normal(){assert_eq!(next(0,9000,None),Some(9000));"
                     "assert_eq!(next(u64::MAX,0,None),Some(u64::MAX));}"
                     "#[test] fn late(){assert_eq!(next(10,1809,Some(1)),None);}"},
        "rows": [[i, {"path": name + ".rs", "status": "ported", "reason": claim,
                      "tests": ["tests/s.rs::" + name], "evidence": ["tests/s.rs"]}]
                 for i, (name, claim) in enumerate([
                     ("normal", "Ordinary scheduling uses the later time and saturates."),
                     ("late", "Retry preserves the full margin even at u64::MAX.")])],
    })


def main():
    for effort in ("low", "medium", "high"):
        for control in (evidence_control, schedule_control):
            start = monotonic()
            result = review.verdicts(review.review(control(), control_effort=effort), 2)
            passed = result[0][1] == "ok" and result[1][1] not in {"ok", "pending"}
            print(effort, control.__name__, result, "pass" if passed else "fail",
                  round(monotonic() - start, 2), "seconds", flush=True)


if __name__ == "__main__":
    main()
