use crate::cli::{Cli, RuneAction, RuneArgs};
use crate::commands::psbt::{
    compute_psbt_sha256, derive_psbt_policy, enforce_policy_mode, PsbtPolicyDecision,
};
use crate::commands::utxo::ensure_verified;
use crate::error::AppError;
use crate::output::CommandOutput;
use crate::policy::{enforce_policy_for_analysis, load_effective_policy, SpendingCheckContext};
use crate::utils::maybe_write_text;
use crate::wallet_service::{
    map_wallet_error, map_zinc_error, sync_and_reconcile_live, WalletSession,
};
use crate::{load_wallet_session, persist_wallet_session, service_config};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use zinc_core::ordinals::shield::AnalysisResult;
use zinc_core::ordinals::types::{RuneBalance, RuneBalanceDisplay};
use zinc_core::{
    CreateRuneBatchTransferRequest, CreateRuneTransferRequest, RuneBatchTransferIntent,
    RuneBatchTransferItem, RuneTransferIntent, SignOptions, ZincWallet,
};

/// Deserializable mirror of [`RuneBalanceDisplay`] for loading display-only cached
/// rune balances stored in `AccountState::runes_json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CachedRuneBalanceDisplay {
    #[serde(flatten)]
    balance: RuneBalance,
    #[allow(clippy::option_option)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    parent: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    parent_resolved: Option<bool>,
}

impl From<CachedRuneBalanceDisplay> for RuneBalanceDisplay {
    fn from(value: CachedRuneBalanceDisplay) -> Self {
        Self {
            balance: value.balance,
            parent: value.parent,
            parent_resolved: value.parent_resolved,
        }
    }
}

pub async fn run(cli: &Cli, args: &RuneArgs) -> Result<CommandOutput, AppError> {
    match &args.action {
        RuneAction::List { limit, sync } => {
            if let Some(n) = limit {
                if *n == 0 {
                    return Err(AppError::Invalid(
                        "--limit must be greater than 0".to_string(),
                    ));
                }
            }

            let mut session = load_wallet_session(cli)?;
            if *sync {
                sync_and_reconcile_live(
                    &mut session,
                    cli.network_timeout_secs,
                    cli.network_retries,
                )
                .await?;
                if let Ok(_lock) = crate::lock::ProfileLock::acquire(&session.profile_path) {
                    let _ = persist_wallet_session(&mut session);
                }
            }

            let synced = session.wallet.ordinals_verified();
            let cached = !synced;
            let mut runes = if synced {
                session.wallet.rune_balances_for_display()
            } else {
                let in_memory = session.wallet.rune_balances_for_display();
                if in_memory.is_empty() {
                    load_cached_runes(session.profile.account_state().runes_json.as_deref())
                } else {
                    in_memory
                }
            };

            runes.sort_by(|a, b| {
                a.balance
                    .rune
                    .cmp(&b.balance.rune)
                    .then_with(|| a.balance.id.cmp(&b.balance.id))
            });

            if let Some(n) = limit {
                runes.truncate(*n);
            }

            Ok(CommandOutput::RuneList {
                runes,
                cached,
                synced,
            })
        }
        RuneAction::Sendable => {
            let mut session = load_wallet_session(cli)?;
            let live = sync_and_reconcile_live(
                &mut session,
                cli.network_timeout_secs,
                cli.network_retries,
            )
            .await?;
            if let Ok(_lock) = crate::lock::ProfileLock::acquire(&session.profile_path) {
                let _ = persist_wallet_session(&mut session);
            }
            let runes = sendable(&session.wallet, &crate::transfer::reserved_inputs(cli)?)?;
            Ok(CommandOutput::Generic(json!({
                "runes":runes, "cached":false, "synced":true,
                "ord_indexed_height": live.ord_indexed_height,
            })))
        }
        RuneAction::Send {
            rune,
            to,
            amount,
            amount_raw,
            amount_display,
            fee_rate,
            out_file,
            dry_run,
        } => {
            let quantity = Quantity::parse(
                amount.as_deref(),
                amount_raw.as_deref(),
                amount_display.as_deref(),
            )?;
            if rune.trim().is_empty() {
                return Err(AppError::Invalid("--rune cannot be empty".to_string()));
            }
            let mut session = transfer_session(cli, to, *fee_rate).await?;
            let (rune_id, divisibility) = resolve_rune_identifier(&session.wallet, rune)?;
            let raw = quantity.raw(divisibility)?.to_string();
            let mut transfer = session
                .wallet
                .create_rune_transfer(&CreateRuneTransferRequest {
                    rune_id: rune_id.clone(),
                    amount: raw.clone(),
                    recipient: to.clone(),
                    fee_rate_sat_vb: *fee_rate,
                    postage_sats: None,
                })
                .map_err(map_zinc_error)?;

            // Core returns an intent-validated analysis, including exact sends
            // with no runestone. Retain the true allocation flag in the report.
            let policy = check_delivery(
                cli,
                &session.wallet,
                &mut transfer.analysis,
                false,
                Some(*fee_rate),
                &[transfer.intent.recipient_vout],
            )?;
            let analysis = serde_json::to_value(&transfer.analysis).map_err(|e| {
                AppError::Internal(format!("failed to serialize Rune analysis: {e}"))
            })?;
            let intent = serde_json::to_value(&transfer.intent)
                .map_err(|e| AppError::Internal(format!("failed to serialize Rune intent: {e}")))?;
            crate::transfer::check_reservations(cli, &transfer.psbt)?;
            save_transfer(&mut session, &transfer.psbt, out_file.as_deref(), *dry_run)?;
            Ok(CommandOutput::RuneSend {
                psbt_sha256: compute_psbt_sha256(&transfer.psbt),
                psbt: transfer.psbt,
                dry_run: *dry_run,
                safe_to_send: policy.safe_to_send,
                inscription_risk: policy.inscription_risk.to_string(),
                policy_reasons: policy.policy_reasons,
                analysis,
                rune_id,
                amount: raw.clone(),
                amount_display: divisibility.map(|d| format_rune_display_amount(&raw, Some(d))),
                amount_raw: raw,
                divisibility,
                fee_sats: transfer.fee_sats,
                vsize: transfer.vsize,
                postage_sats: transfer.postage_sats,
                intent,
            })
        }
        RuneAction::SendBatch {
            batch,
            file,
            to,
            fee_rate,
            out_file,
            dry_run,
        } => {
            let entries = read_batch(batch.as_deref(), file.as_deref())?;
            let mut session = transfer_session(cli, to, *fee_rate).await?;
            let mut items = Vec::with_capacity(entries.len());
            for entry in &entries {
                let (rune_id, div) = resolve_rune_identifier(&session.wallet, &entry.rune)?;
                let quantity = Quantity::parse(
                    None,
                    entry.amount_raw.as_deref(),
                    entry.amount_display.as_deref(),
                )?;
                items.push(RuneBatchTransferItem {
                    rune_id,
                    amount: quantity.raw(div)?.to_string(),
                });
            }
            let capacity =
                ZincWallet::rune_batch_transfer_capacity(&items).map_err(map_zinc_error)?;
            if capacity < items.len() {
                return Err(AppError::Invalid(format!("Runestone fits only {capacity} transfers in canonical Rune ID order. Split the batch.")));
            }
            let mut result = session
                .wallet
                .create_rune_batch_transfer(&CreateRuneBatchTransferRequest {
                    transfers: items,
                    recipient: to.clone(),
                    fee_rate_sat_vb: *fee_rate,
                    postage_sats: None,
                })
                .map_err(map_zinc_error)?;
            let policy = check_delivery(
                cli,
                &session.wallet,
                &mut result.analysis,
                false,
                Some(*fee_rate),
                &batch_targets(&result.intent),
            )?;
            let transfers: Vec<Value> = result.intent.transfers.iter().map(|item| {
                let div = rune_divisibility(&session.wallet, &item.rune_id);
                json!({
                    "rune_id": item.rune_id, "amount": item.amount, "amount_raw": item.amount,
                    "amount_display": div.map(|d| format_rune_display_amount(&item.amount, Some(d))),
                    "divisibility":div, "recipient_vout":item.recipient_vout
                })
            }).collect();
            crate::transfer::check_reservations(cli, &result.psbt)?;
            save_transfer(&mut session, &result.psbt, out_file.as_deref(), *dry_run)?;
            Ok(CommandOutput::Generic(json!({
                "psbt":result.psbt,"psbt_sha256":compute_psbt_sha256(&result.psbt),
                "dry_run":dry_run, "safe_to_send":policy.safe_to_send,
                "inscription_risk":policy.inscription_risk,"policy_reasons":policy.policy_reasons,
                "analysis":result.analysis,"transfers":transfers,"fee_sats":result.fee_sats,
                "vsize":result.vsize, "postage_sats":result.postage_sats,"intent":result.intent
            })))
        }
    }
}

/// Start with Core's classification. Only deduct outpoints Core considers
/// eligible, so a mixed carrier is never counted twice.
pub(crate) fn sendable(
    wallet: &ZincWallet,
    reserved: &BTreeSet<String>,
) -> Result<Value, AppError> {
    ensure_verified(wallet)?;
    let balances = wallet.rune_sendable_balances().map_err(map_zinc_error)?;
    let mut pending: BTreeMap<String, (u128, u128)> = BTreeMap::new();
    let mismatch = || AppError::Policy("inconsistent verified Rune balance".into());
    for u in wallet.list_utxos() {
        if u.runes.is_empty() || u.has_rare_sats || u.has_inscription {
            continue;
        }
        let locked = reserved.contains(&format!("{}:{}", u.txid, u.vout));
        if u.confirmed && !locked {
            continue;
        }
        for rune in u.runes {
            let (held, unconfirmed) = pending.entry(rune.rune_id).or_default();
            let bucket = if locked { held } else { unconfirmed };
            let amount = rune.amount.parse::<u128>().map_err(|_| mismatch())?;
            *bucket = bucket.checked_add(amount).ok_or_else(mismatch)?;
        }
    }
    let mut rows = Vec::with_capacity(balances.len());
    for r in balances {
        let (held, unconfirmed) = pending.remove(&r.rune_id).unwrap_or_default();
        let available = r
            .sendable
            .parse::<u128>()
            .ok()
            .and_then(|n| n.checked_sub(held))
            .and_then(|n| n.checked_sub(unconfirmed))
            .ok_or_else(mismatch)?;
        rows.push(json!({
            "rune_id": r.rune_id,
            "divisibility": rune_divisibility(wallet, &r.rune_id),
            "total": r.total,
            "sendable": available.to_string(),
            "reserved": held.to_string(),
            "unconfirmed": unconfirmed.to_string(),
            "held_with_inscriptions": r.held_with_inscriptions,
            "held_with_rare_sats": r.held_with_rare_sats,
        }));
    }
    if !pending.is_empty() {
        return Err(mismatch());
    }
    Ok(Value::Array(rows))
}

async fn transfer_session(cli: &Cli, to: &str, fee_rate: f64) -> Result<WalletSession, AppError> {
    if to.trim().is_empty() {
        return Err(AppError::Invalid("--to cannot be empty".into()));
    }
    if !fee_rate.is_finite() || fee_rate <= 0.0 {
        return Err(AppError::Invalid(
            "--fee-rate must be a finite number greater than 0".into(),
        ));
    }
    let mut session = load_wallet_session(cli)?;
    session.require_seed_mode()?;
    load_effective_policy(&service_config(cli))?
        .effective
        .enforce(&SpendingCheckContext {
            network: session.profile.network,
            is_broadcast: false,
            spend_sats: None,
            fee_sats: None,
            fee_rate_sat_vb: Some(fee_rate),
            recipients: &[to.to_string()],
            touches_protected_assets: true,
        })?;
    sync_and_reconcile_live(&mut session, cli.network_timeout_secs, cli.network_retries).await?;
    ensure_verified(&session.wallet)?;
    Ok(session)
}

fn save_transfer(
    session: &mut WalletSession,
    psbt: &str,
    path: Option<&Path>,
    dry_run: bool,
) -> Result<(), AppError> {
    if !dry_run {
        if let Some(path) = path {
            maybe_write_text(Some(&path.display().to_string()), psbt)?;
        }
        persist_wallet_session(session)?;
    } else if let Ok(_lock) = crate::lock::ProfileLock::acquire(&session.profile_path) {
        let _ = persist_wallet_session(session);
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BatchItem {
    rune: String,
    amount_raw: Option<String>,
    amount_display: Option<String>,
}

pub(crate) fn batch_source(batch: Option<&str>, file: Option<&Path>) -> Result<String, AppError> {
    use std::io::Read;
    const LIMIT: usize = 64 * 1024;
    let mut text = String::new();
    match (batch, file) {
        (Some(raw), None) => text.push_str(raw),
        (None, Some(path)) => {
            std::fs::File::open(path)
                .and_then(|file| file.take((LIMIT + 1) as u64).read_to_string(&mut text))
                .map_err(|e| AppError::Config(format!("could not read Rune transfer file: {e}")))?;
        }
        _ => {
            return Err(AppError::Invalid(
                "specify exactly one of --file or --batch".into(),
            ))
        }
    }
    if text.len() > LIMIT {
        return Err(AppError::Invalid(
            "Rune transfer list exceeds 64 KiB".into(),
        ));
    }
    Ok(text)
}

fn read_batch(batch: Option<&str>, file: Option<&Path>) -> Result<Vec<BatchItem>, AppError> {
    let raw = batch_source(batch, file)?;
    let entries: Vec<BatchItem> = serde_json::from_str(&raw)
        .map_err(|e| AppError::Invalid(format!("invalid Rune transfer list: {e}")))?;
    if !(2..=32).contains(&entries.len()) {
        return Err(AppError::Invalid(
            "batch must contain between 2 and 32 different Runes".into(),
        ));
    }
    for item in &entries {
        if item.rune.trim().is_empty() {
            return Err(AppError::Invalid("Rune identifier cannot be empty".into()));
        }
        Quantity::parse(
            None,
            item.amount_raw.as_deref(),
            item.amount_display.as_deref(),
        )?;
    }
    Ok(entries)
}

/// Legacy --amount uses the presence of a decimal point to select units.
/// New callers specify units even for whole display amounts.
enum Quantity<'a> {
    Raw(&'a str),
    Display(&'a str),
}

impl<'a> Quantity<'a> {
    fn parse(
        legacy: Option<&'a str>,
        raw: Option<&'a str>,
        display: Option<&'a str>,
    ) -> Result<Self, AppError> {
        match (legacy, raw, display) {
            (Some(n), None, None) if n.contains('.') => Ok(Self::Display(n)),
            (Some(n), None, None) | (None, Some(n), None)
                if !n.trim().is_empty() && n.trim().bytes().all(|c| c.is_ascii_digit()) =>
            {
                Ok(Self::Raw(n))
            }
            (None, None, Some(n)) if !n.trim().is_empty() => Ok(Self::Display(n)),
            _ => Err(AppError::Invalid(
                "supply one positive Rune quantity using --amount-raw (integer base units) or --amount-display (display units)".into(),
            )),
        }
    }

    fn raw(&self, divisibility: Option<u8>) -> Result<u128, AppError> {
        match self {
            Self::Raw(n) => parse_rune_amount(n, None),
            Self::Display(n) if !n.contains('.') => {
                parse_rune_amount(&format!("{}.", n.trim()), divisibility)
            }
            Self::Display(n) => parse_rune_amount(n, divisibility),
        }
    }
}

fn batch_targets(intent: &RuneBatchTransferIntent) -> Vec<u32> {
    intent
        .transfers
        .iter()
        .map(|item| item.recipient_vout)
        .collect()
}

/// Only called with the result of a Core builder or analyze_validated_*.
/// Generic PSBT analysis must continue to warn on every default transfer.
fn check_delivery(
    cli: &Cli,
    wallet: &ZincWallet,
    analysis: &mut AnalysisResult,
    is_broadcast: bool,
    fee_rate: Option<f64>,
    targets: &[u32],
) -> Result<PsbtPolicyDecision, AppError> {
    if analysis.inputs.iter().any(|input| {
        !input.is_mine || !input.rare_sats.is_empty() || !input.inscriptions.is_empty()
    }) {
        return Err(AppError::Policy(
            "Rune transfers require owned inputs without inscriptions or protected rare sats"
                .into(),
        ));
    }
    // Core 0.17.3 builds both types of change at receive index zero.
    // Its generic is_change flag only covers the internal keychain. Classify
    // by the verified recipient output indices and exact wallet scripts so
    // policy and rolling grants count postage, not BTC returning to us.
    let taproot = wallet.peek_taproot_address(0);
    let payment = wallet
        .peek_payment_address(0)
        .unwrap_or_else(|| taproot.clone());
    let scripts = [taproot, payment].map(|addr| hex::encode(addr.script_pubkey().as_bytes()));
    for output in &mut analysis.outputs {
        if targets.contains(&output.vout) {
            output.is_change = false;
        } else if scripts.contains(&output.script_pubkey) {
            output.is_change = true;
        } else if !output.is_op_return || output.value != 0 {
            return Err(AppError::Policy(
                "Rune plan has an unexpected output outside the approved recipient or wallet"
                    .into(),
            ));
        }
    }
    enforce_policy_for_analysis(
        &service_config(cli),
        wallet.network().into(),
        analysis,
        is_broadcast,
        fee_rate,
        true,
    )?;
    let policy = if targets.len() == 1
        && analysis
            .rune_actions
            .as_ref()
            .is_some_and(|a| a.default_transfer_without_runestone)
    {
        // Do not erase the fact from the output. Only the generic warning
        // about an unspecified allocation is inapplicable to this exact intent.
        let mut verified = analysis.clone();
        if let Some(actions) = &mut verified.rune_actions {
            actions.default_transfer_without_runestone = false;
        }
        derive_psbt_policy(&verified)
    } else {
        derive_psbt_policy(analysis)
    };
    enforce_policy_mode(cli, &policy)?;
    Ok(policy)
}

enum Intent {
    Single(RuneTransferIntent),
    Batch(RuneBatchTransferIntent),
}

fn decode_intent(intent: &Value) -> Result<Intent, AppError> {
    if intent.get("transfers").is_some() {
        serde_json::from_value(intent.clone()).map(Intent::Batch)
    } else {
        serde_json::from_value(intent.clone()).map(Intent::Single)
    }
    .map_err(|e| AppError::Policy(format!("invalid stored Rune intent: {e}")))
}

/// Validate the stored intent against this exact transaction on fresh state.
/// Called before signing and again before broadcast, including after resume.
pub(crate) fn check_verified(
    cli: &Cli,
    wallet: &ZincWallet,
    psbt: &str,
    intent: &Value,
    is_broadcast: bool,
) -> Result<AnalysisResult, AppError> {
    ensure_verified(wallet)?;
    let bytes = B64
        .decode(psbt.trim())
        .map_err(|e| AppError::Invalid(format!("invalid PSBT base64: {e}")))?;
    let parsed = bitcoin::psbt::Psbt::deserialize(&bytes)
        .map_err(|e| AppError::Invalid(format!("invalid PSBT: {e}")))?;
    let intent = decode_intent(intent)?;
    let mut analysis = match &intent {
        Intent::Single(i) => wallet.analyze_validated_rune_transfer_psbt(&parsed, i),
        Intent::Batch(i) => wallet.analyze_validated_rune_batch_transfer_psbt(&parsed, i),
    }
    .map_err(|e| AppError::Policy(format!("Rune allocation verification failed: {e}")))?;
    let targets = match &intent {
        Intent::Single(i) => vec![i.recipient_vout],
        Intent::Batch(i) => batch_targets(i),
    };
    check_delivery(cli, wallet, &mut analysis, is_broadcast, None, &targets)?;
    Ok(analysis)
}

/// Sign only the reviewed plan. Core independently revalidates the supplied intent.
pub(crate) fn sign(
    wallet: &mut ZincWallet,
    psbt: &str,
    intent: &Value,
) -> Result<String, AppError> {
    ensure_verified(wallet)?;
    let options = Some(SignOptions {
        finalize: true,
        ..Default::default()
    });
    match decode_intent(intent)? {
        Intent::Single(i) => wallet.sign_rune_transfer_psbt(psbt, &i, options),
        Intent::Batch(i) => wallet.sign_rune_batch_transfer_psbt(psbt, &i, options),
    }
    .map_err(map_wallet_error)
}

fn rune_divisibility(wallet: &ZincWallet, id: &str) -> Option<u8> {
    wallet.rune_info(id).map(|i| i.divisibility).or_else(|| {
        wallet
            .rune_balances()
            .iter()
            .find(|b| b.id.as_deref() == Some(id))
            .and_then(|b| b.divisibility)
    })
}

fn load_cached_runes(raw_json: Option<&str>) -> Vec<RuneBalanceDisplay> {
    let Some(raw) = raw_json else {
        return Vec::new();
    };
    serde_json::from_str::<Vec<CachedRuneBalanceDisplay>>(raw)
        .map(|items| items.into_iter().map(Into::into).collect())
        .unwrap_or_default()
}

fn normalize_rune_name(name: &str) -> String {
    name.chars()
        .filter(|c| !matches!(c, '•' | '.' | ' ' | '\t' | '\n' | '\r'))
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

fn is_canonical_rune_id(value: &str) -> bool {
    let Some((block, tx)) = value.split_once(':') else {
        return false;
    };
    !block.is_empty()
        && !tx.is_empty()
        && block.chars().all(|c| c.is_ascii_digit())
        && tx.chars().all(|c| c.is_ascii_digit())
        && block.parse::<u64>().is_ok()
        && tx.parse::<u32>().is_ok()
}

fn resolve_rune_identifier(
    wallet: &zinc_core::ZincWallet,
    query: &str,
) -> Result<(String, Option<u8>), AppError> {
    let trimmed = query.trim();
    if is_canonical_rune_id(trimmed) {
        let div = rune_divisibility(wallet, trimmed);
        return Ok((trimmed.to_string(), div));
    }

    if let Some(info) = wallet.rune_info(trimmed) {
        return Ok((info.id, Some(info.divisibility)));
    }

    let normalized_query = normalize_rune_name(trimmed);
    for bal in wallet.rune_balances() {
        if bal.rune.eq_ignore_ascii_case(trimmed)
            || normalize_rune_name(&bal.rune) == normalized_query
        {
            if let Some(id) = &bal.id {
                let div = bal
                    .divisibility
                    .or_else(|| wallet.rune_info(id).map(|i| i.divisibility));
                return Ok((id.clone(), div));
            }
        }
    }

    Err(AppError::NotFound(format!(
        "rune '{trimmed}' not found in wallet holdings (specify canonical block:tx rune ID or run 'zinc-cli rune list --sync')"
    )))
}

/// Parse a rune amount supplied as either:
/// - a decimal string containing `.` (scaled by `10^divisibility`, exact base-10 arithmetic), or
/// - a raw integer base-unit `u128` string (no `.`).
pub(crate) fn parse_rune_amount(raw: &str, divisibility: Option<u8>) -> Result<u128, AppError> {
    let s = raw.trim();
    if s.is_empty() {
        return Err(AppError::Invalid("rune amount cannot be empty".to_string()));
    }
    if s.starts_with('-') || s.starts_with('+') {
        return Err(AppError::Invalid(format!(
            "rune amount must be a positive unsigned value: '{s}'"
        )));
    }

    if let Some((whole_str, frac_str)) = s.split_once('.') {
        if frac_str.contains('.') {
            return Err(AppError::Invalid(format!(
                "invalid decimal rune amount '{s}': multiple decimal points"
            )));
        }
        if whole_str.is_empty() && frac_str.is_empty() {
            return Err(AppError::Invalid(format!(
                "invalid decimal rune amount '{s}'"
            )));
        }
        if !whole_str.chars().all(|c| c.is_ascii_digit())
            || !frac_str.chars().all(|c| c.is_ascii_digit())
        {
            return Err(AppError::Invalid(format!(
                "invalid decimal rune amount '{s}': non-digit characters"
            )));
        }

        let div = divisibility.ok_or_else(|| {
            AppError::Invalid(format!(
                "cannot parse decimal rune amount '{s}' without known rune divisibility; pass raw integer base units instead"
            ))
        })?;
        let div_usize = usize::from(div);
        if frac_str.len() > div_usize {
            return Err(AppError::Invalid(format!(
                "decimal amount '{s}' has {} fractional digits, exceeding rune divisibility ({div})",
                frac_str.len()
            )));
        }

        let scale = 10_u128
            .checked_pow(u32::from(div))
            .ok_or_else(|| AppError::Invalid(format!("rune divisibility {div} overflows u128")))?;
        let whole: u128 = if whole_str.is_empty() {
            0
        } else {
            whole_str.parse::<u128>().map_err(|_| {
                AppError::Invalid(format!("rune amount whole part overflows u128: '{s}'"))
            })?
        };
        let padded_frac = format!("{frac_str:0<div_usize$}");
        let frac: u128 = if padded_frac.is_empty() {
            0
        } else {
            padded_frac.parse::<u128>().map_err(|_| {
                AppError::Invalid(format!("rune amount fractional part overflows u128: '{s}'"))
            })?
        };
        let total = whole
            .checked_mul(scale)
            .and_then(|v| v.checked_add(frac))
            .ok_or_else(|| AppError::Invalid(format!("rune amount overflows u128: '{s}'")))?;
        if total == 0 {
            return Err(AppError::Invalid(
                "rune amount must be greater than zero".to_string(),
            ));
        }
        Ok(total)
    } else {
        let value = s.parse::<u128>().map_err(|_| {
            AppError::Invalid(format!(
                "invalid rune amount '{s}': expected decimal or raw unsigned integer"
            ))
        })?;
        if value == 0 {
            return Err(AppError::Invalid(
                "rune amount must be greater than zero".to_string(),
            ));
        }
        Ok(value)
    }
}

/// Format a raw `u128` base-unit rune amount into a human-readable decimal string.
#[must_use]
pub fn format_rune_display_amount(raw: &str, divisibility: Option<u8>) -> String {
    let div = usize::from(divisibility.unwrap_or(0));
    if div == 0 {
        return raw.to_string();
    }
    let trimmed = raw.trim();
    if !trimmed.chars().all(|c| c.is_ascii_digit()) || trimmed.is_empty() {
        return trimmed.to_string();
    }
    if trimmed.len() <= div {
        let zeros = "0".repeat(div - trimmed.len());
        let frac = format!("{zeros}{trimmed}");
        let frac_trimmed = frac.trim_end_matches('0');
        if frac_trimmed.is_empty() {
            "0".to_string()
        } else {
            format!("0.{frac_trimmed}")
        }
    } else {
        let split = trimmed.len() - div;
        let (whole, frac) = trimmed.split_at(split);
        let frac_trimmed = frac.trim_end_matches('0');
        if frac_trimmed.is_empty() {
            whole.to_string()
        } else {
            format!("{whole}.{frac_trimmed}")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{format_rune_display_amount, is_canonical_rune_id, parse_rune_amount};

    #[test]
    fn explicit_units_never_change_when_a_decimal_point_is_removed() {
        use super::Quantity;
        for display in ["10", "10.0", "10.00"] {
            assert_eq!(
                Quantity::parse(None, None, Some(display))
                    .unwrap()
                    .raw(Some(2))
                    .unwrap(),
                1000
            );
        }
        assert_eq!(
            Quantity::parse(None, Some("10"), None)
                .unwrap()
                .raw(Some(2))
                .unwrap(),
            10
        );
        assert_eq!(
            Quantity::parse(Some("10"), None, None)
                .unwrap()
                .raw(Some(2))
                .unwrap(),
            10
        );
        assert_eq!(
            Quantity::parse(Some("10.0"), None, None)
                .unwrap()
                .raw(Some(2))
                .unwrap(),
            1000
        );
        assert_eq!(
            Quantity::parse(None, Some(&u128::MAX.to_string()), None)
                .unwrap()
                .raw(None)
                .unwrap(),
            u128::MAX
        );
        assert!(Quantity::parse(None, None, Some("10"))
            .unwrap()
            .raw(None)
            .is_err());
        assert!(Quantity::parse(None, None, Some("10"))
            .unwrap()
            .raw(Some(38))
            .is_err());
        assert!(Quantity::parse(None, Some("10.0"), None).is_err());
        assert!(Quantity::parse(None, None, None).is_err());
        assert!(Quantity::parse(None, Some("10"), Some("10")).is_err());
    }

    #[test]
    fn batch_requires_explicit_unambiguous_string_quantities() {
        for invalid in [
            "[]",
            r#"[{"rune":"1:1","amount":"1"},{"rune":"1:2","amount_raw":"1"}]"#,
            r#"[{"rune":"1:1","amount_raw":1},{"rune":"1:2","amount_raw":"1"}]"#,
            r#"[{"rune":"1:1","amount_raw":"2","amount_display":"2"},{"rune":"1:2","amount_raw":"1"}]"#,
            r#"[{"rune":"1:1","amount_raw":"2","other":0},{"rune":"1:2","amount_raw":"1"}]"#,
        ] {
            assert!(super::read_batch(Some(invalid), None).is_err());
        }
    }

    #[test]
    fn canonical_rune_id_validation() {
        assert!(is_canonical_rune_id("840000:1"));
        assert!(is_canonical_rune_id("1:0"));
        assert!(!is_canonical_rune_id("DOG•GO•TO•THE•MOON"));
        assert!(!is_canonical_rune_id("840000:"));
        assert!(!is_canonical_rune_id(":1"));
        assert!(!is_canonical_rune_id("abc:1"));
    }

    #[test]
    fn parse_rune_amount_handles_raw_and_decimal_precisely() {
        assert_eq!(parse_rune_amount("1000", Some(2)).unwrap(), 1000);
        assert_eq!(parse_rune_amount("1000", None).unwrap(), 1000);
        assert_eq!(parse_rune_amount("1.5", Some(2)).unwrap(), 150);
        assert_eq!(parse_rune_amount("0.05", Some(2)).unwrap(), 5);
        assert_eq!(parse_rune_amount("12.3400", Some(5)).unwrap(), 1_234_000);
        assert_eq!(
            parse_rune_amount("210000000000000000000000", Some(16)).unwrap(),
            210_000_000_000_000_000_000_000_u128
        );

        assert!(parse_rune_amount("0", Some(2)).is_err());
        assert!(parse_rune_amount("0.00", Some(2)).is_err());
        assert!(parse_rune_amount("-1", Some(2)).is_err());
        assert!(parse_rune_amount("1.234", Some(2)).is_err());
        assert!(parse_rune_amount("1.5", None).is_err());
    }

    #[test]
    fn format_rune_display_amount_renders_decimals() {
        assert_eq!(format_rune_display_amount("150", Some(2)), "1.5");
        assert_eq!(format_rune_display_amount("5", Some(2)), "0.05");
        assert_eq!(format_rune_display_amount("100", Some(2)), "1");
        assert_eq!(format_rune_display_amount("42", Some(0)), "42");
        assert_eq!(format_rune_display_amount("42", None), "42");
    }
}
