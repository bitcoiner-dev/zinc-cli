# zinc-cli Command Contract v1

Status: Implemented (`schema_version = "1.0"`, CLI v0.8.1)
Scope: Native CLI command contract for both human users and AI agents.

This document defines the active `v1` command contract. For runtime machine-generated schemas from the compiled binary, run `zinc-cli --agent schema` (or `zinc-cli --agent schema "<command>"`).

## 1) Design Goals

1. One wallet engine (`zinc-core`) and one command model for both humans and agents.
2. Stable machine-readable JSON envelopes in `--agent` mode.
3. Semantic process exit codes and typed, retry-aware error envelopes.
4. Safe-by-default agent operation (`--policy-mode strict`, fail-closed Ord verification, and unbypassable `SpendingPolicy` guardrails).

## 2) Execution Profiles

1. **Human profile**
   - Default output mode (`ZINC_CLI_OUTPUT=human`).
   - Styled terminal output (`--ascii` disables Unicode formatting).
   - `--policy-mode` defaults to `warn`.
2. **Agent profile**
   - Enabled via `--agent` or `ZINC_CLI_OUTPUT=agent`.
   - Emits exactly one JSON object on `stdout` per invocation (except `mcp serve`, which owns `stdout` exclusively for newline-delimited JSON-RPC 2.0 frames).
   - Forces ASCII mode and defaults `--policy-mode` to `strict`.
   - Non-JSON diagnostics are emitted only to `stderr`.

## 3) Global Flags & Configuration Precedence

Supported global flags (accepted before or after subcommands):

`--agent`, `--yes`, `--password-env`, `--password-stdin`, `--vault-key-env`, `--vault-key-file`, `--reveal`, `--data-dir`, `--profile`, `--network`, `--scheme`, `--payment-address-type`, `--esplora-url`, `--ord-url`, `--ascii`, `--correlation-id`, `--log-json`, `--idempotency-key`, `--network-timeout-secs`, `--network-retries`, `--policy-mode`

Strict precedence order:

`explicit CLI flag > ZINC_CLI_* env var > existing profile > global config (~/.zinc-cli/config.json) > built-in default`

Key defaults and validation rules:
- **Profile name:** default `default`; validated against `^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$` everywhere (profile paths, snapshots, idempotency cache, `config set profile`, `setup`).
- **Network:** default `bitcoin`; passing a `--network` that conflicts with an existing profile fails with `error.code = "profile_network_mismatch"` (exit code `10`).
- **Endpoints:** `--esplora-url` and `--ord-url` are persisted on `wallet init`/`import` and act as transient runtime overrides on existing profiles (never mutating the persisted profile).
- **Vault unlock:** `password_kek` uses `ZINC_WALLET_PASSWORD` (or `--password-env`/`--password-stdin`); external DEK uses `--vault-key-file` (`0600` enforced) or `--vault-key-env` (default `ZINC_WALLET_KEY` when no password source is supplied).
- **Reliability:** `--network-timeout-secs` defaults to `30` (must be `> 0`); `--network-retries` defaults to `0` (not applied around `psbt broadcast`, which uses `zinc-core` single-broadcast reconciliation).
- **Policy mode:** `--policy-mode` defaults to `strict` when `--agent` is set, and `warn` otherwise.

## 4) JSON Envelope

### Success

```json
{
  "ok": true,
  "schema_version": "1.0",
  "correlation_id": "zinc-...",
  "command": "wallet info",
  "meta": {
    "started_at_unix_ms": 1710000000000,
    "duration_ms": 42
  },
  "...": "command-specific fields"
}
```

### Error

```json
{
  "ok": false,
  "schema_version": "1.0",
  "correlation_id": "zinc-...",
  "command": "psbt sign",
  "meta": {
    "started_at_unix_ms": 1710000000000,
    "duration_ms": 42
  },
  "error": {
    "exit_code": 14,
    "type": "policy",
    "code": "spending_policy_blocked",
    "retryable": false,
    "retry_after_secs": 10,
    "hint": "Review active spending guardrails with 'zinc-cli policy show'. Spending policy limits cannot be bypassed with '--policy-mode warn'.",
    "message": "Policy error: spending policy blocked: ..."
  }
}
```

Envelope notes:
1. `retry_after_secs` and `hint` are omitted when `None`.
2. In `--agent` mode, `--help` and `--version` return `ok: true`, `error: null`, `help_text`, `command_list`, `global_flags`, and exit with code `0`.
3. Clients must ignore unknown fields for forward compatibility.

### Idempotency for Mutating Commands

1. On supported writes, `--idempotency-key <key>` claims a request under the profile lock before dispatch. Transfer fingerprints bind resolved request contents and wallet scope. An interrupted claim requires reconciliation.
2. Repeating the exact same mutating command and key replays the cached success result with `idempotency: { key, replayed: true, recorded_at_unix_ms }`.
3. Reusing the same key with a different payload returns `error.type = "invalid"` (exit code `2`).
4. Sensitive fields (`phrase`, `words`, `wallet_phrase`, `mnemonic`, and raw signed `psbt`) are redacted before persistence.

## 5) Exit Codes and Error Taxonomy

The process exit code always matches `error.exit_code` (in both `--agent` JSON and human modes).

| `error.type` | `exit_code` | `error.code` values | Retryable | Meaning |
|---|---:|---|---|---|
| `invalid` | `2` | `invalid_input`, `<dep>_protocol_rejected`, `<dep>_conflict` | `false` | Invalid CLI args, address, PSBT, payload, or upstream protocol rejection/conflict |
| `config` | `10` | `config_error`, `io_error`, `vault_migration_required`, `profile_locked`, `profile_network_mismatch`, `<dep>_wrong_network` | `false` (`true` for `profile_locked`) | Local profile/config/IO issue, legacy vault needing migration, active lock, or network mismatch |
| `auth` | `11` | `auth_failed` | `false` | Missing or incorrect wallet password, passphrase, or vault DEK |
| `network` | `12` | `network_error`, `network_timeout`, `<dep>_<category_or_upstream>` (e.g. `ord_index_lag`, `ord_rate_limited`, `esplora_timeout`) | `true` (broadcast: only `rate_limited`/`offline`/`unavailable`) | Remote Esplora/Ord/Electrum transport or backend failure |
| `insufficient_funds` | `13` | `insufficient_funds` | `false` | Confirmed spendable BTC or Rune balance insufficient |
| `policy` | `14` | `policy_blocked`, `spending_policy_blocked`, `input_reserved`, `approval_required`, `sale_asset_mismatch`, `sale_proceeds_below_minimum`, `sale_lockbox_unsafe`, `sale_ack_required`, `unconfirmed_change_envelope_capable`, `unconfirmed_change_witness_changed`, `unconfirmed_change_protected`, `unconfirmed_change_foreign_sats`, `unconfirmed_change_rune_route`, `unconfirmed_change_stale`, `unconfirmed_change_no_longer_pending`, `unconfirmed_change_unavailable` | `false` | Blocked by Ordinal/Rune Shield strict mode, `SpendingPolicy` guardrails, `sale authorize` safety gates, or unconfirmed-change provenance proofs |
| `not_found` | `15` | `not_found` | `false` | Requested profile, snapshot, Rune, owned address, or command schema not found |
| `capability` | `16` | `capability_missing` | `false` | Command requires a `Seed` profile; active profile is `Watch`-only |
| `internal` | `1` | `internal_error` | `false` | Unexpected internal error |

`<dep>` is one of `esplora`, `electrum`, or `ord` (mapped from `zinc-core`'s `BackendFailureV1`).

## 6) Shared Type Definitions

| Type | Values / Shape |
|---|---|
| `Network` | `bitcoin \| signet \| testnet \| regtest` |
| `Scheme` | `unified \| dual` |
| `PaymentAddressType` | `native \| nested \| legacy` |
| `ProfileMode` | `seed \| watch \| watch_address` |
| `VaultMode` | `password_kek \| key_env \| key_file` |
| `BtcBalance` | `{ immature: u64, trusted_pending: u64, untrusted_pending: u64, confirmed: u64 }` |
| `PsbtPolicy` | `{ safe_to_send: bool, inscription_risk: "none" \| "low" \| "medium" \| "high" \| "unknown", reasons: string[] }` |
| `SpendingPolicy` | `{ max_sats_per_tx?: u64, max_fee_sats?: u64, max_fee_rate_sat_vb?: f64, allow_broadcast?: bool, allow_protected_assets?: bool, allow_sale_authorization?: bool, min_sale_proceeds_sats?: u64, allowed_networks?: Network[], allowed_recipients?: string[] }` |

## 7) Command Contracts (Default Build)

### 7.1 `setup` & `config`
- `setup [--profile <name>] [--data-dir <path>] [--password-env <var>] [--default-network <net>] [--default-scheme <scheme>] [--default-payment-address-type <type>] [--default-esplora-url <url>] [--default-ord-url <url>] [--restore-mnemonic <phrase>] [--words <12|24>]`
  - Success: `config_saved`, `wizard_used`, `profile`, `data_dir`, `password_env`, `defaults`, `wallet`
- `config show`: returns persisted global config JSON object
- `config set <key> <value>`: returns `key`, `value`, `saved`
- `config unset <key>`: returns `key`, `was_set`, `saved`

### 7.2 `wallet`
- `wallet init [--words 12|24] [--network <net>] [--scheme <scheme>] [--payment-address-type <type>] [--passphrase-env <var> | --passphrase-stdin] [--overwrite]`
  - Success: `profile`, `version`, `network`, `scheme`, `payment_address_type`, `account_index`, `esplora_url`, `ord_url`, `bitcoin_cli`, `bitcoin_cli_args`, `vault_mode?`, `has_passphrase`, `phrase`, `words?` (`phrase` redacted and `words` omitted in `--agent` mode unless `--reveal` is set)
- `wallet import (--mnemonic <phrase> [--passphrase-env <var> | --passphrase-stdin] | --taproot-xpub <xpub> [--payment-xpub <xpub>] | --address <addr>) [--network <net>] [--scheme <scheme>] [--payment-address-type <type>] [--overwrite]`
  - Alias: `--xpub` for `--taproot-xpub`. `--address` requires `unified` scheme.
  - Success: `profile`, `network`, `scheme`, `payment_address_type`, `account_index`, `esplora_url`, `ord_url`, `vault_mode?`, `has_passphrase`, `imported`, `phrase?`
- `wallet info`
  - Success: `profile`, `version`, `network`, `scheme`, `payment_address_type`, `account_index`, `esplora_url`, `ord_url`, `bitcoin_cli`, `bitcoin_cli_args`, `vault_mode?`, `has_passphrase`, `has_persistence`, `has_inscriptions`, `has_sealed_ord_cache`, `updated_at_unix`
- `wallet reveal-mnemonic`
  - Success: `phrase`, `words` (Seed profile required)
- `wallet migrate`
  - Upgrades legacy v1/v2 password vault profile to Vault v3 (`PROFILE_VERSION = 3`).
  - Success: `profile`, `migrated`, `already_v3`, `previous_version`, `version`, `vault_mode`

### 7.3 `sync`, `address`, `balance`, `utxo`, `inscription`, `tx`
- `sync chain`: `events` (`string[]`)
- `sync ordinals`: `inscriptions` (`usize`), `ord_indexed_height` (`u32`), `sealed_cache_hit` (`bool`)
- `address taproot [--index N] [--new]`: `type` (`"taproot"`), `address`
- `address payment [--index N] [--new]`: `type` (`"payment"`), `address`
- `balance [--sync]` returns `total`, `cached`, `synced` and nullable `spendable`, `inscribed_sats`. Only live, verified reads report eligibility. `utxo list --spendable-only` always reconciles.
- `utxo list [--limit N] [--spendable-only] [--sync]`: `utxos` (`UtxoItem[]`), `cached` (`bool`), `synced` (`bool`); live-sync reads (`--sync` / `--spendable-only`) persist updated BDK and sealed Ord caches under a brief advisory lock so subsequent runs avoid redundant rescans
- `inscription list [--limit N]`: `inscriptions` (`Inscription[]`, newest-first)
- `tx list [--limit N]`: `transactions` (`TxItem[]`, fetched via `ActivityPager`)

### 7.4 `psbt`
- `psbt create --to <addr> --amount-sats <u64> --fee-rate <f64> [--out-file <path>] [--dry-run]`
  - Runs pre-flight `SpendingPolicy`, live Esplora + Ord reconciliation, post-build `SpendingPolicy` against exact fee/outputs.
  - Success: `psbt`, `psbt_sha256`, `dry_run`
- `psbt analyze (--psbt <b64> | --psbt-file <path> | --psbt-stdin) [--offline]`
  - Live Esplora + Ord reconciliation by default (persisting updated sync caches and auto-fetching missing `non_witness_utxo` prevouts from Esplora with txid and `witness_utxo` verification); `--offline` skips network sync.
  - Success: `analysis`, `safe_to_send`, `inscription_risk`, `policy_reasons`, `policy`
- `psbt sign (--psbt <b64> | --psbt-file <path> | --psbt-stdin) [--sign-inputs 0,1] [--sighash N] [--finalize] [--keep-derivation] [--allow-unconfirmed-change] [--allow-observed-foreign-witness] [--out-file <path>] [--dry-run]`
  - Seed profile required; runs live reconciliation, verified Esplora prevout auto-fetch, `SpendingPolicy` (excluding wallet-owned return/change outputs from external spend and recipient checks), and Ordinal/Rune Shield policy check before signing. Remains strictly `ALL/DEFAULT` on wallet-signed inputs. Strips wallet `bip32_derivation`, `tap_key_origins`, and matching global `xpub` entries from the signed PSBT by default for privacy (leaving foreign/unsigned inputs and Taproot script/internal-key fields intact); pass `--keep-derivation` to preserve them. `--dry-run` persists updated live-sync BDK/Ord caches under a brief advisory lock without signing or writing `--out-file`. Opt-in `--allow-unconfirmed-change` authorizes proven-clean unconfirmed wallet inputs via strict one-shot ancestor proofs; adding `--allow-observed-foreign-witness` (invalid without `--allow-unconfirmed-change`, exit `2`) additionally accepts verified observed foreign SegWit v0 / P2TR key-path ancestor witnesses, revalidated live right before signing and never promoted into global classification.
  - Success: `psbt`, `psbt_sha256`, `dry_run`, `safe_to_send`, `inscription_risk`, `policy_reasons`, `analysis`, `unconfirmed_change_authorizations?`
- `psbt sign-batch (--batch <json> | --batch-file <path> | --batch-stdin) [--keep-derivation] [--allow-unconfirmed-change] [--allow-observed-foreign-witness] [--out-file <path>] [--dry-run]`
  - Seed profile required; signs 1–16 PSBTs atomically under one unlock and one live reconciliation via `preflight_psbt_batch_plan` + `sign_psbt_batch` (or the `*_with_unconfirmed_change` equivalents when opted in). Resolves missing prevouts from deterministic earlier batch parents first (supporting split + purchase batches) then Esplora, runs `zinc-core`'s authenticated generic PSBT review for entries with foreign inputs or Rune mints, enforces `SpendingPolicy` and Shield checks on every entry before signing any entry, and strips wallet derivation metadata (`bip32_derivation`, `tap_key_origins`, matching global `xpub` entries) from each signed entry by default unless `--keep-derivation` is set. `--dry-run` persists updated live-sync BDK/Ord caches under a brief advisory lock without signing or writing `--out-file`.
  - Success: `entries` (`[{ id, psbt, psbt_sha256, safe_to_send, inscription_risk, policy_reasons }]`), `dry_run`, `request_sha256`, `unconfirmed_change_authorizations?`
- `psbt broadcast (--psbt <b64> | --psbt-file <path> | --psbt-stdin) [--dry-run]`
  - Seed profile required; runs live reconciliation, `SpendingPolicy` (`is_broadcast = true`), and Ordinal/Rune Shield check before broadcast. `--dry-run` returns deterministic extracted `txid` without broadcasting.
  - Success: `txid`, `psbt_sha256`, `dry_run`, `safe_to_send`, `inscription_risk`, `policy_reasons`, `analysis`

### 7.4b `sale`
- `sale review (--psbt <b64> | --psbt-file <path> | --psbt-stdin) [--sighash 131|129]`
  - Read-only (never signs; persists updated sync caches under a brief advisory lock). Auto-fills missing `tap_internal_key` on wallet-owned key-path P2TR inputs (indices `0..=20`; never on script-path lockboxes) and runs `zinc-core`'s verified `SignatureAuthorization` capture/resolve/apply pipeline plus Taproot lockbox safety inspection (wallet-owned `tap_internal_key` + complete script-tree disclosure).
  - Success: `psbt`, `psbt_sha256`, `dry_run` (`true`), `sighash`, `carrier_value_sats`, `committed_owned_payment_sats`, `minimum_proceeds_sats`, `payment_exclusivity`, `future_fee_verified`, `asset_destination_verified`, `authorized_inputs`, `lockbox`, `review_id`, `request_sha256`, `analysis`
- `sale authorize (--psbt <b64> | --psbt-file <path> | --psbt-stdin) --min-proceeds-sats <u64> [--dispose-rune <block:tx>=<raw_u128>]... [--dispose-inscription <id>]... [--ack-carrier-disposal] [--sighash 131|129] [--keep-derivation] [--out-file <path>] [--dry-run]`
  - Seed profile required. Enforces `SpendingPolicy.enforce_sale_authorization`, exact disposed-asset manifest matching (`sale_asset_mismatch`), minimum proceeds floor (`sale_proceeds_below_minimum`), Taproot lockbox safety (`sale_lockbox_unsafe`), and `--ack-carrier-disposal` (`sale_ack_required`) before returning a 65-byte partial-sighash Taproot key-path (`tap_key_sig`) or script-path (`tap_script_sig`) signature. Strips wallet `bip32_derivation`, `tap_key_origins`, and matching global `xpub` entries from the signed PSBT by default unless `--keep-derivation` is set.
  - Success: same payload fields as `sale review` with signed `psbt`, updated `psbt_sha256`, and `dry_run: false` (or `true` under `--dry-run`).

### 7.5 `rune`
- `rune list [--limit N] [--sync]`
  - Success: `runes` (`RuneBalanceDisplay[]`), `cached` (`bool`), `synced` (`bool`)
- `rune send --rune <rune_id_or_name> --to <addr> (--amount-raw <string> | --amount-display <string> | --amount <legacy>) --fee-rate <f64> [--out-file <path>] [--dry-run]`
  - Seed profile required; enforces `SpendingPolicy` (`touches_protected_assets = true`), fail-closed live reconciliation, and Ordinal/Rune Shield check.
  - Success: `psbt`, `psbt_sha256`, `dry_run`, `safe_to_send`, `inscription_risk`, `policy_reasons`, `analysis`, `rune_id`, `amount`, `fee_sats`, `vsize`, `postage_sats`, `intent`

### 7.6 `message`
- `message sign --address <addr> (--message <msg> | --message-stdin) [--format bare-base64|prefixed]`
  - Seed profile required; preserves exact UTF-8 bytes (never trimmed; `--message-stdin` reads raw stdin bytes verbatim and is mutually exclusive with `--message` and `--password-stdin`). Auto-selects `bip322-simple` (P2WPKH/P2TR) or `bip322-p2sh-p2wpkh` (P2SH; `bare-base64` only).
  - Success: `address`, `message`, `signature`, `scheme`, `format`, `network`
- `message verify --address <addr> (--message <msg> | --message-stdin) --signature <sig> [--format bare-base64|prefixed]`
  - Offline; requires no wallet profile. Infers network from `--network` -> matching profile -> address prefix, and auto-detects `smp` prefixed proofs.
  - Success: `valid`, `address`, `scheme`, `format`, `network`, `reason?`

### 7.7 `policy` & `schema`
- `policy show` (read-only, no wallet/lock): returns `effective` (`SpendingPolicy`) and `sources` (`[{ source, path, loaded, policy? }]`)
- `schema [command...]` (read-only, no wallet/lock): returns `schema_version`, `cli_version`, `filter`, `global_flags`, `commands`, `error_codes`, `schemas`

### 7.8 `account`, `wait`, `snapshot`, `lock`, `scenario`, `doctor`, `version`
- `account list [--count N]`: `accounts`
- `account use --index N`: `previous_account_index`, `account_index`, `taproot_address`, `payment_address?`
- `wait tx-confirmed --txid <id> [--timeout-secs 300] [--poll-secs 5]`: `txid`, `confirmation_time`, `confirmed`, `waited_secs`
- `wait balance --confirmed-at-least <u64> [--timeout-secs 300] [--poll-secs 5]`: `confirmed`, `confirmed_balance`, `target`, `waited_secs`
- `snapshot save --name <name> [--overwrite]`: `snapshot`
- `snapshot restore --name <name>`: `restored`
- `snapshot list`: `snapshots`
- `lock info`: `profile`, `lock_path`, `locked`, `owner_pid`, `created_at_unix`, `age_secs`
- `lock clear`: `profile`, `lock_path`, `cleared`
- `scenario mine [--blocks 1] [--address <addr>]`: `blocks`, `address`, `raw_output`
- `scenario fund [--amount-btc 1.0] [--address <addr>] [--mine-blocks 1]`: `address`, `amount_btc`, `txid`, `mine_blocks`, `mine_address`, `generated_blocks`
- `scenario reset [--remove-profile] [--remove-snapshots]`: `removed`
- `doctor`: `healthy`, `esplora_url`, `esplora_reachable`, `ord_url`, `ord_reachable`, `ord_indexing_height`, `ord_error`
- `version`: version string / metadata

### 7.9 Opt-In Features (Disabled in Default Builds)
- **`--features mcp`** enables scoped [MCP stdio](./SCHEMAS.md#mcp-stdio). Approval and grants require a trusted local operator.
- **`--features linked-agents`:** hidden `pair` (`start|finish|list|show|pause|resume|revoke`) and `intent` (`pair|send|wait-receipt|fixture-generate|fixture-verify`) subcommands for remote sign-intent pairing and approvals over Nostr.

## 8) Input Source, Stdin & Locking Rules

1. For `psbt analyze`, `psbt sign`, `psbt broadcast`, `sale review`, and `sale authorize`, exactly one of `--psbt`, `--psbt-file`, or `--psbt-stdin` is required. For `psbt sign-batch`, exactly one of `--batch`, `--batch-file`, or `--batch-stdin` is required.
2. `--password-stdin` cannot be combined with `--psbt-stdin`, `--batch-stdin`, `--message-stdin`, or `--passphrase-stdin`.
3. `--passphrase-env` cannot be combined with `--passphrase-stdin`, and neither is permitted on watch-only `wallet import`.
4. The profile advisory lock serializes transfer reservations, approval, grant changes, execution, status refresh, replay claims and bound MCP dispatch. A busy profile can return `profile_locked`. A process lock ends when the command returns. Transfer reservations persist across processes.

See [the 0.7 transfer contract](./AGENT_TRANSFERS.md) for request fields, receipts, grant limits and recovery. See [SCHEMAS.md](./SCHEMAS.md) for inventory and tool schemas.

## 9) Security & Policy Contract

1. Agents should always run with `--agent` (keeping `--policy-mode strict` enabled by default).
2. In `--policy-mode strict`, `psbt sign`, `psbt sign-batch`, `psbt broadcast`, and `rune send` fail closed with `error.type = "policy"`, `error.code = "policy_blocked"` (exit `14`) whenever `AnalysisResult` reports `Warn`/`Danger`, burned inscriptions/rare sats, Rune burn/cenotaph, or unverified indexer state (with foreign unselected `0x83` inputs tolerated in marketplace purchase PSBTs without relaxing wallet-input checks, and `RuneDefaultTransfer` without a Runestone permitted on `psbt sign` / `psbt sign-batch` when the first non-`OP_RETURN` output is verified wallet-owned while `RuneDefaultExternal` to any non-wallet output remains strictly blocked as `Danger`).
3. Signed PSBTs returned by `psbt sign`, `psbt sign-batch`, `sale authorize`, and `transfer execute --sign-only` have wallet `bip32_derivation`, `tap_key_origins`, and matching global `xpub` entries stripped by default for privacy (without touching foreign/unsigned inputs or Taproot script/internal-key fields); pass `--keep-derivation` on `psbt sign`, `psbt sign-batch`, or `sale authorize` (or `keep_derivation: true` on MCP `psbt_sign`, `psbt_sign_batch`, `sale_authorize`) to retain wallet derivation metadata.
4. `SpendingPolicy` (`<data_dir>/policy.json` merged strictest-wins with root-owned `/etc/zinc-cli/policy.json` on Unix) is enforced on `psbt create`, `psbt sign`, `psbt sign-batch`, `psbt broadcast`, `sale authorize`, and `rune send`, excludes wallet-owned return/change outputs from external `max_sats_per_tx` totals and `allowed_recipients` checks, and can **never** be bypassed with `--policy-mode warn` (`error.code = "spending_policy_blocked"`, exit `14`).
5. Partial-sighash listings (`0x83` / `0x81`) are accepted ONLY through `sale authorize` after `zinc-core` `SignatureAuthorization` verification, exact disposed-asset manifest matching, minimum proceeds floor checks, Taproot lockbox safety checks (wallet-owned `tap_internal_key` + full script-tree disclosure), and `--ack-carrier-disposal`.
6. User-writable `<data_dir>/policy.json` is an LLM-mistake guardrail; an adversarial enforcement boundary requires a root-owned `/etc/zinc-cli/policy.json` or process-isolated `mcp serve` under a separate OS user.
7. Structured `stderr` logs (`--log-json`) emit JSON lines with `event` (`command_start|command_finish|command_error`), `correlation_id`, `command`, `ts_unix_ms`, and outcome fields without affecting `stdout`.
