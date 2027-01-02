<p align="center">
  <img src="./assets/zinc-cli-logo.gif" alt="zinc-cli logo" width="260" />
</p>

# zinc-cli

`zinc-cli` is an agent-first Bitcoin, Ordinals, and Runes CLI wallet built on `zinc-core`.

It uses an account-based model where each account defaults to a **dual** address scheme:
- a **Taproot** address for Ordinals and Runes
- a **Native SegWit** address for BTC payments (also configurable to `nested` or `legacy`, or a `unified` single-Taproot scheme)

Default behavior is built for reliable automation (`--agent` JSON envelopes, runtime `schema` introspection, strict Ordinal/Rune Shield defaults, and declarative spending guardrails), with clean human-readable output when `--agent` is omitted.

## Install

Default headless CLI (from crates.io):

```bash
cargo install zinc-wallet-cli
```

With the opt-in Model Context Protocol (MCP) stdio server:

```bash
cargo install zinc-wallet-cli --features mcp
```

With opt-in linked-agent sign-intent commands:

```bash
cargo install zinc-wallet-cli --features linked-agents
```

Minimum Supported Rust Version (MSRV): **1.88**.

## Agent quick start

Install 0.8.1 with `cargo install zinc-wallet-cli --version 0.8.1 --locked --features mcp`. Start with an operator-configured watch-only profile.

```bash
zinc-cli --agent wallet info
zinc-cli --agent portfolio inspect --limit 1
zinc-cli --agent utxo list --spendable-only
```

For [reviewed transfers](./AGENT_TRANSFERS.md), plan once and execute by ID after independent approval or within a bounded grant. Use `operation status --refresh --plan-id <id>` to recover after a lost response. Keep signer credentials and unrestricted CLI access out of the agent process. MCP starts with read access.

Expected `--agent` success envelope:

```json
{
  "ok": true,
  "schema_version": "1.0",
  "correlation_id": "zinc-...",
  "command": "wallet info",
  "meta": {
    "started_at_unix_ms": 1710000000000,
    "duration_ms": 12
  },
  "profile": "default",
  "version": 3,
  "network": "signet",
  "scheme": "dual",
  "vault_mode": "password_kek",
  "has_passphrase": false
}
```

## What You Can Do

- **Wallet lifecycle (Vault v3):** `wallet init|import|info|reveal-mnemonic|migrate` (Seed, Watch xpub, and WatchAddress modes; optional BIP-39 passphrase via `--passphrase-env`/`--passphrase-stdin`; `password_kek`, `key_env`, and `key_file` unlock modes)
- **Sync & sealed Ord cache:** `sync chain`, `sync ordinals` (live Esplora + Ord reconciliation with authenticated sealed Ord cache)
- **Asset custody and transfers** — `portfolio inspect|changes`, `asset explain`, `sat list|locate|extract`, `inscription send|salvage`, `rune sendable|send-batch`, `transfer plan|approve|execute|cancel`, `operation list|status`, `grant set|show|revoke`
- **Addresses, balances, UTXOs & assets:** `address taproot|payment`, `balance`, `utxo list`, `inscription list`, `rune list`, `tx list`
- **PSBT tools and Shield:** `psbt create|analyze|sign|sign-batch|broadcast` and `rune send` with `--dry-run`, `psbt_sha256`, atomic multi-PSBT batch signing under one unlock, opt-in scoped unconfirmed-change proofs (`--allow-unconfirmed-change`, `--allow-observed-foreign-witness`), Ordinal/Rune Shield analysis (`--policy-mode strict` default in `--agent` mode), and declarative `SpendingPolicy` guardrails
- **Verified partial-sighash sale authorization:** `sale review` and `sale authorize` for verified `0x83` / `0x81` Rune & inscription listings (Taproot key-path and confirmed 2-of-2 Taproot lockbox script-path), with exact disposed-asset manifest verification, minimum proceeds floors, wallet-owned lockbox key-path recovery checks, and full Taproot script-tree disclosure while keeping ordinary `psbt sign` strictly `ALL/DEFAULT`
- **BIP-322 simple message proofs:** `message sign` (Seed profile) and offline `message verify` (no wallet profile required)
- **Guardrails & introspection:** `policy show`, `schema [command]` (dynamic CLI + JSON Schema introspection)
- **Accounts, waits & operations:** `account list|use`, `wait tx-confirmed|balance`, `snapshot save|restore|list`, `lock info|clear`, `scenario mine|fund|reset`, `config show|set|unset`, `setup`, `doctor`, `version`
- **Opt-in integrations:** `mcp serve` (`--features mcp`) and hidden `pair` / `intent` linked-agent workflows (`--features linked-agents`)

## Spending Guardrails & Security Model

`zinc-cli` supports declarative spending guardrails (`max_sats_per_tx`, `max_fee_sats`, `max_fee_rate_sat_vb`, `allow_broadcast`, `allow_protected_assets`, `allow_sale_authorization`, `min_sale_proceeds_sats`, `allowed_networks`, `allowed_recipients`) inspected via `zinc-cli policy show` and unconditionally enforced on `psbt create`, `psbt sign`, `psbt sign-batch`, `psbt broadcast`, `sale authorize`, and `rune send` (never bypassed by `--policy-mode warn`):

- **User policy (`<data_dir>/policy.json`):** Protects against accidental LLM mistakes, prompt injection slips, and buggy automation. Because it is user-writable, treat it as a guardrail rather than a hard security boundary against an adversarial process running as the same OS user.
- **System policy (`/etc/zinc-cli/policy.json` on Unix):** Loaded automatically when root-owned (`uid 0`) and not group/world-writable, and merged with the user policy by taking the strictest constraint on every field. Use a root-owned system policy—or run `zinc-cli mcp serve` under a separate OS user with isolated vault credentials—when an untrusted agent requires an enforceable boundary.
- **Watch-only first:** Use watch-only xpub or address profiles whenever signing is not required, and fund only a dedicated low-balance hot wallet for autonomous signing.
- **Secret handling:** Prefer `ZINC_WALLET_PASSWORD`, `--password-stdin`, `ZINC_WALLET_KEY`, or a `0600` `--vault-key-file`. In `--agent` mode, mnemonic output is redacted unless `--reveal` is passed. See [SECURITY.md](./SECURITY.md).
- **Shield scope:** Ordinal and Rune Shield checks transactions against synced wallet and indexer state to help prevent unintended asset burns, but cannot guarantee universal protection or complete transaction understanding if upstream indexer data is stale or misconfigured.

## Docs

- [Transfer and recovery guide](./AGENT_TRANSFERS.md)
- Agent Skill: [SKILL.md](./SKILL.md)
- Usage guide: [USAGE.md](./USAGE.md)
- Agent playbooks: [AGENT_PLAYBOOKS.md](./AGENT_PLAYBOOKS.md)
- Command contract: [COMMAND_CONTRACT_V1.md](./COMMAND_CONTRACT_V1.md)
- JSON schemas: [SCHEMAS.md](./SCHEMAS.md)
- Changelog: [CHANGELOG.md](./CHANGELOG.md)
- Security policy: [SECURITY.md](./SECURITY.md)
- Reference clients: [examples/agent_client.py](./examples/agent_client.py), [examples/agent_client.ts](./examples/agent_client.ts)

## License

MIT. See [LICENSE](./LICENSE).
