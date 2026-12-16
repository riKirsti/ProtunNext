"""Check public OpenCode text tariffs before starting any paid session."""
from decimal import Decimal
import json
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
        if (set(body) != {"model", "instructions", "input", "max_output_tokens", "reasoning"}
                or body["model"] != model or body["max_output_tokens"] != 24000
                or body["reasoning"] not in ([{"effort": e} for e in ("low", "medium", "high")]
                                             if control and model == REVIEWER else [{"effort": "high"}])
                or not all(isinstance(body[key], str) for key in ("instructions", "input"))):
            raise ValueError("Unexpected review request")

    with urlopen(Request(CATALOG, headers={"User-Agent": "ProtunNext-CI/1", "Accept": "application/json"}), timeout=25) as response:
        rows = json.load(response, parse_float=Decimal)["data"]
    validate(model, rows)
