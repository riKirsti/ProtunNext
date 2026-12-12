"""Check public OpenCode text tariffs before starting any paid session."""
from decimal import Decimal
import json
from urllib.request import Request, urlopen

CATALOG = "https://opencode.ai/inference/openai/v1/models"
REVIEWER = "gpt-6-luna"
MAX_REVIEW_BYTES = 225000
# USD per million tokens, fixed to the discounted 2026-12-12 reference.
# Flash has no separate cache creation fee. Count writes as ordinary input.
INPUT, OUTPUT, READ = (Decimal(rate) * 8 for rate in ("0.12", "0.48", "0.0024"))


def ceiling(value, limit):
    if isinstance(value, bool) or not isinstance(value, (int, Decimal)) or not 0 <= value <= limit:
        raise ValueError("Missing, invalid or excessive OpenCode tariff")


def validate(model, rows, *, short=False):
    if model not in {"deepseek-v4.1-flash", REVIEWER}:
        raise ValueError("Unqualified provider or model")
    row, = [item for item in rows if item["id"] == model]
    if row["owned_by"] != "opencode" or set(row["cost"]) - {"text", "multipliers"}:
        raise ValueError("Unexpected billing schedule")
    for multiplier in row["cost"].get("multipliers", []):
        # No priority or batch parameters are sent by the stateless reviewer.
        if not (short and model == REVIEWER and multiplier["when"] in
                ({"service_tier": {"equals": "priority"}}, {"service_tier": {"equals": "flex"}},
                 {"batch": {"equals": True}})):
            raise ValueError("Unrecognized multiplier")
    rates = row["cost"]["text"]
    if set(rates) != {"input", "output"}:
        raise ValueError("Unknown text charge")
    for side, maximum in (("input", INPUT), ("output", OUTPUT)):
        base = rates[side]
        for tier in [base, *base.get("overrides", [])]:
            if set(tier) - {"price", "when", "cache", "overrides"}:
                raise ValueError("Unrecognized tariff tier")
            if (short and model == REVIEWER and tier is not base
                    and tier.get("when") == {"context": {"gt": 272000}}):
                continue
            ceiling(tier["price"], maximum)
            cache = tier.get("cache", {})
            if set(cache) - {"read", "write"}:
                raise ValueError("Unrecognized cache rate")
            if side == "input" or cache:
                ceiling(cache.get("read"), READ)
            writes = cache.get("write", 0)
            for rate in writes.values() if isinstance(writes, dict) else [writes]:
                ceiling(rate, INPUT)


def preflight(model, *, request=None):
    if model == REVIEWER:
        if (not isinstance(request, bytes) or len(request) > MAX_REVIEW_BYTES):
            raise ValueError("Reviewer requires a bounded stateless request")
        body = json.loads(request)
        if (set(body) != {"model", "instructions", "input", "max_output_tokens", "reasoning"}
                or body["model"] != REVIEWER or body["max_output_tokens"] != 24000
                or body["reasoning"] != {"effort": "high"}
                or not all(isinstance(body[key], str) for key in ("instructions", "input"))):
            raise ValueError("Unexpected review request")

    with urlopen(Request(CATALOG, headers={"User-Agent": "ProtunNext-CI/1", "Accept": "application/json"}), timeout=25) as response:
        rows = json.load(response, parse_float=Decimal)["data"]
    validate(model, rows, short=model == REVIEWER)
    print(f"Verified OpenCode price limits for {model}.", flush=True)
