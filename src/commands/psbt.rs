use crate::cli::{Cli, PolicyMode, PsbtAction, PsbtArgs};
use crate::error::AppError;
use crate::lock::ProfileLock;
use crate::output::CommandOutput;
use crate::policy::{
    enforce_policy_for_analysis, load_effective_policy, mark_wallet_owned_outputs_as_change,
    SpendingCheckContext,
};
use crate::utils::{maybe_write_text, parse_indices, resolve_psbt_source, sha256_hex};
use crate::wallet_service::{
    enrich_psbt_missing_prevouts, enrich_psbt_missing_prevouts_with_batch_parents,
    map_wallet_error, map_zinc_error, ord_client_for_url, sync_and_reconcile_live,
};
use crate::{load_wallet_session, persist_wallet_session, service_config};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use bitcoin::psbt::Psbt;
use bitcoin::{OutPoint, Transaction, Txid};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::Read;
use std::time::Duration;
use zinc_core::ordinals::shield::{AnalysisResult, WarningLevel};
use zinc_core::psbt_batch::{PsbtBatchRequestV1, PsbtSigningEntryV1};
use zinc_core::unconfirmed_change::{
    UnconfirmedChangeWitnessPolicy, VerifiedUnconfirmedChangeAuthorization,
};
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
                let (_, mut typed_analysis, _) =
                    analyze_psbt_with_typed_policy(&session.wallet, &psbt)?;
                mark_wallet_owned_outputs_as_change(&session.wallet, &mut typed_analysis);
                // Keep the explicit --to output charged even if sending to a wallet-owned address.
                if let Ok(unchecked) =
                    to.parse::<bitcoin::Address<bitcoin::address::NetworkUnchecked>>()
                {
                    if let Ok(checked) = unchecked.require_network(session.wallet.network()) {
                        let to_spk_hex = hex::encode(checked.script_pubkey().as_bytes());
                        let mut charged = false;
                        for out in &mut typed_analysis.outputs {
                            if !charged
                                && out.script_pubkey == to_spk_hex
                                && out.value == *amount_sats
                            {
                                out.is_change = false;
                                charged = true;
                            }
                        }
                    }
                }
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
            let effective_source = if *offline {
                source
            } else {
                sync_and_reconcile_live(
                    &mut session,
                    cli.network_timeout_secs,
                    cli.network_retries,
                )
                .await?;
                if let Ok(_lock) = ProfileLock::acquire(&session.profile_path) {
                    let _ = persist_wallet_session(&mut session);
                }
                enrich_psbt_missing_prevouts(
                    &source,
                    &session.wallet,
                    &session.runtime_esplora_url,
                    cli.network_timeout_secs,
                    cli.network_retries,
                )
                .await?
            };
            let (parsed, policy) = analyze_psbt_with_policy(&session.wallet, &effective_source)?;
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
            allow_unconfirmed_change,
            allow_observed_foreign_witness,
            keep_derivation,
            out_file,
            dry_run,
        } => {
            let unconfirmed_policy = resolve_unconfirmed_change_policy(
                *allow_unconfirmed_change,
                *allow_observed_foreign_witness,
            )?;
            let source = resolve_psbt_source(psbt.as_deref(), psbt_file.as_deref(), *psbt_stdin)?;
            let mut session = load_wallet_session(cli)?;
            session.require_seed_mode()?;
            sync_and_reconcile_live(&mut session, cli.network_timeout_secs, cli.network_retries)
                .await?;

            let source = enrich_psbt_missing_prevouts(
                &source,
                &session.wallet,
                &session.runtime_esplora_url,
                cli.network_timeout_secs,
                cli.network_retries,
            )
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

            let strip_scope = if sign_input_indices.is_empty() {
                None
            } else {
                Some(sign_input_indices.clone())
            };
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
            let timeout_secs = cli.network_timeout_secs.max(1);
            let esplora_url = session.runtime_esplora_url.clone();
            let ord_url = session.runtime_ord_url.clone();
            let mut unconfirmed_auths = match unconfirmed_policy {
                Some(witness_policy) => {
                    authorize_unconfirmed_wallet_inputs(
                        &session.wallet,
                        &source,
                        Some(&options),
                        witness_policy,
                        &HashMap::new(),
                        &ord_url,
                        &esplora_url,
                        timeout_secs,
                    )
                    .await?
                }
                None => Vec::new(),
            };
            let unconfirmed_auth_metadata: Vec<Value> = unconfirmed_auths
                .iter()
                .map(|auth| unconfirmed_authorization_metadata(auth, None))
                .collect();

            if *dry_run {
                persist_dry_run_sync_cache(cli, &mut session);
                let psbt_sha256 = compute_psbt_sha256(&source);
                return Ok(CommandOutput::PsbtSign {
                    psbt: source,
                    psbt_sha256,
                    dry_run: true,
                    safe_to_send: policy.safe_to_send,
                    inscription_risk: policy.inscription_risk.to_string(),
                    policy_reasons: policy.policy_reasons.clone(),
                    analysis,
                    unconfirmed_change_authorizations: unconfirmed_auth_metadata,
                });
            }

            crate::transfer::check_reservations(cli, &source)?;
            if !unconfirmed_auths.is_empty() {
                revalidate_unconfirmed_authorizations(
                    &mut unconfirmed_auths,
                    &esplora_url,
                    timeout_secs,
                )
                .await?;
            }
            let signed = if unconfirmed_auths.is_empty() {
                session
                    .wallet
                    .sign_psbt(&source, Some(options))
                    .map_err(map_wallet_error)?
            } else {
                session
                    .wallet
                    .sign_psbt_with_unconfirmed_change(&source, Some(options), unconfirmed_auths)
                    .map_err(map_wallet_error)?
            };
            let signed = if *keep_derivation {
                signed
            } else {
                strip_wallet_derivation_metadata(&signed, &session.wallet, strip_scope.as_deref())?
            };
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
                unconfirmed_change_authorizations: unconfirmed_auth_metadata,
            })
        }
        PsbtAction::SignBatch {
            batch,
            batch_file,
            batch_stdin,
            allow_unconfirmed_change,
            allow_observed_foreign_witness,
            keep_derivation,
            out_file,
            dry_run,
        } => {
            let unconfirmed_policy = resolve_unconfirmed_change_policy(
                *allow_unconfirmed_change,
                *allow_observed_foreign_witness,
            )?;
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
            let mut batch_parent_txs: HashMap<Txid, Transaction> = HashMap::new();
            let mut all_unconfirmed_auths: Vec<VerifiedUnconfirmedChangeAuthorization> = Vec::new();
            let mut unconfirmed_auth_metadata: Vec<Value> = Vec::new();

            let ord_url = session.runtime_ord_url.clone();
            let ord_client = ord_client_for_url(&ord_url);
            let esplora_url = session.runtime_esplora_url.clone();
            let timeout_secs = cli.network_timeout_secs.max(1);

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

                // Auto-fetch missing prevouts (from earlier batch entries first, then Esplora)
                // BEFORE generic review capture and batch preflight so Core sees identical PSBTs.
                let enriched_psbt = enrich_psbt_missing_prevouts_with_batch_parents(
                    &item.psbt,
                    &session.wallet,
                    &esplora_url,
                    cli.network_timeout_secs,
                    cli.network_retries,
                    &batch_parent_txs,
                )
                .await?;

                let entry = PsbtSigningEntryV1 {
                    id: item.id.clone(),
                    psbt: enriched_psbt.trim().to_string(),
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
                };

                let entry_auths = match unconfirmed_policy {
                    Some(witness_policy) => {
                        authorize_unconfirmed_wallet_inputs(
                            &session.wallet,
                            &entry.psbt,
                            Some(&entry.options),
                            witness_policy,
                            &batch_parent_txs,
                            &ord_url,
                            &esplora_url,
                            timeout_secs,
                        )
                        .await?
                    }
                    None => Vec::new(),
                };

                if let Some(parent_tx) =
                    deterministic_batch_parent_tx(&enriched_psbt, &session.wallet)
                {
                    batch_parent_txs.insert(parent_tx.compute_txid(), parent_tx);
                }

                let scope = item.sign_inputs.as_deref().filter(|v| !v.is_empty());

                // Run zinc-core's authenticated generic PSBT review for entries with foreign
                // inputs or rune mints so `preflight_psbt_batch_plan` has verified foreign
                // Rune/inscription/rare-sat proofs instead of failing with `generic.review_required`.
                let capture_result = if entry_auths.is_empty() {
                    session.wallet.capture_generic_psbt_review(&entry)
                } else {
                    session
                        .wallet
                        .capture_generic_psbt_review_with_unconfirmed_change(&entry, &entry_auths)
                };
                let (typed_analysis, policy) = match capture_result {
                    Ok(capture) => {
                        let resolved = tokio::time::timeout(
                            Duration::from_secs(timeout_secs),
                            capture.resolve(&ord_client, &esplora_url),
                        )
                        .await
                        .map_err(|_| {
                            AppError::Network(format!(
                                "generic psbt review for batch entry '{}' timed out after {timeout_secs}s",
                                entry.id
                            ))
                        })?
                        .map_err(map_wallet_error)?;

                        let review = session
                            .wallet
                            .apply_generic_psbt_review(resolved)
                            .map_err(map_wallet_error)?;

                        let mut analysis = review.analysis;
                        for &owned_idx in &review.owned_output_indices {
                            if let Some(out) = analysis.outputs.get_mut(owned_idx) {
                                out.is_change = true;
                            }
                        }
                        mark_wallet_owned_outputs_as_change(&session.wallet, &mut analysis);
                        let policy = derive_psbt_policy_for_inputs(&analysis, scope);
                        (analysis, policy)
                    }
                    Err(ref err) if err == "generic.not_required" => {
                        let (_, typed_analysis, policy) =
                            analyze_psbt_with_typed_policy_for_inputs(
                                &session.wallet,
                                &entry.psbt,
                                scope,
                            )?;
                        (typed_analysis, policy)
                    }
                    Err(err) => return Err(map_wallet_error(err)),
                };

                enforce_policy_for_analysis(
                    &svc,
                    session.profile.network,
                    &typed_analysis,
                    false,
                    None,
                    false,
                )?;
                enforce_policy_mode(cli, &policy)?;
                for auth in &entry_auths {
                    unconfirmed_auth_metadata.push(unconfirmed_authorization_metadata(
                        auth,
                        Some(entry.id.as_str()),
                    ));
                }
                all_unconfirmed_auths.extend(entry_auths);
                policy_by_id.push((
                    entry.id.clone(),
                    entry.psbt.clone(),
                    item.sign_inputs.clone(),
                    policy,
                ));
                batch_entries.push(entry);
            }

            let mut batch_req = PsbtBatchRequestV1 {
                version: 1,
                entries: batch_entries,
                review: None,
            };
            let plan = if all_unconfirmed_auths.is_empty() {
                session
                    .wallet
                    .preflight_psbt_batch_plan(&batch_req)
                    .map_err(map_wallet_error)?
            } else {
                session
                    .wallet
                    .preflight_psbt_batch_plan_with_unconfirmed_change(
                        &batch_req,
                        &all_unconfirmed_auths,
                    )
                    .map_err(map_wallet_error)?
            };

            if *dry_run {
                persist_dry_run_sync_cache(cli, &mut session);
                let preview_entries: Vec<PsbtSignBatchEntryOutput> = policy_by_id
                    .into_iter()
                    .map(|(id, psbt, _, policy)| {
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
                    unconfirmed_change_authorizations: unconfirmed_auth_metadata,
                });
            }

            if !all_unconfirmed_auths.is_empty() {
                revalidate_unconfirmed_authorizations(
                    &mut all_unconfirmed_auths,
                    &esplora_url,
                    timeout_secs,
                )
                .await?;
            }

            batch_req.review = Some(plan.review_binding());
            let signed_entries = if all_unconfirmed_auths.is_empty() {
                session
                    .wallet
                    .sign_psbt_batch(&batch_req)
                    .map_err(map_wallet_error)?
            } else {
                session
                    .wallet
                    .sign_psbt_batch_with_unconfirmed_change(&batch_req, all_unconfirmed_auths)
                    .map_err(map_wallet_error)?
            };

            let mut output_entries = Vec::with_capacity(signed_entries.len());
            for (signed, (_, _, item_sign_inputs, policy)) in
                signed_entries.into_iter().zip(policy_by_id)
            {
                let item_scope = item_sign_inputs.as_deref().filter(|v| !v.is_empty());
                let final_psbt = if *keep_derivation {
                    signed.psbt
                } else {
                    strip_wallet_derivation_metadata(&signed.psbt, &session.wallet, item_scope)?
                };
                let psbt_sha256 = compute_psbt_sha256(&final_psbt);
                output_entries.push(PsbtSignBatchEntryOutput {
                    id: signed.id,
                    psbt: final_psbt,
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
                let mut payload = json!({
                    "entries": &entries_value,
                    "request_sha256": &plan.request_sha256
                });
                if !unconfirmed_auth_metadata.is_empty() {
                    payload["unconfirmed_change_authorizations"] =
                        json!(&unconfirmed_auth_metadata);
                }
                let pretty = serde_json::to_string_pretty(&payload).map_err(|e| {
                    AppError::Internal(format!("failed to format batch output file: {e}"))
                })?;
                maybe_write_text(Some(&path.display().to_string()), &pretty)?;
            }
            persist_wallet_session(&mut session)?;

            Ok(CommandOutput::PsbtSignBatch {
                entries: entries_value,
                dry_run: false,
                request_sha256: plan.request_sha256,
                unconfirmed_change_authorizations: unconfirmed_auth_metadata,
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

pub(crate) fn resolve_unconfirmed_change_policy(
    allow_unconfirmed_change: bool,
    allow_observed_foreign_witness: bool,
) -> Result<Option<UnconfirmedChangeWitnessPolicy>, AppError> {
    if allow_observed_foreign_witness && !allow_unconfirmed_change {
        return Err(AppError::Invalid(
            "--allow-observed-foreign-witness requires --allow-unconfirmed-change".to_string(),
        ));
    }
    if !allow_unconfirmed_change {
        return Ok(None);
    }
    if allow_observed_foreign_witness {
        Ok(Some(UnconfirmedChangeWitnessPolicy::ObservedForeignWitness))
    } else {
        Ok(Some(UnconfirmedChangeWitnessPolicy::Strict))
    }
}

#[allow(clippy::too_many_arguments)]
async fn authorize_unconfirmed_wallet_inputs(
    wallet: &ZincWallet,
    psbt_base64: &str,
    options: Option<&SignOptions>,
    policy: UnconfirmedChangeWitnessPolicy,
    batch_parent_txs: &HashMap<Txid, Transaction>,
    ord_url: &str,
    esplora_url: &str,
    timeout_secs: u64,
) -> Result<Vec<VerifiedUnconfirmedChangeAuthorization>, AppError> {
    let bytes = B64
        .decode(psbt_base64.trim())
        .map_err(|e| AppError::Invalid(format!("Invalid base64: {e}")))?;
    let psbt =
        Psbt::deserialize(&bytes).map_err(|e| AppError::Invalid(format!("Invalid PSBT: {e}")))?;

    let unconfirmed_wallet_outpoints: HashSet<OutPoint> = wallet
        .list_utxos()
        .into_iter()
        .filter(|u| !u.confirmed)
        .filter_map(|u| {
            let txid = u.txid.parse::<Txid>().ok()?;
            Some(OutPoint::new(txid, u.vout))
        })
        .collect();

    if unconfirmed_wallet_outpoints.is_empty() {
        return Ok(Vec::new());
    }

    let selected_scope = options
        .and_then(|o| o.sign_inputs.as_deref())
        .filter(|v| !v.is_empty());

    let mut targets = Vec::new();
    let mut seen = BTreeSet::new();
    for (idx, txin) in psbt.unsigned_tx.input.iter().enumerate() {
        if selected_scope.is_some_and(|scope| !scope.contains(&idx)) {
            continue;
        }
        let outpoint = txin.previous_output;
        if batch_parent_txs.contains_key(&outpoint.txid) {
            continue;
        }
        if unconfirmed_wallet_outpoints.contains(&outpoint) && seen.insert(outpoint) {
            targets.push(outpoint);
        }
    }

    let mut authorizations = Vec::with_capacity(targets.len());
    for anchor in targets {
        let capture = wallet
            .capture_unconfirmed_change_authorization(anchor, psbt_base64, options, policy)
            .map_err(map_wallet_error)?;
        let resolved = tokio::time::timeout(
            Duration::from_secs(timeout_secs),
            capture.resolve(ord_url, esplora_url),
        )
        .await
        .map_err(|_| {
            AppError::Network(format!(
                "unconfirmed-change provenance resolution for {anchor} timed out after {timeout_secs}s"
            ))
        })?
        .map_err(map_wallet_error)?;
        authorizations.push(resolved);
    }
    Ok(authorizations)
}

async fn revalidate_unconfirmed_authorizations(
    authorizations: &mut [VerifiedUnconfirmedChangeAuthorization],
    esplora_url: &str,
    timeout_secs: u64,
) -> Result<(), AppError> {
    for auth in authorizations {
        let anchor = auth.anchor();
        tokio::time::timeout(
            Duration::from_secs(timeout_secs),
            auth.revalidate(esplora_url),
        )
        .await
        .map_err(|_| {
            AppError::Network(format!(
                "unconfirmed-change revalidation for {anchor} timed out after {timeout_secs}s"
            ))
        })?
        .map_err(map_wallet_error)?;
    }
    Ok(())
}

fn unconfirmed_authorization_metadata(
    auth: &VerifiedUnconfirmedChangeAuthorization,
    entry_id: Option<&str>,
) -> Value {
    let policy = match auth.policy() {
        UnconfirmedChangeWitnessPolicy::Strict => "strict",
        UnconfirmedChangeWitnessPolicy::ObservedSegwitV0 => "observed_segwit_v0",
        UnconfirmedChangeWitnessPolicy::ObservedForeignWitness => "observed_foreign_witness",
    };
    let ancestor_witnesses: serde_json::Map<String, Value> = auth
        .ancestor_witnesses()
        .iter()
        .map(|(txid, wtxid)| (txid.to_string(), json!(wtxid.to_string())))
        .collect();
    let mut obj = json!({
        "anchor": auth.anchor().to_string(),
        "value_sats": auth.value_sats(),
        "policy": policy,
        "parent_txid": auth.parent_txid().to_string(),
        "parent_wtxid": auth.parent_wtxid().to_string(),
        "ancestor_witnesses": ancestor_witnesses,
        "used_observed_segwit_v0": auth.used_observed_segwit_v0(),
        "used_observed_taproot_keypath": auth.used_observed_taproot_keypath(),
        "observed_foreign_witness": auth.is_observed_foreign_witness(),
        "child_psbt_sha256": auth.child_psbt_sha256_hex(),
    });
    if let Some(id) = entry_id {
        obj["entry_id"] = json!(id);
    }
    obj
}

fn persist_dry_run_sync_cache(cli: &Cli, session: &mut crate::wallet_service::WalletSession) {
    if crate::needs_lock(&cli.command) {
        let _ = persist_wallet_session(session);
    } else if let Ok(_lock) = ProfileLock::acquire(&session.profile_path) {
        let _ = persist_wallet_session(session);
    }
}

fn psbt_input_has_signature(input: &bitcoin::psbt::Input) -> bool {
    !input.partial_sigs.is_empty()
        || input.tap_key_sig.is_some()
        || !input.tap_script_sigs.is_empty()
        || input.final_script_sig.is_some()
        || input.final_script_witness.is_some()
}

fn is_wallet_taproot_key(wallet: &ZincWallet, candidate: bitcoin::XOnlyPublicKey) -> bool {
    let secp = bitcoin::secp256k1::Secp256k1::verification_only();
    let raw_p2tr = bitcoin::ScriptBuf::new_p2tr(&secp, candidate, None);
    let tweaked_p2tr = bitcoin::ScriptBuf::new_p2tr_tweaked(
        bitcoin::key::TweakedPublicKey::dangerous_assume_tweaked(candidate),
    );
    for idx in 0..=20 {
        let ext_spk = wallet.peek_taproot_address(idx).script_pubkey();
        if ext_spk == raw_p2tr || ext_spk == tweaked_p2tr {
            return true;
        }
        for change_addr in wallet.peek_change_addresses(idx) {
            let spk = change_addr.script_pubkey();
            if spk == raw_p2tr || spk == tweaked_p2tr {
                return true;
            }
        }
    }
    false
}

/// Strip wallet BIP-32 derivation paths, Taproot key origins, and matching global XPUBs
/// from a signed PSBT for privacy.
///
/// Foreign inputs, unsigned inputs, signatures/final witnesses, and script-spending fields
/// (`tap_internal_key`, `tap_scripts`, `tap_merkle_root`, `witness_script`, `redeem_script`)
/// are preserved untouched.
pub(crate) fn strip_wallet_derivation_metadata(
    psbt_base64: &str,
    wallet: &ZincWallet,
    signed_inputs: Option<&[usize]>,
) -> Result<String, AppError> {
    let bytes = B64
        .decode(psbt_base64.trim())
        .map_err(|e| AppError::Invalid(format!("Invalid base64: {e}")))?;
    let mut psbt =
        Psbt::deserialize(&bytes).map_err(|e| AppError::Invalid(format!("Invalid PSBT: {e}")))?;

    let owned_scripts = crate::policy::wallet_owned_script_hexes(wallet);
    let owned_outpoints: HashSet<OutPoint> = wallet
        .list_utxos()
        .into_iter()
        .filter_map(|u| {
            let txid = u.txid.parse::<Txid>().ok()?;
            Some(OutPoint::new(txid, u.vout))
        })
        .collect();

    let mut wallet_fingerprints: HashSet<bitcoin::bip32::Fingerprint> = HashSet::new();
    if let Ok(export) = wallet.companion_public_account_export(wallet.active_account_index()) {
        wallet_fingerprints.insert(bitcoin::bip32::Fingerprint::from(
            *export.master_fingerprint(),
        ));
    }

    for idx in 0..psbt.inputs.len() {
        if !psbt_input_has_signature(&psbt.inputs[idx]) {
            continue;
        }
        let should_strip = if let Some(selected) = signed_inputs {
            selected.contains(&idx)
        } else {
            let outpoint_owned = psbt
                .unsigned_tx
                .input
                .get(idx)
                .is_some_and(|txin| owned_outpoints.contains(&txin.previous_output));
            let script_owned = psbt.spend_utxo(idx).is_ok_and(|txout| {
                owned_scripts.contains(&hex::encode(txout.script_pubkey.as_bytes()))
            });
            let tap_key_owned = psbt.inputs[idx]
                .tap_internal_key
                .is_some_and(|key| is_wallet_taproot_key(wallet, key));
            outpoint_owned || script_owned || tap_key_owned
        };
        if !should_strip {
            continue;
        }

        let input = &mut psbt.inputs[idx];
        for (fingerprint, _) in input.bip32_derivation.values() {
            wallet_fingerprints.insert(*fingerprint);
        }
        for (_, (fingerprint, _)) in input.tap_key_origins.values() {
            wallet_fingerprints.insert(*fingerprint);
        }
        input.bip32_derivation.clear();
        input.tap_key_origins.clear();
    }

    for (vout, output) in psbt.outputs.iter_mut().enumerate() {
        let script_is_mine = psbt.unsigned_tx.output.get(vout).is_some_and(|txout| {
            owned_scripts.contains(&hex::encode(txout.script_pubkey.as_bytes()))
        });
        if script_is_mine {
            for (fingerprint, _) in output.bip32_derivation.values() {
                wallet_fingerprints.insert(*fingerprint);
            }
            for (_, (fingerprint, _)) in output.tap_key_origins.values() {
                wallet_fingerprints.insert(*fingerprint);
            }
            output.bip32_derivation.clear();
            output.tap_key_origins.clear();
        } else if !wallet_fingerprints.is_empty() {
            output
                .bip32_derivation
                .retain(|_, (fingerprint, _)| !wallet_fingerprints.contains(fingerprint));
            output
                .tap_key_origins
                .retain(|_, (_, (fingerprint, _))| !wallet_fingerprints.contains(fingerprint));
        }
    }

    if !wallet_fingerprints.is_empty() {
        psbt.xpub.retain(|xpub, (fingerprint, _)| {
            !wallet_fingerprints.contains(fingerprint)
                && !wallet_fingerprints.contains(&xpub.fingerprint())
        });
    }

    Ok(B64.encode(psbt.serialize()))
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
    let psbt =
        Psbt::deserialize(&bytes).map_err(|e| AppError::Invalid(format!("Invalid PSBT: {e}")))?;
    let tx = psbt
        .extract_tx()
        .map_err(|e| AppError::Invalid(format!("Failed to extract finalized tx: {e}")))?;
    Ok(tx.compute_txid().to_string())
}

/// Derive the deterministic post-signing transaction (for matching `txid`) of an earlier
/// SegWit/Taproot or nested-SegWit batch entry so a later entry in the same `psbt sign-batch`
/// (e.g. a purchase spending an unconfirmed split output) can resolve its parent prevout locally.
fn deterministic_batch_parent_tx(psbt_base64: &str, wallet: &ZincWallet) -> Option<Transaction> {
    let bytes = B64.decode(psbt_base64.trim()).ok()?;
    let psbt = Psbt::deserialize(&bytes).ok()?;
    let mut tx = psbt.unsigned_tx.clone();
    let network = wallet.network();
    let utxo_scripts: HashMap<bitcoin::OutPoint, bitcoin::ScriptBuf> = wallet
        .list_utxos()
        .into_iter()
        .filter_map(|u| {
            let txid = u.txid.parse::<Txid>().ok()?;
            let addr = u
                .address?
                .parse::<bitcoin::Address<bitcoin::address::NetworkUnchecked>>()
                .ok()?
                .require_network(network)
                .ok()?;
            Some((bitcoin::OutPoint::new(txid, u.vout), addr.script_pubkey()))
        })
        .collect();

    for (index, txin) in tx.input.iter_mut().enumerate() {
        if !txin.script_sig.is_empty() {
            return None;
        }
        let spk = psbt
            .spend_utxo(index)
            .ok()
            .map(|o| o.script_pubkey.clone())
            .or_else(|| utxo_scripts.get(&txin.previous_output).cloned())?;
        if spk.is_witness_program() {
            continue;
        }
        let redeem = psbt.inputs[index].redeem_script.as_ref()?;
        if !redeem.is_p2wpkh() || bitcoin::ScriptBuf::new_p2sh(&redeem.script_hash()) != spk {
            return None;
        }
        let push = bitcoin::script::PushBytesBuf::try_from(redeem.as_bytes().to_vec()).ok()?;
        txin.script_sig = bitcoin::script::Builder::new()
            .push_slice(push)
            .into_script();
    }
    Some(tx)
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

fn is_permitted_wallet_rune_default_finding(
    finding: &zinc_core::review_facts::ReviewFindingV1,
    permitted_wallet_rune_default_transfer: bool,
) -> bool {
    use zinc_core::review_facts::FindingCode;
    permitted_wallet_rune_default_transfer
        && finding.severity == WarningLevel::Warn
        && matches!(finding.code, FindingCode::RuneDefaultTransfer)
}

fn is_permitted_wallet_rune_default_warning(
    warning: &str,
    permitted_wallet_rune_default_transfer: bool,
) -> bool {
    permitted_wallet_rune_default_transfer
        && warning.starts_with(
            "Inputs hold runes but the transaction has no runestone: all runes will move to output #",
        )
}

pub(crate) fn derive_psbt_policy_for_inputs(
    analysis: &AnalysisResult,
    selected_inputs: Option<&[usize]>,
) -> PsbtPolicyDecision {
    use zinc_core::review_facts::FindingCode;

    let mut policy_reasons = Vec::new();
    let mut has_danger = matches!(analysis.warning_level, WarningLevel::Danger);

    let first_non_op_return_is_mine = analysis
        .outputs
        .iter()
        .find(|o| !o.is_op_return)
        .is_some_and(|o| o.is_change);
    let has_rune_default_external = analysis
        .findings
        .iter()
        .any(|f| matches!(f.code, FindingCode::RuneDefaultExternal));
    let permitted_wallet_rune_default_transfer = analysis
        .rune_actions
        .as_ref()
        .is_some_and(|r| r.default_transfer_without_runestone)
        && first_non_op_return_is_mine
        && !has_rune_default_external
        && !matches!(analysis.warning_level, WarningLevel::Danger);

    // Treat `WarningLevel::Warn` as non-blocking ONLY when every structured finding is either
    // a foreign, unselected `AnyoneCanPay`/`SighashSingle` sighash or a verified wallet-owned
    // `RuneDefaultTransfer` (without `RuneDefaultExternal` or `Danger`).
    let only_permitted_warns = !analysis.findings.is_empty()
        && analysis.findings.iter().all(|finding| {
            finding.severity == WarningLevel::Safe
                || is_permitted_foreign_partial_sighash_finding(finding, analysis, selected_inputs)
                || is_permitted_wallet_rune_default_finding(
                    finding,
                    permitted_wallet_rune_default_transfer,
                )
        });
    let mut has_warn =
        matches!(analysis.warning_level, WarningLevel::Warn) && !only_permitted_warns;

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
        if runes.default_transfer_without_runestone && !permitted_wallet_rune_default_transfer {
            if !first_non_op_return_is_mine || has_rune_default_external {
                has_danger = true;
            } else {
                has_warn = true;
            }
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
        if is_permitted_foreign_partial_sighash_finding(finding, analysis, selected_inputs)
            || is_permitted_wallet_rune_default_finding(
                finding,
                permitted_wallet_rune_default_transfer,
            )
        {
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
            || is_permitted_wallet_rune_default_warning(
                warning,
                permitted_wallet_rune_default_transfer,
            )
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
    let mut typed: AnalysisResult = serde_json::from_str(&analysis_json)
        .map_err(|e| AppError::Internal(format!("invalid Shield AnalysisResult json: {e}")))?;
    mark_wallet_owned_outputs_as_change(wallet, &mut typed);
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

    #[test]
    fn wallet_bounded_unverified_foreign_review_still_blocks_strict_mode() {
        let mut analysis = clean_analysis();
        analysis.assets_verified = false;
        analysis.sat_flow_reliable = false;
        analysis.warning_level = WarningLevel::Warn;
        analysis.findings.push(ReviewFindingV1 {
            code: FindingCode::ForeignInputsUnverified,
            severity: WarningLevel::Warn,
            input_index: None,
        });

        let policy = derive_psbt_policy_for_inputs(&analysis, Some(&[1]));
        assert!(!policy.safe_to_send);
        assert_eq!(policy.inscription_risk, "medium");
        assert!(strict_mode_should_block(&policy));
    }

    #[test]
    fn deterministic_batch_parent_tx_resolves_segwit_split_psbt() {
        use super::deterministic_batch_parent_tx;
        use base64::engine::general_purpose::STANDARD as B64;
        use base64::Engine;
        use bitcoin::hashes::Hash;
        use bitcoin::psbt::Psbt;
        use bitcoin::{Amount, OutPoint, Transaction, TxIn, TxOut, Txid};
        use zinc_core::{AddressScheme, WalletBuilder, ZincMnemonic};

        let mnemonic = ZincMnemonic::parse(
            "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about",
        )
        .expect("mnemonic");
        let wallet = WalletBuilder::from_mnemonic(bitcoin::Network::Regtest, &mnemonic)
            .with_scheme(AddressScheme::Dual)
            .build()
            .expect("wallet");

        let pay_spk = wallet
            .peek_payment_address(0)
            .expect("pay0")
            .script_pubkey();
        let split_tx = Transaction {
            version: bitcoin::transaction::Version::TWO,
            lock_time: bitcoin::absolute::LockTime::ZERO,
            input: vec![TxIn {
                previous_output: OutPoint::new(Txid::from_byte_array([0x12; 32]), 0),
                ..Default::default()
            }],
            output: vec![
                TxOut {
                    value: Amount::from_sat(50_000),
                    script_pubkey: pay_spk.clone(),
                },
                TxOut {
                    value: Amount::from_sat(49_500),
                    script_pubkey: pay_spk.clone(),
                },
            ],
        };
        let expected_txid = split_tx.compute_txid();
        let mut psbt = Psbt::from_unsigned_tx(split_tx).unwrap();
        psbt.inputs[0].witness_utxo = Some(TxOut {
            value: Amount::from_sat(100_000),
            script_pubkey: pay_spk,
        });
        let psbt_b64 = B64.encode(psbt.serialize());

        let resolved = deterministic_batch_parent_tx(&psbt_b64, &wallet)
            .expect("native segwit split tx has deterministic txid");
        assert_eq!(resolved.compute_txid(), expected_txid);
    }

    #[tokio::test]
    async fn sign_batch_split_plus_foreign_purchase_resolves_prevouts_generic_review_and_policy() {
        use super::{
            derive_psbt_policy_for_inputs, deterministic_batch_parent_tx, strict_mode_should_block,
        };
        use crate::policy::{extract_analysis_spending_facts, mark_wallet_owned_outputs_as_change};
        use crate::wallet_service::{
            enrich_psbt_missing_prevouts_with_batch_parents, ord_client_for_url,
        };
        use base64::engine::general_purpose::STANDARD as B64;
        use base64::Engine;
        use bitcoin::hashes::{sha256, Hash};
        use bitcoin::psbt::{Psbt, PsbtSighashType};
        use bitcoin::{Amount, OutPoint, ScriptBuf, Transaction, TxIn, TxOut, Txid};
        use httpmock::prelude::*;
        use serde_json::json;
        use std::collections::HashMap;
        use zinc_core::psbt_batch::{PsbtBatchRequestV1, PsbtSigningEntryV1};
        use zinc_core::{AddressScheme, SignOptions, WalletBuilder, ZincMnemonic};

        let mnemonic = ZincMnemonic::parse(
            "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about",
        )
        .expect("mnemonic");
        let mut wallet = WalletBuilder::from_mnemonic(bitcoin::Network::Regtest, &mnemonic)
            .with_scheme(AddressScheme::Dual)
            .build()
            .expect("wallet");

        let pay_addr = wallet.peek_payment_address(0).expect("pay0");
        let tap_addr = wallet.peek_taproot_address(0);
        let pay_spk = pay_addr.script_pubkey();
        let tap_spk = tap_addr.script_pubkey();

        let seller_xonly = bitcoin::XOnlyPublicKey::from_slice(&[0x02; 32]).unwrap();
        let seller_spk = ScriptBuf::new_p2tr_tweaked(
            bitcoin::key::TweakedPublicKey::dangerous_assume_tweaked(seller_xonly),
        );
        let seller_addr =
            bitcoin::Address::from_script(&seller_spk, bitcoin::Network::Regtest).unwrap();

        let funding_tx = Transaction {
            version: bitcoin::transaction::Version::TWO,
            lock_time: bitcoin::absolute::LockTime::ZERO,
            input: vec![TxIn {
                previous_output: OutPoint::new(Txid::from_byte_array([0x11; 32]), 0),
                ..Default::default()
            }],
            output: vec![TxOut {
                value: Amount::from_sat(1_000_000),
                script_pubkey: pay_spk.clone(),
            }],
        };
        let funding_txid = funding_tx.compute_txid();

        let seller_parent_tx = Transaction {
            version: bitcoin::transaction::Version::TWO,
            lock_time: bitcoin::absolute::LockTime::ZERO,
            input: vec![TxIn {
                previous_output: OutPoint::new(Txid::from_byte_array([0x22; 32]), 0),
                ..Default::default()
            }],
            output: vec![TxOut {
                value: Amount::from_sat(546),
                script_pubkey: seller_spk.clone(),
            }],
        };
        let seller_txid = seller_parent_tx.compute_txid();

        let genesis_hash = "0f9188f13cb7b2c71f2a335e3a4fc328bf5beb436012afca590b1a11466e2206";
        let block_height: u32 = 1;
        let block_hash = "0000000000000000000000000000000000000000000000000000000000000001";
        let block_time: u64 = 1_700_000_200;

        let esplora = MockServer::start();
        let ord = MockServer::start();

        let pay_sh = sha256::Hash::hash(pay_spk.as_bytes()).to_string();
        let funding_tx_json = json!({
            "txid": funding_txid.to_string(),
            "version": 2,
            "locktime": 0,
            "vin": [{
                "txid": funding_tx.input[0].previous_output.txid.to_string(),
                "vout": 0,
                "prevout": {
                    "scriptpubkey": "00140000000000000000000000000000000000000000",
                    "scriptpubkey_asm": "",
                    "scriptpubkey_type": "v0_p2wpkh",
                    "value": 1_000_500
                },
                "scriptsig": "",
                "scriptsig_asm": "",
                "witness": [],
                "is_coinbase": false,
                "sequence": funding_tx.input[0].sequence.to_consensus_u32()
            }],
            "vout": [{
                "scriptpubkey": hex::encode(pay_spk.as_bytes()),
                "scriptpubkey_asm": "",
                "scriptpubkey_type": "v0_p2wpkh",
                "value": 1_000_000
            }],
            "size": bitcoin::consensus::serialize(&funding_tx).len(),
            "weight": funding_tx.weight().to_wu(),
            "fee": 500,
            "status": {
                "confirmed": true,
                "block_height": block_height,
                "block_hash": block_hash,
                "block_time": block_time
            }
        });

        esplora.mock(|when, then| {
            when.method(GET).path("/blocks/tip/hash");
            then.status(200).body(block_hash);
        });
        esplora.mock(|when, then| {
            when.method(GET).path("/blocks/tip/height");
            then.status(200).body(block_height.to_string());
        });
        esplora.mock(|when, then| {
            when.method(GET).path("/block-height/0");
            then.status(200).body(genesis_hash);
        });
        esplora.mock(|when, then| {
            when.method(GET)
                .path(format!("/block-height/{block_height}"));
            then.status(200).body(block_hash);
        });
        esplora.mock(|when, then| {
            when.method(GET).path(format!("/block/{block_hash}/status"));
            then.status(200)
                .header("content-type", "application/json")
                .body(format!(
                    r#"{{"in_best_chain":true,"height":{block_height},"next_best":null}}"#
                ));
        });
        let blocks_body = json!([{
            "id": block_hash,
            "height": block_height,
            "version": 1,
            "timestamp": block_time,
            "tx_count": 2,
            "size": 200,
            "weight": 800,
            "merkle_root": "0000000000000000000000000000000000000000000000000000000000000000",
            "previousblockhash": genesis_hash,
            "mediantime": block_time,
            "nonce": 0,
            "bits": 0,
            "difficulty": 1
        }])
        .to_string();
        let blocks_body_clone = blocks_body.clone();
        esplora.mock(|when, then| {
            when.method(GET).path("/blocks");
            then.status(200)
                .header("content-type", "application/json")
                .body(blocks_body);
        });
        esplora.mock(|when, then| {
            when.method(GET).path(format!("/blocks/{block_height}"));
            then.status(200)
                .header("content-type", "application/json")
                .body(blocks_body_clone);
        });
        esplora.mock(|when, then| {
            when.method(GET).path(format!("/scripthash/{pay_sh}/utxo"));
            then.status(200)
                .header("content-type", "application/json")
                .body(
                    json!([{
                        "txid": funding_txid.to_string(),
                        "vout": 0,
                        "status": {
                            "confirmed": true,
                            "block_height": block_height,
                            "block_hash": block_hash,
                            "block_time": block_time
                        },
                        "value": 1_000_000
                    }])
                    .to_string(),
                );
        });
        esplora.mock(|when, then| {
            when.method(GET)
                .path(format!("/scripthash/{pay_sh}/txs/mempool"));
            then.status(200)
                .header("content-type", "application/json")
                .body("[]");
        });
        esplora.mock(|when, then| {
            when.method(GET)
                .path(format!("/scripthash/{pay_sh}/txs/chain"));
            then.status(200)
                .header("content-type", "application/json")
                .body(json!([funding_tx_json]).to_string());
        });
        esplora.mock(|when, then| {
            when.method(GET).path(format!("/scripthash/{pay_sh}"));
            then.status(200)
                .header("content-type", "application/json")
                .body(r#"{"chain_stats":{"tx_count":1,"funded_txo_count":1,"funded_txo_sum":1000000,"spent_txo_count":0,"spent_txo_sum":0},"mempool_stats":{"tx_count":0,"funded_txo_count":0,"funded_txo_sum":0,"spent_txo_count":0,"spent_txo_sum":0}}"#);
        });
        esplora.mock(|when, then| {
            when.method(GET)
                .path_matches(httpmock::Regex::new(r"^/scripthash/[^/]+/utxo$").unwrap());
            then.status(200)
                .header("content-type", "application/json")
                .body("[]");
        });
        esplora.mock(|when, then| {
            when.method(GET)
                .path_matches(httpmock::Regex::new(r"^/scripthash/[^/]+/txs").unwrap());
            then.status(200)
                .header("content-type", "application/json")
                .body("[]");
        });
        esplora.mock(|when, then| {
            when.method(GET)
                .path_matches(httpmock::Regex::new(r"^/scripthash/[^/]+$").unwrap());
            then.status(200)
                .header("content-type", "application/json")
                .body(r#"{"chain_stats":{"tx_count":0,"funded_txo_count":0,"funded_txo_sum":0,"spent_txo_count":0,"spent_txo_sum":0},"mempool_stats":{"tx_count":0,"funded_txo_count":0,"funded_txo_sum":0,"spent_txo_count":0,"spent_txo_sum":0}}"#);
        });
        esplora.mock(|when, then| {
            when.method(GET).path(format!("/tx/{funding_txid}"));
            then.status(200)
                .header("content-type", "application/json")
                .body(funding_tx_json.to_string());
        });
        esplora.mock(|when, then| {
            when.method(GET).path(format!("/tx/{funding_txid}/raw"));
            then.status(200)
                .body(bitcoin::consensus::serialize(&funding_tx));
        });
        esplora.mock(|when, then| {
            when.method(GET).path(format!("/tx/{funding_txid}/status"));
            then.status(200)
                .header("content-type", "application/json")
                .body(
                    json!({
                        "confirmed": true,
                        "block_height": block_height,
                        "block_hash": block_hash,
                        "block_time": block_time
                    })
                    .to_string(),
                );
        });
        esplora.mock(|when, then| {
            when.method(GET).path(format!("/tx/{seller_txid}/raw"));
            then.status(200)
                .body(bitcoin::consensus::serialize(&seller_parent_tx));
        });
        esplora.mock(|when, then| {
            when.method(GET).path(format!("/tx/{seller_txid}/status"));
            then.status(200)
                .header("content-type", "application/json")
                .body(
                    json!({
                        "confirmed": true,
                        "block_height": block_height,
                        "block_hash": block_hash,
                        "block_time": block_time
                    })
                    .to_string(),
                );
        });
        esplora.mock(|when, then| {
            when.method(GET)
                .path_matches(httpmock::Regex::new(r"^/tx/[^/]+/outspend/\d+$").unwrap());
            then.status(200)
                .header("content-type", "application/json")
                .body(r#"{"spent":false}"#);
        });
        esplora.mock(|when, then| {
            when.method(GET).path("/txs/outspends");
            then.status(200)
                .header("content-type", "application/json")
                .body(r#"[[{"spent":false}]]"#);
        });

        ord.mock(|when, then| {
            when.method(GET).path("/blockheight");
            then.status(200).body(block_height.to_string());
        });
        ord.mock(|when, then| {
            when.method(GET).path(format!("/blockhash/{block_height}"));
            then.status(200).body(block_hash);
        });
        let funding_outpoint_str = format!("{funding_txid}:0");
        let seller_outpoint_str = format!("{seller_txid}:0");
        let pay_addr_str = pay_addr.to_string();
        let seller_addr_str = seller_addr.to_string();
        ord.mock(|when, then| {
            when.method(POST)
                .path("/outputs")
                .body_contains(&funding_outpoint_str);
            then.status(200)
                .header("content-type", "application/json")
                .body(
                    json!([{
                        "indexed": true,
                        "address": pay_addr_str,
                        "outpoint": funding_outpoint_str,
                        "transaction": funding_txid.to_string(),
                        "value": 1_000_000,
                        "sat_ranges": [[5_000_000_001u64, 5_001_000_001u64]],
                        "inscriptions": [],
                        "spent": false,
                        "runes": {}
                    }])
                    .to_string(),
                );
        });
        ord.mock(|when, then| {
            when.method(POST)
                .path("/outputs")
                .body_contains(&seller_outpoint_str);
            then.status(200)
                .header("content-type", "application/json")
                .body(
                    json!([{
                        "indexed": true,
                        "address": seller_addr_str,
                        "outpoint": seller_outpoint_str,
                        "transaction": seller_txid.to_string(),
                        "value": 546,
                        "sat_ranges": [[6_000_000_001u64, 6_000_000_547u64]],
                        "inscriptions": [],
                        "spent": false,
                        "runes": {
                            "TESTRUNE": {
                                "amount": 1000,
                                "divisibility": 0,
                                "symbol": "R"
                            }
                        }
                    }])
                    .to_string(),
                );
        });
        ord.mock(|when, then| {
            when.method(GET).path("/rune/TESTRUNE");
            then.status(200)
                .header("content-type", "application/json")
                .body(
                    json!({
                        "id": "840000:1",
                        "entry": {
                            "spaced_rune": "TESTRUNE",
                            "divisibility": 0,
                            "symbol": "R"
                        }
                    })
                    .to_string(),
                );
        });

        // Live sync + Ord reconciliation
        let esplora_url = esplora.base_url();
        let ord_url = ord.base_url();
        wallet.sync(&esplora_url).await.expect("wallet sync");
        let ord_client = ord_client_for_url(&ord_url);
        let holdings = ord_client
            .reconcile_chain_holdings(wallet.ord_chain_context())
            .await
            .expect("ord reconcile");
        wallet
            .apply_reconciled_ord_holdings(holdings)
            .expect("apply ord holdings");

        // Entry 0 (Satflow split): splits 1,000,000-sat coin into 105,000 + 894,500 on payment[0]
        let split_tx = Transaction {
            version: bitcoin::transaction::Version::TWO,
            lock_time: bitcoin::absolute::LockTime::ZERO,
            input: vec![TxIn {
                previous_output: OutPoint::new(funding_txid, 0),
                ..Default::default()
            }],
            output: vec![
                TxOut {
                    value: Amount::from_sat(105_000),
                    script_pubkey: pay_spk.clone(),
                },
                TxOut {
                    value: Amount::from_sat(894_500),
                    script_pubkey: pay_spk.clone(),
                },
            ],
        };
        let split_txid = split_tx.compute_txid();
        let mut split_psbt = Psbt::from_unsigned_tx(split_tx.clone()).unwrap();
        split_psbt.inputs[0].witness_utxo = Some(funding_tx.output[0].clone());
        let split_b64 = B64.encode(split_psbt.serialize());

        // Entry 1 (Satflow purchase): foreign seller 0x83 input (NO non_witness_utxo!) +
        // unconfirmed split output (NO non_witness_utxo!) -> 100k seller + Runestone -> buyer taproot + 4k return
        let runestone_spk = bitcoin::blockdata::script::Builder::new()
            .push_opcode(bitcoin::opcodes::all::OP_RETURN)
            .push_opcode(bitcoin::opcodes::all::OP_PUSHNUM_13)
            .push_slice([22u8, 2u8]) // pointer -> output 2 (buyer taproot)
            .into_script();
        let purchase_tx = Transaction {
            version: bitcoin::transaction::Version::TWO,
            lock_time: bitcoin::absolute::LockTime::ZERO,
            input: vec![
                TxIn {
                    previous_output: OutPoint::new(seller_txid, 0),
                    ..Default::default()
                },
                TxIn {
                    previous_output: OutPoint::new(split_txid, 0),
                    ..Default::default()
                },
            ],
            output: vec![
                TxOut {
                    value: Amount::from_sat(100_000),
                    script_pubkey: seller_spk.clone(),
                },
                TxOut {
                    value: Amount::from_sat(0),
                    script_pubkey: runestone_spk,
                },
                TxOut {
                    value: Amount::from_sat(546),
                    script_pubkey: tap_spk.clone(),
                },
                TxOut {
                    value: Amount::from_sat(4_000),
                    script_pubkey: pay_spk.clone(),
                },
            ],
        };
        let mut purchase_psbt = Psbt::from_unsigned_tx(purchase_tx).unwrap();
        let foreign_sig = bitcoin::taproot::Signature {
            signature: bitcoin::secp256k1::schnorr::Signature::from_slice(&[0x55; 64]).unwrap(),
            sighash_type: bitcoin::TapSighashType::SinglePlusAnyoneCanPay,
        };
        purchase_psbt.inputs[0].witness_utxo = Some(seller_parent_tx.output[0].clone());
        purchase_psbt.inputs[0].sighash_type = Some(PsbtSighashType::from_u32(0x83));
        purchase_psbt.inputs[0].tap_key_sig = Some(foreign_sig);
        purchase_psbt.inputs[1].witness_utxo = Some(split_tx.output[0].clone());
        let purchase_b64 = B64.encode(purchase_psbt.serialize());

        // Execute our exact SignBatch enrichment + generic review + policy + preflight + sign pipeline!
        let mut batch_parents: HashMap<Txid, Transaction> = HashMap::new();
        let enriched_split = enrich_psbt_missing_prevouts_with_batch_parents(
            &split_b64,
            &wallet,
            &esplora_url,
            10,
            0,
            &batch_parents,
        )
        .await
        .expect("enrich split");
        if let Some(parent_tx) = deterministic_batch_parent_tx(&enriched_split, &wallet) {
            batch_parents.insert(parent_tx.compute_txid(), parent_tx);
        }

        let enriched_purchase = enrich_psbt_missing_prevouts_with_batch_parents(
            &purchase_b64,
            &wallet,
            &esplora_url,
            10,
            0,
            &batch_parents,
        )
        .await
        .expect("enrich purchase from batch parent + Esplora");

        let entry_split = PsbtSigningEntryV1 {
            id: "split".to_string(),
            psbt: enriched_split,
            encoding: "base64".to_string(),
            options: SignOptions {
                sign_inputs: Some(vec![0]),
                signing_addresses: None,
                sighash: None,
                finalize: true,
            },
            operations: None,
            caption: None,
            purchase: None,
            sale: None,
            parent_evidence: None,
        };
        let entry_purchase = PsbtSigningEntryV1 {
            id: "purchase".to_string(),
            psbt: enriched_purchase,
            encoding: "base64".to_string(),
            options: SignOptions {
                sign_inputs: Some(vec![1]),
                signing_addresses: None,
                sighash: None,
                finalize: false,
            },
            operations: None,
            caption: None,
            purchase: None,
            sale: None,
            parent_evidence: None,
        };

        // Entry 0 (wallet-only) -> generic.not_required
        assert_eq!(
            wallet
                .capture_generic_psbt_review(&entry_split)
                .err()
                .as_deref(),
            Some("generic.not_required")
        );

        // Entry 1 (foreign input) -> capture + resolve + apply_generic_psbt_review
        let capture = wallet
            .capture_generic_psbt_review(&entry_purchase)
            .expect("capture generic review for purchase");
        let resolved = capture
            .resolve(&ord_client, &esplora_url)
            .await
            .expect("resolve generic review");
        let review = wallet
            .apply_generic_psbt_review(resolved)
            .expect("apply generic review");
        assert_eq!(review.evidence_status, "verified");

        let mut purchase_analysis = review.analysis;
        for &owned_idx in &review.owned_output_indices {
            if let Some(out) = purchase_analysis.outputs.get_mut(owned_idx) {
                out.is_change = true;
            }
        }
        mark_wallet_owned_outputs_as_change(&wallet, &mut purchase_analysis);

        let policy = derive_psbt_policy_for_inputs(&purchase_analysis, Some(&[1]));
        assert!(
            policy.safe_to_send,
            "verified foreign purchase with 0x83 must be safe_to_send; reasons={:?}",
            policy.policy_reasons
        );
        assert!(!strict_mode_should_block(&policy));

        // Verify external spend counts ONLY the 100k seller payout (NOT buyer's 4k return or 546 taproot)
        let (spend, recipients, _) = extract_analysis_spending_facts(&purchase_analysis, false);
        assert_eq!(spend, 100_000);
        assert_eq!(recipients, vec![seller_addr.to_string()]);

        // Preflight + atomic batch sign succeed with zero errors!
        let mut batch_req = PsbtBatchRequestV1 {
            version: 1,
            entries: vec![entry_split, entry_purchase],
            review: None,
        };
        let plan = wallet
            .preflight_psbt_batch_plan(&batch_req)
            .expect("preflight_psbt_batch_plan succeeds after generic review");
        batch_req.review = Some(plan.review_binding());
        let signed = wallet
            .sign_psbt_batch(&batch_req)
            .expect("sign_psbt_batch signs both split and purchase atomically");
        assert_eq!(signed.len(), 2);

        let signed_split = Psbt::deserialize(&B64.decode(&signed[0].psbt).unwrap()).unwrap();
        assert!(signed_split.inputs[0].final_script_witness.is_some());

        let signed_purchase = Psbt::deserialize(&B64.decode(&signed[1].psbt).unwrap()).unwrap();
        assert_eq!(signed_purchase.inputs[0].tap_key_sig, Some(foreign_sig));
        assert!(
            !signed_purchase.inputs[1].partial_sigs.is_empty(),
            "purchase input #1 should have buyer partial signature"
        );
    }

    #[test]
    fn resolve_unconfirmed_change_policy_enforces_explicit_tiers() {
        use super::resolve_unconfirmed_change_policy;
        use zinc_core::unconfirmed_change::UnconfirmedChangeWitnessPolicy;

        assert_eq!(
            resolve_unconfirmed_change_policy(false, false).unwrap(),
            None
        );
        assert_eq!(
            resolve_unconfirmed_change_policy(true, false).unwrap(),
            Some(UnconfirmedChangeWitnessPolicy::Strict)
        );
        assert_eq!(
            resolve_unconfirmed_change_policy(true, true).unwrap(),
            Some(UnconfirmedChangeWitnessPolicy::ObservedForeignWitness)
        );
        let err = resolve_unconfirmed_change_policy(false, true).unwrap_err();
        assert_eq!(err.exit_code(), 2);
        assert_eq!(err.code(), "invalid_input");
    }

    #[test]
    fn strip_wallet_derivation_metadata_strips_signed_wallet_fields_and_preserves_foreign_and_scripts(
    ) {
        use super::strip_wallet_derivation_metadata;
        use base64::engine::general_purpose::STANDARD as B64;
        use base64::Engine;
        use bitcoin::bip32::{DerivationPath, Fingerprint, Xpriv, Xpub};
        use bitcoin::hashes::Hash;
        use bitcoin::psbt::Psbt;
        use bitcoin::taproot::{ControlBlock, LeafVersion, TapLeafHash, TapNodeHash};
        use bitcoin::{
            Amount, OutPoint, PublicKey, ScriptBuf, Transaction, TxIn, TxOut, Txid, Witness,
            XOnlyPublicKey,
        };
        use std::str::FromStr;
        use zinc_core::{AddressScheme, WalletBuilder, ZincMnemonic};

        let mnemonic = ZincMnemonic::parse(
            "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about",
        )
        .expect("mnemonic");
        let wallet = WalletBuilder::from_mnemonic(bitcoin::Network::Regtest, &mnemonic)
            .with_scheme(AddressScheme::Dual)
            .build()
            .expect("wallet");

        let secp = bitcoin::secp256k1::Secp256k1::new();
        let pay_spk = wallet
            .peek_payment_address(0)
            .expect("pay0")
            .script_pubkey();
        let tap_spk = wallet.peek_taproot_address(0).script_pubkey();
        let tap_pk_bytes = hex::decode(wallet.get_taproot_public_key(0).expect("tap pk")).unwrap();
        let tap_xonly_slice = if tap_pk_bytes.len() == 33 {
            &tap_pk_bytes[1..33]
        } else {
            &tap_pk_bytes[..]
        };
        let wallet_tap_xonly = XOnlyPublicKey::from_slice(tap_xonly_slice).unwrap();

        let foreign_secret = bitcoin::secp256k1::SecretKey::from_slice(&[0x33; 32]).unwrap();
        let foreign_pub = bitcoin::secp256k1::PublicKey::from_secret_key(&secp, &foreign_secret);
        let (foreign_xonly, _) = foreign_pub.x_only_public_key();
        let foreign_spk = ScriptBuf::new_p2tr(&secp, foreign_xonly, None);

        let wallet_secret = bitcoin::secp256k1::SecretKey::from_slice(&[0x44; 32]).unwrap();
        let wallet_pub = bitcoin::secp256k1::PublicKey::from_secret_key(&secp, &wallet_secret);

        let extra_secret = bitcoin::secp256k1::SecretKey::from_slice(&[0x55; 32]).unwrap();
        let extra_pub = bitcoin::secp256k1::PublicKey::from_secret_key(&secp, &extra_secret);
        let extra_spk = ScriptBuf::new_p2wpkh(&PublicKey::new(extra_pub).wpubkey_hash().unwrap());

        let wallet_fp = Fingerprint::from([0xaa, 0xbb, 0xcc, 0xdd]);
        let foreign_fp = Fingerprint::from([0x11, 0x22, 0x33, 0x44]);
        let wallet_path = DerivationPath::from_str("m/84'/1'/0'/0/0").unwrap();
        let foreign_path = DerivationPath::from_str("m/86'/1'/0'/0/0").unwrap();

        let leaf_script = ScriptBuf::from_bytes(vec![0x51]);
        let leaf_hash = TapLeafHash::from_script(&leaf_script, LeafVersion::TapScript);
        let merkle_root = TapNodeHash::from(leaf_hash);
        let control_block = ControlBlock {
            leaf_version: LeafVersion::TapScript,
            output_key_parity: bitcoin::key::Parity::Even,
            internal_key: wallet_tap_xonly,
            merkle_branch: bitcoin::taproot::TaprootMerkleBranch::from([]),
        };

        let tx = Transaction {
            version: bitcoin::transaction::Version::TWO,
            lock_time: bitcoin::absolute::LockTime::ZERO,
            input: vec![
                TxIn {
                    previous_output: OutPoint::new(Txid::from_byte_array([0x10; 32]), 0),
                    ..Default::default()
                },
                TxIn {
                    previous_output: OutPoint::new(Txid::from_byte_array([0x11; 32]), 0),
                    ..Default::default()
                },
                TxIn {
                    previous_output: OutPoint::new(Txid::from_byte_array([0x12; 32]), 0),
                    ..Default::default()
                },
                TxIn {
                    previous_output: OutPoint::new(Txid::from_byte_array([0x13; 32]), 0),
                    ..Default::default()
                },
            ],
            output: vec![
                TxOut {
                    value: Amount::from_sat(10_000),
                    script_pubkey: pay_spk.clone(),
                },
                TxOut {
                    value: Amount::from_sat(20_000),
                    script_pubkey: extra_spk,
                },
                TxOut {
                    value: Amount::from_sat(30_000),
                    script_pubkey: foreign_spk.clone(),
                },
            ],
        };

        let mut psbt = Psbt::from_unsigned_tx(tx).unwrap();

        // Input 0: foreign already-signed Taproot input.
        let foreign_sig = bitcoin::taproot::Signature {
            signature: bitcoin::secp256k1::schnorr::Signature::from_slice(&[0x77; 64]).unwrap(),
            sighash_type: bitcoin::TapSighashType::SinglePlusAnyoneCanPay,
        };
        psbt.inputs[0].witness_utxo = Some(TxOut {
            value: Amount::from_sat(546),
            script_pubkey: foreign_spk,
        });
        psbt.inputs[0].tap_key_sig = Some(foreign_sig);
        psbt.inputs[0].tap_internal_key = Some(foreign_xonly);
        psbt.inputs[0]
            .bip32_derivation
            .insert(foreign_pub, (foreign_fp, foreign_path.clone()));
        psbt.inputs[0]
            .tap_key_origins
            .insert(foreign_xonly, (vec![], (foreign_fp, foreign_path.clone())));

        // Input 1: signed wallet P2WPKH input with partial_sigs, witness_script, and redeem_script.
        let dummy_ecdsa = bitcoin::ecdsa::Signature::sighash_all(secp.sign_ecdsa(
            &bitcoin::secp256k1::Message::from_digest([0x22; 32]),
            &wallet_secret,
        ));
        let dummy_witness_script = ScriptBuf::from_bytes(vec![0x52]);
        let dummy_redeem_script = ScriptBuf::from_bytes(vec![0x53]);
        psbt.inputs[1].witness_utxo = Some(TxOut {
            value: Amount::from_sat(50_000),
            script_pubkey: pay_spk.clone(),
        });
        psbt.inputs[1]
            .partial_sigs
            .insert(PublicKey::new(wallet_pub), dummy_ecdsa);
        psbt.inputs[1].witness_script = Some(dummy_witness_script.clone());
        psbt.inputs[1].redeem_script = Some(dummy_redeem_script.clone());
        psbt.inputs[1]
            .bip32_derivation
            .insert(wallet_pub, (wallet_fp, wallet_path.clone()));

        // Input 2: finalized wallet Taproot input with tap_scripts, tap_internal_key, tap_merkle_root.
        let mut final_witness = Witness::new();
        final_witness.push([0x88; 64]);
        psbt.inputs[2].witness_utxo = Some(TxOut {
            value: Amount::from_sat(25_000),
            script_pubkey: tap_spk,
        });
        psbt.inputs[2].final_script_witness = Some(final_witness.clone());
        psbt.inputs[2].tap_internal_key = Some(wallet_tap_xonly);
        psbt.inputs[2].tap_merkle_root = Some(merkle_root);
        psbt.inputs[2].tap_scripts.insert(
            control_block.clone(),
            (leaf_script.clone(), LeafVersion::TapScript),
        );
        psbt.inputs[2].tap_key_origins.insert(
            wallet_tap_xonly,
            (vec![leaf_hash], (wallet_fp, wallet_path.clone())),
        );

        // Input 3: unsigned wallet input (must NOT be stripped).
        psbt.inputs[3].witness_utxo = Some(TxOut {
            value: Amount::from_sat(15_000),
            script_pubkey: pay_spk,
        });
        psbt.inputs[3]
            .bip32_derivation
            .insert(wallet_pub, (wallet_fp, wallet_path.clone()));

        // Outputs: wallet-owned (0), mixed-fingerprint non-scanned (1), foreign (2).
        psbt.outputs[0]
            .bip32_derivation
            .insert(wallet_pub, (wallet_fp, wallet_path.clone()));
        psbt.outputs[1]
            .bip32_derivation
            .insert(wallet_pub, (wallet_fp, wallet_path.clone()));
        psbt.outputs[1]
            .bip32_derivation
            .insert(foreign_pub, (foreign_fp, foreign_path.clone()));
        psbt.outputs[2]
            .bip32_derivation
            .insert(foreign_pub, (foreign_fp, foreign_path.clone()));
        psbt.outputs[2]
            .tap_key_origins
            .insert(foreign_xonly, (vec![], (foreign_fp, foreign_path.clone())));

        // Global xpubs: one matching wallet_fp, one matching foreign_fp.
        let owned_ext_key = Xpub::from_priv(
            &secp,
            &Xpriv::new_master(bitcoin::Network::Regtest, &[0x61; 32]).unwrap(),
        );
        let peer_ext_key = Xpub::from_priv(
            &secp,
            &Xpriv::new_master(bitcoin::Network::Regtest, &[0x62; 32]).unwrap(),
        );
        psbt.xpub
            .insert(owned_ext_key, (wallet_fp, wallet_path.clone()));
        psbt.xpub
            .insert(peer_ext_key, (foreign_fp, foreign_path.clone()));

        let raw_b64 = B64.encode(psbt.serialize());

        for scope in [Some(&[1usize, 2, 3][..]), None] {
            let stripped_b64 = strip_wallet_derivation_metadata(&raw_b64, &wallet, scope)
                .expect("strip derivation metadata");
            let stripped = Psbt::deserialize(&B64.decode(&stripped_b64).unwrap()).unwrap();

            // Foreign input #0 is completely untouched.
            assert_eq!(stripped.inputs[0].tap_key_sig, Some(foreign_sig));
            assert_eq!(stripped.inputs[0].tap_internal_key, Some(foreign_xonly));
            assert_eq!(stripped.inputs[0].bip32_derivation.len(), 1);
            assert_eq!(stripped.inputs[0].tap_key_origins.len(), 1);

            // Signed wallet input #1 has derivation cleared, sigs & scripts preserved.
            assert_eq!(
                stripped.inputs[1].bip32_derivation,
                std::collections::BTreeMap::new()
            );
            assert_eq!(stripped.inputs[1].partial_sigs.len(), 1);
            assert_eq!(
                stripped.inputs[1].witness_script.as_ref(),
                Some(&dummy_witness_script)
            );
            assert_eq!(
                stripped.inputs[1].redeem_script.as_ref(),
                Some(&dummy_redeem_script)
            );

            // Finalized wallet input #2 has tap_key_origins cleared, witness & Taproot tree preserved.
            assert_eq!(
                stripped.inputs[2].tap_key_origins,
                std::collections::BTreeMap::new()
            );
            assert_eq!(
                stripped.inputs[2].final_script_witness.as_ref(),
                Some(&final_witness)
            );
            assert_eq!(stripped.inputs[2].tap_internal_key, Some(wallet_tap_xonly));
            assert_eq!(stripped.inputs[2].tap_merkle_root, Some(merkle_root));
            assert_eq!(stripped.inputs[2].tap_scripts.len(), 1);
            assert!(stripped.inputs[2].tap_scripts.contains_key(&control_block));

            // Unsigned wallet input #3 is NOT stripped.
            assert_eq!(stripped.inputs[3].bip32_derivation.len(), 1);

            // Outputs: wallet output cleared; mixed output strips only wallet_fp; foreign preserved.
            assert_eq!(
                stripped.outputs[0].bip32_derivation,
                std::collections::BTreeMap::new()
            );
            assert_eq!(stripped.outputs[1].bip32_derivation.len(), 1);
            assert!(stripped.outputs[1]
                .bip32_derivation
                .contains_key(&foreign_pub));
            assert_eq!(stripped.outputs[2].bip32_derivation.len(), 1);
            assert_eq!(stripped.outputs[2].tap_key_origins.len(), 1);

            // Global xpub strips owned_ext_key and keeps peer_ext_key.
            assert!(!stripped.xpub.contains_key(&owned_ext_key));
            assert!(stripped.xpub.contains_key(&peer_ext_key));
        }
    }

    #[test]
    fn rune_default_transfer_allowed_for_wallet_output_and_blocked_for_external() {
        use zinc_core::ordinals::shield::{InputInfo, OutputInfo};

        let make_output = |vout: u32, is_op_return: bool, is_change: bool| OutputInfo {
            vout,
            value: if is_op_return { 0 } else { 546 },
            script_pubkey: String::new(),
            address: None,
            is_change,
            inscriptions: vec![],
            runes: vec![],
            is_op_return,
            is_dust: false,
            rare_sats: vec![],
        };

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

        // Case 1: Output 0 is wallet-owned (combined with foreign unselected 0x83 input #1) -> allowed!
        let mut owned_default = clean_analysis();
        owned_default.warning_level = WarningLevel::Warn;
        owned_default.inputs = vec![make_input(true), make_input(false)];
        owned_default.outputs = vec![make_output(0, false, true), make_output(1, false, false)];
        owned_default.rune_actions = Some(RuneActions {
            has_runestone: false,
            default_transfer_without_runestone: true,
            ..RuneActions::default()
        });
        owned_default.findings = vec![
            ReviewFindingV1 {
                code: FindingCode::RuneDefaultTransfer,
                severity: WarningLevel::Warn,
                input_index: None,
            },
            ReviewFindingV1 {
                code: FindingCode::AnyoneCanPay,
                severity: WarningLevel::Warn,
                input_index: Some(1),
            },
            ReviewFindingV1 {
                code: FindingCode::SighashSingle,
                severity: WarningLevel::Warn,
                input_index: Some(1),
            },
        ];
        owned_default.warnings = vec![
            "Inputs hold runes but the transaction has no runestone: all runes will move to output #0."
                .to_string(),
            "Input #1 uses ANYONECANPAY. Inputs can be added.".to_string(),
            "Input #1 uses SIGHASH_SINGLE. Check output matching.".to_string(),
        ];

        let allowed = derive_psbt_policy_for_inputs(&owned_default, Some(&[0]));
        assert!(allowed.safe_to_send, "reasons={:?}", allowed.policy_reasons);
        assert_eq!(allowed.inscription_risk, "none");
        assert_eq!(allowed.policy_reasons, Vec::<String>::new());
        assert!(!strict_mode_should_block(&allowed));

        // Case 2: Output 0 is OP_RETURN and first non-OP_RETURN output #1 is wallet-owned -> allowed!
        let mut op_return_first = owned_default.clone();
        op_return_first.outputs = vec![
            make_output(0, true, false),
            make_output(1, false, true),
            make_output(2, false, false),
        ];
        op_return_first.warnings[0] =
            "Inputs hold runes but the transaction has no runestone: all runes will move to output #1."
                .to_string();
        let allowed_after_op_return = derive_psbt_policy_for_inputs(&op_return_first, Some(&[0]));
        assert!(allowed_after_op_return.safe_to_send);
        assert_eq!(allowed_after_op_return.inscription_risk, "none");
        assert!(!strict_mode_should_block(&allowed_after_op_return));

        // Case 3: Output 0 is external (is_change == false) -> strictly Danger & blocked!
        let mut external_default = owned_default.clone();
        external_default.outputs = vec![make_output(0, false, false), make_output(1, false, true)];
        let blocked_external = derive_psbt_policy_for_inputs(&external_default, Some(&[0]));
        assert!(!blocked_external.safe_to_send);
        assert_eq!(blocked_external.inscription_risk, "high");
        assert!(strict_mode_should_block(&blocked_external));

        // Case 4: RuneDefaultExternal finding present -> strictly Danger & blocked even if output 0 says is_change!
        let mut explicit_external = owned_default;
        explicit_external.warning_level = WarningLevel::Danger;
        explicit_external.findings.push(ReviewFindingV1 {
            code: FindingCode::RuneDefaultExternal,
            severity: WarningLevel::Danger,
            input_index: None,
        });
        let blocked_finding = derive_psbt_policy_for_inputs(&explicit_external, Some(&[0]));
        assert!(!blocked_finding.safe_to_send);
        assert_eq!(blocked_finding.inscription_risk, "high");
        assert!(strict_mode_should_block(&blocked_finding));
    }
}
