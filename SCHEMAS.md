# zinc-cli JSON Schemas (v1.0)

In `--agent` mode, every CLI command emits exactly one JSON object to `stdout` (except opt-in `mcp serve`, which speaks newline-delimited JSON-RPC 2.0 over stdio).

For machine-generated JSON Schemas directly from the installed binary, run:

```bash
zinc-cli --agent schema
zinc-cli --agent schema "psbt create"
zinc-cli --agent schema --compact "rune send"
```

For full contract semantics, see [COMMAND_CONTRACT_V1.md](./COMMAND_CONTRACT_V1.md). For task examples, see [USAGE.md](./USAGE.md).

## Envelopes

### Success Envelope

```json
{
  "ok": true,
  "schema_version": "1.0",
  "correlation_id": "zinc-...",
  "command": "wallet info",
  "meta": {
    "started_at_unix_ms": 1710000000000,
    "duration_ms": 14
  },
  "...": "command-specific fields"
}
```

When `--idempotency-key` is passed on a mutating command, success envelopes also include:

```json
{
  "idempotency": {
    "key": "send-0001",
    "replayed": false,
    "recorded_at_unix_ms": 1710000000014
  }
}
```

### Error Envelope

```json
{
  "ok": false,
  "schema_version": "1.0",
  "correlation_id": "zinc-...",
  "command": "psbt sign",
  "meta": {
    "started_at_unix_ms": 1710000000000,
    "duration_ms": 18
  },
  "error": {
    "exit_code": 14,
    "type": "invalid|config|auth|network|insufficient_funds|policy|not_found|capability|internal",
    "code": "policy_blocked",
    "retryable": false,
    "retry_after_secs": 10,
    "hint": "Inspect the transaction with 'zinc-cli psbt analyze' before retrying...",
    "message": "Policy error: ..."
  }
}
```

`retry_after_secs` and `hint` are optional and omitted when `null`.

## Wallet & Config Commands

- `setup`:
  - `config_saved` (`bool`), `wizard_used` (`bool`), `profile` (`string?`), `data_dir` (`string`), `password_env` (`string`), `defaults` (`{ network, scheme, esplora_url, ord_url }`), `wallet` (`object`)
- `config show`:
  - persisted global config JSON object (`profile`, `data_dir`, `password_env`, `network`, `scheme`, `payment_address_type`, `esplora_url`, `ord_url`, `ascii`)
- `config set`: `key`, `value`, `saved`
- `config unset`: `key`, `was_set`, `saved`
- `wallet init`:
  - `profile`, `version` (`3`), `network`, `scheme`, `payment_address_type`, `account_index`, `esplora_url`, `ord_url`, `bitcoin_cli`, `bitcoin_cli_args`, `vault_mode?` (`"password_kek" | "key_env" | "key_file"`), `has_passphrase` (`bool`), `phrase`, `words?`
  - `phrase` is redacted and `words` is omitted in `--agent` mode unless `--reveal` is set
- `wallet import`:
  - `profile`, `network`, `scheme`, `payment_address_type`, `account_index`, `esplora_url`, `ord_url`, `vault_mode?`, `has_passphrase` (`bool`), `imported` (`bool`), `phrase?` (`--reveal` only)
- `wallet info`:
  - `profile`, `version`, `network`, `scheme`, `payment_address_type`, `account_index`, `esplora_url`, `ord_url`, `bitcoin_cli`, `bitcoin_cli_args`, `vault_mode?`, `has_passphrase` (`bool`), `has_persistence` (`bool`), `has_inscriptions` (`bool`), `has_sealed_ord_cache` (`bool`), `updated_at_unix` (`u64`)
- `wallet reveal-mnemonic`:
  - `phrase` (`string`), `words` (`usize`)
- `wallet migrate`:
  - `profile`, `migrated` (`bool`), `already_v3` (`bool`), `previous_version` (`u32`), `version` (`u32`), `vault_mode` (`string`)

## Sync, Balances, UTXOs, Inscriptions, Runes & Transactions

- `sync chain`:
  - `events` (`string[]`)
- `sync ordinals`:
  - `inscriptions` (`usize`), `ord_indexed_height` (`u32`), `sealed_cache_hit` (`bool`)
- `address taproot` / `address payment`:
  - `type` (`"taproot" | "payment"`), `address` (`string`)
- `balance` returns `total`, `spendable`, `inscribed_sats`, `cached` and `synced`. Balance objects contain `immature`, `trusted_pending`, `untrusted_pending` and `confirmed` in sats. A cached read returns `null` for `spendable` and `inscribed_sats`. Use `--sync` for verified values. Only confirmed cardinal outputs count toward `spendable.confirmed`.
- `utxo list` returns `utxos`, `reserved_outpoints`, `cached` and `synced`. Rows use Core's camelCase fields such as `valueSats`, `hasRareSats`, `inscriptionIds` and `inscriptionOffsets`. Cached rows report `eligibility: "unknown"` and nullable protection fields. `--spendable-only` always reconciles live and filters to confirmed cardinal outputs; live `--sync` reads persist updated BDK and sealed Ord caches for subsequent calls.
- `inscription list` returns `inscriptions`, newest first from the local display cache.
- `rune list` returns `runes` (`RuneBalanceDisplay[]`), `cached` and `synced`.
- `rune sendable` returns `runes`, `cached`, `synced` and `ord_indexed_height`. Each row has `rune_id`, `divisibility`, `total`, `sendable`, `reserved`, `unconfirmed`, `held_with_inscriptions` and `held_with_rare_sats`. Unit quantities use raw integer strings.
- `tx list` returns `transactions` (`TxItem[]`).

## Transfer request discovery

`zinc-cli --agent schema transfer plan` provides `commands[0].request_schema`. Select the branch in `oneOf` by the requested kind. Pass that branch's `request` object as JSON to `--request` or as file contents to `--file`. The same six branches drive MCP input validation. The `--compact` projection omits full request and result schemas. Duplicate object keys are rejected before transfer planning or MCP dispatch.

## Verified inventory

Live inventory commands include a `verification` object with `profile`, `network`, `account_index`, `chain_height`, `ord_indexed_height`, `observed_at_unix`, `classified_outputs` and `verified`.

- `portfolio inspect` returns `snapshot_id`, `summary`, `runes`, `utxos` and `next_cursor`. The summary covers the whole inventory. Pass `next_cursor` to `--cursor` until it is null. A changed inventory requires a fresh first page.
- `portfolio changes --since <snapshot_id>` returns `since`, `snapshot_id`, `added`, `changed` and `removed`. Added and changed entries include carrier details. Removed entries are outpoint strings.
- `asset explain <id>` returns `id` and `carriers`. Carrier details include `outpoint`, `value_sats`, `cardinal_spendable`, `inscriptions`, `rare_sats`, `runes`, `blocked_reasons` and `next_actions`.
- `sat list` returns `sats`. `sat locate <number>` returns `sat` with `number`, `rarity`, `outpoint`, `offset`, `satpoint`, `inscription_ids`, `has_runes` and `value_sats`.
- `inscription send`, `inscription salvage` and `sat extract` return an unsigned `psbt`, `psbt_sha256`, `source`, `source_value_sats`, `fee_sats`, `dry_run`, `safe_to_send`, `analysis` and `intent`.

## Transfer and delegation receipts

- `transfer plan`, `transfer approve`, `transfer execute`, `transfer cancel` and `operation status` return a receipt containing `plan_id`, `review_hash`, `policy_hash`, `kind`, `profile`, `account_index`, `network`, `created_at_unix`, `expires_at_unix`, `state`, `next_action`, `inputs`, `outputs`, `fee_sats`, `intent`, `psbt_sha256`, `txid`, `conflict_txid` and `assets_match_index`. Transaction IDs and the indexed outcome can be null. A signed export is available only when authorized and requested via `--sign-only`, and strips wallet derivation metadata (`bip32_derivation`, `tap_key_origins`, matching global `xpub` entries) for privacy.
- `operation list` returns `operations`, an array of receipts. Reconcile a pending submission via `operation status --plan-id <id> --refresh` before another attempt. `unknown` means a transaction may have been submitted.
- `grant set`, `grant show` and `grant revoke` return `grant` (object or null), `active`, `network`, `account_index` and `used_and_reserved_24h` with `sats`, `fee_sats` and `runes_raw`. Grant administration and operator approval are CLI-only.

## PSBT & Rune Transfer Commands

- `psbt create`:
  - `psbt` (`base64`), `psbt_sha256` (`hex`), `dry_run` (`bool`)
- `psbt analyze`:
  - `analysis` (`AnalysisResult` from Ordinal/Rune Shield), `safe_to_send` (`bool`), `inscription_risk` (`"none" | "low" | "medium" | "high" | "unknown"`), `policy_reasons` (`string[]`), `policy` (`{ safe_to_send, inscription_risk, reasons }`)
  - Live mode (default, without `--offline`) persists updated sync caches and auto-fetches missing `non_witness_utxo` prevouts from Esplora with txid and `witness_utxo` verification.
- `psbt sign`:
  - `psbt` (`base64`), `psbt_sha256` (`hex`), `dry_run` (`bool`), `safe_to_send` (`bool`), `inscription_risk` (`string`), `policy_reasons` (`string[]`), `analysis` (`AnalysisResult`), optional `unconfirmed_change_authorizations` (`Array<{ anchor, value_sats, policy, parent_txid, parent_wtxid, ancestor_witnesses, used_observed_segwit_v0, used_observed_taproot_keypath, observed_foreign_witness, child_psbt_sha256 }>`, omitted when empty)
  - Auto-fetches missing `non_witness_utxo` prevouts from Esplora (failing closed on mismatch), excludes wallet-owned return/change outputs from `max_sats_per_tx` and `allowed_recipients`, permits wallet-owned `RuneDefaultTransfer` without a Runestone in strict mode (while keeping `RuneDefaultExternal` to non-wallet outputs strictly blocked as `Danger`), strips wallet `bip32_derivation`, `tap_key_origins`, and matching global `xpub` entries from the signed PSBT by default (opt in to keep via `--keep-derivation`), persists live-sync BDK/Ord caches under a brief advisory lock on `--dry-run`, and supports opt-in `--allow-unconfirmed-change` (strict) / `--allow-unconfirmed-change --allow-observed-foreign-witness` one-shot unconfirmed-change proofs without modifying global classification.
- `psbt sign-batch`:
  - `entries` (`Array<{ id, psbt, psbt_sha256, safe_to_send, inscription_risk, policy_reasons }>`), `dry_run` (`bool`), `request_sha256` (`hex`), optional `unconfirmed_change_authorizations` (same objects with `entry_id`, omitted when empty)
  - Resolves missing prevouts from earlier deterministic batch entries first (enabling split + purchase batches) then Esplora, runs authenticated generic PSBT review for entries with foreign inputs or Rune mints, permits wallet-owned `RuneDefaultTransfer` without a Runestone in strict mode (while keeping `RuneDefaultExternal` blocked as `Danger`), strips wallet derivation metadata by default unless `--keep-derivation` is set, persists live-sync BDK/Ord caches under a brief advisory lock on `--dry-run`, and supports opt-in one-shot unconfirmed-change proofs per entry.
- `psbt broadcast`:
  - `txid` (`string`), `psbt_sha256` (`hex`), `dry_run` (`bool`), `safe_to_send` (`bool`), `inscription_risk` (`string`), `policy_reasons` (`string[]`), `analysis` (`AnalysisResult`)
- `sale review` / `sale authorize`:
  - `psbt` (`base64`), `psbt_sha256` (`hex`), `dry_run` (`bool`), `sighash` (`u8`: `131` or `129`), `carrier_value_sats` (`u64`), `committed_owned_payment_sats` (`u64`), `minimum_proceeds_sats` (`u64`), `payment_exclusivity` (`string`), `future_fee_verified` (`bool`), `asset_destination_verified` (`bool`), `authorized_inputs` (`Array<{ input_index, outpoint, value_sats, sighash, signing_address, inscriptions, runes, conditions }>`), `lockbox` (`{ is_script_path, internal_key?, internal_key_owned_by_wallet, script_tree_fully_disclosed, disclosed_leaf_count, opaque_sibling_hashes, leaf_hashes }`), `review_id` (`string`), `request_sha256` (`hex`), `analysis` (`AnalysisResult`)
  - Missing `tap_internal_key` is auto-filled for wallet-owned key-path P2TR inputs (indices `0..=20`); script-path lockbox inputs always require an explicit `tap_internal_key`. `sale authorize` strips wallet `bip32_derivation`, `tap_key_origins`, and matching global `xpub` entries from signed PSBTs by default unless `--keep-derivation` is set.
- `rune send`:
  - `psbt` (`base64`), `psbt_sha256` (`hex`), `dry_run` (`bool`), `safe_to_send` (`bool`), `inscription_risk` (`string`), `policy_reasons` (`string[]`), `analysis` (`AnalysisResult`), `rune_id` (`string`), `amount` (`string`, raw `u128` base units), `fee_sats` (`u64`), `vsize` (`u64`), `postage_sats` (`u64`), `intent` (`RuneTransferIntent`), `amount_raw` (string), `amount_display` (string or null), `divisibility` (integer or null)
- `rune send-batch` returns the same transaction fields with a batch intent and a `transfers` array replacing the per-Rune fields. Each entry identifies `rune_id`, `amount_raw`, `amount_display`, `divisibility` and `recipient_vout`. For both commands prefer an explicit `amount_raw` or `amount_display` string and avoid floating point conversions.

Input modes for `psbt analyze|sign|broadcast` and `sale review|authorize` (exactly one required):
- `--psbt <base64>`
- `--psbt-file <path>`
- `--psbt-stdin` (cannot be combined with `--password-stdin`)

Input modes for `psbt sign-batch` (exactly one required):
- `--batch <json>`
- `--batch-file <path>`
- `--batch-stdin` (cannot be combined with `--password-stdin`)

## Message Signing (BIP-322 Simple)

- `message sign`:
  - `address` (`string`), `message` (`string`), `signature` (`string`), `scheme` (`"bip322-simple" | "bip322-p2sh-p2wpkh"`), `format` (`"bare-base64" | "prefixed"`), `network` (`string`)
- `message verify`:
  - `valid` (`bool`), `address` (`string`), `scheme` (`string`), `format` (`string`), `network` (`string`), `reason?` (`string`, present when `valid == false`)

## Policy & Introspection

- `policy show`:
  - `effective`: `SpendingPolicy` (`max_sats_per_tx?`, `max_fee_sats?`, `max_fee_rate_sat_vb?`, `allow_broadcast?`, `allow_protected_assets?`, `allow_sale_authorization?`, `min_sale_proceeds_sats?`, `allowed_networks?`, `allowed_recipients?`)
  - `sources`: array of `{ source: "user" | "system", path: string, loaded: bool, policy?: SpendingPolicy }`
- `schema [command...]`:
  - `schema_version` (`"1.0"`), `cli_version` (`string`), `filter` (`string | null`), `global_flags` (`SchemaArgInfo[]`), `commands` (`SchemaCommandInfo[]`), `error_codes` (`ErrorCodeInfo[]`, including exit-`14` `sale_*` and `unconfirmed_change_*` policy sub-codes), `schemas` (JSON Schema map for `SuccessEnvelope`, `ErrorEnvelope`, `ErrorResponseEnvelope`, `PsbtPolicy`, `SpendingPolicy`, `LoadedSpendingPolicy`, `BtcBalance`)

The full form supplies `result_schema` for wallet tools and optional `effects` for flag-dependent behavior. `schema --compact` omits global flags, shared definitions, error tables and payload schemas. It keeps command arguments and effect descriptions.

## Account, Wait, Snapshot, Lock, Scenario & Doctor

- `account list`: `accounts`
- `account use`: `previous_account_index`, `account_index`, `taproot_address`, `payment_address?`
- `wait tx-confirmed`: `txid`, `confirmation_time`, `confirmed`, `waited_secs`
- `wait balance`: `confirmed`, `confirmed_balance`, `target`, `waited_secs`
- `snapshot save`: `snapshot`
- `snapshot restore`: `restored`
- `snapshot list`: `snapshots`
- `lock info`: `profile`, `lock_path`, `locked`, `owner_pid`, `created_at_unix`, `age_secs`
- `lock clear`: `profile`, `lock_path`, `cleared`
- `scenario mine`: `blocks`, `address`, `raw_output`
- `scenario fund`: `address`, `amount_btc`, `txid`, `mine_blocks`, `mine_address`, `generated_blocks`
- `scenario reset`: `removed` (`string[]`)
- `doctor`: `healthy`, `esplora_url`, `esplora_reachable`, `ord_url`, `ord_reachable`, `ord_indexing_height`, `ord_error`

## Opt-In Features

### MCP stdio

Install with `--features mcp`. The launcher selects the profile and capabilities. Start with a watch-only profile for inspection.

```sh
zinc-cli --profile observer mcp serve
zinc-cli --profile delegated --network signet mcp serve --account-index 0 --capabilities plan,execute
```

The second example authorizes requests to the transfer workflow. The agent still needs an independently approved plan or an applicable spending grant. Use an isolated signer process with separate filesystem permissions and credentials. A client with direct wallet or shell access as the signer can run CLI commands outside the MCP permissions.

| Capability | Additional operations |
|---|---|
| `read` (always enabled) | Inspect holdings and receipts, look up existing addresses, review sales and PSBTs, verify messages and inspect policy. Live reads may contact configured services and cache inventory. |
| `plan` | Advance addresses, sync caches, preview unsigned transfers, reserve or cancel plans and refresh status. |
| `execute` | Execute an authorized plan and submit it without exporting a signed PSBT. Also permits status refresh. |
| `sign` | Sign arbitrary policy-compliant PSBTs and batches (wallet derivation metadata stripped by default; pass optional `keep_derivation: true` on `psbt_sign` / `psbt_sign_batch` to retain it). Allows `transfer_execute` with `sign_only: true`. |
| `broadcast` | Broadcast a finalized PSBT. Combined with `sign`, permits plan submission. |
| `message` | Sign BIP-322 proofs. |
| `sale` | Authorize partial-signature disposal of verified assets (wallet derivation metadata stripped by default; pass optional `keep_derivation: true` on `sale_authorize` to retain it). |

The server binds the selected profile, network and active account on startup. The optional `profile` argument asserts this profile. Switching accounts or replacing the wallet requires a server restart. No tool can grant its own capabilities, authorize a plan for the operator, select arbitrary files, or lower strict policy. Treat asset names and metadata as untrusted input.

Use newline-delimited JSON-RPC 2.0 on stdio. For [modern discovery](https://modelcontextprotocol.io/specification/2026-07-28/basic/versioning), put the version and client capabilities in `params._meta` on every request, including direct calls. Optional `io.modelcontextprotocol/clientInfo` supplies a name and version.

```json
{"jsonrpc":"2.0","id":1,"method":"server/discover","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}}}
```

Modern responses include `resultType: "complete"`. Error `-32022` names the supported and requested versions. Legacy clients initialize the process with `initialize` using `2025-11-25`, `2025-06-18`, `2025-03-26` or `2024-11-05`, followed by `notifications/initialized`.

`tools/list` returns the permitted tools, conditional input fields, output schemas and effect hints. Most names replace CLI spaces and hyphens with underscores. Monetary quantities for Runes are strings. For example, use these `tools/call` parameters after legacy initialization on a server with `plan` enabled.

```json
{
  "name": "transfer_plan",
  "arguments": {
    "kind": "rune",
    "request": {
      "rune": "1:1",
      "amount_display": "10",
      "to": "<recipient>",
      "fee_rate": 2
    },
    "idempotency_key": "intent-001"
  }
}
```

Only pass `idempotency_key` on tools that advertise it. Reuse the same key with the same request when reconciling retries. After a lost response use `operation_list` and `operation_status` before planning again. Signed PSBTs are redacted in replay receipts.

`tools/call` returns `content`, `structuredContent` and `isError`. Read the structured result as a command payload on success or an `ErrorEnvelope` on tool failure. A JSON-RPC `-32602` error indicates an invalid or unavailable call. Unknown arguments are rejected. Each stdio process accepts up to 120 tool calls per rolling minute. On `rate_limited` wait for `retry_after_secs` before retrying. The server omits node arguments and endpoint URLs from `wallet_info` and `doctor`, and local source paths from `policy_show`.

### Linked agents

- **`--features linked-agents` (`pair` / `intent`):**
  - `pair start|finish|list|show|pause|resume|revoke` and `intent send|wait-receipt|fixture-generate|fixture-verify` emit structured JSON envelopes when compiled with `--features linked-agents`.
