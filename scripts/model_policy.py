"""Check public OpenCode text tariffs before starting any paid session."""
from decimal import Decimal
import json
from urllib.request import Request, urlopen

CATALOG = "https://opencode.ai/inference/openai/v1/models"
REVIEWER = "qwen3.8-flash"
# USD per million tokens, fixed to the discounted 2026-12-12 reference.
# Flash has no separate cache creation fee. Count writes as ordinary input.
INPUT, OUTPUT, READ = (Decimal(rate) * 8 for rate in ("0.12", "0.48", "0.0024"))


def ceiling(value, limit):
    if isinstance(value, bool) or not isinstance(value, (int, Decimal)) or not 0 <= value <= limit:
        raise ValueError("Missing, invalid or excessive OpenCode tariff")


def validate(model, rows):
    if model not in {"deepseek-v4.1-flash", REVIEWER, "muse-ember-1.1-free", "gpt-6-luna",
                     "claude-haiku-5-5", "flint-v1.1-free", "iceman-free", "subq-savant-1.4-free"}:
        raise ValueError("Unqualified provider or model")
    row, = [item for item in rows if item["id"] == model]
    if row["owned_by"] != "opencode" or set(row["cost"]) - {"text", "multipliers"}:
        raise ValueError("Unexpected billing schedule")
    rates = row["cost"]["text"]
    if set(rates) != {"input", "output"}:
        raise ValueError("Unknown text charge")
    for side, maximum in (("input", INPUT), ("output", OUTPUT)):
        base = rates[side]
        for tier in [base, *base.get("overrides", [])]:
            if (tier is not base and model in {"gpt-6-luna", "claude-haiku-5-5"}
                    and tier.get("when") in ({"context": {"gt": 100000}}, {"context": {"gt": 272000}})):
                continue
            if set(tier) - {"price", "when", "cache", "overrides"}:
                raise ValueError("Unrecognized tariff tier")
            ceiling(tier["price"], maximum)
            cache = tier.get("cache", {})
            if set(cache) - {"read", "write"}:
                raise ValueError("Unrecognized cache rate")
            if side == "input" or cache:
                ceiling(cache.get("read"), READ)
            writes = cache.get("write", 0)
            for rate in writes.values() if isinstance(writes, dict) else [writes]:
                ceiling(rate, INPUT)


def preflight(model):
    with urlopen(Request(CATALOG, headers={"User-Agent": "ProtunNext-CI/1", "Accept": "application/json"}), timeout=25) as response:
        rows = json.load(response, parse_float=Decimal)["data"]
    validate(model, rows)
    print(f"Verified OpenCode price limits for {model}.", flush=True)
