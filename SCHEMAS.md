# zinc-cli JSON Schemas (v1.0)

In `--agent` mode, every CLI command emits exactly one JSON object to `stdout` (except opt-in `mcp serve`, which speaks newline-delimited JSON-RPC 2.0 over stdio).

For machine-generated JSON Schemas directly from the installed binary, run:

```bash
zinc-cli --agent schema
zinc-cli --agent schema "psbt create"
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
"idempotency": {
  "key": "send-0001",
  "replayed": false,
  "recorded_at_unix_ms": 1710000000014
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
- `balance`:
  - `total`, `spendable` (each `{ immature, trusted_pending, untrusted_pending, confirmed }`), `inscribed_sats` (`u64`)
- `utxo list`:
  - `utxos` (`UtxoItem[]` with `txid`, `vout`, `value_sats`, `address`, `keychain`, `wallet_role`, `confirmed`, `confirmations`, `is_inscribed`, `has_inscription`, `has_rare_sats`, `rare_sat_count`, `highest_rarity`, `rare_sats`, `inscription_ids`, `inscription_offsets`, `cardinal_salvageable_sats`, `runes`), `cached` (`bool`), `synced` (`bool`)
- `inscription list`:
  - `inscriptions` (`Inscription[]` from `zinc-core`, sorted newest-first)
- `rune list`:
  - `runes` (`RuneBalanceDisplay[]` from `zinc-core`), `cached` (`bool`), `synced` (`bool`)
- `tx list`:
  - `transactions` (`TxItem[]` from `zinc-core`)

## PSBT & Rune Transfer Commands

- `psbt create`:
  - `psbt` (`base64`), `psbt_sha256` (`hex`), `dry_run` (`bool`)
- `psbt analyze`:
  - `analysis` (`AnalysisResult` from Ordinal/Rune Shield), `safe_to_send` (`bool`), `inscription_risk` (`"none" | "low" | "medium" | "high" | "unknown"`), `policy_reasons` (`string[]`), `policy` (`{ safe_to_send, inscription_risk, reasons }`)
- `psbt sign`:
  - `psbt` (`base64`), `psbt_sha256` (`hex`), `dry_run` (`bool`), `safe_to_send` (`bool`), `inscription_risk` (`string`), `policy_reasons` (`string[]`), `analysis` (`AnalysisResult`)
- `psbt sign-batch`:
  - `entries` (`Array<{ id, psbt, psbt_sha256, safe_to_send, inscription_risk, policy_reasons }>`), `dry_run` (`bool`), `request_sha256` (`hex`)
- `psbt broadcast`:
  - `txid` (`string`), `psbt_sha256` (`hex`), `dry_run` (`bool`), `safe_to_send` (`bool`), `inscription_risk` (`string`), `policy_reasons` (`string[]`), `analysis` (`AnalysisResult`)
- `sale review` / `sale authorize`:
  - `psbt` (`base64`), `psbt_sha256` (`hex`), `dry_run` (`bool`), `sighash` (`u8`: `131` or `129`), `carrier_value_sats` (`u64`), `committed_owned_payment_sats` (`u64`), `minimum_proceeds_sats` (`u64`), `payment_exclusivity` (`string`), `future_fee_verified` (`bool`), `asset_destination_verified` (`bool`), `authorized_inputs` (`Array<{ input_index, outpoint, value_sats, sighash, signing_address, inscriptions, runes, conditions }>`), `lockbox` (`{ is_script_path, internal_key?, internal_key_owned_by_wallet, script_tree_fully_disclosed, disclosed_leaf_count, opaque_sibling_hashes, leaf_hashes }`), `review_id` (`string`), `request_sha256` (`hex`), `analysis` (`AnalysisResult`)
- `rune send`:
  - `psbt` (`base64`), `psbt_sha256` (`hex`), `dry_run` (`bool`), `safe_to_send` (`bool`), `inscription_risk` (`string`), `policy_reasons` (`string[]`), `analysis` (`AnalysisResult`), `rune_id` (`string`), `amount` (`string`, raw `u128` base units), `fee_sats` (`u64`), `vsize` (`u64`), `postage_sats` (`u64`), `intent` (`RuneTransferIntent`)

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
  - `schema_version` (`"1.0"`), `cli_version` (`string`), `filter` (`string | null`), `global_flags` (`SchemaArgInfo[]`), `commands` (`SchemaCommandInfo[]`), `error_codes` (`ErrorCodeInfo[]`), `schemas` (JSON Schema map for `SuccessEnvelope`, `ErrorEnvelope`, `ErrorResponseEnvelope`, `PsbtPolicy`, `SpendingPolicy`, `LoadedSpendingPolicy`, `BtcBalance`)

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

- **`--features mcp` (`mcp serve`):**
  - Newline-delimited JSON-RPC 2.0 over stdio (`protocolVersion: "2024-11-05"` or `"2025-03-26"`).
  - `tools/call` returns `{ content: [{ type: "text", text }], structuredContent, isError: bool }`, where `structuredContent` is the command payload on success or the `ErrorEnvelope` on error.
- **`--features linked-agents` (`pair` / `intent`):**
  - `pair start|finish|list|show|pause|resume|revoke` and `intent send|wait-receipt|fixture-generate|fixture-verify` emit structured JSON envelopes when compiled with `--features linked-agents`.
