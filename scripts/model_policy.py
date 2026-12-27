"""Check public OpenCode text tariffs before starting any paid session."""
from decimal import Decimal
import json
import os
import threading
import time
from urllib.request import Request, urlopen

CATALOG = "https://opencode.ai/inference/openai/v1/models"
REVIEWER = "gpt-6-luna"
MAX_REVIEW_BYTES = 225000
WRITER = "claude-opus-5-5"
ALTERNATE = "gpt-6.2-sol"
FINAL = "gpt-6.3-astra"


def validate(model, rows):
    if model not in {"deepseek-v4.1-flash", WRITER, ALTERNATE, REVIEWER, FINAL}:
        raise ValueError("Unqualified provider or model")
    row, = [item for item in rows if item["id"] == model]
    if row["owned_by"] != "opencode":
        raise ValueError("Unexpected model owner")
    rates = row["cost"]["text"]
    for side in ("input", "output"):
        price = rates[side]["price"]
        if type(price) not in (int, Decimal) or not Decimal(price).is_finite() or price < 0:
            raise ValueError("Invalid catalog price")
    print(f"{model} standard USD/M input={rates['input']['price']} output={rates['output']['price']}", flush=True)


def preflight(model, *, request=None, control=False):
    if model in (REVIEWER, FINAL):
        if (not isinstance(request, bytes) or len(request) > MAX_REVIEW_BYTES):
            raise ValueError("Reviewer requires a bounded stateless request")
        body = json.loads(request)
        efforts = ("low", "medium", "high") if control and model == REVIEWER else ("high",)
        if (set(body) != {"model", "instructions", "input", "max_output_tokens", "reasoning"}
                or body["model"] != model or body["max_output_tokens"] != 24000
                or body["reasoning"] not in [{"effort": e} for e in efforts]
                or not all(isinstance(body[key], str) for key in ("instructions", "input"))):
            raise ValueError("Unexpected review request")

    rows = catalog()
    validate(model, rows)
    return next(item["cost"]["text"] for item in rows if item["id"] == model)


_catalog_lock = threading.Lock()
_snapshot = None


def catalog():
    """Share a short-lived price snapshot across concurrent review batches."""
    global _snapshot
    with _catalog_lock:
        if _snapshot is None or time.monotonic() - _snapshot[0] >= 300:
            request = Request(CATALOG, headers={"User-Agent": "ProtunNext-CI/1", "Accept": "application/json"})
            with urlopen(request, timeout=25) as response:
                rows = json.load(response, parse_float=Decimal)["data"]
            _snapshot = time.monotonic(), rows
        return _snapshot[1]


def writer_for(attempt, rows=None):
    """Keep the qualified rotation and skip unavailable writers before billing."""
    rows = catalog() if rows is None else rows
    writers = (ALTERNATE, WRITER) if attempt % 2 == 0 else (WRITER, ALTERNATE)
    for model in writers:
        try:
            validate(model, rows)
        except (KeyError, TypeError, ValueError):
            continue
        return model
    raise ValueError("No qualified writer with a valid tariff")

_usage_lock = threading.Lock()


def record_usage(model, counts, estimate, *, source):
    """Keep numeric evidence only. Estimates from different APIs are not invoices."""
    path = os.getenv("GITHUB_STEP_SUMMARY")
    if not path or model not in (REVIEWER, FINAL, WRITER, ALTERNATE, "deepseek-v4.1-flash"):
        return
    numeric = {key: value for key, value in counts.items() if key in {
        "input_tokens", "output_tokens", "input", "output", "cache_read", "cache_write",
        "reasoning", "turns", "compactions", "missing_usage", "tools"
    } and type(value) is int and value >= 0}
    money = "unavailable" if estimate is None else f"{estimate:.8f}"
    label = "session export" if source == "session" else "standard rates before cache discounts"
    with _usage_lock, open(path, "a", encoding="utf-8") as out:
        print(f"- {model} ({label}), estimated USD {money}, counters `{json.dumps(numeric)}`", file=out)
