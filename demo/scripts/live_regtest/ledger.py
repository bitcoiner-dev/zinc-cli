"""Rebuild ordinal ranges solely from Bitcoin Core blocks on this short regtest chain."""

from decimal import Decimal

# The isolated test stops before the first regtest subsidy halving.
SUBSIDY = 5_000_000_000


def canonical(ranges):
    merged = []
    for low, high in ranges:
        assert high > low
        if merged and merged[-1][1] == low:
            merged[-1][1] = high
        else:
            merged.append([low, high])
    return merged


def take(ranges, n):
    result = []
    while n:
        low, high = ranges[0]
        end = min(low + n, high)
        result.append((low, end))
        n -= end - low
        if end == high:
            ranges.pop(0)
        else:
            ranges[0] = (end, high)
    return result


def replay(blocks):
    unspent = {}
    locations = {}
    for h, block in enumerate(blocks, 1):
        assert block["height"] == h and h < 150
        rewards = [(SUBSIDY * h, SUBSIDY * (h + 1))]
        coinbase, *normal = block["tx"]
        assert "coinbase" in coinbase["vin"][0]
        # Fees follow the subsidy in block transaction order. Handle coinbase last.
        for tx in [*normal, coinbase]:
            locations[tx["txid"]] = h
            if tx is coinbase:
                pool = rewards
            else:
                pool = []
                for entry in tx["vin"]:
                    point = f"{entry['txid']}:{entry['vout']}"
                    pool.extend(unspent.pop(point)[2])
            for out in tx["vout"]:
                script = out["scriptPubKey"]
                amount = int(Decimal(str(out["value"])) * 10**8)
                if script["type"] == "nulldata":
                    assert amount == 0
                    continue
                point = f"{tx['txid']}:{out['n']}"
                unspent[point] = (script["address"], amount, take(pool, amount))
            if tx is coinbase:
                assert not pool, "unexpected unclaimed coinbase amount"
            else:
                rewards.extend(pool)
    return unspent, locations
