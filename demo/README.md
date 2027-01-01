# Demo Kit: First 5 Minutes

This directory provides a reproducible evaluation flow for `zinc-cli` focused on agent usage.

The goal is to let evaluators run a deterministic workflow quickly and get machine-readable
artifacts for results and timing.

## What You Get

- `scripts/run_demo.sh`: one end-to-end agent workflow run with pass/fail output
- `scripts/benchmark.sh`: repeated runs with p50/p95/avg timing summary
- `env.sh`: default demo environment values
- `artifacts/`: generated JSON/Markdown reports

## Prerequisites

- `bash`
- `cargo`
- `jq`
- `python3`

## Quick Start

From repo root:

```bash
./demo/scripts/run_demo.sh
./demo/scripts/benchmark.sh --runs 5
```

Artifacts are written to `demo/artifacts/`.

## Defaults

By default the demo points to regtest endpoints:

- `ZINC_CLI_ESPLORA_URL=https://esplora-regtest.zincwallet.app`
- `ZINC_CLI_ORD_URL=https://ord-regtest.zincwallet.app`
- `ZINC_CLI_NETWORK=regtest`
- `ZINC_CLI_SCHEME=dual`

You can override any value by exporting env vars before running scripts.

## Evaluation Criteria

The first-5-minutes script validates:

1. wallet import/info
2. chain + ordinals sync
3. inscription listing
4. account/address operations
5. optional BTC transfer flow (only if spendable funds are sufficient)

The script marks the run as:

- `passed`: required flow succeeded
- `failed`: any required step failed

## Notes

- The transfer section is intentionally conditional. It is skipped when account 0 does not have
  enough spendable sats to send 1000 sats plus fee buffer.
- Scripts use `--agent` mode and produce JSON envelopes suitable for automation pipelines.

## Deterministic agent workflow evaluation

Run the local mock suite from the repository root.

```bash
python3 demo/scripts/evaluate_agents.py --runs 1
```

This needs Python 3, Cargo, and permission to listen on localhost. Use
`--offline` once dependencies are cached. The tests create disposable regtest
profiles, serve synthetic Ord and Esplora responses, and never submit to a
public network. They cover cached Rune carrier protection, exact and partial
transfers, multi-Rune allocation, approval checks, and policy refusals. They
also check that one MCP plan survives local approval, MCP execution and CLI replay with a single POST. The fixtures compare verified balances, exact PSBT previews and blocked transfers
between CLI and MCP. This suite measures scripted requests, not model behavior.

Redirect stdout to a JSON file to keep a report. Each row groups calls by
transport, command and expected outcome. The script requires passing assertions
and both successes and refusals on each transport. A failed or incomplete suite
exits nonzero. No request arguments, wallet identifiers or transaction bodies
are included in the report.

Durations include startup of a fresh process for each call and, for MCP, its
handshake. Response sizes count the CLI envelope or MCP tool response, excluding
the MCP handshake. Fixture import and Cargo execution are excluded. Percentiles
use the nearest rank. Small samples are smoke checks. Use repeated runs on the
same hardware for performance comparisons.

## Check confirmed regtest results independently

The funded demo targets account 1 with a short-lived BTC grant. It limits the recipient, amount and fees, executes by plan ID and revokes the grant. Use only disposable regtest funds. The demo now refuses an existing data directory. Keep the journal with `--keep-data-dir` to inspect submission results. An ambiguous submission preserves the directory automatically.

For each regtest case, confirm the transaction and wait for the local Ord index to catch up. Use an Ord server with sat, Rune and inscription indexing. Run the following against the same profile before spending any output again.

```sh
zinc-cli --agent operation status --plan-id "$PLAN" --refresh |
  python3 -B demo/scripts/check_regtest_receipt.py --ord-port "$ORD_PORT"
```

The checker only issues GETs to loopback. It ignores the CLI's own match flag and compares the receipt with indexed addresses, values, Rune IDs and integer quantities, inscription satpoints and non-common sat positions derived from sat ranges. It fails on unavailable, spent or mismatched outputs. This checks allocations for the supplied receipt. It cannot prove that the index itself is honest. Test the checker offline with `python3 -B demo/scripts/test_check_regtest_receipt.py`.

## Live mixed-asset regtest

Run the standalone test against a new, isolated chain. It requires a local Docker engine, Python 3.9 or later, `bitcoin-cli`, and `ord` (tested with 0.29.1). The local containers use `lncm/bitcoind:v28.0` and `mempool/electrs:v3.3.0` for the Esplora HTTP API. Run Docker locally with a shared temporary directory. The harness binds random ports on IPv4 loopback, uses cookie authentication for Core and disables peer connections.

```sh
cargo build --locked --features mcp
work="$(mktemp -d)/chain"
python3 -B demo/scripts/live_regtest/run.py --work-dir "$work"
```

Supply a **new** directory. It contains disposable wallet data and keys. Never reuse a real profile, add funds or publish that directory. Only `evidence.json` is intended for inspection outside the harness. Add `--keep-running` to keep the services open for local inspection after a successful run. The runner prints the local API URLs and writes the ports to `services.json`. Interrupt the runner to stop its own containers and Ord. Without this option the runner shuts the stack down when the test finishes.

The harness mines a private 140-block regtest chain. It creates two divisible Runes and four inscriptions including the two etching inscriptions. It positions a non-common sat at offset 1,500 and an inscription at offset 900. It checks cached reads across restarts and exercises nine signed submissions through real CLI processes and MCP stdio, including operator approval, bounded grants, same-key replay, extraction, salvage, two inscription sends, partial and full Rune transfers and a two-Rune batch. The fixture uses 2 sat/vB for wallet transfers to keep small change outputs economical. Fee protection stays enabled.

Each mined transaction is checked against Core, Esplora, the original review and Ord before another transaction spends the outputs. The independent ledger replays Bitcoin Core blocks from the first post-genesis subsidy, accounts for fee ranges in coinbase order and compares every live output with Ord. This replay is intentionally limited to this fixture before the first regtest subsidy halving. Final checks cover each inscription ID and offset, every minted block-first sat after genesis, both Rune supplies by recipient, burn counts, spend accounting and the remaining wallet balance. The proof includes public regtest addresses and transaction IDs.
