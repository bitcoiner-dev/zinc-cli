#!/usr/bin/env python3
"""Read-only, independent output check against a local sat-indexed ord server."""
import argparse
import json
import re
import sys
from urllib.parse import quote
from urllib.request import HTTPRedirectHandler, ProxyHandler, Request, build_opener


def require(condition, message):
    if not condition:
        raise ValueError(message)


def rare_offsets(ranges, value):
    """Find the first sat of every subsidy block, in output order."""
    offset = 0
    result = []
    for low, high in ranges:
        require(0 <= low < high, "invalid sat range")
        subsidy, epoch = 5_000_000_000, 0
        while subsidy and epoch < high:
            end = epoch + 210_000 * subsidy
            start = epoch + max(0, (low - epoch + subsidy - 1) // subsidy) * subsidy
            for sat in range(start, min(end, high), subsidy):
                result.append((sat, offset + sat - low))
            epoch, subsidy = end, subsidy // 2
        require(high <= epoch, "sat range outside subsidy schedule")
        offset += high - low
    require(offset == value, "incomplete sat ranges")
    return sorted(result)


def check(receipt, get):
    require(receipt["network"] == "regtest" and receipt["state"] == "confirmed",
            "expected confirmed regtest receipt")
    txid = receipt["txid"]
    require(re.fullmatch("[0-9a-f]{64}", txid), "invalid txid")
    count = 0
    for expected in receipt["outputs"]:
        if expected["op_return"]:
            continue
        point = f'{txid}:{int(expected["vout"])}'
        row = get("/output/" + point)
        require(row["indexed"] and not row["spent"] and row["outpoint"] == point,
                "expected unspent indexed output")
        require((row["address"], row["value"]) == (expected["address"], expected["value_sats"]),
                "recipient or output value mismatch")
        sats = rare_offsets(row["sat_ranges"], row["value"])
        require(sats == sorted((s["number"], s["offset"]) for s in expected["rare_sats"]),
                "rare sat allocation mismatch")
        ids = row["inscriptions"]
        require(sorted(ids) == sorted(i["id"] for i in expected["inscriptions"]),
                "inscription allocation mismatch")
        for item in expected["inscriptions"]:
            detail = get("/inscription/" + quote(item["id"], safe=""))
            require(detail["satpoint"] == f'{point}:{item["offset"]}', "inscription offset mismatch")
        actual = []
        for name, pile in row["runes"].items():
            rune_id = get("/rune/" + quote(name, safe=""))["id"]
            actual.append((rune_id, str(pile["amount"])))
        require(sorted(actual) == sorted((r["rune_id"], r["amount_raw"]) for r in expected["runes"]),
                "Rune allocation mismatch")
        count += 1
    require(count, "no outputs verified")
    return count


class LocalOnly(HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        raise ValueError("refusing redirects")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--ord-port", required=True, type=int)
    args = parser.parse_args()
    require(0 < args.ord_port < 65536, "invalid port")
    opener = build_opener(ProxyHandler({}), LocalOnly())

    def get(path):
        request = Request(f"http://127.0.0.1:{args.ord_port}{path}",
                          headers={"Accept": "application/json"})
        with opener.open(request, timeout=10) as response:
            return json.load(response)

    result = check(json.load(sys.stdin), get)
    print(json.dumps({"verified_outputs": result}))


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, TypeError, KeyError, AttributeError):
        sys.exit("Regtest output check failed. Inspect the receipt and local Ord index.")
