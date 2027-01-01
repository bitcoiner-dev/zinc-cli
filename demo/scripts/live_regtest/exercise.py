import json
import subprocess as sp
import sys
from pathlib import Path

from lib import b, e, es, get, mine, miner, read, save, wait, z, zcmd

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from collections import Counter
from decimal import Decimal

from check_regtest_receipt import check, rare_offsets


def load_or(name, fn):
    if not Path(name + ".json").exists():
        save(name, fn())
    return read(name)


def mcp(tool, arguments):
    meta = {
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {},
    }
    msg = {
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {"name": tool, "arguments": arguments, "_meta": meta},
    }
    p = sp.run(
        zcmd() + ["mcp", "serve", "--capabilities", "plan,execute"],
        input=json.dumps(msg) + "\n",
        env=dict(e, ZINC_WALLET_KEY=Path("key").read_text()),
        text=True,
        check=False,
        capture_output=True,
        timeout=180,
    )
    if not p.stdout:
        raise RuntimeError(p.stderr[:500])
    r = json.loads(p.stdout)
    if "error" in r:
        raise RuntimeError(r["error"])
    result = r["result"]
    if result["isError"]:
        raise RuntimeError(result["structuredContent"])
    return result["structuredContent"]


def actual(op):
    row = get("/output/" + op)
    assert row["outpoint"] == op and row["indexed"] and not row["spent"]
    ins = []
    for ident in row["inscriptions"]:
        t = get("/inscription/" + ident)
        assert t["satpoint"].rsplit(":", 1)[0] == op
        offset = int(t["satpoint"].split(":")[-1])
        n = offset
        for lo, hi in row["sat_ranges"]:
            if n < hi - lo:
                assert lo + n == t["sat"]
                break
            n -= hi - lo
        else:
            raise AssertionError("unmapped inscription")
        ins.append({"id": ident, "offset": offset, "sat": t["sat"]})
    runes = {
        get("/rune/" + name)["id"]: int(pile["amount"])
        for name, pile in row["runes"].items()
    }
    rare = rare_offsets(row["sat_ranges"], row["value"])
    for num, off in rare:
        assert get("/sat/" + str(num))["satpoint"] == f"{op}:{off}"
    return {
        "outpoint": op,
        "value": row["value"],
        "address": row["address"],
        "ranges": row["sat_ranges"],
        "inscriptions": ins,
        "runes": runes,
        "rare": rare,
    }


def check_plan(p, kind, req, inputs):
    assert p["network"] == "regtest" and p["kind"] == kind and p["fee_sats"] < 5000
    assert (
        sum(i["value"] for i in inputs)
        == sum(o["value_sats"] for o in p["outputs"]) + p["fee_sats"]
    )
    expected = {
        t["rune"]: int(t["amount_raw"])
        if "amount_raw" in t
        else int(Decimal(t["amount_display"]) * 100)
        for t in req.get("transfers", [req] if kind == "rune" else [])
    }
    dest = req.get("to")
    if dest:
        assert miner("getaddressinfo", dest)["ismine"]
    delivered = Counter()
    for out in p["outputs"]:
        if out["op_return"]:
            assert out["value_sats"] == 0
            continue
        if out["address"] == dest:
            delivered.update({r["rune_id"]: int(r["amount_raw"]) for r in out["runes"]})
        else:
            assert out["address"] in (read("addrs")["pay"], read("addrs")["tap"]), out
        if out["rare_sats"]:
            assert out["address"] == read("addrs")["tap"] and kind == "extract"
        if out["inscriptions"]:
            assert out["address"] == (dest or read("addrs")["tap"])
    assert delivered == expected, (delivered, expected)
    if kind == "btc":
        assert (
            sum(o["value_sats"] for o in p["outputs"] if o["address"] == dest)
            == req["amount_sats"]
        )
    if kind == "inscription":
        assert [
            i["id"]
            for o in p["outputs"]
            if o["address"] == dest
            for i in o["inscriptions"]
        ] == [req["id"]]
    if kind in ("salvage", "extract"):
        assert req["outpoint"] in p["inputs"]
    if kind == "extract":
        assert any(o["rare_sats"] and o["value_sats"] < 9500 for o in p["outputs"])
    if kind == "salvage":
        assert any(o["inscriptions"] and o["value_sats"] < 10000 for o in p["outputs"])


def validate(p, inputs, r):
    txid = r["txid"]
    tx = b("getrawtransaction", txid, True)
    assert tx["confirmations"] >= 1 and tx["txid"] == txid
    assert tx["blockhash"] == get("/tx/" + txid + "/status", es)["block_hash"]
    assert [f"{i['txid']}:{i['vout']}" for i in tx["vin"]] == p["inputs"]
    assert len(tx["vout"]) == len(p["outputs"])
    outputs = []
    for n, (o, exp) in enumerate(zip(tx["vout"], p["outputs"])):
        assert n == exp["vout"] == o["n"]
        assert Decimal(str(o["value"])) * 10**8 == exp["value_sats"]
        if exp["op_return"]:
            assert o["scriptPubKey"]["type"] == "nulldata"
            continue
        assert o["scriptPubKey"]["address"] == exp["address"]
        outputs.append(actual(f"{txid}:{n}"))
    assert r["outputs"] == p["outputs"] and r["review_hash"] == p["review_hash"]
    assert check(r, get) == len(outputs)

    def offset_map(rows):
        sats = {}
        ins = {}
        runes = Counter()
        offset = 0
        for row in rows:
            runes.update(row["runes"])
            for n, i in row["rare"]:
                sats[n] = offset + i
            for item in row["inscriptions"]:
                ins[(item["id"], item["sat"])] = offset + item["offset"]
            offset += row["value"]
        return sats, ins, runes

    assert offset_map(inputs) == offset_map(outputs), (
        "asset loss or change of ordinal position"
    )
    # Independently apply Bitcoin ordinal input order to every output, including change.
    ranges = [list(x) for i in inputs for x in i["ranges"]]
    for out in outputs:
        for lo, hi in out["ranges"]:
            while lo < hi:
                assert ranges[0][0] == lo
                lo = min(hi, ranges[0][1])
                if lo == ranges[0][1]:
                    ranges.pop(0)
                else:
                    ranges[0][0] = lo
    assert sum(hi - lo for lo, hi in ranges) == r["fee_sats"]
    assert not rare_offsets(ranges, r["fee_sats"])
    return {
        "kind": r["kind"],
        "txid": txid,
        "block": tx["blockhash"],
        "fee_sats": p["fee_sats"],
        "fee_ranges": ranges,
        "inputs": inputs,
        "outputs": outputs,
        "index_match": r["assets_match_index"],
    }


def step(i, kind, req):
    print("starting", i, kind, flush=True)
    k = str(i)
    if Path("proof" + k + ".json").exists():
        return
    via = i in (4, 5, 6, 8)

    def plan():
        if via:
            return mcp(
                "transfer_plan",
                {"kind": kind, "request": req, "idempotency_key": "plan" + k},
            )
        return z(
            "--idempotency-key",
            "plan" + k,
            "transfer",
            "plan",
            "--kind",
            kind,
            "--request",
            json.dumps(req),
        )

    p = load_or("p" + k, plan)
    pid = p["plan_id"]
    inputs = load_or("inputs" + k, lambda: [actual(op) for op in p["inputs"]])
    check_plan(p, kind, req, inputs)
    status = z("operation", "status", "--plan-id", pid)
    assert (
        status["review_hash"] == p["review_hash"] and status["outputs"] == p["outputs"]
    )
    if status["state"] == "planned" and i < 5:
        if i == 0:
            denied = z("transfer", "execute", "--plan-id", pid, ok=False)
            assert denied["error"]["code"] == "approval_required" and not b(
                "getrawmempool"
            )
        z(
            "transfer",
            "approve",
            "--plan-id",
            pid,
            "--review-hash",
            p["review_hash"],
        )

    def execute():
        if via:
            return mcp(
                "transfer_execute", {"plan_id": pid, "idempotency_key": "run" + k}
            )
        return z(
            "--idempotency-key", "run" + k, "transfer", "execute", "--plan-id", pid
        )

    r = load_or("r" + k, execute)
    print("submitted", r["state"], r["txid"], flush=True)
    retry = z("--idempotency-key", "run" + k, "transfer", "execute", "--plan-id", pid)
    assert retry["txid"] == r["txid"] and retry["idempotency"]["replayed"]
    if b("getrawmempool"):
        assert b("getrawmempool") == [r["txid"]]
        mine()
    wait()
    done = z("operation", "status", "--plan-id", pid, "--refresh")
    save("done" + k, done)
    assert done["state"] == "confirmed", done["state"]
    proof = validate(p, inputs, done)
    assert done["assets_match_index"] is True, done["assets_match_index"]
    save("proof" + k, proof)
    print("verified", kind, done["fee_sats"], flush=True)


if __name__ == "__main__":
    assert b("getblockchaininfo")["chain"] == "regtest" and b("getblockcount") >= 131
    for i, (kind, req) in enumerate(read("requests")):
        if i == 5 and not Path("grant.json").exists():
            to = []
            for _, body in read("requests")[5:]:
                to += ["--recipient", body["to"]]
            limits = []
            for row in read("initial")["runes"]:
                limits += ["--rune-limit", row["rune_id"] + "=1000"]
            save(
                "grant",
                z(
                    "grant",
                    "set",
                    *to,
                    *limits,
                    "--max-sats-24h",
                    "30000",
                    "--max-fees-24h",
                    "20000",
                    "--expires-in-secs",
                    "3600",
                ),
            )
        step(i, kind, req)
    save("usage", z("grant", "show")["used_and_reserved_24h"])
    z("grant", "revoke")
    save("final", z("portfolio", "inspect"))
    print("Final", read("final")["summary"])
