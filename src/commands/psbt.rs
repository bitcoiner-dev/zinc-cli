use crate::cli::{Cli, PolicyMode, PsbtAction, PsbtArgs};
use crate::error::AppError;
use crate::output::CommandOutput;
use crate::policy::{enforce_policy_for_analysis, load_effective_policy, SpendingCheckContext};
use crate::utils::{maybe_write_text, parse_indices, resolve_psbt_source, sha256_hex};
use crate::wallet_service::{map_wallet_error, map_zinc_error, sync_and_reconcile_live};
use crate::{load_wallet_session, persist_wallet_session, service_config};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::Read;
use std::time::Duration;
use zinc_core::ordinals::shield::{AnalysisResult, WarningLevel};
use zinc_core::psbt_batch::{PsbtBatchRequestV1, PsbtSigningEntryV1};
use zinc_core::{CreatePsbtRequest, SignOptions, ZincWallet};

const MAX_BATCH_INPUT_BYTES: usize = 512 * 1024;
const MAX_BATCH_ENTRIES: usize = 16;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct CliBatchEntryInput {
    id: String,
    psbt: String,
    #[serde(default)]
    sign_inputs: Option<Vec<usize>>,
    #[serde(default)]
    sighash: Option<u8>,
    #[serde(default)]
    finalize: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum CliBatchPayload {
    Array(Vec<CliBatchEntryInput>),
    Object { entries: Vec<CliBatchEntryInput> },
}

#[derive(Debug, Clone, Serialize)]
pub struct PsbtSignBatchEntryOutput {
    pub id: String,
    pub psbt: String,
    pub psbt_sha256: String,
    pub safe_to_send: bool,
    pub inscription_risk: String,
    pub policy_reasons: Vec<String>,
}

pub async fn run(cli: &Cli, args: &PsbtArgs) -> Result<CommandOutput, AppError> {
    let psbt_stdin = match &args.action {
        PsbtAction::Create { .. } => false,
        PsbtAction::Analyze { psbt_stdin, .. }
        | PsbtAction::Sign { psbt_stdin, .. }
        | PsbtAction::Broadcast { psbt_stdin, .. } => *psbt_stdin,
        PsbtAction::SignBatch { batch_stdin, .. } => *batch_stdin,
    };
    if cli.password_stdin && psbt_stdin {
        return Err(AppError::Invalid(
            "--password-stdin cannot be combined with --psbt-stdin or --batch-stdin".to_string(),
        ));
    }

    match &args.action {
        PsbtAction::Create {
            to,
            amount_sats,
            fee_rate,
            out_file,
            dry_run,
        } => {
            if !fee_rate.is_finite() || *fee_rate <= 0.0 {
                return Err(AppError::Invalid(
                    "--fee-rate must be a finite number greater than 0".to_string(),
                ));
            }
            let request = CreatePsbtRequest::from_parts(to, *amount_sats, *fee_rate)
                .map_err(map_zinc_error)?;
            let mut session = load_wallet_session(cli)?;
            let svc = service_config(cli);

            // Pre-flight spending guardrail check (never bypassed by --policy-mode warn).
            let loaded_policy = load_effective_policy(&svc)?;
            if loaded_policy.effective.has_any_constraint() {
                let recipients = vec![to.clone()];
                loaded_policy.effective.enforce(&SpendingCheckContext {
                    network: session.profile.network,
                    is_broadcast: false,
                    spend_sats: Some(*amount_sats),
                    fee_sats: None,
                    fee_rate_sat_vb: Some(*fee_rate),
                    recipients: &recipients,
                    touches_protected_assets: false,
                })?;
            }

            sync_and_reconcile_live(&mut session, cli.network_timeout_secs, cli.network_retries)
                .await?;

            let psbt = session
                .wallet
                .create_psbt_base64(&request)
                .map_err(map_zinc_error)?;

            // Post-build spending guardrail check against exact fee_sats and Shield outputs.
            if loaded_policy.effective.has_any_constraint() {
                let (_, typed_analysis, _) =
                    analyze_psbt_with_typed_policy(&session.wallet, &psbt)?;
                enforce_policy_for_analysis(
                    &svc,
                    session.profile.network,
                    &typed_analysis,
                    false,
                    Some(*fee_rate),
                    false,
                )?;
            }

            let psbt_sha256 = compute_psbt_sha256(&psbt);

            if !*dry_run {
                if let Some(path) = out_file {
                    maybe_write_text(Some(&path.display().to_string()), &psbt)?;
                }
                persist_wallet_session(&mut session)?;
            }

            Ok(CommandOutput::PsbtCreate {
                psbt,
                psbt_sha256,
                dry_run: *dry_run,
            })
        }
        PsbtAction::Analyze {
            psbt,
            psbt_file,
            psbt_stdin,
            offline,
        } => {
            let source = resolve_psbt_source(psbt.as_deref(), psbt_file.as_deref(), *psbt_stdin)?;
            let mut session = load_wallet_session(cli)?;
            if !*offline {
                sync_and_reconcile_live(
                    &mut session,
                    cli.network_timeout_secs,
                    cli.network_retries,
                )
                .await?;
            }
            let (parsed, policy) = analyze_psbt_with_policy(&session.wallet, &source)?;
            Ok(CommandOutput::PsbtAnalyze {
                analysis: parsed,
                safe_to_send: policy.safe_to_send,
                inscription_risk: policy.inscription_risk.to_string(),
                policy_reasons: policy.policy_reasons.clone(),
                policy: json!({
                    "safe_to_send": policy.safe_to_send,
                    "inscription_risk": policy.inscription_risk,
                    "reasons": policy.policy_reasons
                }),
            })
        }
        PsbtAction::Sign {
            psbt,
            psbt_file,
            psbt_stdin,
            sign_inputs,
            sighash,
            finalize,
            out_file,
            dry_run,
        } => {
            let source = resolve_psbt_source(psbt.as_deref(), psbt_file.as_deref(), *psbt_stdin)?;
            let mut session = load_wallet_session(cli)?;
            session.require_seed_mode()?;
            sync_and_reconcile_live(&mut session, cli.network_timeout_secs, cli.network_retries)
                .await?;

            let sign_input_indices = parse_indices(sign_inputs.as_deref())?;
            let selected_scope = if sign_input_indices.is_empty() {
                None
            } else {
                Some(sign_input_indices.as_slice())
            };
            let (analysis, typed_analysis, policy) = analyze_psbt_with_typed_policy_for_inputs(
                &session.wallet,
                &source,
                selected_scope,
            )?;
            // Enforce SpendingPolicy unconditionally BEFORE signing (never bypassed by --policy-mode warn).
            enforce_policy_for_analysis(
                &service_config(cli),
                session.profile.network,
                &typed_analysis,
                false,
                None,
                false,
            )?;
            enforce_policy_mode(cli, &policy)?;

            if *dry_run {
                let psbt_sha256 = compute_psbt_sha256(&source);
                return Ok(CommandOutput::PsbtSign {
                    psbt: source,
                    psbt_sha256,
                    dry_run: true,
                    safe_to_send: policy.safe_to_send,
                    inscription_risk: policy.inscription_risk.to_string(),
                    policy_reasons: policy.policy_reasons.clone(),
                    analysis,
                });
            }

            crate::transfer::check_reservations(cli, &source)?;
            let options = SignOptions {
                sign_inputs: if sign_input_indices.is_empty() {
                    None
                } else {
                    Some(sign_input_indices)
                },
                signing_addresses: None,
                sighash: *sighash,
                finalize: *finalize,
            };
            let signed = session
                .wallet
                .sign_psbt(&source, Some(options))
                .map_err(map_wallet_error)?;
            let psbt_sha256 = compute_psbt_sha256(&signed);

            if let Some(path) = out_file {
                maybe_write_text(Some(&path.display().to_string()), &signed)?;
            }
            persist_wallet_session(&mut session)?;
            Ok(CommandOutput::PsbtSign {
                psbt: signed,
                psbt_sha256,
                dry_run: false,
                safe_to_send: policy.safe_to_send,
                inscription_risk: policy.inscription_risk.to_string(),
                policy_reasons: policy.policy_reasons.clone(),
                analysis,
            })
        }
        PsbtAction::SignBatch {
            batch,
            batch_file,
            batch_stdin,
            out_file,
            dry_run,
        } => {
            let raw_json =
                resolve_batch_json_source(batch.as_deref(), batch_file.as_deref(), *batch_stdin)?;
            let entries = parse_cli_batch_entries(&raw_json)?;

            let mut session = load_wallet_session(cli)?;
            session.require_seed_mode()?;
            sync_and_reconcile_live(&mut session, cli.network_timeout_secs, cli.network_retries)
                .await?;

            let svc = service_config(cli);
            let mut batch_entries = Vec::with_capacity(entries.len());
            let mut policy_by_id = Vec::with_capacity(entries.len());

            for item in &entries {
                if !dry_run {
                    crate::transfer::check_reservations(cli, &item.psbt)?;
                }
                if item.id.trim().is_empty()
                    || item.id.len() > 64
                    || !item
                        .id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
                {
                    return Err(AppError::Invalid(format!(
                        "invalid batch entry id '{}' (1-64 ASCII letters/digits/_/-)",
                        item.id
                    )));
                }
                let scope = item.sign_inputs.as_deref().filter(|v| !v.is_empty());
                let (_, typed_analysis, policy) =
                    analyze_psbt_with_typed_policy_for_inputs(&session.wallet, &item.psbt, scope)?;
                enforce_policy_for_analysis(
                    &svc,
                    session.profile.network,
                    &typed_analysis,
                    false,
                    None,
                    false,
                )?;
                enforce_policy_mode(cli, &policy)?;
                policy_by_id.push((item.id.clone(), item.psbt.clone(), policy));
                batch_entries.push(PsbtSigningEntryV1 {
                    id: item.id.clone(),
                    psbt: item.psbt.trim().to_string(),
                    encoding: "base64".to_string(),
                    options: SignOptions {
                        sign_inputs: item.sign_inputs.clone(),
                        signing_addresses: None,
                        sighash: item.sighash,
                        finalize: item.finalize,
                    },
                    operations: None,
                    caption: None,
                    purchase: None,
                    sale: None,
                    parent_evidence: None,
                });
            }

            let mut batch_req = PsbtBatchRequestV1 {
                version: 1,
                entries: batch_entries,
                review: None,
            };
            let plan = session
                .wallet
                .preflight_psbt_batch_plan(&batch_req)
                .map_err(map_wallet_error)?;

            if *dry_run {
                let preview_entries: Vec<PsbtSignBatchEntryOutput> = policy_by_id
                    .into_iter()
                    .map(|(id, psbt, policy)| {
                        let psbt_sha256 = compute_psbt_sha256(&psbt);
                        PsbtSignBatchEntryOutput {
                            id,
                            psbt,
                            psbt_sha256,
                            safe_to_send: policy.safe_to_send,
                            inscription_risk: policy.inscription_risk.to_string(),
                            policy_reasons: policy.policy_reasons,
                        }
                    })
                    .collect();
                return Ok(CommandOutput::PsbtSignBatch {
                    entries: serde_json::to_value(&preview_entries).map_err(|e| {
                        AppError::Internal(format!("failed to serialize batch preview: {e}"))
                    })?,
                    dry_run: true,
                    request_sha256: plan.request_sha256,
                });
            }

            batch_req.review = Some(plan.review_binding());
            let signed_entries = session
                .wallet
                .sign_psbt_batch(&batch_req)
                .map_err(map_wallet_error)?;

            let mut output_entries = Vec::with_capacity(signed_entries.len());
            for (signed, (_, _, policy)) in signed_entries.into_iter().zip(policy_by_id) {
                let psbt_sha256 = compute_psbt_sha256(&signed.psbt);
                output_entries.push(PsbtSignBatchEntryOutput {
                    id: signed.id,
                    psbt: signed.psbt,
                    psbt_sha256,
                    safe_to_send: policy.safe_to_send,
                    inscription_risk: policy.inscription_risk.to_string(),
                    policy_reasons: policy.policy_reasons,
                });
            }

            let entries_value = serde_json::to_value(&output_entries).map_err(|e| {
                AppError::Internal(format!("failed to serialize signed batch: {e}"))
            })?;
            if let Some(path) = out_file {
                let pretty = serde_json::to_string_pretty(&json!({
                    "entries": &entries_value,
                    "request_sha256": &plan.request_sha256
                }))
                .map_err(|e| {
                    AppError::Internal(format!("failed to format batch output file: {e}"))
                })?;
                maybe_write_text(Some(&path.display().to_string()), &pretty)?;
            }
            persist_wallet_session(&mut session)?;

            Ok(CommandOutput::PsbtSignBatch {
                entries: entries_value,
                dry_run: false,
                request_sha256: plan.request_sha256,
            })
        }
        PsbtAction::Broadcast {
            psbt,
            psbt_file,
            psbt_stdin,
            dry_run,
        } => {
            let source = resolve_psbt_source(psbt.as_deref(), psbt_file.as_deref(), *psbt_stdin)?;
            let mut session = load_wallet_session(cli)?;
            session.require_seed_mode()?;
            sync_and_reconcile_live(&mut session, cli.network_timeout_secs, cli.network_retries)
                .await?;

            let (analysis, typed_analysis, policy) =
                analyze_psbt_with_typed_policy(&session.wallet, &source)?;
            // Enforce SpendingPolicy unconditionally BEFORE broadcasting (never bypassed by --policy-mode warn).
            enforce_policy_for_analysis(
                &service_config(cli),
                session.profile.network,
                &typed_analysis,
                true,
                None,
                false,
            )?;
            enforce_policy_mode(cli, &policy)?;
            let psbt_sha256 = compute_psbt_sha256(&source);

            if *dry_run {
                let preview_txid = extract_psbt_txid(&source)?;
                return Ok(CommandOutput::PsbtBroadcast {
                    txid: preview_txid,
                    psbt_sha256,
                    dry_run: true,
                    safe_to_send: policy.safe_to_send,
                    inscription_risk: policy.inscription_risk.to_string(),
                    policy_reasons: policy.policy_reasons.clone(),
                    analysis,
                });
            }

            crate::transfer::check_reservations(cli, &source)?;
            // Do NOT wrap wallet.broadcast() in outer with_network_retry:
            // zinc-core already performs single-broadcast ambiguous reconciliation safely.
            let esplora_url = session.runtime_esplora_url.clone();
            let timeout_secs = cli.network_timeout_secs.max(1);
            let txid = tokio::time::timeout(
                Duration::from_secs(timeout_secs),
                session.wallet.broadcast(&source, &esplora_url),
            )
            .await
            .map_err(|_| {
                AppError::Network(format!("psbt broadcast timed out after {timeout_secs}s"))
            })?
            .map_err(map_wallet_error)?;

            persist_wallet_session(&mut session)?;
            Ok(CommandOutput::PsbtBroadcast {
                txid,
                psbt_sha256,
                dry_run: false,
                safe_to_send: policy.safe_to_send,
                inscription_risk: policy.inscription_risk.to_string(),
                policy_reasons: policy.policy_reasons.clone(),
                analysis,
            })
        }
    }
}

pub(crate) fn compute_psbt_sha256(psbt_base64: &str) -> String {
    let trimmed = psbt_base64.trim();
    match B64.decode(trimmed) {
        Ok(bytes) => sha256_hex(&bytes),
        Err(_) => sha256_hex(trimmed.as_bytes()),
    }
}

pub(crate) fn resolve_batch_json_source(
    inline: Option<&str>,
    file: Option<&std::path::Path>,
    from_stdin: bool,
) -> Result<String, AppError> {
    let count =
        usize::from(inline.is_some()) + usize::from(file.is_some()) + usize::from(from_stdin);
    if count != 1 {
        return Err(AppError::Invalid(
            "specify exactly one of --batch, --batch-file, or --batch-stdin".to_string(),
        ));
    }
    if let Some(raw) = inline {
        if raw.len() > MAX_BATCH_INPUT_BYTES {
            return Err(AppError::Invalid(format!(
                "batch JSON exceeds maximum size of {MAX_BATCH_INPUT_BYTES} bytes"
            )));
        }
        return Ok(raw.to_string());
    }
    if let Some(path) = file {
        let data = std::fs::read_to_string(path).map_err(|e| {
            AppError::Config(format!("failed to read batch file {}: {e}", path.display()))
        })?;
        if data.len() > MAX_BATCH_INPUT_BYTES {
            return Err(AppError::Invalid(format!(
                "batch file exceeds maximum size of {MAX_BATCH_INPUT_BYTES} bytes"
            )));
        }
        return Ok(data);
    }
    let mut raw = Vec::new();
    std::io::stdin()
        .take((MAX_BATCH_INPUT_BYTES + 1) as u64)
        .read_to_end(&mut raw)
        .map_err(|e| AppError::Invalid(format!("failed to read batch JSON from stdin: {e}")))?;
    if raw.len() > MAX_BATCH_INPUT_BYTES {
        return Err(AppError::Invalid(format!(
            "batch JSON from stdin exceeds maximum size of {MAX_BATCH_INPUT_BYTES} bytes"
        )));
    }
    let text = String::from_utf8(raw)
        .map_err(|e| AppError::Invalid(format!("batch JSON from stdin is not valid UTF-8: {e}")))?;
    if text.trim().is_empty() {
        return Err(AppError::Invalid(
            "batch JSON from stdin is empty".to_string(),
        ));
    }
    Ok(text)
}

fn parse_cli_batch_entries(raw_json: &str) -> Result<Vec<CliBatchEntryInput>, AppError> {
    let payload: CliBatchPayload = serde_json::from_str(raw_json)
        .map_err(|e| AppError::Invalid(format!("invalid batch JSON: {e}")))?;
    let entries = match payload {
        CliBatchPayload::Array(v) | CliBatchPayload::Object { entries: v } => v,
    };
    if entries.is_empty() || entries.len() > MAX_BATCH_ENTRIES {
        return Err(AppError::Invalid(format!(
            "batch must contain between 1 and {MAX_BATCH_ENTRIES} entries (got {})",
            entries.len()
        )));
    }
    let mut seen = std::collections::BTreeSet::new();
    for entry in &entries {
        if !seen.insert(entry.id.as_str()) {
            return Err(AppError::Invalid(format!(
                "duplicate batch entry id '{}'",
                entry.id
            )));
        }
    }
    Ok(entries)
}

fn extract_psbt_txid(psbt_base64: &str) -> Result<String, AppError> {
    let bytes = B64
        .decode(psbt_base64.trim())
        .map_err(|e| AppError::Invalid(format!("Invalid base64: {e}")))?;
    let psbt = bitcoin::psbt::Psbt::deserialize(&bytes)
        .map_err(|e| AppError::Invalid(format!("Invalid PSBT: {e}")))?;
    let tx = psbt
        .extract_tx()
        .map_err(|e| AppError::Invalid(format!("Failed to extract finalized tx: {e}")))?;
    Ok(tx.compute_txid().to_string())
}

pub(crate) struct PsbtPolicyDecision {
    pub safe_to_send: bool,
    pub inscription_risk: &'static str,
    pub policy_reasons: Vec<String>,
}

pub(crate) fn derive_psbt_policy(analysis: &AnalysisResult) -> PsbtPolicyDecision {
    derive_psbt_policy_for_inputs(analysis, None)
}

fn is_permitted_foreign_partial_sighash_finding(
    finding: &zinc_core::review_facts::ReviewFindingV1,
    analysis: &AnalysisResult,
    selected_inputs: Option<&[usize]>,
) -> bool {
    use zinc_core::review_facts::FindingCode;
    if finding.severity != WarningLevel::Warn {
        return false;
    }
    if !matches!(
        finding.code,
        FindingCode::AnyoneCanPay | FindingCode::SighashSingle
    ) {
        return false;
    }
    let Some(idx) = finding.input_index else {
        return false;
    };
    let is_foreign = analysis.inputs.get(idx).is_some_and(|input| !input.is_mine);
    let is_unselected = selected_inputs.is_none_or(|sel| !sel.contains(&idx));
    is_foreign && is_unselected
}

fn is_permitted_foreign_partial_sighash_warning(
    warning: &str,
    analysis: &AnalysisResult,
    selected_inputs: Option<&[usize]>,
) -> bool {
    let Some(rest) = warning.strip_prefix("Input #") else {
        return false;
    };
    let Some((num_str, tail)) = rest.split_once(' ') else {
        return false;
    };
    let Ok(idx) = num_str.parse::<usize>() else {
        return false;
    };
    let matches_sighash_warn =
        tail.starts_with("uses ANYONECANPAY.") || tail.starts_with("uses SIGHASH_SINGLE.");
    if !matches_sighash_warn {
        return false;
    }
    let is_foreign = analysis.inputs.get(idx).is_some_and(|input| !input.is_mine);
    let is_unselected = selected_inputs.is_none_or(|sel| !sel.contains(&idx));
    is_foreign && is_unselected
}

pub(crate) fn derive_psbt_policy_for_inputs(
    analysis: &AnalysisResult,
    selected_inputs: Option<&[usize]>,
) -> PsbtPolicyDecision {
    let mut policy_reasons = Vec::new();
    let mut has_danger = matches!(analysis.warning_level, WarningLevel::Danger);
    // Treat `WarningLevel::Warn` as non-blocking ONLY when every structured finding is a
    // foreign, unselected `AnyoneCanPay` or `SighashSingle` sighash (matches `zinc-core`'s
    // `review_facts` rule for marketplace buyer purchases).
    let only_permitted_foreign_sighash_warns = !analysis.findings.is_empty()
        && analysis.findings.iter().all(|finding| {
            finding.severity == WarningLevel::Safe
                || is_permitted_foreign_partial_sighash_finding(finding, analysis, selected_inputs)
        });
    let mut has_warn = matches!(analysis.warning_level, WarningLevel::Warn)
        && !only_permitted_foreign_sighash_warns;

    if !analysis.inscriptions_burned.is_empty() {
        has_danger = true;
        policy_reasons.push(format!(
            "inscriptions would be burned: {}",
            analysis.inscriptions_burned.join(", ")
        ));
    }

    if !analysis.rare_sats_burned.is_empty() {
        has_danger = true;
        policy_reasons.push(format!(
            "{} rare sat(s) would be burned",
            analysis.rare_sats_burned.len()
        ));
    }

    if let Some(runes) = &analysis.rune_actions {
        if runes.is_cenotaph {
            has_danger = true;
            let detail = runes
                .cenotaph_flaw
                .as_deref()
                .map(|f| format!(" ({f})"))
                .unwrap_or_default();
            policy_reasons.push(format!(
                "runestone is a cenotaph: all input runes would be burned{detail}"
            ));
        }
        if !runes.burned.is_empty() {
            has_danger = true;
            policy_reasons.push(format!(
                "{} rune balance(s) would be burned",
                runes.burned.len()
            ));
        }
        if runes.default_transfer_without_runestone {
            has_warn = true;
            policy_reasons.push(
                "inputs hold runes without a runestone (default transfer to first non-OP_RETURN output)"
                    .to_string(),
            );
        }
        if runes.mint_amount_unknown {
            has_warn = true;
            policy_reasons.push("rune mint amount is unknown offline".to_string());
        }
    }

    if !analysis.sat_flow_reliable {
        has_warn = true;
        policy_reasons.push("sat flow is unreliable (missing prevout values)".to_string());
    }

    if !analysis.assets_verified {
        has_warn = true;
        policy_reasons.push("wallet ordinals/runes asset state is unverified".to_string());
    }

    for finding in &analysis.findings {
        if is_permitted_foreign_partial_sighash_finding(finding, analysis, selected_inputs) {
            continue;
        }
        match finding.severity {
            WarningLevel::Danger => {
                has_danger = true;
                policy_reasons.push(format!("finding:{:?} (danger)", finding.code));
            }
            WarningLevel::Warn => {
                has_warn = true;
                policy_reasons.push(format!("finding:{:?} (warn)", finding.code));
            }
            WarningLevel::Safe => {}
        }
    }

    for warning in &analysis.warnings {
        if warning.trim().is_empty()
            || is_permitted_foreign_partial_sighash_warning(warning, analysis, selected_inputs)
        {
            continue;
        }
        policy_reasons.push(warning.clone());
    }

    policy_reasons.sort();
    policy_reasons.dedup();

    let inscription_risk = if has_danger {
        "high"
    } else if !analysis.sat_flow_reliable || !analysis.assets_verified {
        "medium"
    } else if has_warn || !policy_reasons.is_empty() {
        "low"
    } else {
        "none"
    };

    let safe_to_send = !has_danger
        && !has_warn
        && analysis.sat_flow_reliable
        && analysis.assets_verified
        && analysis.inscriptions_burned.is_empty()
        && analysis.rare_sats_burned.is_empty();

    PsbtPolicyDecision {
        safe_to_send,
        inscription_risk,
        policy_reasons,
    }
}

pub(crate) fn analyze_psbt_with_typed_policy(
    wallet: &ZincWallet,
    source: &str,
) -> Result<(Value, AnalysisResult, PsbtPolicyDecision), AppError> {
    analyze_psbt_with_typed_policy_for_inputs(wallet, source, None)
}

pub(crate) fn analyze_psbt_with_typed_policy_for_inputs(
    wallet: &ZincWallet,
    source: &str,
    selected_inputs: Option<&[usize]>,
) -> Result<(Value, AnalysisResult, PsbtPolicyDecision), AppError> {
    let analysis_json = wallet.analyze_psbt(source).map_err(map_wallet_error)?;
    let typed: AnalysisResult = serde_json::from_str(&analysis_json)
        .map_err(|e| AppError::Internal(format!("invalid Shield AnalysisResult json: {e}")))?;
    let parsed: Value = serde_json::from_str(&analysis_json)
        .map_err(|e| AppError::Internal(format!("invalid analysis json: {e}")))?;
    let policy = derive_psbt_policy_for_inputs(&typed, selected_inputs);
    Ok((parsed, typed, policy))
}

pub(crate) fn analyze_psbt_with_policy(
    wallet: &ZincWallet,
    source: &str,
) -> Result<(Value, PsbtPolicyDecision), AppError> {
    let (parsed, _, policy) = analyze_psbt_with_typed_policy(wallet, source)?;
    Ok((parsed, policy))
}

fn strict_mode_should_block(policy: &PsbtPolicyDecision) -> bool {
    if !policy.safe_to_send {
        return true;
    }
    matches!(
        policy.inscription_risk,
        "low" | "medium" | "high" | "unknown"
    )
}

pub(crate) fn enforce_policy_mode(cli: &Cli, policy: &PsbtPolicyDecision) -> Result<(), AppError> {
    if matches!(cli.effective_policy_mode(), PolicyMode::Strict) && strict_mode_should_block(policy)
    {
        let reasons = if policy.policy_reasons.is_empty() {
            "no explicit policy reasons returned".to_string()
        } else {
            policy.policy_reasons.join("; ")
        };
        return Err(AppError::Policy(format!(
            "strict policy mode blocked operation (inscription_risk={}, reasons={})",
            policy.inscription_risk, reasons
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{derive_psbt_policy, derive_psbt_policy_for_inputs, strict_mode_should_block};
    use std::collections::HashMap;
    use zinc_core::ordinals::runes::{RuneActions, RuneAmount};
    use zinc_core::ordinals::shield::{AnalysisResult, RareSatInfo, WarningLevel};
    use zinc_core::review_facts::{FindingCode, ReviewFindingV1};

    fn clean_analysis() -> AnalysisResult {
        AnalysisResult {
            wallet_bound: None,
            warning_level: WarningLevel::Safe,
            new_inscriptions: vec![],
            inscriptions_burned: vec![],
            inscription_destinations: HashMap::new(),
            fee_sats: 250,
            warnings: vec![],
            findings: vec![],
            inputs: vec![],
            outputs: vec![],
            rare_sats_burned: vec![],
            rune_actions: None,
            fee_rate_sat_vb: Some(2.0),
            sat_flow_reliable: true,
            assets_verified: true,
            unconfirmed_delivery: None,
        }
    }

    #[test]
    fn clean_verified_analysis_is_safe_and_passes_strict() {
        let policy = derive_psbt_policy(&clean_analysis());
        assert!(policy.safe_to_send);
        assert_eq!(policy.inscription_risk, "none");
        assert_eq!(policy.policy_reasons, Vec::<String>::new());
        assert!(!strict_mode_should_block(&policy));
    }

    #[test]
    fn inscription_burn_is_high_risk_and_blocked() {
        let mut analysis = clean_analysis();
        analysis.warning_level = WarningLevel::Danger;
        analysis.inscriptions_burned = vec!["abc123i0".to_string()];

        let policy = derive_psbt_policy(&analysis);
        assert!(!policy.safe_to_send);
        assert_eq!(policy.inscription_risk, "high");
        assert!(policy.policy_reasons.iter().any(|r| r.contains("abc123i0")));
        assert!(strict_mode_should_block(&policy));
    }

    #[test]
    fn rare_sat_burn_is_high_risk() {
        let mut analysis = clean_analysis();
        analysis.rare_sats_burned = vec![RareSatInfo {
            number: 50_000_000,
            offset: 0,
            rarity: "uncommon".to_string(),
            inscriptions: vec![],
        }];

        let policy = derive_psbt_policy(&analysis);
        assert!(!policy.safe_to_send);
        assert_eq!(policy.inscription_risk, "high");
        assert!(strict_mode_should_block(&policy));
    }

    #[test]
    fn rune_cenotaph_or_burn_is_high_risk() {
        let mut cenotaph = clean_analysis();
        cenotaph.rune_actions = Some(RuneActions {
            has_runestone: true,
            is_cenotaph: true,
            cenotaph_flaw: Some("invalid_script".to_string()),
            ..RuneActions::default()
        });
        let p1 = derive_psbt_policy(&cenotaph);
        assert!(!p1.safe_to_send);
        assert_eq!(p1.inscription_risk, "high");

        let mut burned = clean_analysis();
        burned.rune_actions = Some(RuneActions {
            has_runestone: true,
            burned: vec![RuneAmount {
                rune_id: "840000:1".to_string(),
                amount: "100".to_string(),
                name: None,
                divisibility: None,
                symbol: None,
            }],
            ..RuneActions::default()
        });
        let p2 = derive_psbt_policy(&burned);
        assert!(!p2.safe_to_send);
        assert_eq!(p2.inscription_risk, "high");
    }

    #[test]
    fn unverified_assets_or_unreliable_sat_flow_block_strict_mode() {
        let mut unverified = clean_analysis();
        unverified.assets_verified = false;
        let p1 = derive_psbt_policy(&unverified);
        assert!(!p1.safe_to_send);
        assert_eq!(p1.inscription_risk, "medium");
        assert!(strict_mode_should_block(&p1));

        let mut unreliable = clean_analysis();
        unreliable.sat_flow_reliable = false;
        let p2 = derive_psbt_policy(&unreliable);
        assert!(!p2.safe_to_send);
        assert_eq!(p2.inscription_risk, "medium");
        assert!(strict_mode_should_block(&p2));
    }

    #[test]
    fn findings_escalate_risk_correctly() {
        let mut analysis = clean_analysis();
        analysis.findings.push(ReviewFindingV1 {
            code: FindingCode::AnyoneCanPay,
            severity: WarningLevel::Danger,
            input_index: Some(0),
        });
        let policy = derive_psbt_policy(&analysis);
        assert!(!policy.safe_to_send);
        assert_eq!(policy.inscription_risk, "high");
        assert!(strict_mode_should_block(&policy));
    }

    #[test]
    fn foreign_unselected_0x83_is_permitted_while_owned_or_selected_0x83_blocks() {
        use zinc_core::ordinals::shield::InputInfo;

        let make_input = |is_mine: bool| InputInfo {
            txid: "00".repeat(32),
            vout: 0,
            value: 546,
            script_pubkey: String::new(),
            address: None,
            is_mine,
            inscriptions: vec![],
            runes: vec![],
            rare_sats: vec![],
            confirmation: None,
            signature_status: None,
        };

        let mut analysis = clean_analysis();
        analysis.warning_level = WarningLevel::Warn;
        analysis.inputs = vec![make_input(false), make_input(true)];
        analysis.findings = vec![
            ReviewFindingV1 {
                code: FindingCode::AnyoneCanPay,
                severity: WarningLevel::Warn,
                input_index: Some(0),
            },
            ReviewFindingV1 {
                code: FindingCode::SighashSingle,
                severity: WarningLevel::Warn,
                input_index: Some(0),
            },
        ];
        analysis.warnings = vec![
            "Input #0 uses ANYONECANPAY. Inputs can be added.".to_string(),
            "Input #0 uses SIGHASH_SINGLE. Check output matching.".to_string(),
        ];

        // Foreign unselected input #0 while signing owned input #1 -> safe!
        let p_foreign_unselected = derive_psbt_policy_for_inputs(&analysis, Some(&[1]));
        assert!(p_foreign_unselected.safe_to_send);
        assert_eq!(p_foreign_unselected.inscription_risk, "none");
        assert!(!strict_mode_should_block(&p_foreign_unselected));

        // Selecting input #0 itself -> blocked!
        let p_selected = derive_psbt_policy_for_inputs(&analysis, Some(&[0]));
        assert!(!p_selected.safe_to_send);
        assert!(strict_mode_should_block(&p_selected));

        // Owned input #0 with 0x83 -> ALWAYS blocked!
        let mut owned_analysis = analysis;
        owned_analysis.inputs[0].is_mine = true;
        let p_owned = derive_psbt_policy_for_inputs(&owned_analysis, Some(&[1]));
        assert!(!p_owned.safe_to_send);
        assert!(strict_mode_should_block(&p_owned));
    }
}
