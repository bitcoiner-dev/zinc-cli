//! Reconcile by exact txid. Never submit a transaction on a read or retry.
use super::{Record, State};
use crate::wallet_service::{ord_client_for_url, resolve_runtime_endpoints};
use crate::{cli::Cli, error::AppError, profile_path, read_profile, service_config};
use bitcoin::{OutPoint, Txid};
use serde_json::json;
use std::{str::FromStr, time::Duration};
use zinc_core::ordinals::types::ResolvedAssets;

fn allocations_match(r: &Record, txid: Txid, assets: &ResolvedAssets) -> bool {
    for o in &r.review.outputs {
        if o["op_return"] == true {
            continue;
        }
        let Some(vout) = o["vout"].as_u64().and_then(|n| u32::try_from(n).ok()) else {
            return false;
        };
        let out = OutPoint::new(txid, vout);
        let mut inscriptions: Vec<_> = assets
            .inscriptions
            .iter()
            .filter(|i| i.satpoint.outpoint == out)
            .map(|i| json!({"id":i.id,"offset":i.satpoint.offset}))
            .collect();
        inscriptions.sort_by_key(|i| i["id"].to_string());
        let mut runes = assets.outpoint_runes.get(&out).cloned().unwrap_or_default();
        runes.sort();
        let raw: Vec<_> = runes
            .into_iter()
            .map(|(id, n)| json!({"rune_id":id,"amount_raw":n.to_string()}))
            .collect();
        let mut sats = Vec::new();
        if let Some(summary) = assets.rare_sat_outpoints.get(&out) {
            if summary.count != summary.sats.len() as u64 {
                return false;
            }
            sats = summary
                .sats
                .iter()
                .map(|s| json!({"number":s.number,"offset":s.offset,"rarity":s.rarity}))
                .collect();
            sats.sort_by_key(|s| s["number"].as_u64());
        }
        if o["inscriptions"].as_array() != Some(&inscriptions)
            || o["runes"].as_array() != Some(&raw)
            || o["rare_sats"].as_array() != Some(&sats)
        {
            return false;
        }
    }
    true
}
async fn lookup(cli: &Cli, r: &mut Record) -> Result<(), AppError> {
    let id = Txid::from_str(r.txid.as_deref().unwrap_or_default())
        .map_err(|e| AppError::Config(e.to_string()))?;
    let p = read_profile(&profile_path(cli)?)?;
    let (url, ord) = resolve_runtime_endpoints(&p, &service_config(cli));
    let c = zinc_core::wallet::configured_esplora_client(&url)
        .map_err(|e| AppError::Config(e.to_string()))?;
    r.indexed = None;
    r.conflict_txid = None;
    match c
        .get_tx(&id)
        .await
        .map_err(|e| AppError::Network(e.to_string()))?
    {
        Some(tx) if tx.compute_txid() == id => {
            let status = c
                .get_tx_status(&id)
                .await
                .map_err(|e| AppError::Network(e.to_string()))?;
            if !status.confirmed {
                r.state = State::Accepted;
                return Ok(());
            }
            r.state = State::Confirmed;
            let outputs: Vec<_> = tx
                .output
                .iter()
                .enumerate()
                .filter(|(_, o)| !o.script_pubkey.is_op_return())
                .map(|(vout, o)| (format!("{id}:{vout}"), o.value.to_sat()))
                .collect();
            let index = ord_client_for_url(&ord);
            let (Some(included), Ok(indexed)) =
                (status.block_height, index.get_indexing_height().await)
            else {
                return Ok(());
            };
            if indexed < included {
                return Ok(());
            }
            if let Ok(assets) = index.resolve_assets_for_utxos(&outputs).await {
                r.indexed = Some(allocations_match(r, id, &assets));
            }
        }
        Some(_) => {
            return Err(AppError::Policy(
                "transaction returned by indexer has a different ID".into(),
            ))
        }
        None => {
            r.state = State::Unknown;
            for raw in &r.review.inputs {
                let out = OutPoint::from_str(raw).map_err(|e| AppError::Config(e.to_string()))?;
                if let Ok(Some(status)) = c.get_output_status(&out.txid, u64::from(out.vout)).await
                {
                    if let Some(other) = status.txid.filter(|other| status.spent && *other != id) {
                        r.state = State::Conflicted;
                        r.conflict_txid = Some(other.to_string());
                        break;
                    }
                }
            }
        }
    }
    Ok(())
}

pub(super) async fn refresh(cli: &Cli, r: &mut Record) -> Result<(), AppError> {
    tokio::time::timeout(
        Duration::from_secs(cli.network_timeout_secs),
        lookup(cli, r),
    )
    .await
    .map_err(|_| AppError::Network("receipt refresh timed out".into()))?
}
