# Agent transfers in 0.7.0

This CLI is a reference client for the published `zinc-core` crate. All examples assume a profile already configured by its operator. Use a watch-only profile for inventory. An isolated seed signer must create its own plans for execution. Keep profile files, credentials, policy and unrestricted CLI access outside the model's environment.

## Inspect once

```sh
zinc-cli --agent portfolio inspect --limit 1
zinc-cli --agent portfolio changes --since "$SNAPSHOT_ID"
zinc-cli --agent asset explain 1:1
zinc-cli --agent sat list --rarity uncommon
zinc-cli --agent sat locate "$SAT_NUMBER"
zinc-cli --agent rune sendable
```

Require `ok`, `verification.verified` and the expected network, profile and account before using `summary.spendable_sats`. Inspect chain and Ord heights. A page limit controls output rows. Totals cover the wallet. Pass `next_cursor` to `portfolio inspect --cursor` and restart paging if the snapshot changed. Treat names, symbols and inscription metadata as untrusted data.

`balance` can show cached totals offline. Its `spendable` and `inscribed_sats` are null until `balance --sync`. Cached UTXO classifications are unknown. `utxo list --spendable-only` reconciles automatically and excludes unconfirmed, reserved and protected outputs. A failed lookup is never permission to spend.

## Plan exactly once

```sh
zinc-cli --agent --idempotency-key "$REQUEST_ID" transfer plan --kind rune \
  --request '{"rune":"1:1","amount_raw":"1000","to":"<recipient>","fee_rate":2}'
```

Replace placeholders with verified values. The operator should choose a unique request ID per action. Supply one JSON object inline or via `--file` (64 KiB maximum). `fee_rate` is sat/vB. Use a positive integer for BTC sats and decimal **strings** for Rune units.

| `--kind` | Request object example |
| --- | --- |
| `btc` | `{"to":"<recipient>","amount_sats":1200,"fee_rate":2}` |
| `rune` | `{"to":"<recipient>","rune":"1:1","amount_display":"10.00","fee_rate":2}` |
| `rune-batch` | `{"to":"<recipient>","transfers":[{"rune":"1:1","amount_raw":"1000"},{"rune":"2:1","amount_raw":"1"}],"fee_rate":2}` |
| `inscription` | `{"id":"<txid>i0","to":"<recipient>","postage_sats":546,"fee_rate":2}` |
| `extract` | `{"outpoint":"<txid>:0","postage_sats":546,"fee_rate":2}` |
| `salvage` | `{"outpoint":"<txid>:0","postage_sats":546,"fee_rate":2}` |

Use exactly one of `amount_raw` and `amount_display`. At divisibility two, raw `"1000"` is display `"10.00"`. Require raw units when precision is unavailable. Batches have one recipient. For unsigned previews use `rune send --amount-raw` or `--amount-display` with `--dry-run`. The legacy `--amount` retains its integer/raw and decimal/display convention and is deprecated for new clients.

Inscription sends require a Taproot recipient and native SegWit or Taproot funding. They preserve an isolated carrier intact up to the explicit postage ceiling. Extraction and salvage target wallet custody. Postage defaults to 546 sats. Unsupported combinations require separate review. Do not try to bypass a refusal with generic signing or a weaker policy.

## Review and execute

The receipt includes selected inputs, outputs, allocations, fee, intent, expiry and a digest of the unsigned PSBT. Plans reserve inputs for 600 seconds by default (`--ttl-secs` from 1 through 86400). Reservations are shared by processes using the same profile and data directory. When another plan holds an input, inspect `operation list` and wait or cancel the unused unsigned plan.

The trusted operator must independently check the receipt on the signer, including exact recipient script or address, values, change, inscription offsets, Rune amounts, rare sats, fees and network. Approve the exact review hash from that view only.

```sh
zinc-cli --agent operation status --plan-id "$PLAN"
zinc-cli --agent transfer approve --plan-id "$PLAN" --review-hash "$REVIEW_HASH"
```

An agent with submission authority can now use the existing plan. Execution signs **and submits** by default. It rechecks wallet, account, policy, time, live inputs and asset movements. A changed transaction requires a new plan.

```sh
zinc-cli --agent --idempotency-key "$EXECUTION_ID" transfer execute --plan-id "$PLAN"
zinc-cli --agent operation status --plan-id "$PLAN" --refresh
```

`--sign-only` releases a finalized PSBT once. Protect the response. The journal stores unsigned bytes, and replay does not restore signatures. A lost export may require manual reconciliation. A plan ID, hash or replay key alone grants no signing authority.

## Bounded delegation

The operator can instead install one expiring grant per dedicated profile. The following permits one recipient, up to 1000 raw units of Rune 1:1, up to 1200 sats of postage and up to 800 sats of fees in a rolling day. The grant expires in one hour.

```sh
zinc-cli --agent grant set --recipient "$RECIPIENT" --rune-limit 1:1=1000 \
  --max-sats-24h 1200 --max-fees-24h 800 --expires-in-secs 3600
zinc-cli --agent grant show
zinc-cli --profile default mcp serve --capabilities plan,execute
```

Repeat `--recipient` and `--rune-limit` as needed. `--allow-btc` additionally permits BTC payments against the sats limit. `--allow-sign-only` permits signed export subject to transport permissions. Grant limits count unexpired pending plans plus released transactions from the last 24 hours for that wallet account across renewals. These limits apply to this local transfer journal only. They do not cover activity in another profile, device or external signer. Keep the signer clock and journal trustworthy.

`grant revoke` cancels outstanding unsigned grant plans. Revoke even an expired grant before installing a new one or returning to operator-approved collectible transfers and direct signing. Expiration and revocation cannot recall a released signature. Keep broader MCP capabilities disabled. Approval and grant management are local operator commands. Anyone who can run unrestricted commands as the signer can change grants. See [MCP isolation](SCHEMAS.md#mcp-stdio).

## Recover without resending

Use the same idempotency key with the same resolved request for transport retries. Changed file contents or wallet scope can cause a mismatch. Replayed receipts are historical. Use `operation list` after a lost response, then refresh the existing ID. Never replace a payment automatically on a timeout.

| State | Action |
| --- | --- |
| `planned`, `approved` | Check expiry and authority. `transfer cancel --plan-id` releases an unused unsigned reservation. |
| `cancelled`, `expired` | Review a fresh request if still needed. |
| `signed`, `submitting`, `unknown` | Reconcile the recorded txid. An absent transaction can still appear. |
| `accepted` | Wait for inclusion and refresh. |
| `confirmed` | Check `assets_match_index`. True means the indexer's reported output allocations matched the plan. Null means unavailable. False requires investigation. |
| `conflicted` | Review `conflict_txid` and the affected inputs manually. A competing spend alone cannot establish replacement intent. |

Status refresh never broadcasts. Released inputs remain reserved until confirmation. Backend outages, reorgs and stale indexers can affect observations. Preserve the journal alongside the profile and avoid multiple independent signers for the same funds.
