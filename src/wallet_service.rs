pub use crate::config::*;
use crate::error::AppError;
pub use crate::lock::*;
use crate::network_retry::with_network_retry_params;
pub use crate::paths::*;
use crate::vault_v3::{load_or_create_ord_cache_key, unseal_wallet_v3};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use bitcoin::psbt::Psbt;
use bitcoin::{OutPoint, Transaction, Txid};
use is_terminal::IsTerminal;
use rpassword::read_password;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use zeroize::Zeroizing;

pub use zinc_core::{
    generate_wallet, validate_mnemonic, BackendFailureV1, BackendOperationV1, Inscription,
    OrdClient, OrdError, WalletBuilder, ZincError, ZincMnemonic, ZincWallet,
};

pub const HOSTED_MAINNET_ORD_URL: &str = "https://ord.zincwallet.app";

/// Maximum distinct unattached previous transactions fetched from Esplora per PSBT.
const MAX_PREVOUT_FETCH_TXIDS: usize = 32;
/// Maximum raw serialized transaction size (400 KiB, matching Bitcoin standardness limits).
const MAX_RAW_PREVOUT_TX_BYTES: usize = 400 * 1024;

pub struct WalletSession {
    pub wallet: ZincWallet,
    /// Persisted profile state. Transient CLI overrides MUST NOT mutate this struct.
    pub profile: Profile,
    pub profile_name: String,
    pub profile_path: PathBuf,
    pub runtime_esplora_url: String,
    pub runtime_ord_url: String,
    /// Dedicated random 32-byte key for `seal_ord_details` / `open_ord_details`.
    /// Never reused from or derived from the vault DEK.
    pub ord_cache_key: [u8; 32],
}

impl WalletSession {
    /// Ensure the profile is in Seed mode. Returns a Capability error otherwise.
    pub fn require_seed_mode(&self) -> Result<(), AppError> {
        if self.profile.mode != ProfileModeArg::Seed {
            return Err(AppError::Capability(
                "This command requires a 'Seed' profile and cannot be performed in 'Watch' mode."
                    .to_string(),
            ));
        }
        Ok(())
    }

    pub fn ord_details_scope(&self) -> String {
        ord_details_scope(&self.profile_name, self.profile.account_index)
    }
}

pub fn ord_details_scope(profile_name: &str, account_index: u32) -> String {
    format!("zinc-cli:{profile_name}:account:{account_index}")
}

/// Construct an `OrdClient`, enabling bulk inscription reads ONLY for Zinc's hosted
/// mainnet Ord endpoint (`https://ord.zincwallet.app`), matching `network-endpoints.ts`.
pub fn ord_client_for_url(ord_url: &str) -> OrdClient {
    let client = OrdClient::new(ord_url.to_string());
    if ord_url.trim().trim_end_matches('/') == HOSTED_MAINNET_ORD_URL {
        client.with_bulk_inscriptions()
    } else {
        client
    }
}

pub struct LiveSyncSummary {
    pub inscription_count: usize,
    pub ord_indexed_height: u32,
    pub sealed_cache_hit: bool,
}

/// Run live Esplora chain sync followed by sealed-cache-accelerated Ord reconciliation
/// in-process so `wallet.ordinals_verified()` is genuinely verified before any PSBT
/// creation, signing, analysis, or broadcast.
pub async fn sync_and_reconcile_live(
    session: &mut WalletSession,
    timeout_secs: u64,
    retries: u32,
) -> Result<LiveSyncSummary, AppError> {
    let esplora_url = session.runtime_esplora_url.clone();
    let ord_url = session.runtime_ord_url.clone();
    let scope = session.ord_details_scope();
    let ord_cache_key = session.ord_cache_key;
    let sealed_b64 = session.profile.account_state().sealed_ord_details_b64;

    let _chain_events = with_network_retry_params(
        timeout_secs,
        retries,
        "sync chain",
        &mut session.wallet,
        |wallet| {
            let url = esplora_url.clone();
            Box::pin(async move { wallet.sync(&url).await.map_err(map_wallet_error) })
        },
    )
    .await?;

    let mut sealed_cache_hit = false;
    let (reconciled, hit) = with_network_retry_params(
        timeout_secs,
        retries,
        "sync ordinals",
        &mut (&session.wallet, &sealed_b64),
        |(wallet, sealed_b64)| {
            let mut ctx = wallet.ord_chain_context();
            let mut opened = false;
            if let Some(b64) = sealed_b64.as_deref() {
                if let Ok(bytes) = B64.decode(b64) {
                    opened = ctx.open_ord_details(&ord_url, &scope, &ord_cache_key, &bytes);
                }
            }
            let ord = ord_client_for_url(&ord_url);
            Box::pin(async move {
                let holdings = ord
                    .reconcile_chain_holdings(ctx)
                    .await
                    .map_err(map_ord_error)?;
                Ok((holdings, opened))
            })
        },
    )
    .await?;
    sealed_cache_hit |= hit;

    let ord_indexed_height = reconciled.indexed_height();
    let inscription_count = session
        .wallet
        .apply_reconciled_ord_holdings(reconciled)
        .map_err(map_wallet_error)?;

    Ok(LiveSyncSummary {
        inscription_count,
        ord_indexed_height,
        sealed_cache_hit,
    })
}

/// Auto-fetch missing `non_witness_utxo` previous transactions from Esplora so non-Taproot
/// signing (P2WPKH / P2SH-P2WPKH) can cryptographically authenticate every input amount.
pub async fn enrich_psbt_missing_prevouts(
    psbt_b64: &str,
    wallet: &ZincWallet,
    esplora_url: &str,
    timeout_secs: u64,
    retries: u32,
) -> Result<String, AppError> {
    enrich_psbt_missing_prevouts_with_batch_parents(
        psbt_b64,
        wallet,
        esplora_url,
        timeout_secs,
        retries,
        &HashMap::new(),
    )
    .await
}

/// Auto-fetch missing `non_witness_utxo` previous transactions from in-batch parent transactions
/// first, then from Esplora (`/tx/{txid}/raw` with `/tx/{txid}/hex` fallback).
///
/// Cryptographically verifies `tx.compute_txid() == expected_txid`, `vout < tx.output.len()`,
/// and (when `witness_utxo` is present) `tx.output[vout] == witness_utxo`, failing closed with
/// [`AppError::Invalid`] on any mismatch.
pub async fn enrich_psbt_missing_prevouts_with_batch_parents(
    psbt_b64: &str,
    wallet: &ZincWallet,
    esplora_url: &str,
    timeout_secs: u64,
    retries: u32,
    batch_parents: &HashMap<Txid, Transaction>,
) -> Result<String, AppError> {
    let trimmed = psbt_b64.trim();
    let bytes = B64
        .decode(trimmed)
        .map_err(|e| AppError::Invalid(format!("Invalid base64: {e}")))?;
    let mut psbt =
        Psbt::deserialize(&bytes).map_err(|e| AppError::Invalid(format!("Invalid PSBT: {e}")))?;

    let mut modified = false;

    // 1. Resolve any unconfirmed parent transactions supplied by earlier entries in the same batch.
    for (idx, input) in psbt.inputs.iter_mut().enumerate() {
        if input.non_witness_utxo.is_some() {
            continue;
        }
        let outpoint = psbt.unsigned_tx.input[idx].previous_output;
        if let Some(parent_tx) = batch_parents.get(&outpoint.txid) {
            validate_and_attach_prevout_tx(idx, outpoint, input, parent_tx, "batch parent")?;
            modified = true;
        }
    }

    // 2. Collect known unspent wallet outpoints (Core already authenticates these from its
    //    local wallet graph) and wallet-owned scripts (to detect non-Taproot signing).
    let mut known_wallet_outpoints: HashSet<OutPoint> = HashSet::new();
    let mut known_wallet_scripts: HashMap<OutPoint, String> = HashMap::new();
    let network = wallet.network();
    for utxo in wallet.list_utxos() {
        if let Ok(txid) = Txid::from_str(&utxo.txid) {
            let op = OutPoint::new(txid, utxo.vout);
            known_wallet_outpoints.insert(op);
            if let Some(addr_str) = utxo.address {
                if let Ok(unchecked) =
                    addr_str.parse::<bitcoin::Address<bitcoin::address::NetworkUnchecked>>()
                {
                    if let Ok(addr) = unchecked.require_network(network) {
                        known_wallet_scripts
                            .insert(op, hex::encode(addr.script_pubkey().as_bytes()));
                    }
                }
            }
        }
    }
    let wallet_scripts = crate::policy::wallet_owned_script_hexes(wallet);

    // Determine whether this PSBT contains any unfinalized non-Taproot wallet input (in which
    // case Core requires authenticated `non_witness_utxo` on every non-wallet input).
    let has_unfinalized_non_taproot_wallet_input =
        psbt.inputs.iter().enumerate().any(|(idx, input)| {
            if input.final_script_witness.is_some() || input.final_script_sig.is_some() {
                return false;
            }
            let outpoint = psbt.unsigned_tx.input[idx].previous_output;
            let spk_opt = psbt
                .spend_utxo(idx)
                .ok()
                .map(|txout| txout.script_pubkey.clone());
            if let Some(spk) = spk_opt {
                if spk.is_p2tr() {
                    return false;
                }
                let spk_hex = hex::encode(spk.as_bytes());
                return known_wallet_outpoints.contains(&outpoint)
                    || wallet_scripts.contains(&spk_hex);
            }
            // If no prevout metadata yet, fall back to known UTXO script type.
            known_wallet_scripts.get(&outpoint).is_some_and(|spk_hex| {
                bitcoin::ScriptBuf::from_hex(spk_hex)
                    .map(|s| !s.is_p2tr())
                    .unwrap_or(false)
            })
        });

    // 3. Identify unique txids missing `non_witness_utxo` (skipping known wallet UTXOs that
    //    Core already authenticates locally).
    let mut txids_to_fetch: Vec<Txid> = Vec::new();
    let mut seen_txids: HashSet<Txid> = HashSet::new();
    let mut strict_txids: HashSet<Txid> = HashSet::new();

    for (idx, input) in psbt.inputs.iter().enumerate() {
        if input.non_witness_utxo.is_some() {
            continue;
        }
        let outpoint = psbt.unsigned_tx.input[idx].previous_output;
        if known_wallet_outpoints.contains(&outpoint) {
            continue;
        }
        if has_unfinalized_non_taproot_wallet_input || input.witness_utxo.is_none() {
            strict_txids.insert(outpoint.txid);
        }
        if seen_txids.insert(outpoint.txid) {
            txids_to_fetch.push(outpoint.txid);
        }
    }

    if txids_to_fetch.is_empty() {
        return Ok(if modified {
            B64.encode(psbt.serialize())
        } else {
            psbt_b64.to_string()
        });
    }

    if txids_to_fetch.len() > MAX_PREVOUT_FETCH_TXIDS {
        return Err(AppError::Invalid(format!(
            "PSBT references {} unattached previous transactions (maximum {MAX_PREVOUT_FETCH_TXIDS})",
            txids_to_fetch.len()
        )));
    }

    let mut client = zinc_core::wallet::configured_esplora_client(esplora_url).map_err(|err| {
        AppError::from_backend_failure(BackendFailureV1::from_esplora(
            &err,
            BackendOperationV1::Connect,
        ))
    })?;

    let mut fetched_txs: HashMap<Txid, Transaction> = HashMap::with_capacity(txids_to_fetch.len());

    for txid in txids_to_fetch {
        let fetched = with_network_retry_params(
            timeout_secs,
            retries,
            "fetch prevout transaction",
            &mut client,
            |c| {
                let c = c.clone();
                Box::pin(async move {
                    let raw_path = format!("/tx/{txid}/raw");
                    match c
                        .get_bounded_bytes(&raw_path, MAX_RAW_PREVOUT_TX_BYTES)
                        .await
                        .map_err(|err| {
                            AppError::from_backend_failure(BackendFailureV1::from_esplora(
                                &err,
                                BackendOperationV1::TransactionLookup,
                            ))
                        }) {
                        Ok(Some(raw_bytes)) => {
                            let tx: Transaction =
                                bitcoin::consensus::deserialize(&raw_bytes).map_err(|e| {
                                    AppError::Invalid(format!(
                                        "Esplora returned invalid raw transaction bytes for {txid}: {e}"
                                    ))
                                })?;
                            return Ok(Some(tx));
                        }
                        Ok(None) => {}
                        Err(AppError::Backend { failure, .. })
                            if matches!(failure.upstream_status, Some(404 | 406)) => {}
                        Err(err) => return Err(err),
                    }

                    let hex_path = format!("/tx/{txid}/hex");
                    match c
                        .get_bounded_bytes(&hex_path, MAX_RAW_PREVOUT_TX_BYTES * 2 + 16)
                        .await
                        .map_err(|err| {
                            AppError::from_backend_failure(BackendFailureV1::from_esplora(
                                &err,
                                BackendOperationV1::TransactionLookup,
                            ))
                        }) {
                        Ok(Some(hex_bytes)) => decode_hex_prevout_tx(txid, &hex_bytes).map(Some),
                        Ok(None) => Ok(None),
                        Err(AppError::Backend { failure, .. })
                            if failure.upstream_status == Some(404) =>
                        {
                            Ok(None)
                        }
                        Err(err) => Err(err),
                    }
                })
            },
        )
        .await?;

        match fetched {
            Some(tx) => {
                let actual_txid = tx.compute_txid();
                if actual_txid != txid {
                    return Err(AppError::Invalid(format!(
                        "Esplora returned mismatched prevout transaction: expected {txid}, got {actual_txid}"
                    )));
                }
                fetched_txs.insert(txid, tx);
            }
            None => {
                if strict_txids.contains(&txid) {
                    return Err(AppError::NotFound(format!(
                        "previous transaction {txid} not found on Esplora (required to authenticate PSBT prevouts)"
                    )));
                }
            }
        }
    }

    for (idx, input) in psbt.inputs.iter_mut().enumerate() {
        if input.non_witness_utxo.is_some() {
            continue;
        }
        let outpoint = psbt.unsigned_tx.input[idx].previous_output;
        if let Some(tx) = fetched_txs.get(&outpoint.txid) {
            validate_and_attach_prevout_tx(idx, outpoint, input, tx, "Esplora")?;
            modified = true;
        }
    }

    Ok(if modified {
        B64.encode(psbt.serialize())
    } else {
        psbt_b64.to_string()
    })
}

fn decode_hex_prevout_tx(txid: Txid, hex_bytes: &[u8]) -> Result<Transaction, AppError> {
    let hex_str = std::str::from_utf8(hex_bytes).map_err(|e| {
        AppError::Invalid(format!(
            "Esplora returned non-UTF-8 hex transaction for {txid}: {e}"
        ))
    })?;
    let raw_bytes = hex::decode(hex_str.trim()).map_err(|e| {
        AppError::Invalid(format!(
            "Esplora returned invalid hex transaction for {txid}: {e}"
        ))
    })?;
    if raw_bytes.len() > MAX_RAW_PREVOUT_TX_BYTES {
        return Err(AppError::Invalid(format!(
            "prevout transaction {txid} exceeds maximum size of {MAX_RAW_PREVOUT_TX_BYTES} bytes"
        )));
    }
    bitcoin::consensus::deserialize(&raw_bytes).map_err(|e| {
        AppError::Invalid(format!(
            "Esplora returned invalid hex transaction bytes for {txid}: {e}"
        ))
    })
}

fn validate_and_attach_prevout_tx(
    input_index: usize,
    outpoint: OutPoint,
    input: &mut bitcoin::psbt::Input,
    tx: &Transaction,
    source_label: &str,
) -> Result<(), AppError> {
    let actual_txid = tx.compute_txid();
    if actual_txid != outpoint.txid {
        return Err(AppError::Invalid(format!(
            "PSBT input #{input_index} {source_label} transaction txid mismatch: expected {}, got {actual_txid}",
            outpoint.txid
        )));
    }
    let vout = outpoint.vout as usize;
    let Some(proven_txout) = tx.output.get(vout) else {
        return Err(AppError::Invalid(format!(
            "PSBT input #{input_index} references out-of-bounds vout {vout} on {source_label} transaction {} ({} outputs)",
            outpoint.txid,
            tx.output.len()
        )));
    };
    if let Some(declared_witness_utxo) = input.witness_utxo.as_ref() {
        if declared_witness_utxo != proven_txout {
            return Err(AppError::Invalid(format!(
                "PSBT input #{input_index} witness_utxo does not match {source_label} prevout transaction {}:{}",
                outpoint.txid, outpoint.vout
            )));
        }
    }
    input.non_witness_utxo = Some(tx.clone());
    Ok(())
}

#[must_use]
pub fn map_ord_error(err: OrdError) -> AppError {
    match err {
        OrdError::Backend(failure) => AppError::from_backend_failure(failure),
        OrdError::RareSatProtectionUnverified { reason } => AppError::Policy(format!(
            "ordinals/rare-sat protection unverified ({reason}); safety lock engaged"
        )),
        OrdError::InvalidRequest => {
            AppError::Invalid("invalid ordinals reconciliation request".to_string())
        }
        OrdError::InvalidData(msg) => AppError::Invalid(format!("invalid ordinals data: {msg}")),
    }
}

#[must_use]
pub fn map_zinc_error(err: ZincError) -> AppError {
    match err {
        ZincError::CapabilityMissing => AppError::Capability(err.to_string()),
        ZincError::InvalidWordCount(_)
        | ZincError::MnemonicError(_)
        | ZincError::ConfigError(_) => AppError::Invalid(err.to_string()),
        ZincError::DecryptionError => AppError::Auth(err.to_string()),
        ZincError::WalletError(msg) | ZincError::BdkError(msg) => map_wallet_error(msg),
        other => AppError::Internal(other.to_string()),
    }
}

#[must_use]
pub fn map_wallet_error(message: String) -> AppError {
    if let Ok(failure) = serde_json::from_str::<BackendFailureV1>(message.trim()) {
        return AppError::from_backend_failure(failure);
    }

    if message.starts_with("REVIEW_BLOCKED_V1:") {
        return AppError::Policy(message);
    }

    let lower = message.to_ascii_lowercase();
    if lower == "generic.invalid_request"
        || lower == "generic.missing_prevout"
        || lower == "generic.duplicate_input"
        || lower == "generic.money_overflow"
        || lower == "generic.parent_resource_limit"
        || lower == "generic.invalid_review_accounts"
        || lower == "unconfirmed_change.child_mismatch"
        || lower == "unconfirmed_change.resource_limit"
        || lower.starts_with("parent.")
    {
        return AppError::Invalid(message);
    }
    if lower.starts_with("generic.")
        || lower.starts_with("authorization.")
        || lower.starts_with("purchase.")
        || lower.starts_with("sale.")
        || lower.starts_with("review.")
        || lower.starts_with("signing.")
        || lower.starts_with("unconfirmed_change.")
    {
        return AppError::Policy(message);
    }
    if lower.contains("wrong password") || lower.contains("decryption failed") {
        return AppError::Auth(message);
    }
    if lower.contains("capability missing")
        || lower.contains("read-only")
        || lower.contains("requires a seed-mode profile")
    {
        return AppError::Capability(message);
    }
    if lower.contains("insufficient")
        || lower.contains("not enough")
        || lower.contains("insufficientfunds")
    {
        return AppError::InsufficientFunds(message);
    }
    if lower.contains("security violation")
        || lower.contains("safety lock")
        || lower.contains("ordinal shield")
        || lower.contains("protection unverified")
        || lower.contains("not verified")
        || lower.contains("refused")
    {
        return AppError::Policy(message);
    }
    if lower.contains("invalid address")
        || lower.contains("invalid base64")
        || lower.contains("invalid psbt")
        || lower.contains("network mismatch")
        || lower.contains("below dust")
        || lower.contains("output below dust")
        || lower.contains("dust limit")
        || lower.contains("fee rate")
        || lower.contains("failed to extract tx")
        || lower.contains("page size must be positive")
    {
        return AppError::Invalid(message);
    }
    if lower.contains("http")
        || lower.contains("network")
        || lower.contains("esplora")
        || lower.contains("request")
        || lower.contains("provider unavailable")
        || lower.contains("timed out")
    {
        return AppError::Network(message);
    }
    if lower.contains("not found") {
        return AppError::NotFound(message);
    }
    AppError::Internal(message)
}

#[must_use]
pub fn read_lock_metadata(path: &Path) -> Option<LockMetadata> {
    let data = fs::read_to_string(path).ok()?;
    serde_json::from_str::<LockMetadata>(&data).ok()
}

pub fn wallet_password(config: &ServiceConfig<'_>) -> Result<Zeroizing<String>, AppError> {
    if let Some(pass) = config.password_override {
        return Ok(Zeroizing::new(pass.to_string()));
    }

    if config.password_stdin {
        let mut buffer = String::new();
        io::stdin()
            .read_line(&mut buffer)
            .map_err(|e| AppError::Auth(format!("failed to read password from stdin: {e}")))?;
        let pass = strip_line_endings(buffer);
        if pass.is_empty() {
            return Err(AppError::Auth("password from stdin is empty".to_string()));
        }
        return Ok(Zeroizing::new(pass));
    }

    if let Some(pass) = std::env::var_os(config.password_env) {
        let pass = pass.to_string_lossy().to_string();
        if pass.is_empty() {
            return Err(AppError::Auth(format!(
                "environment variable {} is empty",
                config.password_env
            )));
        }
        return Ok(Zeroizing::new(pass));
    }

    if config.agent {
        return Err(AppError::Auth(format!(
            "wallet password missing (use --password-env or set {}, or --password-stdin)",
            config.password_env
        )));
    }

    if io::stdin().is_terminal() {
        eprint!("Enter wallet password: ");
        io::stderr().flush().ok();
        let pass = match read_password() {
            Ok(pass) => {
                let normalized = strip_line_endings(pass);
                if normalized.is_empty() {
                    eprintln!();
                    eprintln!(
                        "Hidden password input returned empty value; falling back to visible input."
                    );
                    read_visible_password()?
                } else {
                    normalized
                }
            }
            Err(hidden_err) => {
                eprintln!();
                eprintln!("Hidden password input unavailable; falling back to visible input.");
                let mut buffer = String::new();
                io::stdin().read_line(&mut buffer).map_err(|e| {
                    AppError::Auth(format!(
                        "failed to read password: {e} (hidden-input error: {hidden_err})"
                    ))
                })?;
                strip_line_endings(buffer)
            }
        };
        if pass.is_empty() {
            return Err(AppError::Auth("password cannot be empty".to_string()));
        }

        return Ok(Zeroizing::new(pass));
    }

    Err(AppError::Auth(format!(
        "wallet password missing (use --password-env, set {}, or run in interactive terminal)",
        config.password_env
    )))
}

fn strip_line_endings(value: String) -> String {
    value.trim_end_matches(['\n', '\r']).to_string()
}

fn read_visible_password() -> Result<String, AppError> {
    let mut buffer = String::new();
    io::stdin()
        .read_line(&mut buffer)
        .map_err(|e| AppError::Auth(format!("failed to read password: {e}")))?;
    Ok(strip_line_endings(buffer))
}

/// Resolve runtime `(esplora_url, ord_url)` for an existing profile without mutating it.
pub fn resolve_runtime_endpoints(
    profile: &Profile,
    config: &ServiceConfig<'_>,
) -> (String, String) {
    let persisted = load_persisted_config().unwrap_or_default();
    let resolver = crate::config_resolver::ConfigResolver::new(&persisted, config);
    let esplora = resolver
        .resolve_esplora_url(Some(profile), profile.network)
        .value;
    let ord = resolver
        .resolve_ord_url(Some(profile), profile.network)
        .value;
    (esplora, ord)
}

pub fn load_wallet_session(config: &ServiceConfig<'_>) -> Result<WalletSession, AppError> {
    let path = profile_path(config)?;
    let mut profile = read_profile(&path)?;
    if apply_scan_policy_migration(&mut profile) {
        write_profile(&path, &profile)?;
    }

    // Reject conflicting --network override on an existing profile rather than
    // silently mutating or wiping persisted account state.
    if config.explicit_network {
        if let Some(net_str) = config.network_override {
            let requested = crate::utils::parse_network(net_str)?;
            if requested != profile.network {
                return Err(AppError::Config(format!(
                    "network override '{}' conflicts with existing profile '{}' network '{}' (use a separate --profile or re-initialize with --overwrite)",
                    requested, config.profile, profile.network
                )));
            }
        }
    }

    // Compute runtime scheme/payment-address-type without mutating persisted `profile`.
    let runtime_scheme = match config.scheme_override {
        Some(s) => crate::utils::parse_scheme(s)?,
        None => profile.scheme,
    };
    let runtime_payment_address_type = match config.payment_address_type_override {
        Some(s) => crate::utils::parse_payment_address_type(s)?,
        None => profile.payment_address_type,
    };
    let descriptors_match_profile = runtime_scheme == profile.scheme
        && runtime_payment_address_type == profile.payment_address_type;

    let (runtime_esplora_url, runtime_ord_url) = resolve_runtime_endpoints(&profile, config);
    let ord_cache_key = load_or_create_ord_cache_key(&path)?;

    let state = profile.account_state();
    let persistence_for_load = descriptors_match_profile
        .then_some(state.persistence_json.as_deref())
        .flatten();

    let mut wallet = match profile.mode {
        ProfileModeArg::Seed => {
            let encrypted = profile.encrypted_mnemonic.as_ref().ok_or_else(|| {
                AppError::Config("Seed profile missing encrypted mnemonic".to_string())
            })?;
            let secret = unseal_wallet_v3(encrypted, profile.vault_key.as_ref(), config)?;

            let mnemonic = ZincMnemonic::parse(&secret.phrase)
                .map_err(|e| AppError::Internal(format!("invalid mnemonic in vault: {e}")))?;

            let mut builder = WalletBuilder::from_mnemonic_with_passphrase(
                profile.network.into(),
                &mnemonic,
                &secret.passphrase,
            )
            .map_err(|e| AppError::Internal(format!("wallet seed init failed: {e}")))?
            .with_scheme(runtime_scheme.into())
            .with_payment_address_type(runtime_payment_address_type.into())
            .with_account_index(profile.account_index)
            .scan_policy(zinc_core::ScanPolicy {
                account_gap_limit: profile.account_gap_limit,
                address_scan_depth: profile.address_scan_depth,
            });

            if let Some(persistence_json) = persistence_for_load {
                builder = builder
                    .with_persistence(persistence_json)
                    .map_err(|e| AppError::Config(format!("failed to load persistence: {e}")))?;
            }

            builder
                .build()
                .map_err(|e| AppError::Internal(format!("wallet build failed: {e}")))?
        }
        ProfileModeArg::Watch => {
            let taproot_xpub = profile.taproot_xpub.as_ref().ok_or_else(|| {
                AppError::Config("Watch profile requires a taproot xpub".to_string())
            })?;

            let mut builder = WalletBuilder::from_watch_only(profile.network.into())
                .with_scheme(runtime_scheme.into())
                .with_payment_address_type(runtime_payment_address_type.into())
                .with_account_index(profile.account_index)
                .scan_policy(zinc_core::ScanPolicy {
                    account_gap_limit: profile.account_gap_limit,
                    address_scan_depth: profile.address_scan_depth,
                });

            builder = builder
                .with_taproot_xpub(taproot_xpub)
                .map_err(|e| AppError::Config(format!("invalid taproot xpub: {e}")))?;
            if let Some(payment_xpub) = &profile.payment_xpub {
                builder = builder
                    .with_payment_xpub(payment_xpub)
                    .map_err(|e| AppError::Config(format!("invalid payment xpub: {e}")))?;
            }

            if let Some(persistence_json) = persistence_for_load {
                builder = builder
                    .with_persistence(persistence_json)
                    .map_err(|e| AppError::Config(format!("failed to load persistence: {e}")))?;
            }

            builder
                .build()
                .map_err(|e| AppError::Internal(format!("wallet build failed: {e}")))?
        }
        ProfileModeArg::WatchAddress => {
            let watch_address = profile.watch_address.as_ref().ok_or_else(|| {
                AppError::Config("Watch-address profile requires an address".to_string())
            })?;

            let mut builder = WalletBuilder::from_watch_only(profile.network.into())
                .with_scheme(runtime_scheme.into())
                .with_payment_address_type(runtime_payment_address_type.into())
                .with_account_index(profile.account_index)
                .scan_policy(zinc_core::ScanPolicy {
                    account_gap_limit: profile.account_gap_limit,
                    address_scan_depth: profile.address_scan_depth,
                })
                .with_watch_address(watch_address)
                .map_err(|e| AppError::Config(format!("invalid watch address: {e}")))?;

            if let Some(persistence_json) = persistence_for_load {
                builder = builder
                    .with_persistence(persistence_json)
                    .map_err(|e| AppError::Config(format!("failed to load persistence: {e}")))?;
            }

            builder
                .build()
                .map_err(|e| AppError::Internal(format!("wallet build failed: {e}")))?
        }
    };

    // Display-only inscription cache: NEVER calls apply_verified_ordinals_update.
    // Protection state remains unverified until live sync + Ord reconciliation runs.
    if descriptors_match_profile {
        if let Some(inscriptions_json) = &state.inscriptions_json {
            if let Ok(inscriptions) = serde_json::from_str::<Vec<Inscription>>(inscriptions_json) {
                wallet.apply_unverified_inscriptions_cache(inscriptions);
            }
        }
    }

    Ok(WalletSession {
        wallet,
        profile,
        profile_name: config.profile.to_string(),
        profile_path: path,
        runtime_esplora_url,
        runtime_ord_url,
        ord_cache_key,
    })
}

fn apply_scan_policy_migration(profile: &mut Profile) -> bool {
    if profile.scan_policy_version >= SCAN_POLICY_VERSION_MAIN_ONLY {
        return false;
    }

    for state in profile.accounts.values_mut() {
        state.persistence_json = None;
        state.inscriptions_json = None;
        state.runes_json = None;
        state.sealed_ord_details_b64 = None;
    }

    profile.scan_policy_version = SCAN_POLICY_VERSION_MAIN_ONLY;
    profile.updated_at_unix = now_unix();
    true
}

pub fn persist_wallet_session(session: &mut WalletSession) -> Result<(), AppError> {
    let persistence = session
        .wallet
        .export_changeset()
        .map_err(map_wallet_error)
        .and_then(|persist| {
            serde_json::to_string(&persist)
                .map_err(|e| AppError::Internal(format!("persistence serialize failed: {e}")))
        })?;

    let prev = session.profile.account_state();

    let (inscriptions_json, runes_json, sealed_ord_details_b64) =
        if session.wallet.ordinals_verified() {
            let ins_json = serde_json::to_string(session.wallet.inscriptions()).map_err(|e| {
                AppError::Internal(format!("inscription cache serialize failed: {e}"))
            })?;
            let runes_json = serde_json::to_string(&session.wallet.rune_balances_for_display())
                .map_err(|e| AppError::Internal(format!("rune cache serialize failed: {e}")))?;
            let scope = session.ord_details_scope();
            let sealed = session
                .wallet
                .seal_ord_details(&session.runtime_ord_url, &scope, &session.ord_cache_key)
                .map(|bytes| B64.encode(bytes));
            (Some(ins_json), Some(runes_json), sealed)
        } else {
            (
                prev.inscriptions_json,
                prev.runes_json,
                prev.sealed_ord_details_b64,
            )
        };

    session.profile.set_account_state(AccountState {
        persistence_json: Some(persistence),
        inscriptions_json,
        runes_json,
        sealed_ord_details_b64,
    });

    write_profile(&session.profile_path, &session.profile)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{AccountState, NetworkArg, Profile, SchemeArg};
    use std::collections::BTreeMap;
    use zinc_core::{BackendDependencyV1, BackendFailureCategoryV1, BackendOperationV1};

    #[test]
    fn scan_policy_migration_clears_cached_account_state_once() {
        let mut accounts = BTreeMap::new();
        accounts.insert(
            0,
            AccountState {
                persistence_json: Some("{\"mock\":true}".to_string()),
                inscriptions_json: Some("[{\"id\":\"i0\"}]".to_string()),
                runes_json: Some("[]".to_string()),
                sealed_ord_details_b64: Some("YWJj".to_string()),
            },
        );
        accounts.insert(
            1,
            AccountState {
                persistence_json: Some("{\"mock\":true}".to_string()),
                inscriptions_json: None,
                runes_json: None,
                sealed_ord_details_b64: None,
            },
        );

        let mut profile = Profile {
            version: PROFILE_VERSION,
            scan_policy_version: 0,
            network: NetworkArg::Regtest,
            scheme: SchemeArg::Dual,
            payment_address_type: crate::config::PaymentAddressTypeArg::Native,
            account_index: 0,
            esplora_url: "https://esplora-regtest.zincwallet.app".to_string(),
            ord_url: "https://ord-regtest.zincwallet.app".to_string(),
            bitcoin_cli: "bitcoin-cli".to_string(),
            bitcoin_cli_args: vec!["-regtest".to_string()],
            encrypted_mnemonic: Some("encrypted".to_string()),
            vault_key: None,
            has_passphrase: false,
            mode: crate::config::ProfileModeArg::Seed,
            taproot_xpub: None,
            payment_xpub: None,
            watch_address: None,
            account_gap_limit: crate::config::default_gap_limit(),
            address_scan_depth: crate::config::default_scan_depth(),
            accounts,
            updated_at_unix: 123,
        };

        assert!(apply_scan_policy_migration(&mut profile));
        assert_eq!(profile.scan_policy_version, SCAN_POLICY_VERSION_MAIN_ONLY);
        assert!(profile.accounts.values().all(|state| {
            state.persistence_json.is_none()
                && state.inscriptions_json.is_none()
                && state.sealed_ord_details_b64.is_none()
        }));

        let migrated_updated_at = profile.updated_at_unix;
        assert!(!apply_scan_policy_migration(&mut profile));
        assert_eq!(profile.scan_policy_version, SCAN_POLICY_VERSION_MAIN_ONLY);
        assert_eq!(profile.updated_at_unix, migrated_updated_at);
    }

    #[test]
    fn strip_line_endings_only_removes_trailing_newlines() {
        assert_eq!(strip_line_endings("abc\n".to_string()), "abc");
        assert_eq!(strip_line_endings("abc\r\n".to_string()), "abc");
        assert_eq!(strip_line_endings("  abc  \n".to_string()), "  abc  ");
        assert_eq!(strip_line_endings("abc".to_string()), "abc");
    }

    fn service<'a>(
        password_env: &'a str,
        password_override: Option<&'a str>,
        agent: bool,
    ) -> crate::config::ServiceConfig<'a> {
        crate::config::ServiceConfig {
            data_dir: Some(std::path::Path::new("/tmp")),
            profile: "default",
            password_env,
            password_stdin: false,
            password_override,
            vault_key_env: None,
            vault_key_file: None,
            agent,
            network_override: None,
            explicit_network: false,
            scheme_override: None,
            payment_address_type_override: None,
            esplora_url_override: None,
            ord_url_override: None,
            ascii_mode: false,
        }
    }

    #[test]
    fn map_wallet_error_parses_backend_failure_v1_json() {
        let failure = BackendFailureV1::new(
            BackendDependencyV1::Esplora,
            BackendOperationV1::Sync,
            BackendFailureCategoryV1::RateLimited,
        )
        .with_status(429)
        .with_retry_after_ms(Some(5_000));
        let json = serde_json::to_string(&failure).unwrap();
        let err = map_wallet_error(json);
        assert!(matches!(err, AppError::Backend { .. }));
        assert_eq!(err.tag(), "network");
        assert_eq!(err.exit_code(), 12);
        assert_eq!(err.code(), "esplora_rate_limited");
        assert!(err.retryable());
        assert_eq!(err.retry_after_secs(), Some(5));
    }

    #[test]
    fn map_wallet_error_classifies_messages() {
        assert!(matches!(
            map_wallet_error("Wrong password provided".to_string()),
            AppError::Auth(_)
        ));
        assert!(matches!(
            map_wallet_error("decryption failed".to_string()),
            AppError::Auth(_)
        ));
        assert!(matches!(
            map_wallet_error("capability missing for action".to_string()),
            AppError::Capability(_)
        ));
        assert!(matches!(
            map_wallet_error("profile is read-only".to_string()),
            AppError::Capability(_)
        ));
        assert!(matches!(
            map_wallet_error("this requires a seed-mode profile".to_string()),
            AppError::Capability(_)
        ));
        assert!(matches!(
            map_wallet_error("insufficient funds".to_string()),
            AppError::InsufficientFunds(_)
        ));
        assert!(matches!(
            map_wallet_error("not enough sats".to_string()),
            AppError::InsufficientFunds(_)
        ));
        assert!(matches!(
            map_wallet_error("Ordinal Shield blocked this".to_string()),
            AppError::Policy(_)
        ));
        assert!(matches!(
            map_wallet_error("safety lock engaged".to_string()),
            AppError::Policy(_)
        ));
        assert!(matches!(
            map_wallet_error("esplora request failed".to_string()),
            AppError::Network(_)
        ));
        assert!(matches!(
            map_wallet_error("HTTP 500".to_string()),
            AppError::Network(_)
        ));
        assert!(matches!(
            map_wallet_error("inscription not found".to_string()),
            AppError::NotFound(_)
        ));
        assert!(matches!(
            map_wallet_error("Invalid address: bad bech32".to_string()),
            AppError::Invalid(_)
        ));
        assert!(matches!(
            map_wallet_error("something unexpected".to_string()),
            AppError::Internal(_)
        ));
    }

    #[test]
    fn read_lock_metadata_parses_valid_and_handles_invalid() {
        let dir = std::env::temp_dir().join(format!("zinc-cli-ws-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();

        let valid = dir.join("valid.lock");
        std::fs::write(&valid, b"{\"pid\":99,\"created_at_unix\":1700000000}").unwrap();
        let meta = read_lock_metadata(&valid).expect("valid metadata parses");
        assert_eq!(meta.pid, 99);
        assert_eq!(meta.created_at_unix, 1_700_000_000);

        let invalid = dir.join("invalid.lock");
        std::fs::write(&invalid, b"not json").unwrap();
        assert!(read_lock_metadata(&invalid).is_none());

        let missing = dir.join("missing.lock");
        assert!(read_lock_metadata(&missing).is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wallet_password_prefers_override() {
        let cfg = service("ZINC_WALLET_PASSWORD", Some("hunter2"), false);
        let pass = wallet_password(&cfg).expect("override password");
        assert_eq!(pass.as_str(), "hunter2");
    }

    #[test]
    fn wallet_password_agent_mode_missing_is_auth_error() {
        let env_name = format!("ZINC_CLI_TEST_PW_{}", std::process::id());
        std::env::remove_var(&env_name);
        let cfg = service(&env_name, None, true);
        let err = wallet_password(&cfg).expect_err("missing password in agent mode");
        assert!(matches!(err, AppError::Auth(_)));
    }

    #[test]
    fn map_wallet_error_classifies_review_blocked_and_generic_codes() {
        let blocked = map_wallet_error(
            r#"REVIEW_BLOCKED_V1:{"version":1,"code":"inscription_burn"}"#.to_string(),
        );
        assert!(matches!(blocked, AppError::Policy(_)));
        assert_eq!(blocked.exit_code(), 14);

        let req = map_wallet_error("generic.review_required".to_string());
        assert!(matches!(req, AppError::Policy(_)));
        assert_eq!(req.exit_code(), 14);

        let postage = map_wallet_error("generic.postage_not_preserved".to_string());
        assert!(matches!(postage, AppError::Policy(_)));
        assert_eq!(postage.exit_code(), 14);

        let invalid_req = map_wallet_error("generic.invalid_request".to_string());
        assert!(matches!(invalid_req, AppError::Invalid(_)));
        assert_eq!(invalid_req.exit_code(), 2);

        let missing_prev = map_wallet_error("generic.missing_prevout".to_string());
        assert!(matches!(missing_prev, AppError::Invalid(_)));
        assert_eq!(missing_prev.exit_code(), 2);

        let parent_err = map_wallet_error("parent.unused_evidence".to_string());
        assert!(matches!(parent_err, AppError::Invalid(_)));
        assert_eq!(parent_err.exit_code(), 2);
    }

    #[tokio::test]
    async fn enrich_psbt_missing_prevouts_fetches_raw_hex_verifies_and_fails_closed() {
        use bitcoin::hashes::Hash;
        use bitcoin::{Amount, ScriptBuf, TxIn, TxOut};
        use httpmock::prelude::*;
        use zinc_core::AddressScheme;

        let mnemonic = ZincMnemonic::parse(
            "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about",
        )
        .expect("mnemonic");
        let wallet = WalletBuilder::from_mnemonic(bitcoin::Network::Regtest, &mnemonic)
            .with_scheme(AddressScheme::Dual)
            .build()
            .expect("wallet");

        let buyer_pay_spk = wallet
            .peek_payment_address(0)
            .expect("pay0")
            .script_pubkey();
        let seller_spk =
            ScriptBuf::new_p2tr_tweaked(bitcoin::key::TweakedPublicKey::dangerous_assume_tweaked(
                bitcoin::XOnlyPublicKey::from_slice(&[0x02; 32]).unwrap(),
            ));

        let seller_parent = Transaction {
            version: bitcoin::transaction::Version::TWO,
            lock_time: bitcoin::absolute::LockTime::ZERO,
            input: vec![TxIn {
                previous_output: OutPoint::new(Txid::from_byte_array([0x33; 32]), 0),
                ..Default::default()
            }],
            output: vec![TxOut {
                value: Amount::from_sat(546),
                script_pubkey: seller_spk.clone(),
            }],
        };
        let seller_txid = seller_parent.compute_txid();

        let buyer_parent = Transaction {
            version: bitcoin::transaction::Version::TWO,
            lock_time: bitcoin::absolute::LockTime::ZERO,
            input: vec![TxIn {
                previous_output: OutPoint::new(Txid::from_byte_array([0x44; 32]), 0),
                ..Default::default()
            }],
            output: vec![TxOut {
                value: Amount::from_sat(100_000),
                script_pubkey: buyer_pay_spk.clone(),
            }],
        };
        let buyer_txid = buyer_parent.compute_txid();

        let build_psbt_b64 = |seller_witness_val: u64| {
            let tx = Transaction {
                version: bitcoin::transaction::Version::TWO,
                lock_time: bitcoin::absolute::LockTime::ZERO,
                input: vec![
                    TxIn {
                        previous_output: OutPoint::new(seller_txid, 0),
                        ..Default::default()
                    },
                    TxIn {
                        previous_output: OutPoint::new(buyer_txid, 0),
                        ..Default::default()
                    },
                ],
                output: vec![TxOut {
                    value: Amount::from_sat(99_000),
                    script_pubkey: buyer_pay_spk.clone(),
                }],
            };
            let mut psbt = Psbt::from_unsigned_tx(tx).unwrap();
            psbt.inputs[0].witness_utxo = Some(TxOut {
                value: Amount::from_sat(seller_witness_val),
                script_pubkey: seller_spk.clone(),
            });
            psbt.inputs[1].witness_utxo = Some(buyer_parent.output[0].clone());
            B64.encode(psbt.serialize())
        };

        // Case 1: seller served via /raw, buyer served via /hex fallback (404 on /raw).
        let server = MockServer::start();
        let seller_raw = bitcoin::consensus::serialize(&seller_parent);
        let buyer_hex = hex::encode(bitcoin::consensus::serialize(&buyer_parent));
        server.mock(|when, then| {
            when.method(GET).path(format!("/tx/{seller_txid}/raw"));
            then.status(200).body(seller_raw.clone());
        });
        server.mock(|when, then| {
            when.method(GET).path(format!("/tx/{buyer_txid}/raw"));
            then.status(404);
        });
        server.mock(|when, then| {
            when.method(GET).path(format!("/tx/{buyer_txid}/hex"));
            then.status(200).body(buyer_hex.clone());
        });

        let psbt_b64 = build_psbt_b64(546);
        let enriched_b64 =
            enrich_psbt_missing_prevouts(&psbt_b64, &wallet, &server.base_url(), 5, 0)
                .await
                .expect("enrichment succeeds");
        let enriched = Psbt::deserialize(&B64.decode(enriched_b64).unwrap()).unwrap();
        assert_eq!(
            enriched.inputs[0].non_witness_utxo,
            Some(seller_parent.clone())
        );
        assert_eq!(
            enriched.inputs[1].non_witness_utxo,
            Some(buyer_parent.clone())
        );

        // Case 2: witness_utxo value mismatch fails closed with AppError::Invalid!
        let bad_witness_b64 = build_psbt_b64(999);
        let err = enrich_psbt_missing_prevouts(&bad_witness_b64, &wallet, &server.base_url(), 5, 0)
            .await
            .expect_err("mismatched witness_utxo must fail closed");
        assert!(matches!(err, AppError::Invalid(_)));

        // Case 3: Esplora returns wrong transaction (txid mismatch) -> fails closed!
        let bad_server = MockServer::start();
        bad_server.mock(|when, then| {
            when.method(GET).path(format!("/tx/{seller_txid}/raw"));
            then.status(200)
                .body(bitcoin::consensus::serialize(&buyer_parent));
        });
        let err = enrich_psbt_missing_prevouts(&psbt_b64, &wallet, &bad_server.base_url(), 5, 0)
            .await
            .expect_err("mismatched txid from Esplora must fail closed");
        assert!(matches!(err, AppError::Invalid(_)));

        // Case 4: Batch parent resolves buyer input locally without hitting Esplora for buyer_txid.
        let batch_server = MockServer::start();
        batch_server.mock(|when, then| {
            when.method(GET).path(format!("/tx/{seller_txid}/raw"));
            then.status(200).body(seller_raw);
        });
        let mut batch_parents = HashMap::new();
        batch_parents.insert(buyer_txid, buyer_parent.clone());
        let batch_enriched_b64 = enrich_psbt_missing_prevouts_with_batch_parents(
            &psbt_b64,
            &wallet,
            &batch_server.base_url(),
            5,
            0,
            &batch_parents,
        )
        .await
        .expect("batch parent resolution succeeds without Esplora buyer tx");
        let batch_enriched = Psbt::deserialize(&B64.decode(batch_enriched_b64).unwrap()).unwrap();
        assert_eq!(
            batch_enriched.inputs[1].non_witness_utxo,
            Some(buyer_parent)
        );
    }
}
