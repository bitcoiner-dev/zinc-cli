# zinc-cli Usage (Human + Agent)

This guide is task-oriented for `zinc-cli` v0.8.1. For formal response contracts and field schemas, see [COMMAND_CONTRACT_V1.md](./COMMAND_CONTRACT_V1.md) and [SCHEMAS.md](./SCHEMAS.md). For AI agent instructions, see [SKILL.md](./SKILL.md).

## 1) Command Shape & Global Flags

Global flags can appear before or after command tokens:

```bash
zinc-cli [global flags] <command> [command flags]
```

Global flags:

- `--agent` machine-readable JSON output mode (defaults `--policy-mode` to `strict` and enables ASCII mode)
- `--yes` skip confirmation prompts
- `--password-env <ENV_NAME>` environment variable holding wallet password (default: `ZINC_WALLET_PASSWORD`)
- `--password-stdin` read wallet password from stdin (mutually exclusive with `--psbt-stdin`, `--batch-stdin`, `--message-stdin`, and `--passphrase-stdin`)
- `--vault-key-env <ENV_NAME>` environment variable holding a 32-byte (64-hex-char) v3 vault DEK (default when no password source is set: `ZINC_WALLET_KEY`)
- `--vault-key-file <PATH>` path to a `0600` file holding a 32-byte (64-hex-char) v3 vault DEK (created on init/import if missing)
- `--reveal` include mnemonic fields in `--agent` output and on `wallet import`
- `--data-dir <PATH>` override wallet data root
- `--profile <NAME>` select profile (default: `default`; must match `^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$`)
- `--network <bitcoin|signet|testnet|regtest>` override network (default: `bitcoin`; conflicting `--network` on an existing profile is rejected with `profile_network_mismatch`)
- `--scheme <unified|dual>` override address scheme (default: `dual`)
- `--payment-address-type <native|nested|legacy>` override payment address branch (default: `native`)
- `--esplora-url <URL>` override Esplora API URL (persisted on `wallet init`/`import`; transient at runtime on existing profiles)
- `--ord-url <URL>` override Ordinals indexer URL (persisted on `wallet init`/`import`; transient at runtime on existing profiles)
- `--ascii` force ASCII table/output formatting
- `--correlation-id <ID>` stable workflow/request identifier (auto-generated if omitted)
- `--log-json` emit structured lifecycle events to `stderr` (`command_start`, `command_finish`, `command_error`)
- `--idempotency-key <KEY>` replay-safe deduplication for mutating commands (SHA-256 request fingerprinting; redacts sensitive fields before caching)
- `--network-timeout-secs <N>` timeout for remote calls in seconds (default: `30`, must be `> 0`)
- `--network-retries <N>` retry count for transient network failures/timeouts (default: `0`; not applied around `psbt broadcast` because `zinc-core` performs single-broadcast reconciliation)
- `--policy-mode <warn|strict>` Ordinal/Rune Shield policy behavior (defaults to `strict` in `--agent` mode, `warn` in human mode; never bypasses `SpendingPolicy`)

Environment variables:

- `ZINC_WALLET_PASSWORD` (default password env)
- `ZINC_WALLET_KEY` (default external v3 DEK env when no password source is configured)
- `ZINC_CLI_OUTPUT` (`human|agent`)
- `ZINC_CLI_PROFILE`
- `ZINC_CLI_DATA_DIR`
- `ZINC_CLI_PASSWORD_ENV`
- `ZINC_CLI_VAULT_KEY_ENV`
- `ZINC_CLI_VAULT_KEY_FILE`
- `ZINC_CLI_NETWORK`
- `ZINC_CLI_SCHEME`
- `ZINC_CLI_PAYMENT_ADDRESS_TYPE` (fallback: `ZINC_PAYMENT_ADDRESS_TYPE`)
- `ZINC_CLI_ESPLORA_URL`
- `ZINC_CLI_ORD_URL`
- `ZINC_CLI_ASCII` (`1|true|yes|on`)
- `ZINC_CLI_CORRELATION_ID`
- `ZINC_CLI_LOG_JSON` (`1|true|yes|on`)
- `ZINC_CLI_IDEMPOTENCY_KEY`
- `ZINC_CLI_NETWORK_TIMEOUT_SECS`
- `ZINC_CLI_NETWORK_RETRIES`
- `ZINC_CLI_POLICY_MODE` (`warn|strict`)

Configuration precedence (highest to lowest):

1. Explicit CLI flag
2. `ZINC_CLI_*` environment variable
3. Existing profile settings (for `network`, `scheme`, `payment_address_type`, `esplora_url`, `ord_url`)
4. Global persisted config (`~/.zinc-cli/config.json`)
5. Built-in defaults

Default network endpoints:

| Network | Default Esplora URL | Default Ord URL |
|---|---|---|
| `bitcoin` (default) | `https://esplora.zincwallet.app` | `https://ord.zincwallet.app` |
| `signet` | `https://esplora-signet.zincwallet.app` | `https://ord-signet.zincwallet.app` |
| `testnet` | `https://blockstream.info/testnet/api` | `https://testnet.ordinals.com` |
| `regtest` | `https://esplora-regtest.zincwallet.app` | `https://ord-regtest.zincwallet.app` |

Inspect or update persisted config defaults:

```bash
zinc-cli --agent config show
zinc-cli setup --profile bot-a --data-dir /var/lib/zinc --password-env BOT_PASS --default-network signet
zinc-cli config set network signet
zinc-cli config set scheme dual
zinc-cli config set payment-address-type native
zinc-cli config unset ord-url
```

Supported `config set`/`unset` keys: `profile`, `data-dir`, `password-env`, `network`, `scheme`, `payment-address-type`, `esplora-url`, `ord-url`, `ascii`.

## 2) Wallet Setup, Vault v3 & Passphrases

### Password-wrapped v3 vault (default)

```bash
export ZINC_WALLET_PASSWORD='your-wallet-password'
zinc-cli wallet init --network signet --overwrite
zinc-cli wallet init --network signet --words 24 --payment-address-type nested --overwrite
```

### Fast external DEK vault (recommended for headless agents)

Use a 32-byte (64-hex-char) key via environment variable or a `0600` file to avoid Argon2id KDF overhead on every CLI invocation:

```bash
# Auto-creates a 0600 key file if missing
zinc-cli --agent --vault-key-file /var/lib/zinc/bot-a.key \
  wallet init --profile bot-a --network signet --overwrite

# Or supply a 64-hex-char key via env
export ZINC_WALLET_KEY='<64-hex-chars>'
zinc-cli --agent wallet init --profile bot-b --network signet --overwrite
```

### Optional BIP-39 passphrase

Passphrases are validated by `zinc-core` and preserved verbatim (never trimmed; `--passphrase-stdin` strips only a single trailing `\r\n` or `\n`). Passphrases apply to Seed profiles only:

```bash
export MY_BIP39_PASSPHRASE='exact passphrase text'
zinc-cli --agent wallet init --network signet --passphrase-env MY_BIP39_PASSPHRASE --overwrite

printf '%s\n' 'exact passphrase text' | \
  zinc-cli --agent wallet import --mnemonic "your twelve word mnemonic ..." \
  --network signet --passphrase-stdin --overwrite
```

`--passphrase-stdin` cannot be combined with `--passphrase-env` or `--password-stdin`.

### Import watch-only wallets (recommended when signing is not needed)

```bash
# Watch-only xpubs (Taproot + Payment)
zinc-cli wallet import --taproot-xpub "xpub..." --payment-xpub "xpub..." --network signet --overwrite

# Watch-only single address (unified scheme only)
zinc-cli wallet import --address "tb1p..." --network signet --overwrite
```

### Inspect, reveal, or migrate legacy vaults

```bash
zinc-cli wallet info
zinc-cli --yes --agent wallet reveal-mnemonic

# Upgrade a legacy v1/v2 password vault to v3
zinc-cli --agent wallet migrate
```

## 3) Sync, Balances, UTXOs, Inscriptions, and Runes

```bash
zinc-cli portfolio inspect --limit 1
zinc-cli balance --sync
zinc-cli utxo list --spendable-only --sync
zinc-cli inscription list --limit 25
zinc-cli rune list --sync
zinc-cli tx list --limit 20
zinc-cli address taproot
zinc-cli address payment
```

Notes:
- `sync ordinals` performs live Esplora + Ord reconciliation and persists an authenticated sealed Ord details cache encrypted with a dedicated per-profile `<profile>.ordkey` (`0600`).
- `utxo list` and `rune list` read local cached state by default (`cached: true, synced: false`) and run live reconciliation when `--sync` is passed. Live-sync reads and dry runs (`utxo list --sync`, `balance --sync`, `rune list --sync`, `portfolio`, live `psbt analyze`, `psbt sign --dry-run`, `psbt sign-batch --dry-run`, `sale review`) persist updated BDK and sealed Ord caches under a brief advisory lock so subsequent reads and signing runs avoid redundant full rescans.
- `utxo list --spendable-only` automatically verifies confirmed and unreserved cardinal outputs. Offline `balance` reports null spendability.

## 4) Agent Mode & Runtime Schema Introspection

Run with `--agent` (or `ZINC_CLI_OUTPUT=agent`) and parse `stdout` as a single JSON object:

```bash
zinc-cli --agent wallet info
zinc-cli --agent schema
zinc-cli --agent schema "psbt create"
zinc-cli --agent schema rune
```

Bash error handling pattern using semantic exit codes and structured error fields:

```bash
out="$(zinc-cli --agent wallet info)"
code=$?
if [ "$code" -ne 0 ]; then
  printf '%s\n' "$out" | jq -r '.error | "\(.type)/\(.code) (retryable=\(.retryable)): \(.message)"' >&2
  exit "$code"
fi
```

## 5) Audited PSBT Flow (BTC Transfers)

```bash
# 1. Dry-run preview (no files written, no state persisted)
zinc-cli --agent psbt create \
  --to <address> --amount-sats 10000 --fee-rate 2.5 --dry-run

# 2. Build unsigned PSBT
zinc-cli --agent psbt create \
  --to <address> --amount-sats 10000 --fee-rate 2.5 --out-file /tmp/send.psbt

# 3. Analyze with Ordinal/Rune Shield (live verification by default; --offline skips network)
zinc-cli --agent psbt analyze --psbt-file /tmp/send.psbt
zinc-cli --agent psbt analyze --psbt-file /tmp/send.psbt --offline

# 4. Sign & finalize (strict Shield + SpendingPolicy enforced by default in --agent mode)
zinc-cli --agent psbt sign --psbt-file /tmp/send.psbt --finalize --dry-run
zinc-cli --agent psbt sign \
  --psbt-file /tmp/send.psbt --finalize --out-file /tmp/send.signed.psbt

# 5. Preview deterministic txid, then broadcast
zinc-cli --agent psbt broadcast --psbt-file /tmp/send.signed.psbt --dry-run
zinc-cli --agent psbt broadcast --psbt-file /tmp/send.signed.psbt
```

Rules:
- For `psbt analyze|sign|broadcast`, provide exactly one of `--psbt`, `--psbt-file`, or `--psbt-stdin`.
- `--password-stdin` cannot be combined with `--psbt-stdin` or `--batch-stdin`.
- `--fee-rate` supports fractional `sat/vB` values (`f64`).
- Live `psbt analyze`, `psbt sign`, and `psbt sign-batch` auto-fetch missing `non_witness_utxo` prevouts from Esplora and verify txid and `witness_utxo` equality, failing closed (`invalid_input`) on any mismatch.
- `psbt sign --dry-run` and `psbt sign-batch --dry-run` persist freshly synced BDK/Ord caches under a brief advisory lock without signing or writing `--out-file`.
- For privacy, `psbt sign` and `psbt sign-batch` strip wallet `bip32_derivation`, `tap_key_origins`, and matching global `xpub` entries from signed PSBTs by default (leaving foreign/unsigned inputs and Taproot script/internal-key fields intact). Pass `--keep-derivation` if a downstream tool explicitly requires wallet derivation paths or master key fingerprints.
- In `--policy-mode strict`, `RuneDefaultTransfer` (no Runestone) is permitted on `psbt sign` and `psbt sign-batch` when the first non-`OP_RETURN` output is verified wallet-owned; `RuneDefaultExternal` (routing default Runes to any non-wallet output) remains strictly blocked as `Danger`.

### Atomic Batch Signing (`psbt sign-batch`)

Sign 1–16 PSBTs atomically under a single vault unlock and single live Esplora/Ord sync:

```bash
# Batch JSON: array of entries (or { "entries": [...] })
cat <<'EOF' > /tmp/batch.json
[
  { "id": "tx-1", "psbt": "<base64-psbt-1>", "sign_inputs": [0], "finalize": true },
  { "id": "tx-2", "psbt": "<base64-psbt-2>", "sign_inputs": [0], "finalize": false }
]
EOF

zinc-cli --agent psbt sign-batch --batch-file /tmp/batch.json --dry-run
zinc-cli --agent psbt sign-batch --batch-file /tmp/batch.json --out-file /tmp/batch.signed.json
```

For entries with foreign inputs (such as marketplace purchases or 2-entry split + purchase batches), `psbt sign-batch` resolves earlier batch parent prevouts locally before falling back to Esplora and runs `zinc-core`'s authenticated generic PSBT review automatically. If any entry violates `SpendingPolicy`, Ordinal/Rune Shield strict mode, or `zinc-core` batch preflight, the command aborts atomically and signs zero entries.

### Spending Proven-Clean Unconfirmed Wallet Change (`--allow-unconfirmed-change`)

By default, `psbt sign` and `psbt sign-batch` refuse to spend unconfirmed wallet UTXOs. To spend unconfirmed wallet change (e.g., from a mempool split or a prior unconfirmed marketplace purchase) while preserving strict global classification:

```bash
# Strict ancestor proofs only (wallet-only splits or strict CPFP foreign inputs)
zinc-cli --agent psbt sign --psbt-file /tmp/child.psbt --allow-unconfirmed-change --dry-run
zinc-cli --agent psbt sign --psbt-file /tmp/child.psbt --allow-unconfirmed-change --finalize

# Also accept verified observed foreign SegWit v0 / P2TR key-path witnesses on unconfirmed ancestors
zinc-cli --agent psbt sign \
  --psbt-file /tmp/purchase2.psbt --sign-inputs 1 \
  --allow-unconfirmed-change --allow-observed-foreign-witness

zinc-cli --agent psbt sign-batch \
  --batch-file /tmp/batch.json \
  --allow-unconfirmed-change --allow-observed-foreign-witness
```

- `--allow-unconfirmed-change` alone refuses foreign P2WPKH or P2TR key-path ancestors (`unconfirmed_change_envelope_capable`).
- `--allow-observed-foreign-witness` requires `--allow-unconfirmed-change` (fails with exit `2` alone) and explicitly accepts conditional observed-witness evidence for foreign SegWit v0 / P2TR key-path inputs (observed Tapscript envelopes and Rune/rare-sat/inscription routes into change remain refused under all policies).
- Authorizations are live-revalidated against Esplora immediately before signing, consumed once, surfaced under `unconfirmed_change_authorizations`, and never promoted into global `classified_outpoints` or ordinary coin selection.

## 5b) Verified Sale Authorization (`sale review` & `sale authorize`)

Ordinary `psbt sign` and `--policy-mode strict` remain strictly `ALL/DEFAULT` for wallet-signed inputs. For verified partial-sighash (`0x83` `SIGHASH_SINGLE|ANYONECANPAY` or `0x81` `SIGHASH_ALL|ANYONECANPAY`) Rune or inscription listings—both Taproot key-path and confirmed 2-of-2 Taproot lockbox script-path—use `sale review` and `sale authorize`:

```bash
# 1. Review Core-verified carrier assets, committed proceeds, and lockbox safety (read-only)
zinc-cli --agent sale review --psbt-file /tmp/listing.psbt

# 2. Preview authorization without signing
zinc-cli --agent sale authorize \
  --psbt-file /tmp/listing.psbt \
  --min-proceeds-sats 100000 \
  --dispose-rune 840000:1=1000 \
  --ack-carrier-disposal \
  --dry-run

# 3. Authorize and write signed PSBT (65-byte tap_key_sig or tap_script_sig ending in 0x83)
zinc-cli --agent sale authorize \
  --psbt-file /tmp/listing.psbt \
  --min-proceeds-sats 100000 \
  --dispose-rune 840000:1=1000 \
  --ack-carrier-disposal \
  --out-file /tmp/listing.signed.psbt
```

Guardrails enforced on `sale authorize`:
- `--min-proceeds-sats <u64>` is required and compared against Core-verified minimum net proceeds (`committed_owned_payment_sats - carrier_value_sats`).
- `--dispose-rune <block:tx>=<raw_u128>` and `--dispose-inscription <id>` must match the exact set of Runes and inscriptions verified on the carrier input.
- `--ack-carrier-disposal` is required on non-dry-run signing.
- On Taproot key-path listings, missing `tap_internal_key` is auto-filled when the prevout script matches a wallet Taproot address (indices `0..=20`); foreign or unmatched key-path scripts fail with an actionable `tap_internal_key` error.
- On Taproot script-path (2-of-2 lockbox) listings, `tap_internal_key` is never auto-filled—it must be supplied explicitly, must belong to the active wallet (preserving unilateral key-path cancellation), and every leaf in the Taproot script tree must be disclosed (zero opaque sibling hashes).
- Wallet `bip32_derivation`, `tap_key_origins`, and matching global `xpub` entries are stripped from the signed PSBT by default for privacy; pass `--keep-derivation` to preserve them.
- Enforces `SpendingPolicy.allow_sale_authorization` and `SpendingPolicy.min_sale_proceeds_sats` (cannot be bypassed by `--policy-mode warn`).

## 6) Reviewed transfers

For routine transfers use the [agent transfer guide](./AGENT_TRANSFERS.md). It covers BTC, single and batched Rune sends, isolated inscriptions, extraction, salvage, reservations and recovery.

```bash
zinc-cli --agent --idempotency-key "$REQUEST_ID" transfer plan --kind rune --request '{"rune":"1:1","amount_raw":"1000","to":"<recipient>","fee_rate":2}'
zinc-cli --agent operation status --plan-id "$PLAN"
```

Use exactly one string quantity, `amount_raw` or `amount_display`. Verify the output allocation including change. Obtain operator approval on the signer or use an existing grant. `transfer execute --plan-id "$PLAN"` signs and submits (`--sign-only` exports the signed PSBT with wallet derivation metadata stripped for privacy). For uncertain outcomes use `operation status --plan-id "$PLAN" --refresh`. Never rebuild a payment on timeout or remove its intent by falling back to generic signing.

## 7) BIP-322 Simple Message Proofs

```bash
# Sign with an owned Taproot, Native SegWit, or P2SH-P2WPKH address (Seed profile required)
zinc-cli --agent message sign \
  --address <owned_address> \
  --message "Exact UTF-8 statement" \
  --format bare-base64

# Sign a multiline UTF-8 challenge verbatim from stdin (mutually exclusive with --password-stdin)
printf 'Sign in to example.org\nNonce: 12345\n' | zinc-cli --agent message sign \
  --address <owned_address> \
  --message-stdin

# Prefixed ('smp...') format for P2WPKH / P2TR
zinc-cli --agent message sign \
  --address <owned_taproot_or_segwit_address> \
  --message "Exact UTF-8 statement" \
  --format prefixed

# Verify offline (no wallet profile required; auto-detects network and 'smp' prefix)
zinc-cli --agent message verify \
  --address <address> \
  --message "Exact UTF-8 statement" \
  --signature "<signature>"
```

Messages are never trimmed. `bip322-p2sh-p2wpkh` supports `--format bare-base64` only.

## 8) Spending Guardrails Policy (`policy.json` & `policy show`)

Create `<data_dir>/policy.json` (user guardrail) and/or root-owned `/etc/zinc-cli/policy.json` on Unix (system guardrail, `uid 0`, mode `0644` — ignored if group/world-writable):

```json
{
  "max_sats_per_tx": 100000,
  "max_fee_sats": 5000,
  "max_fee_rate_sat_vb": 25.0,
  "allow_broadcast": true,
  "allow_protected_assets": false,
  "allow_sale_authorization": false,
  "min_sale_proceeds_sats": 50000,
  "allowed_networks": ["signet", "regtest"],
  "allowed_recipients": ["tb1q..."]
}
```

Inspect active merged guardrails:

```bash
zinc-cli --agent policy show
```

Enforcement rules:
- When both user and system policies exist, `zinc-cli` merges them by taking the **strictest** bound for every field (minimum numeric caps, maximum `min_sale_proceeds_sats` floor, logical AND for booleans, set intersection for allowlists).
- Enforced unconditionally on `psbt create`, `psbt sign`, `psbt sign-batch`, `psbt broadcast`, `sale authorize`, and `rune send`. Wallet-owned return/change outputs (including change sent back to external Taproot/payment receive addresses) are excluded from `max_sats_per_tx` totals and `allowed_recipients` checks.
- If `allow_sale_authorization` is omitted and `allow_protected_assets` is `false`, `sale authorize` is blocked by default; set `allow_sale_authorization: true` explicitly to allow verified sales while keeping ordinary protected-asset spends blocked.
- `--policy-mode warn` **never** bypasses `SpendingPolicy` (violations fail with exit code `14`, `code: "spending_policy_blocked"`).
- **Threat model:** `<data_dir>/policy.json` protects against accidental LLM mistakes, whereas an adversarial boundary requires root-owned `/etc/zinc-cli/policy.json` or process-isolated `mcp serve` under a separate OS user.

## 9) MCP stdio (`--features mcp`)

Start `zinc-cli --profile delegated mcp serve` in an isolated signer process for read access. The operator can opt into `--capabilities plan,execute` for authorized transfers. Exclude the agent from signer files and unrestricted commands. Use `tools/list` for the exact available operations. See [discovery, version negotiation and permissions](./SCHEMAS.md#mcp-stdio).

## 10) Opt-In Linked Agents (`--features linked-agents`)

Build with `--features linked-agents` to enable hidden `pair` (`start|finish|list|show|pause|resume|revoke`) and `intent` (`pair|send|wait-receipt|fixture-generate|fixture-verify`) subcommands for remote sign-intent approval workflows over Nostr relays.

## 11) Accounts, Waits, Snapshots, Locks & Regtest Scenarios

```bash
zinc-cli --agent account list --count 3
zinc-cli --agent account use --index 1

zinc-cli --agent wait tx-confirmed --txid <txid> --timeout-secs 300 --poll-secs 5
zinc-cli --agent wait balance --confirmed-at-least 10000 --timeout-secs 300 --poll-secs 5

zinc-cli --agent snapshot save --name before-send --overwrite
zinc-cli --agent snapshot list
zinc-cli --agent snapshot restore --name before-send

zinc-cli --agent lock info
zinc-cli --agent lock clear

zinc-cli --agent doctor
zinc-cli --agent version
```

Regtest helpers (require local `bitcoin-cli` configured on the profile):

```bash
zinc-cli --agent --network regtest scenario mine --blocks 1
zinc-cli --agent --network regtest scenario fund --amount-btc 1.0 --mine-blocks 1
zinc-cli --agent --network regtest scenario reset --remove-profile --remove-snapshots
```
