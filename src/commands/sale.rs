//! Explicit carrier-disposal sale review & authorization (`sale review` / `sale authorize`).
//!
//! Ordinary `psbt sign` stays strictly `ALL/DEFAULT`. This module exposes `zinc-core`'s
//! verified `SignatureAuthorization` pipeline (`capture_signature_authorization_review` ->
//! `resolve` -> `apply_signature_authorization_review` -> `preflight_psbt_batch_plan` ->
//! `sign_psbt_batch`) for:
//! - Single-UTXO Taproot key-path `SIGHASH_SINGLE|ANYONECANPAY` (`0x83`) Rune/Inscription sales
//! - 2-step `ALL/DEFAULT` Rune split -> `0x83` sale batches
//! - 2-of-2 Taproot lockbox script-path `0x83` sales with verified wallet-owned internal key
//!   (guaranteeing unilateral seller cancel/recovery) and complete script-tree disclosure.

use crate::cli::{Cli, SaleAction, SaleArgs};
use crate::commands::psbt::compute_psbt_sha256;
use crate::error::AppError;
use crate::output::CommandOutput;
use crate::policy::load_effective_policy;
use crate::utils::{maybe_write_text, resolve_psbt_source};
use crate::wallet_service::{map_wallet_error, ord_client_for_url, sync_and_reconcile_live};
use crate::{load_wallet_session, persist_wallet_session, service_config};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use bitcoin::key::TweakedPublicKey;
use bitcoin::psbt::Psbt;
use bitcoin::taproot::{LeafVersion, TapLeafHash, TapNodeHash};
use bitcoin::{ScriptBuf, XOnlyPublicKey};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;
use zinc_core::psbt_batch::{PsbtBatchRequestV1, PsbtSigningEntryV1};
use zinc_core::{SignOptions, ZincWallet};

/// Bounded address index window for verifying wallet ownership of a lockbox Taproot internal key.
const LOCKBOX_INTERNAL_KEY_SCAN_WINDOW: u32 = 20;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SaleLockboxInfo {
    pub is_script_path: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub internal_key: Option<String>,
    pub internal_key_owned: bool,
    pub tree_fully_disclosed: bool,
    pub leaf_count: usize,
    pub leaf_hashes: Vec<String>,
}

pub async fn run(cli: &Cli, args: &SaleArgs) -> Result<CommandOutput, AppError> {
    match &args.action {
        SaleAction::Review {
            psbt,
            psbt_file,
            psbt_stdin,
            parent_psbt,
            parent_psbt_file,
            sighash,
        } => {
            execute_sale_flow(
                cli,
                SaleFlowParams {
                    psbt: psbt.as_deref(),
                    psbt_file: psbt_file.as_deref(),
                    psbt_stdin: *psbt_stdin,
                    parent_psbt: parent_psbt.as_deref(),
                    parent_psbt_file: parent_psbt_file.as_deref(),
                    sighash: *sighash,
                    min_proceeds_sats: None,
                    dispose_runes: &[],
                    dispose_inscriptions: &[],
                    ack_carrier_disposal: false,
                    out_file: None,
                    dry_run: true,
                },
            )
            .await
        }
        SaleAction::Authorize {
            psbt,
            psbt_file,
            psbt_stdin,
            parent_psbt,
            parent_psbt_file,
            sighash,
            min_proceeds_sats,
            dispose_rune,
            dispose_inscription,
            ack_carrier_disposal,
            out_file,
            dry_run,
        } => {
            execute_sale_flow(
                cli,
                SaleFlowParams {
                    psbt: psbt.as_deref(),
                    psbt_file: psbt_file.as_deref(),
                    psbt_stdin: *psbt_stdin,
                    parent_psbt: parent_psbt.as_deref(),
                    parent_psbt_file: parent_psbt_file.as_deref(),
                    sighash: *sighash,
                    min_proceeds_sats: *min_proceeds_sats,
                    dispose_runes: dispose_rune,
                    dispose_inscriptions: dispose_inscription,
                    ack_carrier_disposal: *ack_carrier_disposal,
                    out_file: out_file.as_deref(),
                    dry_run: *dry_run,
                },
            )
            .await
        }
    }
}

struct SaleFlowParams<'a> {
    psbt: Option<&'a str>,
    psbt_file: Option<&'a Path>,
    psbt_stdin: bool,
    parent_psbt: Option<&'a str>,
    parent_psbt_file: Option<&'a Path>,
    sighash: Option<u8>,
    min_proceeds_sats: Option<u64>,
    dispose_runes: &'a [String],
    dispose_inscriptions: &'a [String],
    ack_carrier_disposal: bool,
    out_file: Option<&'a Path>,
    dry_run: bool,
}

async fn execute_sale_flow(
    cli: &Cli,
    params: SaleFlowParams<'_>,
) -> Result<CommandOutput, AppError> {
    if cli.password_stdin && params.psbt_stdin {
        return Err(AppError::Invalid(
            "--password-stdin cannot be combined with --psbt-stdin".to_string(),
        ));
    }

    let sale_psbt_b64 = resolve_psbt_source(params.psbt, params.psbt_file, params.psbt_stdin)?;
    let parent_psbt_b64 = match (params.parent_psbt, params.parent_psbt_file) {
        (Some(_), Some(_)) => {
            return Err(AppError::Invalid(
                "specify at most one of --parent-psbt or --parent-psbt-file".to_string(),
            ));
        }
        (Some(raw), None) => Some(raw.trim().to_string()),
        (None, Some(path)) => Some(resolve_psbt_source(None, Some(path), false)?),
        (None, None) => None,
    };

    if !params.dry_run {
        crate::transfer::check_reservations(cli, &sale_psbt_b64)?;
        if let Some(parent) = &parent_psbt_b64 {
            crate::transfer::check_reservations(cli, parent)?;
        }
    }

    // Parse caller's explicit disposed-asset declarations early so bad syntax fails fast.
    let declared_runes = parse_dispose_runes(params.dispose_runes)?;
    let declared_inscriptions = parse_dispose_inscriptions(params.dispose_inscriptions)?;

    let sale_psbt = decode_psbt(&sale_psbt_b64)?;
    if sale_psbt.inputs.len() != 1 {
        return Err(AppError::Invalid(format!(
            "sale authorization requires a 1-input PSBT (got {} inputs)",
            sale_psbt.inputs.len()
        )));
    }

    let effective_sighash = resolve_sale_sighash(params.sighash, &sale_psbt)?;

    let mut session = load_wallet_session(cli)?;
    session.require_seed_mode()?;
    let svc = service_config(cli);

    // Pre-check lockbox Taproot tree & wallet-owned internal key for script-path sales.
    let lockbox = inspect_and_verify_lockbox(&session.wallet, &sale_psbt)?;

    // Live sync + sealed-cache-accelerated Ord reconciliation (fail-closed).
    sync_and_reconcile_live(&mut session, cli.network_timeout_secs, cli.network_retries).await?;

    // Build PsbtBatchRequestV1 (optional ALL/DEFAULT split parent + 0x83/0x81 sale entry).
    let mut entries = Vec::new();
    if let Some(ref parent_b64) = parent_psbt_b64 {
        entries.push(PsbtSigningEntryV1 {
            id: "parent".to_string(),
            psbt: parent_b64.clone(),
            encoding: "base64".to_string(),
            options: SignOptions {
                sign_inputs: None,
                signing_addresses: None,
                sighash: None,
                finalize: false,
            },
            operations: None,
            caption: None,
            purchase: None,
            sale: None,
            parent_evidence: None,
        });
    }
    entries.push(PsbtSigningEntryV1 {
        id: "sale".to_string(),
        psbt: sale_psbt_b64.clone(),
        encoding: "base64".to_string(),
        options: SignOptions {
            sign_inputs: Some(vec![0]),
            signing_addresses: None,
            sighash: Some(effective_sighash),
            finalize: false,
        },
        operations: None,
        caption: None,
        purchase: None,
        sale: None,
        parent_evidence: None,
    });

    let mut batch_req = PsbtBatchRequestV1 {
        version: 1,
        entries,
        review: None,
    };

    // Run zinc-core's authenticated SignatureAuthorization pipeline.
    let capture = session
        .wallet
        .capture_signature_authorization_review(&batch_req)
        .map_err(map_sale_core_error)?;

    let ord_client = ord_client_for_url(&session.runtime_ord_url);
    let esplora_url = session.runtime_esplora_url.clone();
    let timeout_secs = cli.network_timeout_secs.max(1);
    let resolved = tokio::time::timeout(
        Duration::from_secs(timeout_secs),
        capture.resolve(&ord_client, &esplora_url),
    )
    .await
    .map_err(|_| {
        AppError::Network(format!(
            "sale authorization review timed out after {timeout_secs}s"
        ))
    })?
    .map_err(map_sale_core_error)?;

    let auth_batch = session
        .wallet
        .apply_signature_authorization_review(resolved)
        .map_err(map_sale_core_error)?;

    let sale_review = auth_batch
        .entries
        .iter()
        .find(|e| e.id == "sale")
        .ok_or_else(|| {
            AppError::Internal("missing 'sale' entry in Core authorization review".to_string())
        })?;
    let carrier_input = sale_review.authorization.inputs.first().ok_or_else(|| {
        AppError::Internal("missing authorized input facts in Core review".to_string())
    })?;

    let minimum_proceeds_sats = carrier_input
        .committed_owned_payment_sats
        .saturating_sub(carrier_input.value_sats);

    // Enforce SpendingPolicy unconditionally (never bypassed by --policy-mode warn).
    let loaded_policy = load_effective_policy(&svc)?;
    if loaded_policy.effective.has_any_constraint() {
        loaded_policy
            .effective
            .enforce_sale_authorization(session.profile.network, minimum_proceeds_sats)?;
    }

    // Enforce caller's minimum net proceeds floor when signing (or if explicitly supplied on dry-run).
    if let Some(required_min) = params.min_proceeds_sats {
        if minimum_proceeds_sats < required_min {
            return Err(AppError::Policy(format!(
                "sale proceeds below minimum: committed net proceeds {minimum_proceeds_sats} sats (payout {} - carrier {}) is less than --min-proceeds-sats {required_min}",
                carrier_input.committed_owned_payment_sats, carrier_input.value_sats
            )));
        }
    } else if !params.dry_run {
        return Err(AppError::Invalid(
            "--min-proceeds-sats is required for 'sale authorize' (use 'sale review' or '--dry-run' to inspect first)"
                .to_string(),
        ));
    }

    // Enforce exact disposed-asset manifest (prevents surprise co-located Rune/Inscription giveaways).
    let has_caller_manifest = !declared_runes.is_empty() || !declared_inscriptions.is_empty();
    if !params.dry_run || has_caller_manifest {
        verify_disposed_asset_manifest(
            &carrier_input.outpoint,
            &carrier_input.runes,
            &carrier_input.inscription_ids,
            &declared_runes,
            &declared_inscriptions,
        )?;
    }

    let analysis_value = serde_json::to_value(&sale_review.analysis)
        .map_err(|e| AppError::Internal(format!("failed to serialize sale analysis: {e}")))?;
    let authorized_inputs_value = serde_json::to_value(&sale_review.authorization.inputs)
        .map_err(|e| AppError::Internal(format!("failed to serialize authorized inputs: {e}")))?;
    let lockbox_value = serde_json::to_value(&lockbox)
        .map_err(|e| AppError::Internal(format!("failed to serialize lockbox info: {e}")))?;

    if params.dry_run {
        let psbt_sha256 = compute_psbt_sha256(&sale_psbt_b64);
        return Ok(CommandOutput::SaleAuthorize {
            psbt: sale_psbt_b64,
            psbt_sha256,
            parent_psbt: parent_psbt_b64,
            dry_run: true,
            review_id: auth_batch.review_id,
            request_sha256: auth_batch.request_sha256,
            unsigned_txid: sale_review.authorization.unsigned_txid.clone(),
            sighash: effective_sighash,
            minimum_proceeds_sats,
            committed_owned_payment_sats: carrier_input.committed_owned_payment_sats,
            carrier_value_sats: carrier_input.value_sats,
            asset_set_verified: sale_review.authorization.asset_set_verified,
            future_fee_verified: sale_review.authorization.future_fee_verified,
            asset_destination_verified: sale_review.authorization.asset_destination_verified,
            payment_exclusivity: sale_review.authorization.payment_exclusivity.clone(),
            authorized_inputs: authorized_inputs_value,
            lockbox: lockbox_value,
            analysis: analysis_value,
        });
    }

    if !params.ack_carrier_disposal {
        return Err(AppError::Policy(
            "sale disposal acknowledgment required: pass --ack-carrier-disposal after reviewing carrier assets, minimum proceeds, and non-expiring partial-signature risks"
                .to_string(),
        ));
    }

    // Bind exact Core signing plan and execute atomic sign_psbt_batch.
    let plan = session
        .wallet
        .preflight_psbt_batch_plan(&batch_req)
        .map_err(map_sale_core_error)?;
    batch_req.review = Some(plan.review_binding());

    let signed_entries = session
        .wallet
        .sign_psbt_batch(&batch_req)
        .map_err(map_sale_core_error)?;

    let signed_sale = signed_entries
        .iter()
        .find(|e| e.id == "sale")
        .ok_or_else(|| {
            AppError::Internal("missing signed 'sale' entry from Core batch signer".to_string())
        })?
        .psbt
        .clone();
    let signed_parent = signed_entries
        .iter()
        .find(|e| e.id == "parent")
        .map(|e| e.psbt.clone());

    let psbt_sha256 = compute_psbt_sha256(&signed_sale);
    if let Some(path) = params.out_file {
        maybe_write_text(Some(&path.display().to_string()), &signed_sale)?;
    }
    persist_wallet_session(&mut session)?;

    Ok(CommandOutput::SaleAuthorize {
        psbt: signed_sale,
        psbt_sha256,
        parent_psbt: signed_parent,
        dry_run: false,
        review_id: auth_batch.review_id,
        request_sha256: auth_batch.request_sha256,
        unsigned_txid: sale_review.authorization.unsigned_txid.clone(),
        sighash: effective_sighash,
        minimum_proceeds_sats,
        committed_owned_payment_sats: carrier_input.committed_owned_payment_sats,
        carrier_value_sats: carrier_input.value_sats,
        asset_set_verified: sale_review.authorization.asset_set_verified,
        future_fee_verified: sale_review.authorization.future_fee_verified,
        asset_destination_verified: sale_review.authorization.asset_destination_verified,
        payment_exclusivity: sale_review.authorization.payment_exclusivity.clone(),
        authorized_inputs: authorized_inputs_value,
        lockbox: lockbox_value,
        analysis: analysis_value,
    })
}

fn decode_psbt(psbt_b64: &str) -> Result<Psbt, AppError> {
    let bytes = B64
        .decode(psbt_b64.trim())
        .map_err(|e| AppError::Invalid(format!("invalid base64 PSBT: {e}")))?;
    Psbt::deserialize(&bytes).map_err(|e| AppError::Invalid(format!("invalid PSBT: {e}")))
}

fn resolve_sale_sighash(requested: Option<u8>, psbt: &Psbt) -> Result<u8, AppError> {
    let psbt_sighash = psbt
        .inputs
        .first()
        .and_then(|i| i.sighash_type)
        .map(|s| s.to_u32());
    if let (Some(req), Some(existing)) = (requested, psbt_sighash) {
        if u32::from(req) != existing {
            return Err(AppError::Invalid(format!(
                "conflicting sighash: --sighash {req} disagrees with PSBT input sighash {existing}"
            )));
        }
    }
    let effective = match (requested, psbt_sighash) {
        (Some(req), _) => req,
        (None, Some(existing)) => u8::try_from(existing)
            .map_err(|_| AppError::Invalid(format!("unsupported PSBT sighash {existing}")))?,
        (None, None) => 0x83, // Default to SIGHASH_SINGLE|ANYONECANPAY for listings
    };
    if !matches!(effective, 0x81 | 0x83) {
        return Err(AppError::Invalid(format!(
            "sale authorization only supports sighash 131 (0x83 SINGLE|ANYONECANPAY) or 129 (0x81 ALL|ANYONECANPAY), got {effective}"
        )));
    }
    Ok(effective)
}

fn parse_dispose_runes(specs: &[String]) -> Result<BTreeMap<String, u128>, AppError> {
    let mut map = BTreeMap::new();
    for raw in specs {
        let trimmed = raw.trim();
        let Some((id_part, amt_part)) = trimmed.split_once('=') else {
            return Err(AppError::Invalid(format!(
                "invalid --dispose-rune '{raw}': expected <block:tx>=<raw_amount>, e.g. 840000:1=1000"
            )));
        };
        let id = id_part.trim();
        let Some((blk, tx_idx)) = id.split_once(':') else {
            return Err(AppError::Invalid(format!(
                "invalid rune ID '{id}' in --dispose-rune '{raw}': expected <block>:<tx>"
            )));
        };
        let blk_num = blk.parse::<u64>().map_err(|_| {
            AppError::Invalid(format!("invalid rune block height '{blk}' in '{raw}'"))
        })?;
        let tx_num = tx_idx.parse::<u32>().map_err(|_| {
            AppError::Invalid(format!("invalid rune tx index '{tx_idx}' in '{raw}'"))
        })?;
        if blk_num == 0 && tx_num == 0 {
            return Err(AppError::Invalid(
                "placeholder rune ID 0:0 cannot be used in --dispose-rune".to_string(),
            ));
        }
        let canonical_id = format!("{blk_num}:{tx_num}");
        let amount = amt_part.trim().parse::<u128>().map_err(|_| {
            AppError::Invalid(format!(
                "invalid raw u128 amount '{}' in --dispose-rune '{raw}'",
                amt_part.trim()
            ))
        })?;
        if amount == 0 {
            return Err(AppError::Invalid(format!(
                "--dispose-rune amount must be greater than 0 in '{raw}'"
            )));
        }
        if map.insert(canonical_id.clone(), amount).is_some() {
            return Err(AppError::Invalid(format!(
                "duplicate --dispose-rune entry for rune '{canonical_id}'"
            )));
        }
    }
    Ok(map)
}

fn parse_dispose_inscriptions(specs: &[String]) -> Result<BTreeSet<String>, AppError> {
    let mut set = BTreeSet::new();
    for raw in specs {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(AppError::Invalid(
                "--dispose-inscription cannot be empty".to_string(),
            ));
        }
        if !set.insert(trimmed.to_string()) {
            return Err(AppError::Invalid(format!(
                "duplicate --dispose-inscription entry '{trimmed}'"
            )));
        }
    }
    Ok(set)
}

fn verify_disposed_asset_manifest(
    outpoint: &str,
    runes: &[zinc_core::ordinals::runes::RuneAmount],
    inscription_ids: &[String],
    declared_runes: &BTreeMap<String, u128>,
    declared_inscriptions: &BTreeSet<String>,
) -> Result<(), AppError> {
    let mut actual_runes = BTreeMap::new();
    for rune in runes {
        let amt = rune.amount.parse::<u128>().map_err(|_| {
            AppError::Internal(format!(
                "Core returned non-integer rune amount '{}' for {}",
                rune.amount, rune.rune_id
            ))
        })?;
        let entry = actual_runes.entry(rune.rune_id.clone()).or_insert(0u128);
        *entry = entry.saturating_add(amt);
    }

    let actual_inscriptions: BTreeSet<String> = inscription_ids.iter().cloned().collect();

    if actual_runes != *declared_runes || actual_inscriptions != *declared_inscriptions {
        let actual_r: Vec<String> = actual_runes
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        let declared_r: Vec<String> = declared_runes
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        let actual_i: Vec<String> = actual_inscriptions.into_iter().collect();
        let declared_i: Vec<String> = declared_inscriptions.iter().cloned().collect();
        return Err(AppError::Policy(format!(
            "sale asset mismatch: carrier {outpoint} holds runes=[{}] inscriptions=[{}], but caller declared --dispose-rune [{}] --dispose-inscription [{}]",
            actual_r.join(", "),
            actual_i.join(", "),
            declared_r.join(", "),
            declared_i.join(", "),
        )));
    }
    Ok(())
}

/// Inspect and strictly verify Taproot lockbox invariants before allowing script-path `0x83`.
///
/// For script-path (`!tap_scripts.is_empty()`) sales:
/// 1. `tap_internal_key` MUST be present and match a wallet-owned Taproot key (guaranteeing
///    the seller can always unilaterally cancel/reclaim on-chain via key-path spend).
/// 2. The COMPLETE Taproot script tree MUST be disclosed in `tap_scripts` (no hidden/opaque
///    Merkle sibling branches), and every leaf's control block must commit to `prevout.script_pubkey`
///    under `tap_internal_key`.
pub(crate) fn inspect_and_verify_lockbox(
    wallet: &ZincWallet,
    psbt: &Psbt,
) -> Result<SaleLockboxInfo, AppError> {
    let record = psbt
        .inputs
        .first()
        .ok_or_else(|| AppError::Invalid("PSBT has no inputs".to_string()))?;

    if record.tap_scripts.is_empty() {
        let internal_key = record.tap_internal_key.map(|k| k.to_string());
        let internal_key_owned = record
            .tap_internal_key
            .is_none_or(|k| is_wallet_owned_taproot_internal_key(wallet, k));
        return Ok(SaleLockboxInfo {
            is_script_path: false,
            internal_key,
            internal_key_owned,
            tree_fully_disclosed: true,
            leaf_count: 0,
            leaf_hashes: vec![],
        });
    }

    let secp = bitcoin::secp256k1::Secp256k1::verification_only();
    let prevout = psbt
        .spend_utxo(0)
        .map_err(|_| AppError::Invalid("sale PSBT input #0 is missing prevout data".to_string()))?;
    if !prevout.script_pubkey.is_p2tr() {
        return Err(AppError::Policy(
            "sale lockbox unsafe: input #0 prevout is not Taproot (P2TR)".to_string(),
        ));
    }
    let output_key_bytes = &prevout.script_pubkey.as_bytes()[2..34];
    let output_key = XOnlyPublicKey::from_slice(output_key_bytes).map_err(|_| {
        AppError::Policy("sale lockbox unsafe: invalid P2TR output key".to_string())
    })?;

    // All control blocks must agree on a single internal key, matching tap_internal_key if set.
    let mut shared_internal: Option<XOnlyPublicKey> = record.tap_internal_key;
    let mut leaf_hashes = Vec::new();
    let mut known_nodes: BTreeSet<TapNodeHash> = BTreeSet::new();

    for (control, (script, version)) in &record.tap_scripts {
        if *version != LeafVersion::TapScript || control.leaf_version != *version {
            return Err(AppError::Policy(
                "sale lockbox unsafe: unsupported Taproot leaf version".to_string(),
            ));
        }
        if !control.verify_taproot_commitment(&secp, output_key, script) {
            return Err(AppError::Policy(
                "sale lockbox unsafe: Taproot control block commitment does not match prevout"
                    .to_string(),
            ));
        }
        match shared_internal {
            Some(expected) if expected != control.internal_key => {
                return Err(AppError::Policy(
                    "sale lockbox unsafe: conflicting Taproot internal keys across leaves"
                        .to_string(),
                ));
            }
            None => shared_internal = Some(control.internal_key),
            Some(_) => {}
        }
        let leaf_hash = TapLeafHash::from_script(script, *version);
        leaf_hashes.push(leaf_hash.to_string());
        known_nodes.insert(TapNodeHash::from(leaf_hash));
    }

    let internal_key = shared_internal.ok_or_else(|| {
        AppError::Policy("sale lockbox unsafe: missing Taproot internal key".to_string())
    })?;

    // Invariant 1: wallet-owned internal key (guarantees unilateral on-chain cancel/recovery).
    if !is_wallet_owned_taproot_internal_key(wallet, internal_key) {
        return Err(AppError::Policy(format!(
            "sale lockbox unsafe: tap_internal_key {internal_key} is not owned by this wallet (unilateral key-path cancel/recovery is not guaranteed)"
        )));
    }

    // Invariant 2: complete Taproot script tree disclosure (zero undisclosed sibling hashes).
    let mut computed_roots: BTreeSet<TapNodeHash> = BTreeSet::new();
    loop {
        let before = known_nodes.len();
        for (control, (script, version)) in &record.tap_scripts {
            let mut node = TapNodeHash::from_script(script, *version);
            let mut fully_resolved = true;
            for sibling in &control.merkle_branch {
                if !known_nodes.contains(sibling) {
                    fully_resolved = false;
                    break;
                }
                node = TapNodeHash::from_node_hashes(node, *sibling);
                known_nodes.insert(node);
            }
            if fully_resolved {
                computed_roots.insert(node);
            }
        }
        if known_nodes.len() == before {
            break;
        }
    }

    if computed_roots.len() != 1 {
        return Err(AppError::Policy(
            "sale lockbox unsafe: incomplete Taproot script tree (undisclosed sibling branch detected; all script leaves must be disclosed)"
                .to_string(),
        ));
    }
    let merkle_root = *computed_roots.iter().next().expect("checked len == 1");
    if record
        .tap_merkle_root
        .is_some_and(|declared| declared != merkle_root)
    {
        return Err(AppError::Policy(
            "sale lockbox unsafe: PSBT tap_merkle_root disagrees with disclosed script tree"
                .to_string(),
        ));
    }
    let expected_spk = ScriptBuf::new_p2tr(&secp, internal_key, Some(merkle_root));
    if expected_spk != prevout.script_pubkey {
        return Err(AppError::Policy(
            "sale lockbox unsafe: disclosed Taproot tree and internal key do not reproduce prevout scriptPubKey"
                .to_string(),
        ));
    }

    leaf_hashes.sort();
    leaf_hashes.dedup();
    Ok(SaleLockboxInfo {
        is_script_path: true,
        internal_key: Some(internal_key.to_string()),
        internal_key_owned: true,
        tree_fully_disclosed: true,
        leaf_count: leaf_hashes.len(),
        leaf_hashes,
    })
}

/// Check whether `candidate` is a wallet-owned Taproot internal key (either the raw BIP-86
/// internal x-only key or the tweaked output x-only key on receive/change indices 0..20).
fn is_wallet_owned_taproot_internal_key(wallet: &ZincWallet, candidate: XOnlyPublicKey) -> bool {
    let secp = bitcoin::secp256k1::Secp256k1::verification_only();
    let candidate_raw_p2tr = ScriptBuf::new_p2tr(&secp, candidate, None);
    let candidate_tweaked_p2tr =
        ScriptBuf::new_p2tr_tweaked(TweakedPublicKey::dangerous_assume_tweaked(candidate));

    for idx in 0..LOCKBOX_INTERNAL_KEY_SCAN_WINDOW {
        let ext_spk = wallet.peek_taproot_address(idx).script_pubkey();
        if ext_spk == candidate_raw_p2tr || ext_spk == candidate_tweaked_p2tr {
            return true;
        }
        for change_addr in wallet.peek_change_addresses(idx) {
            let spk = change_addr.script_pubkey();
            if spk == candidate_raw_p2tr || spk == candidate_tweaked_p2tr {
                return true;
            }
        }
    }
    false
}

fn map_sale_core_error(message: String) -> AppError {
    let lower = message.to_ascii_lowercase();
    if lower.starts_with("authorization.")
        || lower.starts_with("signing.")
        || lower.starts_with("sale.")
        || lower.contains("security violation")
        || lower.contains("commitment_insufficient")
        || lower.contains("payment_address_mismatch")
    {
        return AppError::Policy(message);
    }
    map_wallet_error(message)
}

#[cfg(test)]
mod tests {
    use super::{parse_dispose_inscriptions, parse_dispose_runes, resolve_sale_sighash};
    use bitcoin::hashes::Hash;
    use bitcoin::psbt::{Psbt, PsbtSighashType};
    use bitcoin::{OutPoint, Transaction, TxIn, Txid};

    fn one_input_psbt(sighash: Option<u32>) -> Psbt {
        let tx = Transaction {
            version: bitcoin::transaction::Version::TWO,
            lock_time: bitcoin::absolute::LockTime::ZERO,
            input: vec![TxIn {
                previous_output: OutPoint::new(Txid::from_byte_array([1u8; 32]), 0),
                ..Default::default()
            }],
            output: vec![],
        };
        let mut psbt = Psbt::from_unsigned_tx(tx).expect("psbt");
        psbt.inputs[0].sighash_type = sighash.map(PsbtSighashType::from_u32);
        psbt
    }

    #[test]
    fn parse_dispose_runes_validates_canonical_id_and_u128_amount() {
        let parsed =
            parse_dispose_runes(&["840000:1=1000000000000000000000".to_string()]).expect("parse");
        assert_eq!(
            parsed.get("840000:1"),
            Some(&1_000_000_000_000_000_000_000u128)
        );
        assert!(parse_dispose_runes(&["840000:1=0".to_string()]).is_err());
        assert!(parse_dispose_runes(&["0:0=10".to_string()]).is_err());
        assert!(parse_dispose_runes(&["notarune=10".to_string()]).is_err());
        assert!(parse_dispose_runes(&["840000:1".to_string()]).is_err());
    }

    #[test]
    fn parse_dispose_inscriptions_rejects_empty_and_duplicates() {
        let set = parse_dispose_inscriptions(&["abc123i0".to_string()]).expect("ok");
        assert!(set.contains("abc123i0"));
        assert!(parse_dispose_inscriptions(&[String::new()]).is_err());
        assert!(
            parse_dispose_inscriptions(&["abc123i0".to_string(), "abc123i0".to_string()]).is_err()
        );
    }

    #[test]
    fn resolve_sale_sighash_defaults_to_0x83_and_rejects_disallowed_modes() {
        assert_eq!(
            resolve_sale_sighash(None, &one_input_psbt(None)).unwrap(),
            0x83
        );
        assert_eq!(
            resolve_sale_sighash(None, &one_input_psbt(Some(0x81))).unwrap(),
            0x81
        );
        assert_eq!(
            resolve_sale_sighash(Some(0x83), &one_input_psbt(Some(0x83))).unwrap(),
            0x83
        );
        assert!(resolve_sale_sighash(Some(0x83), &one_input_psbt(Some(0x81))).is_err());
        assert!(resolve_sale_sighash(Some(0x01), &one_input_psbt(None)).is_err());
    }
}
