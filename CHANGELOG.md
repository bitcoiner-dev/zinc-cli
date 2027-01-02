# Changelog

All notable changes to this project will be documented in this file.

## [0.8.1] - 2027-01-01

### Added
- **Default PSBT wallet derivation metadata stripping (`--keep-derivation` opt-in):**
  - Strips wallet `bip32_derivation`, `tap_key_origins`, and matching global `xpub` entries from signed PSBTs by default across `psbt sign`, `psbt sign-batch`, `sale authorize`, and `transfer execute --sign-only` (before hashing `psbt_sha256` and writing `--out-file`), while leaving foreign/unsigned inputs, `tap_internal_key`, `tap_scripts`, `tap_merkle_root`, `witness_script`, and `redeem_script` intact.
  - Added opt-in `--keep-derivation` flag to `psbt sign`, `psbt sign-batch`, and `sale authorize` (and optional `keep_derivation` boolean to MCP `psbt_sign`, `psbt_sign_batch`, and `sale_authorize`) for workflows that explicitly need wallet BIP-32 derivation metadata preserved.

### Changed & Fixed
- **Strict-mode wallet-owned `RuneDefaultTransfer` support (`psbt sign` & `psbt sign-batch`):**
  - Permits `RuneDefaultTransfer` (Rune transfer without a Runestone) in `--policy-mode strict` when the first non-`OP_RETURN` output is verified wallet-owned, while keeping `RuneDefaultExternal` (default Rune routing to any non-wallet output) strictly blocked as `Danger`.
- **Dry-run live-sync cache persistence (`psbt sign --dry-run` & `psbt sign-batch --dry-run`):**
  - Persists freshly synced BDK chain state and sealed Ord caches under a brief advisory profile lock on `psbt sign --dry-run` and `psbt sign-batch --dry-run` (matching `psbt analyze` and `sale review`) so subsequent signing runs avoid redundant rescans.
- **Schema error-code introspection (`zinc-cli --agent schema`):**
  - Advertises the exit-`14` `sale_*` (`sale_asset_mismatch`, `sale_proceeds_below_minimum`, `sale_lockbox_unsafe`, `sale_ack_required`) and `unconfirmed_change_*` (`unconfirmed_change_envelope_capable`, `unconfirmed_change_witness_changed`, `unconfirmed_change_protected`, `unconfirmed_change_foreign_sats`, `unconfirmed_change_rune_route`, `unconfirmed_change_stale`, `unconfirmed_change_no_longer_pending`, `unconfirmed_change_unavailable`) policy sub-codes alongside `policy_blocked` and `spending_policy_blocked` in the `Policy` entry of `error_codes`.

## [0.8.0] - 2027-01-01

### Added
- **Opt-in scoped unconfirmed-change signing (`psbt sign` & `psbt sign-batch`, backed by `zinc-core 0.17.4`):**
  - Upgraded core dependency to `zinc-core = "=0.17.4"`.
  - Added two explicit, opt-in risk-acceptance flags to `psbt sign` and `psbt sign-batch` (and MCP `psbt_sign` / `psbt_sign_batch`):
    - `--allow-unconfirmed-change`: enables strict one-shot ancestor proofs (`UnconfirmedChangeWitnessPolicy::Strict`) for spending proven-clean unconfirmed wallet change (such as wallet mempool splits or ancestors with empty-witness legacy / complete single-leaf envelope-free Taproot script-path foreign inputs). Refuses foreign SegWit v0 / P2TR key-path ancestors with `unconfirmed_change_envelope_capable`.
    - `--allow-unconfirmed-change --allow-observed-foreign-witness`: explicitly accepts verified observed foreign SegWit v0 / P2TR key-path witnesses (`UnconfirmedChangeWitnessPolicy::ObservedForeignWitness`), enabling back-to-back marketplace purchases spending unconfirmed change from a prior `0x83` purchase while still refusing observed Tapscript envelopes (including Ord `pointer` reveals) and Rune/rare-sat/inscription routes into the change output. Passing `--allow-observed-foreign-witness` without `--allow-unconfirmed-change` fails immediately with `invalid_input` (exit `2`).
  - Default `psbt sign` and `psbt sign-batch` behavior is unchanged: unclassified unconfirmed wallet inputs continue to fail closed.
  - Every unconfirmed-change authorization is cryptographically bound to exact ancestor `(txid, wtxid)` pairs, change `(outpoint, value, script_pubkey)`, and exact child PSBT + `SignOptions`, live-revalidated against Esplora immediately before signing (`revalidate`), consumed once by value, and never persisted or promoted into global `classified_outpoints` or ordinary coin selection.
  - Added optional `unconfirmed_change_authorizations` audit metadata array to `psbt sign` and `psbt sign-batch` responses (omitted when unused) and structured exit-`14` policy error codes (`unconfirmed_change_envelope_capable`, `unconfirmed_change_witness_changed`, `unconfirmed_change_protected`, `unconfirmed_change_foreign_sats`, `unconfirmed_change_rune_route`, `unconfirmed_change_stale`, `unconfirmed_change_no_longer_pending`, `unconfirmed_change_unavailable`) with actionable hints.

## [0.7.1] - 2027-01-01

### Fixed
- **Batch foreign-input review & split-and-buy batches (`psbt sign-batch`):**
  - Runs `zinc-core`'s authenticated `capture_generic_psbt_review` -> `resolve` -> `apply_generic_psbt_review` pipeline for batch entries with foreign inputs or Rune mints before `preflight_psbt_batch_plan`, enabling strict-mode marketplace purchases and 2-entry split + purchase batches without `generic.review_required` failures.
  - Resolves unconfirmed parent prevouts from deterministic earlier entries in the same batch before falling back to Esplora, and maps `REVIEW_BLOCKED_V1:*` / `generic.*` / `parent.*` core errors to semantic `policy` (exit `14`) or `invalid` (exit `2`) errors.
- **Spending policy wallet-owned return exclusion (`max_sats_per_tx` & `allowed_recipients`):**
  - Marks outputs returning to wallet-owned Taproot/payment receive or change addresses (indices `0..=20` plus known UTXO scripts) as change before evaluating `SpendingPolicy` on `psbt create`, `psbt sign`, `psbt sign-batch`, and `psbt broadcast` (preserving explicit `--to` charges on self-sends).
  - Prevents wallet change returned to an external receive address from counting against `max_sats_per_tx` or triggering `allowed_recipients` rejections during marketplace purchases.
- **Authenticated Esplora prevout auto-fetch (`non_witness_utxo`):**
  - Automatically fetches missing `non_witness_utxo` prevout transactions from Esplora (`/tx/{txid}/raw` with `/tx/{txid}/hex` fallback, bounded to 32 unique txids and 400 KiB per tx) in live `psbt analyze`, `psbt sign`, and `psbt sign-batch`.
  - Cryptographically verifies `tx.compute_txid() == expected_txid`, output index bounds, and exact `witness_utxo` equality, failing closed with `invalid_input` (exit `2`) on any mismatch.
- **Live-sync cache persistence on read and dry-run commands:**
  - Persists updated BDK chain state and sealed Ord caches under a brief advisory profile lock after live reconciliation in `utxo list --sync`, `balance --sync`, `portfolio`/`asset`/`sat`/`inscription` live commands, `rune list --sync`, `rune sendable`, `rune send --dry-run`, live `psbt analyze`, `sale review`, and `sale authorize --dry-run`, avoiding redundant full rescans on subsequent runs.
- **Key-path `tap_internal_key` autofill & actionable errors (`sale review` / `sale authorize`):**
  - Auto-fills missing `PSBT_IN_TAP_INTERNAL_KEY` for wallet-owned key-path P2TR sale inputs (scanning indices `0..=20` when `tap_scripts` and `tap_merkle_root` are absent).
  - Never auto-fills script-path lockbox inputs (still safely rejected with `sale_lockbox_unsafe`), and maps missing-key errors to clear `invalid_input` guidance referencing `tap_internal_key`.

## [0.7.0] - 2027-01-01

- Verify wallet return scripts on inscription, salvage and rare-sat transactions so internal value does not consume the external spending budget. The [live regression harness](demo/README.md#live-mixed-asset-regtest) reconciles all nine transfers with Bitcoin Core and Ord.
- Fix cross-process cached spendability for rare sats and Rune carriers. Cached eligibility is now nullable. Use `portfolio inspect`, `balance --sync` or `utxo list --spendable-only`.
- Validate full and partial Rune sends against exact intent. Add explicit raw and display strings, sendable balances and single-recipient batches.
- Add inventory changes, asset explanations, rare-sat lookup and extraction, inscription send and salvage.
- Add durable transfer plans, local review, rolling grants, input reservations, replay-safe execution and receipt refresh. See [migration and examples](./AGENT_TRANSFERS.md).
- MCP now starts read-only. Opt into individual capabilities, discover typed schemas and use scoped requests. Test agent workflows through CLI processes and MCP stdio against local fixtures.

## [0.6.0] - 2026-04-06

### Added
- **Verified partial-sighash sale authorization (`sale review` & `sale authorize`):**
  - Dedicated commands backed by `zinc-core 0.17.3`'s `SignatureAuthorization` pipeline (`capture_signature_authorization_review` -> `resolve` -> `apply_signature_authorization_review` -> `preflight_psbt_batch_plan` -> `sign_psbt_batch`) for verified `SIGHASH_SINGLE|ANYONECANPAY` (`0x83`) and `SIGHASH_ALL|ANYONECANPAY` (`0x81`) Rune and inscription listings.
  - Supports both Taproot key-path listings (`tap_key_sig`) and confirmed 2-of-2 Taproot lockbox script-path listings (`tap_script_sig`) without weakening ordinary `psbt sign` or `--policy-mode strict` (which remain strictly `ALL/DEFAULT` on wallet-signed inputs).
  - Enforces CLI-side sale guardrails before signing:
    - exact disposed asset manifest matching (`--dispose-rune <block:tx>=<raw_u128>`, `--dispose-inscription <id>`, failing with `sale_asset_mismatch`);
    - mandatory minimum net proceeds floor (`--min-proceeds-sats <u64>`, failing with `sale_proceeds_below_minimum`);
    - explicit carrier-disposal acknowledgment (`--ack-carrier-disposal`, failing with `sale_ack_required`);
    - Taproot lockbox safety verification requiring a wallet-owned `tap_internal_key` (unilateral on-chain recovery path) and complete Taproot script-tree disclosure with zero opaque sibling hashes (`sale_lockbox_unsafe`);
    - `--dry-run` preview without signing or persisting state.
- **Atomic batch PSBT signing (`psbt sign-batch`):**
  - Signs 1–16 PSBTs atomically under a single vault unlock and single live Esplora/Ord sync via `zinc-core`'s `preflight_psbt_batch_plan` + `sign_psbt_batch`.
  - Accepts `--batch <json>`, `--batch-file <path>`, or `--batch-stdin`, plus `--out-file <path>` and `--dry-run`.
  - Runs `SpendingPolicy` and Ordinal/Rune Shield checks across every entry before signing; if any entry fails, no entry is signed.
- **Sale-specific `SpendingPolicy` guardrails:**
  - Added `allow_sale_authorization` (optional `bool`; defaults to blocked when `allow_protected_assets == false`) and `min_sale_proceeds_sats` (optional `u64`), merged strictest-wins across user and root-owned system `policy.json` files and enforced unconditionally on `sale authorize`.
- **Expanded MCP server (`--features mcp`):**
  - Added `sale_review`, `sale_authorize`, and `psbt_sign_batch` tools to `zinc-cli mcp serve` (now 22 tools total).
- **Idempotency & locking coverage:**
  - Redacts signed PSBTs from idempotency caches on `psbt sign-batch` and `sale authorize`, and scopes OS advisory profile locking strictly to non-dry-run mutating invocations.

## [0.5.0] - 2026-04-06

### Breaking Changes
- Upgraded core dependency to `zinc-core = "0.17.3"` (published directly on crates.io; removed local sibling `[patch.crates-io]` override).
- Removed experimental/hosted marketplace and TUI surfaces from the CLI:
  - removed `listing`, `offer`, `pulse`, and `insight` command families and their flags (`--pulse-url`, `--pulse-api-token`, `ZINC_CLI_PULSE_URL`, `ZINC_CLI_PULSE_API_TOKEN`);
  - removed `--features ui`, `dashboard`, interactive TUI/image/browser dependencies, and thumbnail toggles (`--thumb`, `--no-thumb`, `--no-images`).
- Gated `intent` and `pair` commands behind the opt-in `--features linked-agents` Cargo feature (disabled in default builds).
- Default network changed to `bitcoin` (mainnet) with `zincwallet.app` default Esplora/Ord endpoints (`esplora.zincwallet.app`, `ord.zincwallet.app`, signet/regtest counterparts, and `blockstream.info/testnet/api` + `testnet.ordinals.com` for testnet).
- `--agent` mode now defaults to `--policy-mode strict` (human mode remains `warn`).
- Existing v1/v2 password-encrypted profiles require an explicit `zinc-cli wallet migrate` to upgrade to Vault v3 (unlock attempts fail with `error.code = "vault_migration_required"` and an actionable migration hint).

### Added
- **Vault v3 & key management:**
  - `wallet migrate` command to upgrade legacy v1/v2 password vaults to v3 (`PROFILE_VERSION = 3`).
  - `VaultKeyEnvelope` supporting `password_kek` (Argon2id-wrapped random 256-bit DEK) and external DEK modes via `--vault-key-env` (default `ZINC_WALLET_KEY`) and `--vault-key-file` (`0600` permissions enforced/created).
  - Dedicated random 32-byte Ord sealed-cache key (`<profile>.ordkey`, `0600`) independent of the vault DEK, enabling authenticated `sealed_ord_details_b64` caching for both Seed and Watch profiles.
  - Optional BIP-39 passphrase support on `wallet init` and `wallet import` via `--passphrase-env` and `--passphrase-stdin` (exact bytes preserved; `has_passphrase` exposed on `wallet init|import|info`).
- **New wallet & agent commands:**
  - `utxo list [--limit N] [--spendable-only] [--sync]` for inspecting confirmed/unconfirmed UTXOs and cardinal vs protected asset status.
  - `rune list [--limit N] [--sync]` and `rune send --rune <id_or_name> --to <addr> --amount <decimal_or_raw_u128> --fee-rate <f64> [--out-file <path>] [--dry-run]` with fail-closed live reconciliation, `SpendingPolicy`, and Ordinal/Rune Shield checks.
  - `message sign` and offline `message verify` for BIP-322 simple message proofs (`bip322-simple` and `bip322-p2sh-p2wpkh`, `bare-base64` and `prefixed` formats, `--message` or exact-byte `--message-stdin`).
  - `schema [command...]` for runtime CLI flag/command introspection, error-code tables, and `schemars` JSON Schemas.
  - `policy show` and declarative `SpendingPolicy` guardrails (`<data_dir>/policy.json` merged strictest-wins with root-owned `/etc/zinc-cli/policy.json` on Unix), unconditionally enforced on `psbt create`, `psbt sign`, `psbt broadcast`, and `rune send`.
- **Opt-in MCP stdio server (`--features mcp`):**
  - `zinc-cli mcp serve` implementing newline-delimited JSON-RPC 2.0 (`initialize`, `notifications/initialized`, `ping`, `tools/list`, `tools/call`) over 19 wallet tools with `agent = true`, `PolicyMode::Strict`, `SpendingPolicy`, and `ProfileLock` enforced.
- **Simulation & introspection enhancements:**
  - `--dry-run` on `psbt create`, `psbt sign`, `psbt broadcast`, and `rune send`; `--offline` on `psbt analyze`; fractional `--fee-rate` (`f64`); `--limit` on `inscription list`.
  - `psbt_sha256` and `dry_run` added to `psbt create|sign|broadcast` and `rune send` responses; `ord_indexed_height` and `sealed_cache_hit` added to `sync ordinals`; `vault_mode`, `has_passphrase`, and `has_sealed_ord_cache` added to `wallet info`.
- **Structured error metadata:**
  - Agent error envelopes now include `code`, `retryable`, optional `retry_after_secs`, and optional `hint`, with `BackendFailureV1` parsing from `zinc-core`.
- **Supply-chain & CI hardening:**
  - Added `SKILL.md` (open Agent Skills specification), `deny.toml`, `.cargo/audit.toml`, `.github/dependabot.yml`, and SHA-pinned GitHub Actions CI covering formatting, Clippy and tests across default / `linked-agents` / `mcp` features, MSRV 1.88, `cargo deny check`, `cargo audit --deny warnings`, and `cargo package --locked`.
  - Tracked `Cargo.lock` in git for reproducible `--locked` builds and audits.

### Changed & Fixed
- Enforced semantic process exit codes (`0, 1, 2, 10, 11, 12, 13, 14, 15, 16`) across all JSON and human error paths.
- Enforced strict profile name validation (`^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$`) across profiles, snapshots, idempotency caches, `config set profile`, and `setup`.
- Enforced strict configuration precedence (`explicit CLI > ZINC_CLI_* env > profile > global config > default`); transient `--esplora-url`/`--ord-url` overrides no longer mutate persisted profiles; conflicting `--network` on an existing profile is rejected with `code: "profile_network_mismatch"`.
- Replaced file-existence locking with `fs2` OS advisory locks (`try_lock_exclusive`) and scoped lock acquisition strictly to mutating commands.
- Upgraded idempotency fingerprinting to SHA-256 and redacted sensitive fields (`phrase`, `words`, `wallet_phrase`, `mnemonic`, and raw signed `psbt`) before caching.
- Ported `tx list` to `zinc-core` `ActivityPager` (`prepare_activity_page` + `fetch`), `wait tx-confirmed` to direct Esplora queries, and removed outer retry wrapping around `wallet.broadcast()` so `zinc-core` handles single-broadcast reconciliation cleanly.
- Migrated PSBT policy derivation to typed `AnalysisResult` inspection (`derive_psbt_policy`), covering inscriptions, rare sats, Rune burns/cenotaphs, and unverified indexer state.

## [0.3.0] - 2026-03-27

### Changed
- Removed `quiet` mode from CLI surface and config plumbing:
  - removed `--quiet` global flag,
  - removed `ZINC_CLI_QUIET` env handling,
  - removed persisted config key `quiet`,
  - removed setup `--quiet-default`.
- Updated command contract/docs to reflect the current global flag set.
- Improved wallet/account config resolution and wallet-info consistency with effective runtime network/scheme values.
- Improved wallet-info recency presentation in human output.

### Fixed
- Fixed account-switch address preview paths to use receive index `0` consistently.
- Refined offer/PSBT input-source handling and stdin conflict validation.
- Updated dependency pin to `zinc-core = =0.1.2`.

## [0.2.1] - 2026-03-26

### Fixed
- Updated `zinc-core` dependency pin to `=0.1.1` for compatibility with current CLI features.
- Removed local `path` dependency override for release packaging so `cargo package`/`cargo publish` resolve from crates.io in CI.

## [0.2.0] - 2026-03-26

### Added
- ANSI logo asset and branded `version` command output.

### Changed
- `inscription list` now shows newest received inscriptions first.
- `offer` commands remain available via `zinc-cli offer ...` but are hidden from top-level help output.
- Improved human-output inscription thumbnail rendering fidelity in terminal-friendly output modes.

### Docs
- Aligned README/usage/contract/schema docs with the current CLI surface, including `--agent` output mode and thumbnail toggles (`--thumb`, `--no-thumb`).

## [0.1.1] - 2026-03-21

### Fixed
- Removed `image` `avif-native` feature from optional `ui` build path to avoid `dav1d` system-library failures in CI and constrained environments.

## [0.1.0] - 2026-03-17

### Added
- Initial standalone public packaging for `zinc-cli`.
- Human-friendly command output plus stable agent envelope.
- Wallet profile management with profile lock and atomic writes.
- PSBT create/analyze/sign/broadcast command family.
- Snapshot, account switching, and diagnostic command support.

### Changed
- `zinc-wallet-service` functionality is inlined as an internal module to keep `zinc-cli` publishable without a second public crate dependency.
