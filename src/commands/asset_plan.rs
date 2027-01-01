//! Build unsigned plans from verified public Core facts. Authorization binds
//! every input/output plus the operation-specific asset disposition.
use crate::assets_cli::PlanArgs;
use crate::cli::Cli;
use crate::commands::portfolio::{outpoint, reconcile};
use crate::commands::psbt::{analyze_psbt_with_typed_policy, compute_psbt_sha256};
use crate::commands::utxo::{ensure_verified, is_spendable_utxo};
use crate::error::AppError;
use crate::output::CommandOutput;
use crate::policy::enforce_policy_for_analysis;
use crate::service_config;
use crate::utils::maybe_write_text;
use crate::wallet_service::{map_wallet_error, map_zinc_error, ProfileModeArg};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use bitcoin::{psbt::Psbt, Address, Amount, Sequence, Transaction, TxIn, TxOut, Witness};
use serde_json::{json, Value};
use std::str::FromStr;
use zinc_core::ordinals::shield::{AnalysisResult, WarningLevel};
use zinc_core::review_facts::FindingCode;
use zinc_core::wallet::tx::fees::{fee_for_vsize, fee_rate_from_sat_per_vb_f64};
use zinc_core::wallet::UtxoItem;
use zinc_core::{
    CoinControlAction, CoinControlIntentRequest, ConstructedTransactionIntent as Intent,
    ConstructedTransactionIntentRequest as Request, InscriptionTransferIntentRequest, SignOptions,
    ZincWallet,
};

pub(crate) enum Operation<'a> {
    Send { id: &'a str, to: &'a str },
    Salvage(&'a str),
    Extract(&'a str),
}

fn decode(encoded: &str) -> Result<Psbt, AppError> {
    let bytes = B64
        .decode(encoded)
        .map_err(|e| AppError::Invalid(format!("invalid asset PSBT encoding: {e}")))?;
    Psbt::deserialize(&bytes).map_err(|e| AppError::Invalid(format!("invalid asset PSBT: {e}")))
}

/// Transfer the entire carrier at its original offset. The first output
/// exactly matches the first input value. Only Core-selected clean funding
/// follows, so no portion of the inscription output enters the fee.
fn build_send(
    wallet: &ZincWallet,
    id: &str,
    to: &str,
    plan: &PlanArgs,
) -> Result<(Psbt, Request), AppError> {
    let recipient = Address::from_str(to)
        .map_err(|e| AppError::Invalid(e.to_string()))?
        .require_network(wallet.network())
        .map_err(|e| AppError::Invalid(e.to_string()))?;
    if !recipient.script_pubkey().is_p2tr() {
        return Err(AppError::Invalid(
            "inscription recipient must be a Taproot address".into(),
        ));
    }
    let ids = vec![id.to_owned()];
    let facts = wallet
        .inscription_transfer_construction_snapshot(&ids)
        .map_err(AppError::Policy)?;
    let source = facts
        .inscriptions()
        .first()
        .ok_or_else(|| AppError::Policy("inscription input missing".into()))?;
    if source.txout().value.to_sat() > plan.postage_sats {
        return Err(AppError::Policy(format!("carrier value {} exceeds --postage-sats cap {}, review the whole carrier or salvage excess first",source.txout().value.to_sat(),plan.postage_sats)));
    }
    let rate = fee_rate_from_sat_per_vb_f64(plan.fee_rate).map_err(map_zinc_error)?;
    let change = wallet
        .peek_payment_address(0)
        .unwrap_or_else(|| wallet.peek_taproot_address(0));
    let mut tx = Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![],
        output: vec![
            TxOut {
                value: source.txout().value,
                script_pubkey: recipient.script_pubkey(),
            },
            TxOut {
                value: Amount::ZERO,
                script_pubkey: change.script_pubkey(),
            },
        ],
    };
    let mut prevouts = vec![];
    let mut funding = 0u64;
    let candidates = std::iter::once((source.satpoint().outpoint, source.txout()))
        .chain(facts.fee_inputs().iter().map(|u| (u.outpoint(), u.txout())));
    for (op, prevout) in candidates {
        let mut witness = Witness::new();
        if prevout.script_pubkey.is_p2tr() {
            witness.push([0u8; 64]);
        } else if prevout.script_pubkey.is_p2wpkh() {
            witness.push([0u8; 73]);
            witness.push([0u8; 33]);
        } else {
            return Err(AppError::Capability(
                "inscription sends require Taproot or native SegWit inputs".into(),
            ));
        }
        tx.input.push(TxIn {
            previous_output: op,
            sequence: Sequence::ENABLE_RBF_NO_LOCKTIME,
            witness,
            ..Default::default()
        });
        prevouts.push(prevout.clone());
        if prevouts.len() == 1 {
            continue;
        }
        funding = funding
            .checked_add(prevout.value.to_sat())
            .ok_or_else(|| AppError::Invalid("funding value overflow".into()))?;
        let fee = fee_for_vsize(rate, tx.vsize() as u64);
        if funding < fee {
            continue;
        }
        let remainder = Amount::from_sat(funding - fee);
        if remainder < change.script_pubkey().minimal_non_dust() {
            tx.output.pop();
        } else {
            tx.output[1].value = remainder;
        }
        for input in &mut tx.input {
            input.witness.clear();
        }
        let mut psbt = Psbt::from_unsigned_tx(tx).map_err(|e| AppError::Internal(e.to_string()))?;
        for (input, prevout) in psbt.inputs.iter_mut().zip(prevouts) {
            input.witness_utxo = Some(prevout);
        }
        if !wallet.inscription_transfer_snapshot_is_current(&facts) {
            return Err(AppError::Policy(
                "inscription construction facts expired".into(),
            ));
        }
        return Ok((
            psbt,
            Request::InscriptionTransfer(InscriptionTransferIntentRequest {
                inscription_ids: ids,
                recipient: recipient.to_string(),
            }),
        ));
    }
    Err(AppError::InsufficientFunds(
        "inscription transfer needs an additional clean confirmed payment output for fees".into(),
    ))
}

fn source<'a>(
    operation: &Operation<'_>,
    outputs: &'a [UtxoItem],
) -> Result<&'a UtxoItem, AppError> {
    let u = outputs
        .iter()
        .find(|u| match operation {
            Operation::Send { id, .. } => u.inscription_ids.iter().any(|s| s == id),
            Operation::Salvage(op) | Operation::Extract(op) => outpoint(u) == *op,
        })
        .ok_or_else(|| AppError::NotFound("asset not found in verified holdings".into()))?;
    if !u.confirmed || !u.runes.is_empty() {
        return Err(AppError::Policy(
            "asset planning requires a confirmed output without Runes".into(),
        ));
    }
    if !matches!(operation, Operation::Extract(_))
        && (u.has_rare_sats || u.inscription_ids.len() != 1)
    {
        return Err(AppError::Policy(
            "inscription operation requires one isolated inscription without rare sats".into(),
        ));
    }
    Ok(u)
}

pub(crate) async fn build(
    cli: &Cli,
    operation: Operation<'_>,
    plan: &PlanArgs,
) -> Result<CommandOutput, AppError> {
    if plan.postage_sats < 546 || plan.postage_sats > Amount::MAX_MONEY.to_sat() {
        return Err(AppError::Invalid(
            "--postage-sats must be at least 546 and within the Bitcoin supply".into(),
        ));
    }
    fee_rate_from_sat_per_vb_f64(plan.fee_rate).map_err(map_zinc_error)?;
    let inventory = reconcile(cli).await?;
    if inventory.session.profile.mode == ProfileModeArg::WatchAddress {
        return Err(AppError::Capability(
            "address-only profiles cannot prepare protected asset transactions".into(),
        ));
    }
    let wallet = &inventory.session.wallet;
    let u = source(&operation, &inventory.outputs)?;
    let (parsed, request) = match operation {
        Operation::Send { id, to } => build_send(wallet, id, to, plan)?,
        Operation::Extract(op) | Operation::Salvage(op) => {
            let tap = wallet.peek_taproot_address(0).to_string();
            let change = wallet
                .peek_payment_address(0)
                .map_or_else(|| tap.clone(), |a| a.to_string());
            let selected_outpoints = vec![op.to_owned()];
            let (psbt, action) = if matches!(operation, Operation::Extract(_)) {
                (
                    wallet.plan_extract_rare_sats_base64(
                        op,
                        plan.fee_rate,
                        plan.postage_sats,
                        &tap,
                        &change,
                    ),
                    CoinControlAction::ExtractRareSats,
                )
            } else {
                (
                    wallet.plan_salvage_base64(
                        &selected_outpoints,
                        plan.fee_rate,
                        plan.postage_sats,
                        &tap,
                        &change,
                    ),
                    CoinControlAction::Salvage,
                )
            };
            (
                decode(&psbt.map_err(map_zinc_error)?)?,
                Request::CoinControl(CoinControlIntentRequest {
                    action,
                    selected_outpoints,
                }),
            )
        }
    };
    let intent = wallet
        .create_constructed_transaction_intent(&parsed, request)
        .map_err(AppError::Policy)?;
    let intent = serde_json::to_value(&intent).map_err(|e| AppError::Internal(e.to_string()))?;
    let psbt = B64.encode(parsed.serialize());
    crate::transfer::check_reservations(cli, &psbt)?;
    let analysis = check_verified(cli, wallet, &psbt, &intent, false)?;
    if !plan.dry_run {
        if let Some(file) = &plan.out_file {
            maybe_write_text(Some(&file.display().to_string()), &psbt)?;
        }
    }
    Ok(CommandOutput::Generic(json!({
        "psbt":psbt,"psbt_sha256":compute_psbt_sha256(&psbt),"dry_run":plan.dry_run,
        "source":outpoint(u),"source_value_sats":u.value_sats,"fee_sats":analysis.fee_sats,
        "safe_to_send":true,"analysis":analysis,"intent":intent,
        "verification":inventory.verification
    })))
}

fn checked_intent(wallet: &ZincWallet, encoded: &str, intent: &Value) -> Result<Intent, AppError> {
    ensure_verified(wallet)?;
    let psbt = decode(encoded)?;
    let intent: Intent = serde_json::from_value(intent.clone())
        .map_err(|e| AppError::Policy(format!("invalid stored asset intent: {e}")))?;
    wallet
        .validate_constructed_transaction_psbt(&psbt, &intent)
        .map_err(AppError::Policy)?;
    let outputs = wallet.list_utxos();
    for (i, input) in psbt.unsigned_tx.input.iter().enumerate() {
        let op = input.previous_output;
        let u = outputs
            .iter()
            .find(|u| u.txid == op.txid.to_string() && u.vout == op.vout)
            .ok_or_else(|| AppError::Policy("asset plan input no longer unspent".into()))?;
        if i > 0 {
            if !is_spendable_utxo(u) {
                return Err(AppError::Policy(
                    "asset plan fee input no longer clean".into(),
                ));
            }
            continue;
        }
        let valid = match &intent {
            Intent::InscriptionTransfer(_) => {
                u.inscription_ids.len() == 1
                    && !u.has_rare_sats
                    && psbt
                        .unsigned_tx
                        .output
                        .first()
                        .is_some_and(|o| o.value.to_sat() == u.value_sats)
            }
            Intent::CoinControl(c) => match c.action {
                CoinControlAction::Salvage => {
                    u.inscription_ids.len() == 1
                        && !u.has_rare_sats
                        && psbt.unsigned_tx.input.len() == 1
                }
                CoinControlAction::ExtractRareSats => u.has_rare_sats,
                _ => false,
            },
            _ => false,
        };
        if !valid || !u.confirmed || !u.runes.is_empty() {
            return Err(AppError::Policy(
                "asset plan source or operation is no longer valid".into(),
            ));
        }
    }
    Ok(intent)
}

pub(crate) fn check_verified(
    cli: &Cli,
    wallet: &ZincWallet,
    psbt: &str,
    intent: &Value,
    is_broadcast: bool,
) -> Result<AnalysisResult, AppError> {
    let intent = checked_intent(wallet, psbt, intent)?;
    let (_, mut analysis, policy) = analyze_psbt_with_typed_policy(wallet, psbt)?;
    // Core's generic change flag only recognizes the internal keychain.
    // Our constructed plans use receive index zero for protected returns
    // and cardinal change. Verify each script before excluding its value
    // from spending limits. Always charge the explicit inscription carrier.
    let taproot = wallet.peek_taproot_address(0);
    let payment = wallet
        .peek_payment_address(0)
        .unwrap_or_else(|| taproot.clone());
    let scripts = [taproot, payment].map(|address| hex::encode(address.script_pubkey().as_bytes()));
    for output in &mut analysis.outputs {
        if output.vout == 0 && matches!(&intent, Intent::InscriptionTransfer(_)) {
            output.is_change = false;
        } else if scripts.contains(&output.script_pubkey) {
            output.is_change = true;
        } else {
            return Err(AppError::Policy("unexpected asset return script".into()));
        }
    }
    enforce_policy_for_analysis(
        &service_config(cli),
        wallet.network().into(),
        &analysis,
        is_broadcast,
        None,
        true,
    )?;
    // Only wallet-owned Core coin-control plans may intentionally change
    // postage or reposition a rare sat. Preserve the full warnings in the
    // review, and reject any other finding or unexpected warning.
    let coin_control = matches!(&intent, Intent::CoinControl(_));
    let extraction =
        matches!(&intent,Intent::CoinControl(c) if c.action==CoinControlAction::ExtractRareSats);
    let expected = analysis.findings.iter().all(|finding| {
        finding.severity == WarningLevel::Safe
            || (finding.severity == WarningLevel::Warn
                && match finding.code {
                    FindingCode::PostageChanged => coin_control,
                    FindingCode::RareSatMovement => extraction,
                    _ => false,
                })
    });
    let warnings_expected=analysis.warnings.iter().all(|w|{
        (coin_control && w.starts_with("Inscription ") && w.contains(" UTXO size changed ("))
        || (extraction && w=="This transaction moves protected rare sats. Verify their highlighted destination before signing.")
    });
    if !expected
        || !warnings_expected
        || analysis.warning_level == WarningLevel::Danger
        || (analysis.warning_level == WarningLevel::Warn && analysis.findings.is_empty())
        || !analysis.sat_flow_reliable
        || !analysis.assets_verified
        || !analysis.inscriptions_burned.is_empty()
        || !analysis.rare_sats_burned.is_empty()
        || analysis.rune_actions.is_some()
        || analysis.outputs.iter().any(|o| o.is_dust || o.is_op_return)
        || !analysis.new_inscriptions.is_empty()
    {
        return Err(AppError::Policy(format!(
            "asset plan failed Shield review: {}",
            policy.policy_reasons.join(", ")
        )));
    }
    Ok(analysis)
}

pub(crate) fn sign(
    wallet: &mut ZincWallet,
    psbt: &str,
    intent: &Value,
) -> Result<String, AppError> {
    let intent = checked_intent(wallet, psbt, intent)?;
    wallet
        .sign_companion_constructed_transaction_psbt(
            psbt,
            &intent,
            Some(SignOptions {
                finalize: true,
                ..Default::default()
            }),
        )
        .map_err(map_wallet_error)
}
