import secrets
import time
from pathlib import Path

from lib import b, es, get, mine, new, o, save, send, z

assert b("getblockchaininfo")["chain"] == "regtest" and b("getblockcount") == 0
for _ in range(100):
    try:
        if get("/blockheight") == 0 and get("/blocks/tip/height", es) == 0:
            break
    except OSError:
        pass
    time.sleep(0.25)
else:
    raise RuntimeError("Loopback indexers did not start")
Path("key").write_text(secrets.token_hex(32))
b("createwallet", "miner")
Path("mine").write_text(new())
o("create")
z("wallet", "init", "--scheme", "dual")
tap = z("address", "taproot")["address"]
pay = z("address", "payment")["address"]
addresses = [o("receive")["addresses"][0] for i in range(5)]
save("addrs", {"tap": tap, "pay": pay, "ord": addresses})
mine(110)
first = b("getblock", b("getblockhash", 1))["tx"][0]
outs = [(new(), 10000), (pay, 800000), (new(), 1500), (new(), 900)] + [
    (addr, 1000000) for addr in addresses
]
outs.append((new(), 5000000000 - sum(n for _, n in outs) - 2500))
fund = send([(first, 0)], outs)
save("fund", fund)
mine()
second = b("getblock", b("getblockhash", 2))["tx"][0]
rare = send([(fund, 2), (second, 0)], [(tap, 9500), (new(), 5000000000 - 8000 - 2000)])
save("rare", rare)
mine()
assert get("/sat/10000000000")["satpoint"] == rare + ":0:1500"
print("Funded with a known uncommon sat at offset 1500")
