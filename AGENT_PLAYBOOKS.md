# Agent Playbooks

Reference operational workflows for AI agents running `zinc-cli` v0.5.0 in `--agent` mode.

Configure credentials once per shell/session (choose one):

```bash
# Option A: Password-wrapped v3 vault (Argon2id KEK)
export ZINC_WALLET_PASSWORD='your-wallet-password'

# Option B: External 32-byte hex DEK (fast headless loops, no Argon2 KDF overhead)
export ZINC_WALLET_KEY='<64-hex-chars>'
# or pass --vault-key-file /path/to/vault.key (0600 permissions enforced)
```

In `--agent` mode, `--policy-mode` defaults to `strict`.

## 1) Capability Discovery & Guardrail Check (Read-Only)

Goal: Discover available commands, verify endpoint health, and inspect active spending guardrails before taking action.

```bash
zinc-cli --agent schema
zinc-cli --agent schema "psbt create"
zinc-cli --agent policy show
zinc-cli --agent doctor
```

Success criteria:
- `schema` confirms exact flags, mutability, and error codes from the installed binary
- `policy show` reports active merged guardrails (`effective`) and contributing `sources` (`user` / `system`)
- `doctor` returns `healthy: true` (both Esplora and Ord reachable)

## 2) Portfolio & Asset Snapshot (Read-Only / Watch-Only Friendly)

Goal: Collect balances, spendable UTXOs, inscriptions, and Runes for the active account.

```bash
zinc-cli --agent wallet info
zinc-cli --agent sync chain
zinc-cli --agent sync ordinals
zinc-cli --agent balance
zinc-cli --agent utxo list --spendable-only
zinc-cli --agent inscription list --limit 50
zinc-cli --agent rune list
```

Success criteria:
- every response has `ok: true`
- `sync ordinals` returns `ord_indexed_height` and `sealed_cache_hit`
- `balance` separates `total`, `spendable`, and `inscribed_sats`
- `utxo list --spendable-only` returns only cardinal UTXOs (excluding inscriptions, Runes, and rare sats)

Note: Use a watch-only profile (`wallet import --taproot-xpub ... --payment-xpub ...` or `--address <addr>`) whenever the agent only performs read-only monitoring or unsigned PSBT preparation.

## 3) Safe BTC Send Using PSBT, Dry-Run, Shield, and Guardrails

Goal: Transfer BTC while enforcing `SpendingPolicy` guardrails and Ordinal/Rune Shield checks.

```bash
# 1. Dry-run preview (no files written, no state persisted)
zinc-cli --agent psbt create \
  --to <destination> --amount-sats <amount> --fee-rate <fee_rate> --dry-run

# 2. Build unsigned PSBT
zinc-cli --agent --idempotency-key send-create-001 psbt create \
  --to <destination> --amount-sats <amount> --fee-rate <fee_rate> \
  --out-file /tmp/send.psbt

# 3. Live Ordinal/Rune Shield analysis
zinc-cli --agent psbt analyze --psbt-file /tmp/send.psbt

# 4. Dry-run sign & execute sign (strict Shield + SpendingPolicy enforced)
zinc-cli --agent psbt sign --psbt-file /tmp/send.psbt --finalize --dry-run
zinc-cli --agent psbt sign --psbt-file /tmp/send.psbt --finalize --out-file /tmp/send.signed.psbt

# 5. Dry-run broadcast (previews deterministic txid), then broadcast
zinc-cli --agent psbt broadcast --psbt-file /tmp/send.signed.psbt --dry-run
zinc-cli --agent psbt broadcast --psbt-file /tmp/send.signed.psbt
```

Policy gate:
- Require `safe_to_send: true` and `inscription_risk: "none"` (or `"low"` only when explicitly expected and verified).
- Stop and escalate to a human if `error.code` is `policy_blocked` or `spending_policy_blocked` (exit code `14`).
- Log `psbt_sha256` and `policy_reasons` in the agent's audit trail.

## 4) Audited Rune Transfer

Goal: Inspect Rune holdings and build/sign/broadcast an audited Rune transfer.

```bash
# 1. Live-sync and list Rune balances
zinc-cli --agent rune list --sync

# 2. Dry-run Rune transfer (runs live sync, SpendingPolicy, and Shield)
zinc-cli --agent rune send \
  --rune <rune_id_or_name> \
  --to <destination> \
  --amount <decimal_or_raw_u128> \
  --fee-rate <fee_rate> \
  --dry-run

# 3. Build PSBT, sign, and broadcast
zinc-cli --agent rune send \
  --rune <rune_id_or_name> \
  --to <destination> \
  --amount <decimal_or_raw_u128> \
  --fee-rate <fee_rate> \
  --out-file /tmp/rune.psbt

zinc-cli --agent psbt sign --psbt-file /tmp/rune.psbt --finalize --out-file /tmp/rune.signed.psbt
zinc-cli --agent psbt broadcast --psbt-file /tmp/rune.signed.psbt
```

Checks:
- Confirm `allow_protected_assets` is not set to `false` in `policy show` (Rune transfers intentionally move protected assets).
- Decimal `--amount` values (containing `.`) are scaled by exact Rune divisibility; integers without `.` are treated as raw `u128` base units.
- Verify `fee_sats`, `postage_sats`, `safe_to_send`, and `policy_reasons` in the `rune send` response before signing.

## 5) BIP-322 Ownership Proof & Offline Verification

Goal: Prove ownership of a wallet address or verify a counterparty's proof offline.

```bash
# Sign with an owned address (Seed profile required; exact UTF-8 message, never trimmed)
zinc-cli --agent message sign \
  --address <owned_address> \
  --message "Verify control for session 42"

# Verify offline (works even with no wallet profile configured)
zinc-cli --agent message verify \
  --address <address> \
  --message "Verify control for session 42" \
  --signature "<signature>"
```

Checks:
- Verify `valid: true` and confirm `address`, `network`, `scheme`, and `format` match expectations.
- Preserve exact whitespace in `--message`; `zinc-cli` never trims signed or verified messages.

## 6) Fund Account 1 from Account 0 (Dual Scheme)

Goal: Move BTC between accounts without touching Taproot inscriptions/Runes.

```bash
zinc-cli --agent account use --index 1
zinc-cli --agent address payment
zinc-cli --agent account use --index 0
zinc-cli --agent psbt create \
  --to <account1_payment_address> --amount-sats 1000 --fee-rate 1.5 --out-file /tmp/acct1.psbt
zinc-cli --agent psbt analyze --psbt-file /tmp/acct1.psbt
zinc-cli --agent psbt sign --psbt-file /tmp/acct1.psbt --finalize --out-file /tmp/acct1.signed.psbt
zinc-cli --agent psbt broadcast --psbt-file /tmp/acct1.signed.psbt
```

Verification:
- `wait tx-confirmed --txid <txid>` confirms inclusion
- `tx list` reflects the transfer on both accounts after `sync chain`
- account 1 balance increases by at least the send amount and no inscription/Rune burn warnings appear

## 7) Upgrading Legacy v1/v2 Profiles

Goal: Detect and migrate a legacy password vault cleanly.

If any command returns `error.code = "vault_migration_required"` (exit code `10`):

```bash
zinc-cli --agent wallet migrate
zinc-cli --agent wallet info
```

Verify `version: 3` and `vault_mode` (`password_kek`, `key_env`, or `key_file`) in `wallet info`.

## 8) Reliability, Correlation, and Structured Error Recovery

Chain multi-step runs with a shared correlation ID and structured stderr logs:

```bash
CID="agent-run-001"
zinc-cli --agent \
  --log-json \
  --correlation-id "$CID" \
  --network-timeout-secs 20 \
  --network-retries 2 \
  ... 2>>workflow.log
```

Error handling rules:
- Parse `error.type`, `error.code`, `error.retryable`, `error.retry_after_secs`, `error.hint`, and `error.exit_code` from `stdout`.
- Retry ONLY when `error.retryable == true` (for example, `network_timeout`, `ord_index_lag`, `ord_rate_limited`, `profile_locked`). Wait `retry_after_secs` when present, and reuse `--idempotency-key` on supported mutating commands (idempotency keys use SHA-256 request fingerprinting and automatically redact `phrase`, `words`, `wallet_phrase`, `mnemonic`, and raw signed `psbt` before persisting).
- Never retry blindly on `retryable: false` (`invalid_input`, `auth_failed`, `insufficient_funds`, `policy_blocked`, `spending_policy_blocked`, `capability_missing`, `profile_network_mismatch`, `esplora_conflict`). Surface `error.hint` to the operator.

## 9) Process-Isolated MCP Deployment (`--features mcp`)

Goal: Give an LLM agent tool access without exposing the vault key or wallet profile files to the agent's OS user.

1. Run `zinc-cli mcp serve` under a dedicated signing OS user (or container) that holds the wallet profile, vault key (`--vault-key-file`, mode `0600`), and optionally a root-owned `/etc/zinc-cli/policy.json` (`uid 0`, mode `0644`).
2. Connect the agent host to `zinc-cli mcp serve` over stdio JSON-RPC 2.0 (`initialize` -> `notifications/initialized` -> `tools/list` -> `tools/call`).
3. Every MCP tool call automatically enforces `agent = true`, `PolicyMode::Strict`, `SpendingPolicy`, and `ProfileLock`, and never writes non-JSON-RPC noise to `stdout`.

For remote human-approved signing over Nostr instead of a local hot signer, build with `--features linked-agents` and pair via `zinc-cli pair start` / `pair finish` and `zinc-cli intent send` / `intent wait-receipt`.
