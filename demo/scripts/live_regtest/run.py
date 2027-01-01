"""Launch a fresh loopback regtest, perform real transfers and check mined outputs."""

import argparse
import json
import os
import secrets
import shutil
import socket
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--work-dir",
        type=Path,
        required=True,
        help="New, private directory for disposable keys, indexes and evidence",
    )
    parser.add_argument(
        "--cli", type=Path, default=HERE.parents[2] / "target/debug/zinc-cli"
    )
    parser.add_argument(
        "--keep-running",
        action="store_true",
        help="Keep local services running after the checks until interrupted",
    )
    args = parser.parse_args()
    if not __debug__:
        parser.error("Validation requires Python assertions enabled")
    docker = shutil.which("docker")
    if not docker or not all(shutil.which(t) for t in ("ord", "bitcoin-cli")):
        parser.error("Put docker, ord and bitcoin-cli on PATH")
    if not args.cli.is_file():
        parser.error("Build zinc-cli with --features mcp first")
    os.umask(0o077)
    root = args.work_dir.resolve()
    if ":" in str(root) or "," in str(root):
        parser.error("Use a simple work directory path")
    root.mkdir(mode=0o700)
    for folder in ["core", "home", "ord"]:
        (root / folder).mkdir()
    # A parallel cargo package or build can replace target/debug/zinc-cli.
    # Use one binary throughout the run, including restarted MCP servers.
    binary = root / "zinc-cli"
    shutil.copyfile(args.cli, binary)
    binary.chmod(0o700)
    probe = subprocess.run(
        [binary, "mcp", "serve", "--help"],
        cwd=root,
        env={"HOME": str(root / "home"), "PATH": os.environ["PATH"]},
        capture_output=True,
        check=False,
    )
    if probe.returncode or b"--capabilities" not in probe.stdout:
        parser.error("The selected CLI needs the mcp feature and scoped capabilities")
    name = "zinc-regtest-" + secrets.token_hex(5)

    def d(*cmd):
        return subprocess.check_output([docker, *cmd], text=True).strip()

    def port(service, n):
        addr = d("port", service, str(n) + "/tcp")
        assert addr.startswith("127.0.0.1:")
        return addr.rsplit(":", 1)[1]

    services = []
    server = None
    try:
        core = d(
            "run",
            "--rm",
            "-d",
            "--name",
            name + "-core",
            "--cap-drop",
            "ALL",
            "--user",
            f"{os.getuid()}:{os.getgid()}",
            "-v",
            f"{root}/core:/data",
            "-p",
            "127.0.0.1::18443",
            "-p",
            "127.0.0.1::3002",
            "lncm/bitcoind:v28.0",
            "-regtest",
            "-datadir=/data",
            "-server=1",
            "-txindex=1",
            "-listen=0",
            "-connect=0",
            "-dnsseed=0",
            "-rpcbind=0.0.0.0:18443",
            "-rpcallowip=0.0.0.0/0",
            "-rpcworkqueue=128",
            "-fallbackfee=0.0001",
            "-printtoconsole=1",
        )
        services.append(core)
        rpc = port(core, 18443)
        esplora = port(core, 3002)
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            ord_port = str(sock.getsockname()[1])
        config = {"rpc": rpc, "esplora": esplora, "ord": ord_port, "name": name}
        (root / "services.json").write_text(json.dumps(config))
        env = {
            "HOME": str(root / "home"),
            "PATH": os.environ["PATH"],
            "LANG": "en_US.UTF-8",
            "Z": str(binary),
        }
        # bitcoin-cli can reject a missing cookie before -rpcwait starts.
        for _ in range(180):
            cookie = root / "core/regtest/.cookie"
            if cookie.exists() and cookie.stat().st_size:
                break
            time.sleep(0.25)
        else:
            raise RuntimeError(
                "No RPC cookie from the disposable Bitcoin Core container"
            )
        info = subprocess.check_output(
            [
                "bitcoin-cli",
                "-regtest",
                f"-datadir={root}/core",
                f"-rpcport={rpc}",
                "-rpcwait",
                "-rpcwaittimeout=45",
                "getblockchaininfo",
            ],
            env=env,
        )
        assert (
            json.loads(info)["chain"] == "regtest" and json.loads(info)["blocks"] == 0
        )
        services.append(
            d(
                "run",
                "--rm",
                "-d",
                "--name",
                name + "-esplora",
                "--network",
                "container:" + core,
                "--cap-drop",
                "ALL",
                "-v",
                f"{root}/core:/data:ro",
                "mempool/electrs:v3.3.0",
                "--network",
                "regtest",
                "--daemon-dir",
                "/data",
                "--daemon-rpc-addr",
                "127.0.0.1:18443",
                "--db-dir",
                "/tmp/db",
                "--http-addr",
                "0.0.0.0:3002",
                "--jsonrpc-import",
                "--index-unspendables",
                "--main-loop-delay",
                "250",
            )
        )
        with (root / "ord.log").open("w") as log:
            server = subprocess.Popen(
                [
                    "ord",
                    "-r",
                    "--data-dir",
                    str(root / "ord"),
                    "--bitcoin-rpc-url",
                    f"http://127.0.0.1:{rpc}",
                    "--cookie-file",
                    str(root / "core/regtest/.cookie"),
                    "--index-sats",
                    "--index-runes",
                    "--index-addresses",
                    "--index-transactions",
                    "--index-cache-size",
                    "134217728",
                    "server",
                    "--address",
                    "127.0.0.1",
                    "--http-port",
                    ord_port,
                    "--polling-interval",
                    "250ms",
                ],
                stdout=log,
                stderr=log,
                cwd=root,
                env=env,
            )
        print(
            f"Esplora http://127.0.0.1:{esplora}  Ord http://127.0.0.1:{ord_port}",
            flush=True,
        )
        for task in ("fund", "etch", "seed", "exercise", "audit"):
            subprocess.run(
                [sys.executable, "-B", "-u", str(HERE / (task + ".py"))],
                cwd=root,
                env=env,
                check=True,
            )
        if args.keep_running:
            print(
                "Checks passed. Local services available until interrupted.", flush=True
            )
            server.wait()
    finally:
        if server and server.poll() is None:
            server.terminate()
            try:
                server.wait(timeout=10)
            except subprocess.TimeoutExpired:
                server.kill()
        for service in reversed(services):
            subprocess.run(
                [docker, "stop", service], stdout=subprocess.DEVNULL, check=False
            )


if __name__ == "__main__":
    try:
        main()
    except KeyboardInterrupt:
        pass
