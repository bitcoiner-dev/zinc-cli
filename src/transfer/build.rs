use super::{policy_hash, wallet_scope, Kind, Review};
use crate::assets_cli::{PlanArgs, SatAction, SatArgs};
use crate::cli::{Cli, InscriptionAction, InscriptionArgs, RuneAction, RuneArgs};
use crate::commands::{asset_plan, inscription, psbt, rune, sat};
use crate::error::AppError;
use crate::policy::enforce_policy_for_analysis;
use crate::wallet_service::{map_wallet_error, map_zinc_error, sync_and_reconcile_live};
use crate::{load_wallet_session, now_unix, profile_path, read_profile, service_config};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use bitcoin::psbt::Psbt;
use serde::Deserialize;
use serde_json::{json, Value};
use zinc_core::{
    ordinals::shield::AnalysisResult, BitcoinTransferIntent, CreatePsbtRequest, SignOptions,
    ZincWallet,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Bitcoin {
    to: String,
    amount_sats: u64,
    fee_rate: f64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SingleRequest {
    to: String,
    rune: String,
    fee_rate: f64,
    amount_raw: Option<String>,
    amount_display: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Batch {
    to: String,
    transfers: Vec<Value>,
    fee_rate: f64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Send {
    to: String,
    id: String,
    fee_rate: f64,
    postage_sats: Option<u64>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Extract {
    outpoint: String,
    fee_rate: f64,
    postage_sats: Option<u64>,
}

fn parse<T: serde::de::DeserializeOwned>(v: Value) -> Result<T, AppError> {
    serde_json::from_value(v)
        .map_err(|e| AppError::Invalid(format!("invalid transfer details: {e}")))
}
fn options(fee_rate: f64, postage_sats: Option<u64>) -> PlanArgs {
    PlanArgs {
        fee_rate,
        postage_sats: postage_sats.unwrap_or(546),
        dry_run: true,
        out_file: None,
    }
}
pub(super) fn decode(s: &str) -> Result<Psbt, AppError> {
    let bytes = B64
        .decode(s.trim())
        .map_err(|e| AppError::Invalid(e.to_string()))?;
    Psbt::deserialize(&bytes).map_err(|e| AppError::Invalid(e.to_string()))
}

async fn construct(
    cli: &Cli,
    kind: Kind,
    raw: Value,
) -> Result<(String, Value, AnalysisResult), AppError> {
    let output = match kind {
        Kind::Btc => {
            let b: Bitcoin = parse(raw)?;
            if b.amount_sats == 0 || b.fee_rate <= 0.0 {
                return Err(AppError::Invalid(
                    "positive amount_sats and fee_rate required".into(),
                ));
            }
            let mut s = load_wallet_session(cli)?;
            let req = CreatePsbtRequest::from_parts(&b.to, b.amount_sats, b.fee_rate)
                .map_err(map_zinc_error)?;
            sync_and_reconcile_live(&mut s, cli.network_timeout_secs, cli.network_retries).await?;
            crate::commands::utxo::ensure_verified(&s.wallet)?;
            let result = s
                .wallet
                .create_bitcoin_transfer(&req)
                .map_err(map_zinc_error)?;
            let intent = json!(result.intent);
            let analysis = verify(cli, &s.wallet, kind, &result.psbt, &intent, false)?;
            // Preserve newly derived change scripts for later validation on restart.
            crate::persist_wallet_session(&mut s)?;
            return Ok((result.psbt, intent, analysis));
        }
        Kind::Rune | Kind::RuneBatch => {
            let action = if kind == Kind::Rune {
                let a: SingleRequest = parse(raw)?;
                RuneAction::Send {
                    rune: a.rune,
                    to: a.to,
                    fee_rate: a.fee_rate,
                    amount: None,
                    amount_raw: a.amount_raw,
                    amount_display: a.amount_display,
                    out_file: None,
                    dry_run: true,
                }
            } else {
                let a: Batch = parse(raw)?;
                RuneAction::SendBatch {
                    batch: Some(json!(a.transfers).to_string()),
                    file: None,
                    to: a.to,
                    fee_rate: a.fee_rate,
                    out_file: None,
                    dry_run: true,
                }
            };
            Box::pin(rune::run(cli, &RuneArgs { action })).await?
        }
        Kind::Inscription | Kind::Salvage => {
            let action = if kind == Kind::Inscription {
                let a: Send = parse(raw)?;
                InscriptionAction::Send {
                    id: a.id,
                    to: a.to,
                    plan: options(a.fee_rate, a.postage_sats),
                }
            } else {
                let a: Extract = parse(raw)?;
                InscriptionAction::Salvage {
                    outpoint: a.outpoint,
                    plan: options(a.fee_rate, a.postage_sats),
                }
            };
            Box::pin(inscription::run(cli, &InscriptionArgs { action })).await?
        }
        Kind::Extract => {
            let a: Extract = parse(raw)?;
            Box::pin(sat::run(
                cli,
                &SatArgs {
                    action: SatAction::Extract {
                        outpoint: a.outpoint,
                        plan: options(a.fee_rate, a.postage_sats),
                    },
                },
            ))
            .await?
        }
    };
    let mut result = serde_json::to_value(output).map_err(|e| AppError::Internal(e.to_string()))?;
    if result["safe_to_send"] != true {
        return Err(AppError::Policy(
            "transfer builder declined approval".into(),
        ));
    }
    Ok((
        parse(result["psbt"].take())?,
        result["intent"].take(),
        parse(result["analysis"].take())?,
    ))
}

fn allocations(a: &AnalysisResult) -> Vec<Value> {
    a.outputs.iter().map(|o|{
        let mut runes:Vec<_>=o.runes.iter().map(|r|(&r.rune_id,&r.amount)).collect();
        runes.sort();
        let mut inscriptions:Vec<_>=a.inscription_destinations.iter().filter(|(_,d)|d.vout==Some(o.vout)).map(|(id,d)|(id,d.offset)).collect();
        inscriptions.sort();
        let mut rare:Vec<_>=o.rare_sats.iter().map(|s|(s.number,s.offset,&s.rarity)).collect();
        rare.sort();
        json!({"vout":o.vout,"address":o.address,"value_sats":o.value,"change":o.is_change,"op_return":o.is_op_return,
        "runes":runes.iter().map(|(id,n)|json!({"rune_id":id,"amount_raw":n})).collect::<Vec<_>>(),
        "inscriptions":inscriptions.iter().map(|(id,offset)|json!({"id":id,"offset":offset})).collect::<Vec<_>>(),
        "rare_sats":rare.iter().map(|(number,offset,rarity)|json!({"number":number,"offset":offset,"rarity":rarity})).collect::<Vec<_>>()})
    }).collect()
}
pub(super) async fn prepare(
    cli: &Cli,
    kind: Kind,
    raw: Value,
    ttl: u64,
) -> Result<Review, AppError> {
    if !raw.is_object() || !(1..=86400).contains(&ttl) {
        return Err(AppError::Invalid(
            "expected request object and 1..86400 second expiry".into(),
        ));
    }
    let profile = read_profile(&profile_path(cli)?)?;
    let policy_hash = policy_hash(cli)?;
    let (psbt, intent, a) = Box::pin(construct(cli, kind, raw)).await?;
    let parsed = decode(&psbt)?;
    let inputs = parsed
        .unsigned_tx
        .input
        .iter()
        .map(|i| i.previous_output.to_string())
        .collect();
    let mut nonce = [0u8; 16];
    getrandom::getrandom(&mut nonce).map_err(|e| AppError::Internal(e.to_string()))?;
    let now = now_unix();
    Ok(Review {
        plan_id: hex::encode(nonce),
        kind,
        profile: service_config(cli).profile.into(),
        network: profile.network.to_string(),
        account_index: profile.account_index,
        wallet_scope: wallet_scope(&profile, true),
        policy_hash,
        created_at_unix: now,
        expires_at_unix: now + ttl,
        inputs,
        outputs: allocations(&a),
        fee_sats: a.fee_sats,
        intent,
        psbt,
    })
}
pub(super) fn compare(p: &Review, a: &AnalysisResult) -> Result<(), AppError> {
    if p.outputs != allocations(a)
        || p.fee_sats != a.fee_sats
        || !a.assets_verified
        || !a.sat_flow_reliable
    {
        return Err(AppError::Policy(
            "asset allocations or fees changed since review".into(),
        ));
    }
    Ok(())
}
pub(super) fn verify(
    cli: &Cli,
    w: &ZincWallet,
    kind: Kind,
    encoded: &str,
    intent: &Value,
    broadcast: bool,
) -> Result<AnalysisResult, AppError> {
    match kind {
        Kind::Btc => {
            let intent: BitcoinTransferIntent = parse(intent.clone())?;
            w.validate_bitcoin_transfer_psbt(&decode(encoded)?, &intent)
                .map_err(AppError::Policy)?;
            let (_, mut a, policy) = psbt::analyze_psbt_with_typed_policy(w, encoded)?;
            // Core has just proven every other output belongs to this wallet.
            // Its BTC builder can return change on the external descriptor.
            for output in &mut a.outputs {
                output.is_change = output.vout != intent.recipient_vout;
            }
            if a.inputs.iter().any(|i| {
                !i.is_mine
                    || !i.inscriptions.is_empty()
                    || !i.rare_sats.is_empty()
                    || !i.runes.is_empty()
            }) {
                return Err(AppError::Policy(
                    "BTC plan requires owned cardinal inputs".into(),
                ));
            }
            enforce_policy_for_analysis(
                &service_config(cli),
                w.network().into(),
                &a,
                broadcast,
                None,
                false,
            )?;
            psbt::enforce_policy_mode(cli, &policy)?;
            Ok(a)
        }
        Kind::Rune | Kind::RuneBatch => rune::check_verified(cli, w, encoded, intent, broadcast),
        _ => asset_plan::check_verified(cli, w, encoded, intent, broadcast),
    }
}
pub(super) fn sign(w: &mut ZincWallet, p: &Review) -> Result<String, AppError> {
    match p.kind {
        Kind::Btc => w
            .sign_bitcoin_transfer_psbt(
                &p.psbt,
                &parse(p.intent.clone())?,
                Some(SignOptions {
                    finalize: true,
                    ..Default::default()
                }),
            )
            .map_err(map_wallet_error),
        Kind::Rune | Kind::RuneBatch => rune::sign(w, &p.psbt, &p.intent),
        _ => asset_plan::sign(w, &p.psbt, &p.intent),
    }
}
