pub use crate::config::*;
use crate::error::AppError;
pub use crate::lock::*;
use crate::network_retry::with_network_retry_params;
pub use crate::paths::*;
use crate::vault_v3::{load_or_create_ord_cache_key, unseal_wallet_v3};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use is_terminal::IsTerminal;
use rpassword::read_password;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

pub use zinc_core::{
    generate_wallet, validate_mnemonic, BackendFailureV1, Inscription, OrdClient, OrdError,
    WalletBuilder, ZincError, ZincMnemonic, ZincWallet,
};

pub const HOSTED_MAINNET_ORD_URL: &str = "https://ord.zincwallet.app";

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

    let lower = message.to_ascii_lowercase();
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
}
