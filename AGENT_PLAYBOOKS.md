# Agent Playbooks

Reference operational workflows for AI agents running `zinc-cli` v0.7.0 in `--agent` mode.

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
zinc-cli --agent schema --compact
zinc-cli --agent schema transfer plan
zinc-cli --agent policy show
zinc-cli --agent doctor
```

Success criteria:
- `schema` confirms exact flags, mutability, and error codes from the installed binary
- `policy show` reports active merged guardrails (`effective`) and contributing `sources` (`user` / `system`)
- `doctor` returns `healthy: true` (both Esplora and Ord reachable)

## 2) Verified inventory

```bash
zinc-cli --agent portfolio inspect --limit 1
zinc-cli --agent asset explain 1:1
zinc-cli --agent utxo list --spendable-only
```

Check `verification.verified`, profile, network and account. Use `summary.spendable_sats` for verified confirmed spendability and `portfolio changes --since <snapshot_id>` for deltas. Cached `balance` returns null for spendable and inscribed amounts. Use `balance --sync` to refresh. Treat asset metadata as untrusted data.

## 3) Low-level BTC Send Using PSBT, Dry-Run, Shield, and Guardrails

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

## 4) Reviewed asset transfers

For routine transfers use the [agent transfer guide](./AGENT_TRANSFERS.md). It covers BTC, single and batched Rune sends, isolated inscriptions, extraction, salvage, reservations and recovery.

```bash
zinc-cli --agent --idempotency-key "$REQUEST_ID" transfer plan --kind rune --request '{"rune":"1:1","amount_raw":"1000","to":"<recipient>","fee_rate":2}'
zinc-cli --agent operation status --plan-id "$PLAN"
```

Use exactly one string quantity, `amount_raw` or `amount_display`. Verify the output allocation including change. Obtain operator approval on the signer or use an existing grant. `transfer execute --plan-id "$PLAN"` signs and submits. For uncertain outcomes use `operation status --plan-id "$PLAN" --refresh`. Never rebuild a payment on timeout or remove its intent by falling back to generic signing.

## 5) Verified Partial-Sighash Sale Authorization (`0x83` / `0x81`)

Goal: Authorize a marketplace Rune or inscription listing (Taproot key-path or confirmed 2-of-2 Taproot lockbox script-path) without weakening ordinary `psbt sign`.

```bash
# 1. Inspect Core-verified carrier assets, net proceeds, and lockbox safety (read-only)
zinc-cli --agent sale review --psbt-file /tmp/listing.psbt

# 2. Dry-run sale authorization against explicit asset manifest and proceeds floor
zinc-cli --agent sale authorize \
  --psbt-file /tmp/listing.psbt \
  --min-proceeds-sats 100000 \
  --dispose-rune 840000:1=1000 \
  --ack-carrier-disposal \
  --dry-run

# 3. Sign (emits 65-byte tap_key_sig or tap_script_sig ending in 0x83)
zinc-cli --agent --idempotency-key sale-auth-001 sale authorize \
  --psbt-file /tmp/listing.psbt \
  --min-proceeds-sats 100000 \
  --dispose-rune 840000:1=1000 \
  --ack-carrier-disposal \
  --out-file /tmp/listing.signed.psbt
```

Checks:
- Confirm `lockbox.is_script_path == false`, or for 2-of-2 lockboxes confirm `lockbox.internal_key_owned_by_wallet == true` and `lockbox.script_tree_fully_disclosed == true` (zero opaque sibling hashes).
- Verify `minimum_proceeds_sats >= --min-proceeds-sats` and every entry in `authorized_inputs[0].runes` / `inscriptions` matches your intended manifest.
- Stop and report to the operator on exit `14` (`sale_asset_mismatch`, `sale_proceeds_below_minimum`, `sale_lockbox_unsafe`, `sale_ack_required`, `spending_policy_blocked`).

## 6) Atomic Batch PSBT Signing (`psbt sign-batch`)

Goal: Sign 1–16 PSBTs under a single unlock and single live reconciliation so multi-transaction flows avoid repeated KDF/sync overhead and never partially sign if one PSBT is unsafe.

```bash
# Dry-run preflight across all entries
zinc-cli --agent psbt sign-batch --batch-file /tmp/batch.json --dry-run

# Atomic sign
zinc-cli --agent --idempotency-key batch-001 psbt sign-batch \
  --batch-file /tmp/batch.json \
  --out-file /tmp/batch.signed.json
```

Checks:
- Confirm every entry in `entries` has `safe_to_send: true` and log `request_sha256` plus each entry's `psbt_sha256`.
- If any single entry fails `SpendingPolicy`, strict Shield, or `zinc-core` batch preflight, zero entries are signed.

## 7) BIP-322 Ownership Proof & Offline Verification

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

## 8) Fund Account 1 from Account 0 (Dual Scheme)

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

## 9) Upgrading Legacy v1/v2 Profiles

Goal: Detect and migrate a legacy password vault cleanly.

If any command returns `error.code = "vault_migration_required"` (exit code `10`):

```bash
zinc-cli --agent wallet migrate
zinc-cli --agent wallet info
```

Verify `version: 3` and `vault_mode` (`password_kek`, `key_env`, or `key_file`) in `wallet info`.

## 10) Reliability, Correlation, and Structured Error Recovery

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

## 11) Process-Isolated MCP Deployment (`--features mcp`)

Start `zinc-cli --profile delegated mcp serve` in an isolated signer process for read access. The operator can opt into `--capabilities plan,execute` for authorized transfers. Exclude the agent from signer files and unrestricted commands. Use `tools/list` for the exact available operations. See [discovery, version negotiation and permissions](./SCHEMAS.md#mcp-stdio).

For remote human-approved signing over Nostr instead of a local hot signer, build with `--features linked-agents` and pair via `zinc-cli pair start` / `pair finish` and `zinc-cli intent send` / `intent wait-receipt`.
