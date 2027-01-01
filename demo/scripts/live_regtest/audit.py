"""Audit the entire disposable chain independently of CLI spendability and receipt flags."""

from collections import Counter

from exercise import actual
from ledger import canonical, replay
from lib import b, es, get, read, save, wait

wait()
height = b("getblockcount")
assert (
    b("getblockchaininfo")["chain"] == "regtest"
    and height == 140
    and not b("getrawmempool")
)
proofs = [read("proof" + str(i)) for i in range(9)]
requests = read("requests")
# Reconstruct the live UTXO set from Core, omitting only unspendable outputs and genesis.
utxos, locations = replay(
    b("getblock", b("getblockhash", h), 2) for h in range(1, height + 1)
)
assert len(utxos) == b("gettxoutsetinfo")["txouts"]
assert [locations[p["txid"]] for p in proofs] == list(range(132, 141))
inscriptions = {}
runes = Counter()
rare = {}
carriers = []
for op, (address, value, ranges) in utxos.items():
    row = actual(op)
    assert row["address"] == address and row["value"] == value
    assert canonical(row["ranges"]) == canonical(ranges), op
    if row["inscriptions"] or row["runes"] or row["rare"]:
        carriers.append(row)
    for item in row["inscriptions"]:
        assert item["id"] not in inscriptions
        inscriptions[item["id"]] = (op, item["offset"], address, item["sat"])
    for rune, amount in row["runes"].items():
        runes[rune, address] += amount
    for sat, offset in row["rare"]:
        assert sat not in rare
        rare[sat] = (op, offset, address)
assert set(rare) == {i * 5_000_000_000 for i in range(1, height + 1)}
assert rare[10_000_000_000] == (proofs[1]["txid"] + ":1", 0, read("addrs")["tap"])
expected = {}
for i in (0, 1):
    etch = read("etch" + str(i))["inscriptions"][0]
    op, off = etch["location"].rsplit(":", 1)
    expected[etch["id"]] = (op, int(off), etch["destination"])
    direct = read("ins" + str(i))["inscriptions"][0]["id"]
    expected[direct] = (proofs[3 + i]["txid"] + ":0", 900 * i, requests[3 + i][1]["to"])
assert {k: v[:3] for k, v in inscriptions.items()} == expected
alpha, beta = [
    get("/rune/" + read("etch" + str(i))["rune"]["rune"])["id"] for i in range(2)
]
wanted = Counter()
for i, rune, n in [
    (5, alpha, 250),
    (6, alpha, 350),
    (6, beta, 400),
    (7, alpha, 400),
    (8, beta, 600),
]:
    wanted[rune, requests[i][1]["to"]] += n
assert runes == wanted, (runes, wanted)
for rune in (alpha, beta):
    entry = get("/rune/" + rune)["entry"]
    assert entry["burned"] == 0 and entry["premine"] == 1000
usage = read("usage")
charged = (
    2400
    + 546
    + 2000
    + sum(
        o["value"]
        for i in range(5, 9)
        for o in proofs[i]["outputs"]
        if o["address"] == requests[i][1]["to"]
    )
)
assert usage["sats"] == charged and usage["fee_sats"] == sum(
    p["fee_sats"] for p in proofs
)
assert usage["runes_raw"] == {alpha: "1000", beta: "1000"}
summary = read("final")["summary"]
assert (
    summary["inscription_count"] == summary["rune_count"] == 0
    and summary["rare_sat_count"] == 1
)
assert (
    summary["total_sats"]
    == read("initial")["summary"]["total_sats"] - charged - usage["fee_sats"]
)
assert summary["spendable_sats"] == summary["total_sats"] - 546
assert (
    get("/blocks/tip/hash", es)
    == b("getbestblockhash")
    == get("/blockhash/" + str(height))
)
save(
    "evidence",
    {
        "network": "regtest",
        "chain_tip": b("getbestblockhash"),
        "height": height,
        "utxo_count": len(utxos),
        "transactions": proofs,
        "requests": requests,
        "accounting": usage,
        "final_portfolio": summary,
        "final_carriers": carriers,
        "inscriptions": inscriptions,
        "rare_satpoints": rare,
        "runes": [
            {"rune_id": rune, "address": address, "amount_raw": str(n)}
            for (rune, address), n in runes.items()
        ],
    },
)
print(
    f"Verified {len(utxos)} live outputs, {len(rare)} non-common sats, {len(inscriptions)} inscriptions and both Rune supplies."
)
