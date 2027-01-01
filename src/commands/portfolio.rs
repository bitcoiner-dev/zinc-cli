//! Single-reconciliation inventory. Snapshot files hold output fingerprints
//! only and are never consulted for constructing or approving a spend.
use crate::assets_cli::{PortfolioAction, PortfolioArgs};
use crate::cli::Cli;
use crate::commands::utxo::{ensure_verified, is_spendable_utxo};
use crate::error::AppError;
use crate::lock::now_unix;
use crate::output::CommandOutput;
use crate::paths::{data_dir, write_bytes_atomic};
use crate::utils::sha256_hex;
use crate::wallet_service::{sync_and_reconcile_live, WalletSession};
use crate::{load_wallet_session, service_config};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use zinc_core::wallet::UtxoItem;

pub(crate) struct Inventory {
    pub session: WalletSession,
    pub outputs: Vec<UtxoItem>,
    pub verification: Value,
    pub reserved: BTreeSet<String>,
}

pub(crate) async fn reconcile(cli: &Cli) -> Result<Inventory, AppError> {
    let mut session = load_wallet_session(cli)?;
    let live = sync_and_reconcile_live(&mut session, cli.network_timeout_secs, cli.network_retries)
        .await?;
    if let Ok(_lock) = crate::lock::ProfileLock::acquire(&session.profile_path) {
        let _ = crate::persist_wallet_session(&mut session);
    }
    ensure_verified(&session.wallet)?;
    let mut outputs = session.wallet.list_utxos();
    outputs.sort_by(|a, b| (&a.txid, a.vout).cmp(&(&b.txid, b.vout)));
    for u in &mut outputs {
        u.runes.sort_by(|a, b| a.rune_id.cmp(&b.rune_id));
        u.rare_sats.sort_by_key(|s| s.offset);
    }
    let verification = json!({
        "verified": true,
        "profile": session.profile_name,
        "network": session.profile.network,
        "account_index":session.profile.account_index,
        "chain_height": session.wallet.chain_tip_height(),
        "ord_indexed_height": live.ord_indexed_height,
        "observed_at_unix":now_unix(),
        "classified_outputs": outputs.len()
    });
    Ok(Inventory {
        reserved: crate::transfer::reserved_inputs(cli)?,
        session,
        outputs,
        verification,
    })
}

pub(crate) fn outpoint(u: &UtxoItem) -> String {
    format!("{}:{}", u.txid, u.vout)
}

pub(crate) fn describe(u: &UtxoItem, reserved: &BTreeSet<String>) -> Value {
    let reserved = reserved.contains(&outpoint(u));
    let mut reasons = Vec::new();
    let mut actions = Vec::new();
    if !u.confirmed {
        reasons.push("unconfirmed");
        actions.push("wait tx-confirmed");
    }
    if u.has_inscription {
        reasons.push("inscription");
    }
    if u.has_rare_sats {
        reasons.push("rare_sat");
    }
    if !u.runes.is_empty() {
        reasons.push("rune");
    }
    if u.is_inscribed && reasons.is_empty() {
        reasons.push("protected");
    }
    if reserved {
        reasons.push("input_reserved");
        actions.clear();
        actions.push("operation list");
    } else if is_spendable_utxo(u) {
        actions.push("psbt create");
    } else if u.confirmed {
        if !u.runes.is_empty() {
            actions.push("rune sendable");
        } else if u.has_rare_sats {
            actions.push("sat extract");
        } else if u.inscription_ids.len() == 1 {
            actions.push("inscription send");
            if u.cardinal_salvageable_sats > 0 {
                actions.push("inscription salvage");
            }
        }
    }
    json!({
        "outpoint":outpoint(u),"confirmed":u.confirmed,"confirmations":u.confirmations,
        "value_sats":u.value_sats,"role":u.wallet_role,
        "cardinal_spendable":!reserved && is_spendable_utxo(u),"reserved":reserved,
        "blocked_reasons":reasons,"next_actions":actions,
        "inscriptions":u.inscription_ids.iter().zip(&u.inscription_offsets)
              .map(|(id,offset)|json!({"id":id,"offset":offset})).collect::<Vec<_>>(),
        "rare_sats":u.rare_sats,"runes":u.runes
    })
}

type Snapshot = BTreeMap<String, String>;

fn snapshot_id(scope: &str, index: &Snapshot) -> Result<String, AppError> {
    let bytes = serde_json::to_vec(&(scope, index))
        .map_err(|e| AppError::Internal(format!("cannot fingerprint snapshot: {e}")))?;
    Ok(sha256_hex(&bytes))
}

fn page(cursor: Option<&str>, current: &str, len: usize) -> Result<usize, AppError> {
    let Some(token) = cursor else { return Ok(0) };
    let (id, start) = token
        .split_once('.')
        .ok_or_else(|| AppError::Invalid("invalid portfolio cursor".into()))?;
    if id != current {
        return Err(AppError::Invalid(
            "portfolio snapshot changed, restart portfolio inspect".into(),
        ));
    }
    start
        .parse::<usize>()
        .ok()
        .filter(|v| *v < len)
        .ok_or_else(|| AppError::Invalid("invalid portfolio page offset".into()))
}

pub async fn run(cli: &Cli, args: &PortfolioArgs) -> Result<CommandOutput, AppError> {
    match &args.action {
        PortfolioAction::Inspect { limit: Some(n), .. } if !(1..=250).contains(n) => {
            return Err(AppError::Invalid("--limit must be 1 to 250".into()))
        }
        PortfolioAction::Changes { since }
            if since.len() != 64 || !since.bytes().all(|b| b.is_ascii_hexdigit()) =>
        {
            return Err(AppError::Invalid(
                "--since must be a portfolio snapshot ID".into(),
            ))
        }
        _ => {}
    }
    let Inventory {
        session,
        outputs,
        verification,
        reserved,
    } = reconcile(cli).await?;
    let scope = sha256_hex(
        json!([
            session.profile_name,
            session.profile.network,
            session.profile.account_index,
            session.wallet.discovery_context_key(),
            session
                .wallet
                .peek_payment_address(0)
                .map(|a| a.to_string())
        ])
        .to_string()
        .as_bytes(),
    );
    let snapshot_dir = data_dir(&service_config(cli))
        .join("portfolio")
        .join(&scope);
    // Ignore growing confirmation counts when comparing holdings. An
    // unconfirmed -> confirmed transition still changes the fingerprint.
    let index: Snapshot = outputs
        .iter()
        .map(|u| {
            let mut row = describe(u, &reserved);
            row["confirmations"] = Value::Null;
            (outpoint(u), sha256_hex(row.to_string().as_bytes()))
        })
        .collect();
    let id = snapshot_id(&scope, &index)?;
    let response = match &args.action {
        PortfolioAction::Inspect { cursor, limit, .. } => {
            let start = page(cursor.as_deref(), &id, outputs.len())?;
            let end = (start + limit.unwrap_or(25)).min(outputs.len());
            let sendable = crate::commands::rune::sendable(&session.wallet, &reserved)?;
            json!({
                "snapshot_id":id, "verification":verification,
                "summary":{
                    "total_sats":outputs.iter().map(|u|u.value_sats).sum::<u64>(),
                    "spendable_sats":outputs.iter().filter(|u|is_spendable_utxo(u) && !reserved.contains(&outpoint(u))).map(|u|u.value_sats).sum::<u64>(),
                    "utxo_count":outputs.len(),
                    "inscription_count":session.wallet.inscriptions().len(),
                    "rare_sat_count":outputs.iter().map(|u|u.rare_sat_count).sum::<u64>(),
                    "rune_count":sendable.as_array().map_or(0,Vec::len)
                },
                "runes":sendable,
                "utxos":outputs[start..end].iter().map(|u|describe(u,&reserved)).collect::<Vec<_>>(),
                "next_cursor":(end<outputs.len()).then(|| format!("{id}.{end}"))
            })
        }
        PortfolioAction::Changes { since } => {
            let bytes = std::fs::read(snapshot_dir.join(since)).map_err(|_| {
                AppError::NotFound(
                    "snapshot unavailable for this wallet, account and network".into(),
                )
            })?;
            let previous: Snapshot = serde_json::from_slice(&bytes)
                .map_err(|_| AppError::Invalid("invalid portfolio snapshot".into()))?;
            if snapshot_id(&scope, &previous)? != *since {
                return Err(AppError::Invalid(
                    "portfolio snapshot fingerprint mismatch".into(),
                ));
            }
            let mut added = Vec::new();
            let mut changed = Vec::new();
            for row in &outputs {
                let key = outpoint(row);
                match previous.get(&key) {
                    None => added.push(describe(row, &reserved)),
                    Some(old) if Some(old) != index.get(&key) => {
                        changed.push(describe(row, &reserved));
                    }
                    _ => {}
                }
            }
            let removed = previous
                .keys()
                .filter(|k| !index.contains_key(*k))
                .collect::<Vec<_>>();
            json!({"snapshot_id":id,"since":since,"added":added,"removed":removed,"changed":changed,"verification":verification})
        }
    };
    let bytes = serde_json::to_vec(&index).map_err(|e| AppError::Internal(e.to_string()))?;
    write_bytes_atomic(&snapshot_dir.join(&id), &bytes, "portfolio snapshot")?;
    Ok(CommandOutput::Generic(response))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cursors_and_history_are_scoped() {
        let id = snapshot_id("a", &Snapshot::new()).unwrap();
        assert_ne!(id, snapshot_id("b", &Snapshot::new()).unwrap());
        assert_eq!(page(Some(&format!("{id}.2")), &id, 3).unwrap(), 2);
        assert!(page(Some("stale.2"), &id, 3).is_err());
        assert!(page(Some(&format!("{id}.3")), &id, 3).is_err());
    }
}
