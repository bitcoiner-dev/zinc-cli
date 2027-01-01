import json
from pathlib import Path

from lib import b, get, mine, new, o, read, save, send, z

a = read("addrs")
for i in range(2):
    name = read("etch" + str(i))["rune"]["rune"]
    if not Path(f"runefund{i}.json").exists():
        tx = o("send", "--fee-rate", "3", a["tap"], "10:" + name)
        save("runefund" + str(i), tx["txid"])
        mine()
        print("transferred premine", name)
for i in range(2):
    if not Path(f"ins{i}.json").exists():
        Path("data.txt").write_text("Zinc fixture " + str(i))
        x = o(
            "inscribe",
            "--fee-rate",
            "3",
            "--postage",
            "10000sat",
            "--file",
            "data.txt",
            "--destination",
            a["tap"] if not i else new(),
        )
        save("ins" + str(i), x)
        mine()
        print("inscribed", x["inscriptions"][0]["id"])
if not Path("offset.json").exists():
    ref = read("ins1")["inscriptions"][0]
    point = ref["location"].split(":")
    assert point[2] == "0"
    move = send(
        [(read("fund"), 3), (point[0], int(point[1]))],
        [(a["tap"], 2000), (new(), 6900)],
    )
    save("offset", move)
    mine()
    assert get("/inscription/" + ref["id"])["satpoint"] == move + ":0:900"
print("verified new satpoint")
inv = z("portfolio", "inspect")
save("initial", inv)
print(inv["summary"], inv["runes"])


a = read("addrs")
alpha, beta = [
    get("/rune/" + read("etch" + str(i))["rune"]["rune"])["id"] for i in range(2)
]
i0, i1 = [read("ins" + str(i))["inscriptions"][0]["id"] for i in range(2)]
reqs = [
    ("btc", {"to": new(), "amount_sats": 2400}),
    ("extract", {"outpoint": read("rare") + ":0"}),
    (
        "salvage",
        {"outpoint": read("ins0")["inscriptions"][0]["location"].rsplit(":", 1)[0]},
    ),
    ("inscription", {"to": new(), "id": i0}),
    ("inscription", {"to": new(), "id": i1, "postage_sats": 2000}),
    ("rune", {"to": new(), "rune": alpha, "amount_display": "2.50"}),
    (
        "rune-batch",
        {
            "to": new(),
            "transfers": [
                {"rune": alpha, "amount_raw": "350"},
                {"rune": beta, "amount_raw": "400"},
            ],
        },
    ),
    ("rune", {"to": new(), "rune": alpha, "amount_raw": "400"}),
    ("rune", {"to": new(), "rune": beta, "amount_raw": "600"}),
]
save("requests", [[kind, dict(req, fee_rate=2)] for kind, req in reqs])
assert b("getblockchaininfo")["chain"] == "regtest"
z("sync", "ordinals")
cache = z("utxo", "list")
assert all(u["eligibility"] == "unknown" for u in cache["utxos"])
assert z("balance")["spendable"] is None
live = z("utxo", "list", "--spendable-only")
assert [u["valueSats"] for u in live["utxos"]] == [800000]
print("cache and verified balance passed")
save(
    "p0",
    z(
        "--idempotency-key",
        "plan0",
        "transfer",
        "plan",
        "--kind",
        "btc",
        "--request",
        json.dumps(read("requests")[0][1]),
    ),
)
print("first plan ready")
