import json
import subprocess as sp
import time
from pathlib import Path

from lib import b, e, get, mine, ordcmd, save


def etch(i):
    name = ["ZINCAGENTREGTESTALPHA", "ZINCAGENTREGTESTBETA"][i]
    # keep the etching inscription in the fixture wallet
    Path("token.txt").write_text("Regtest token " + name)
    Path("batch.yaml").write_text(f"""mode: separate-outputs
etching:
  rune: {name}
  symbol: Z
  divisibility: 2
  premine: 10
  supply: 10
  turbo: false
inscriptions:
  - file: token.txt
""")
    cmd = ordcmd + ["batch", "--batch", "batch.yaml", "--fee-rate", "3"]
    assert b("getrawmempool") == []
    p = sp.Popen(cmd, env=e, stdout=sp.PIPE, stderr=sp.PIPE, text=True)
    for j in range(150):
        if b("getrawmempool"):
            print("mining commitment", name)
            mine(6)
            break
        if p.poll() is not None:
            break
        time.sleep(0.2)
    out, err = p.communicate(timeout=120)
    if p.returncode:
        raise RuntimeError(err[-500:])
    result = json.loads(out)
    save(
        "etch" + str(i),
        {"rune": result["rune"], "inscriptions": result["inscriptions"]},
    )
    mine()
    print("etched", get("/rune/" + name)["id"])


etch(0)
etch(1)
