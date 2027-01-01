import json
import os
import subprocess as sp
import time
import urllib.request as ur
from pathlib import Path

root = Path.cwd()
e = {"HOME": str(root / "home"), "PATH": os.environ["PATH"], "LANG": "en_US.UTF-8"}
config = json.loads(Path("services.json").read_text())
rpc = "http://127.0.0.1:" + config["rpc"]
es = "http://127.0.0.1:" + config["esplora"]
od = "http://127.0.0.1:" + config["ord"]


def run(args, env=e, timeout=100):
    p = sp.run(
        args, env=env, check=False, capture_output=True, text=True, timeout=timeout
    )
    if p.returncode:
        raise RuntimeError(p.stderr[:360] or "local command failed")
    t = p.stdout.strip()
    try:
        return json.loads(t)
    except ValueError:
        return t


bc = [
    "bitcoin-cli",
    "-regtest",
    "-datadir=" + str(root / "core"),
    "-rpcport=" + config["rpc"],
]


def b(*args, w=None):
    return run(
        bc
        + (["-rpcwallet=" + w] if w else [])
        + [x if isinstance(x, str) else json.dumps(x) for x in args]
    )


def miner(*args):
    return b(*args, w="miner")


def new():
    return miner("getnewaddress", "", "bech32m")


def get(path, base=od):
    with ur.urlopen(
        ur.Request(base + path, headers={"Accept": "application/json"}), timeout=10
    ) as resp:
        t = resp.read().decode().strip()
    try:
        return json.loads(t)
    except ValueError:
        return t


def wait():
    n = b("getblockcount")
    for i in range(200):
        if get("/blockheight") == n and get("/blocks/tip/height", es) == n:
            if n:
                assert (
                    get("/blockhash/" + str(n))
                    == b("getblockhash", n)
                    == get("/blocks/tip/hash", es)
                )
            return
        time.sleep(0.2)
    raise RuntimeError("lagging")


def mine(n=1):
    b("generatetoaddress", n, Path("mine").read_text())
    wait()


ordcmd = [
    "ord",
    "-r",
    "--data-dir",
    str(root / "ord"),
    "--cookie-file",
    str(root / "core/regtest/.cookie"),
    "--bitcoin-rpc-url",
    rpc,
    "wallet",
    "--server-url",
    od,
]


def o(*args):
    return run(ordcmd + list(args))


def zcmd(name="wallet"):
    return [
        os.environ["Z"],
        "--agent",
        "--data-dir",
        str(root / name),
        "--esplora-url",
        es,
        "--ord-url",
        od,
        "--network",
        "regtest",
        "--network-timeout-secs",
        "60",
    ]


def z(*args, name="wallet", ok=True):
    p = sp.run(
        zcmd(name) + list(args),
        env=dict(e, ZINC_WALLET_KEY=Path("key").read_text()),
        text=True,
        check=False,
        capture_output=True,
        timeout=150,
    )
    if not p.stdout:
        raise RuntimeError(p.stderr[:300])
    out = json.loads(p.stdout)
    if out["ok"] != ok:
        raise RuntimeError(out.get("error", "unexpected success"))
    return out


def send(inputs, outs, w="miner"):
    raw = b(
        "createrawtransaction",
        [{"txid": t, "vout": v} for t, v in inputs],
        [{a: n / 100000000} for a, n in outs],
    )
    signed = b("signrawtransactionwithwallet", raw, w=w)
    assert signed["complete"]
    return b("sendrawtransaction", signed["hex"])


def save(file, v):
    Path(file + ".json").write_text(json.dumps(v, indent=2))


def read(file):
    return json.loads(Path(file + ".json").read_text())
