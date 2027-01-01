use miette::Diagnostic;
use serde::Serialize;
use thiserror::Error;
use zinc_core::{
    BackendDependencyV1, BackendFailureCategoryV1, BackendFailureV1, BackendOperationV1,
};

#[derive(Debug, Error, Diagnostic)]
pub enum AppError {
    #[error("Invalid input: {0}")]
    #[diagnostic(
        code(zinc::invalid_input),
        help("Check your command arguments and try again.")
    )]
    Invalid(String),

    #[error("Configuration error: {0}")]
    #[diagnostic(
        code(zinc::config_error),
        help("Ensure your config file exists and is valid. Run 'zinc-cli setup' to reconfigure.")
    )]
    Config(String),

    #[error("Internal error: {0}")]
    #[diagnostic(code(zinc::internal_error))]
    Internal(String),

    #[error("IO error: {0}")]
    #[diagnostic(code(zinc::io_error))]
    Io(String),

    #[error("Not found: {0}")]
    #[diagnostic(code(zinc::not_found))]
    NotFound(String),

    #[error("Auth error: {0}")]
    #[diagnostic(code(zinc::auth_error))]
    Auth(String),

    #[error("Network error: {0}")]
    #[diagnostic(code(zinc::network_error))]
    Network(String),

    #[error("{message}")]
    #[diagnostic(code(zinc::backend_error))]
    Backend {
        message: String,
        failure: BackendFailureV1,
    },

    #[error("Insufficient funds: {0}")]
    #[diagnostic(code(zinc::insufficient_funds))]
    InsufficientFunds(String),

    #[error("Policy error: {0}")]
    #[diagnostic(code(zinc::policy_error))]
    Policy(String),

    #[error("Transfer refused: {message}")]
    #[diagnostic(code(zinc::transfer_refused))]
    Transfer {
        code: &'static str,
        message: &'static str,
        hint: &'static str,
    },

    #[error("Capability error: {0}")]
    #[diagnostic(
        code(zinc::capability_error),
        help("This command requires a 'Seed' profile. Your current profile is 'Watch' only.")
    )]
    Capability(String),
}

#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct ErrorEnvelope {
    pub exit_code: i32,
    #[serde(rename = "type")]
    pub error_type: String,
    pub code: String,
    pub retryable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after_secs: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    pub message: String,
}

impl AppError {
    pub fn from_backend_failure(failure: BackendFailureV1) -> Self {
        let message = format_backend_failure(&failure);
        Self::Backend { message, failure }
    }

    pub fn spending_policy(reason: impl Into<String>) -> Self {
        Self::Policy(format!("spending policy blocked: {}", reason.into()))
    }

    pub fn tag(&self) -> &str {
        match self {
            Self::Invalid(_) => "invalid",
            Self::Config(_) | Self::Io(_) => "config",
            Self::NotFound(_) => "not_found",
            Self::Auth(_) => "auth",
            Self::Network(_) => "network",
            Self::Backend { failure, .. } => match failure.category {
                BackendFailureCategoryV1::WrongNetwork => "config",
                BackendFailureCategoryV1::ProtocolRejected | BackendFailureCategoryV1::Conflict => {
                    "invalid"
                }
                BackendFailureCategoryV1::Offline
                | BackendFailureCategoryV1::Timeout
                | BackendFailureCategoryV1::RateLimited
                | BackendFailureCategoryV1::Unavailable
                | BackendFailureCategoryV1::InvalidResponse
                | BackendFailureCategoryV1::Unknown => "network",
            },
            Self::InsufficientFunds(_) => "insufficient_funds",
            Self::Policy(_) | Self::Transfer { .. } => "policy",
            Self::Capability(_) => "capability",
            Self::Internal(_) => "internal",
        }
    }

    pub fn exit_code(&self) -> i32 {
        match self {
            Self::Invalid(_) => 2,
            Self::Config(_) | Self::Io(_) => 10,
            Self::NotFound(_) => 15,
            Self::Auth(_) => 11,
            Self::Network(_) => 12,
            Self::Backend { failure, .. } => match failure.category {
                BackendFailureCategoryV1::WrongNetwork => 10,
                BackendFailureCategoryV1::ProtocolRejected | BackendFailureCategoryV1::Conflict => {
                    2
                }
                BackendFailureCategoryV1::Offline
                | BackendFailureCategoryV1::Timeout
                | BackendFailureCategoryV1::RateLimited
                | BackendFailureCategoryV1::Unavailable
                | BackendFailureCategoryV1::InvalidResponse
                | BackendFailureCategoryV1::Unknown => 12,
            },
            Self::InsufficientFunds(_) => 13,
            Self::Policy(_) | Self::Transfer { .. } => 14,
            Self::Capability(_) => 16,
            Self::Internal(_) => 1,
        }
    }

    pub fn code(&self) -> String {
        match self {
            Self::Invalid(_) => "invalid_input".to_string(),
            Self::Config(msg) => {
                let lower = msg.to_ascii_lowercase();
                if lower.contains("legacy vault") || lower.contains("wallet migrate") {
                    "vault_migration_required".to_string()
                } else if lower.contains("locked by another instance") {
                    "profile_locked".to_string()
                } else if lower.contains("conflicts with existing profile") {
                    "profile_network_mismatch".to_string()
                } else {
                    "config_error".to_string()
                }
            }
            Self::Io(_) => "io_error".to_string(),
            Self::NotFound(_) => "not_found".to_string(),
            Self::Auth(_) => "auth_failed".to_string(),
            Self::Network(msg) => {
                if msg.to_ascii_lowercase().contains("timed out") {
                    "network_timeout".to_string()
                } else {
                    "network_error".to_string()
                }
            }
            Self::Backend { failure, .. } => {
                let dep = match failure.dependency {
                    BackendDependencyV1::Esplora => "esplora",
                    BackendDependencyV1::Electrum => "electrum",
                    BackendDependencyV1::Ord => "ord",
                };
                if let Some(upstream) = failure.upstream_code.as_deref() {
                    let sanitized: String = upstream
                        .chars()
                        .map(|c| {
                            if c.is_ascii_alphanumeric() {
                                c.to_ascii_lowercase()
                            } else {
                                '_'
                            }
                        })
                        .collect();
                    if !sanitized.is_empty() {
                        return format!("{dep}_{sanitized}");
                    }
                }
                let cat = match failure.category {
                    BackendFailureCategoryV1::Offline => "offline",
                    BackendFailureCategoryV1::Timeout => "timeout",
                    BackendFailureCategoryV1::RateLimited => "rate_limited",
                    BackendFailureCategoryV1::Unavailable => "unavailable",
                    BackendFailureCategoryV1::InvalidResponse => "invalid_response",
                    BackendFailureCategoryV1::WrongNetwork => "wrong_network",
                    BackendFailureCategoryV1::ProtocolRejected => "protocol_rejected",
                    BackendFailureCategoryV1::Conflict => "conflict",
                    BackendFailureCategoryV1::Unknown => "unknown",
                };
                format!("{dep}_{cat}")
            }
            Self::InsufficientFunds(_) => "insufficient_funds".to_string(),
            Self::Transfer { code, .. } => (*code).to_owned(),
            Self::Policy(msg) => {
                let lower = msg.to_ascii_lowercase();
                if lower.contains("spending policy") {
                    "spending_policy_blocked".to_string()
                } else if lower.contains("sale asset mismatch") {
                    "sale_asset_mismatch".to_string()
                } else if lower.contains("sale proceeds below minimum") {
                    "sale_proceeds_below_minimum".to_string()
                } else if lower.contains("sale lockbox unsafe") {
                    "sale_lockbox_unsafe".to_string()
                } else if lower.contains("sale disposal acknowledgment") {
                    "sale_ack_required".to_string()
                } else if lower == "unconfirmed_change.witness_changed" {
                    "unconfirmed_change_witness_changed".to_string()
                } else if lower == "unconfirmed_change.envelope_capable_input" {
                    "unconfirmed_change_envelope_capable".to_string()
                } else if lower == "unconfirmed_change.protected" {
                    "unconfirmed_change_protected".to_string()
                } else if lower == "unconfirmed_change.foreign_sats" {
                    "unconfirmed_change_foreign_sats".to_string()
                } else if lower == "unconfirmed_change.rune_route" {
                    "unconfirmed_change_rune_route".to_string()
                } else if lower == "unconfirmed_change.stale" {
                    "unconfirmed_change_stale".to_string()
                } else if lower == "unconfirmed_change.no_longer_pending" {
                    "unconfirmed_change_no_longer_pending".to_string()
                } else if lower == "unconfirmed_change.provenance_unavailable" {
                    "unconfirmed_change_unavailable".to_string()
                } else {
                    "policy_blocked".to_string()
                }
            }
            Self::Capability(_) => "capability_missing".to_string(),
            Self::Internal(_) => "internal_error".to_string(),
        }
    }

    pub fn retryable(&self) -> bool {
        match self {
            Self::Network(_) => true,
            Self::Config(msg) => msg
                .to_ascii_lowercase()
                .contains("locked by another instance"),
            Self::Backend { failure, .. } => {
                if failure.operation == BackendOperationV1::Broadcast {
                    // Broadcast has already been reconciled in zinc-core; only rate-limit or
                    // pre-submit offline/unavailable conditions are safe to retry by caller.
                    matches!(
                        failure.category,
                        BackendFailureCategoryV1::RateLimited
                            | BackendFailureCategoryV1::Offline
                            | BackendFailureCategoryV1::Unavailable
                    )
                } else {
                    failure.is_scan_retryable()
                }
            }
            Self::Invalid(_)
            | Self::Io(_)
            | Self::NotFound(_)
            | Self::Auth(_)
            | Self::InsufficientFunds(_)
            | Self::Policy(_)
            | Self::Transfer { .. }
            | Self::Capability(_)
            | Self::Internal(_) => false,
        }
    }

    pub fn retry_after_secs(&self) -> Option<u64> {
        match self {
            Self::Backend { failure, .. } => failure.retry_after_ms.map(|ms| ms.div_ceil(1_000)),
            _ => None,
        }
    }

    pub fn hint(&self) -> Option<String> {
        match self {
            Self::Transfer { hint, .. } => Some((*hint).to_owned()),
            Self::Config(msg) => {
                let lower = msg.to_ascii_lowercase();
                if lower.contains("legacy vault") || lower.contains("wallet migrate") {
                    Some(
                        "Run 'zinc-cli wallet migrate' to upgrade this legacy v1/v2 profile to vault v3."
                            .to_string(),
                    )
                } else if lower.contains("locked by another instance") {
                    Some(
                        "Another zinc-cli process holds the profile lock. Wait for it to finish and retry."
                            .to_string(),
                    )
                } else {
                    None
                }
            }
            Self::Auth(_) => Some(
                "Check your wallet password (ZINC_WALLET_PASSWORD / --password-env / --password-stdin) or vault key (--vault-key-env / --vault-key-file)."
                    .to_string(),
            ),
            Self::Capability(_) => Some(
                "This command requires a Seed profile; the active profile is Watch-only."
                    .to_string(),
            ),
            Self::InsufficientFunds(_) => Some(
                "Check 'zinc-cli balance --sync' (spendable excludes inscribed/protected UTXOs) and ensure confirmed funds cover amount plus fee."
                    .to_string(),
            ),
            Self::Policy(msg) => {
                let lower = msg.to_ascii_lowercase();
                if lower.contains("spending policy") {
                    Some(
                        "Review active spending guardrails with 'zinc-cli policy show'. Spending policy limits cannot be bypassed with '--policy-mode warn'."
                            .to_string(),
                    )
                } else if lower == "unconfirmed_change.envelope_capable_input" {
                    Some(
                        "An unconfirmed ancestor spends a foreign SegWit/Taproot input that strict proofs cannot unconditionally exclude from carrying an inscription envelope. Wait for 1 confirmation, or pass '--allow-unconfirmed-change --allow-observed-foreign-witness' if you accept the conditional observed-witness risk."
                            .to_string(),
                    )
                } else if lower == "unconfirmed_change.witness_changed" {
                    Some(
                        "An unconfirmed ancestor changed its witness (WTXID) under the same TXID before signing. Do not blindly retry; inspect the mempool transaction or wait for confirmation."
                            .to_string(),
                    )
                } else if lower == "unconfirmed_change.protected"
                    || lower == "unconfirmed_change.foreign_sats"
                    || lower == "unconfirmed_change.rune_route"
                {
                    Some(
                        "The unconfirmed change output cannot be proven free of inscriptions, rare sats, or runes. Wait for 1 confirmation and run 'sync ordinals'."
                            .to_string(),
                    )
                } else if lower == "unconfirmed_change.no_longer_pending"
                    || lower == "unconfirmed_change.stale"
                {
                    Some(
                        "The unconfirmed change output confirmed, was spent, or the chain tip changed before signing. Resync and retry."
                            .to_string(),
                    )
                } else if lower == "unconfirmed_change.provenance_unavailable" {
                    Some(
                        "Esplora or Ord provenance for the unconfirmed ancestor could not be verified. Check 'zinc-cli doctor' or wait for 1 confirmation."
                            .to_string(),
                    )
                } else {
                    Some(
                        "Keep strict mode enabled. Review the operation and verified asset destinations before retrying."
                            .to_string(),
                    )
                }
            }
            Self::Backend { failure, .. } => {
                if failure.upstream_code.as_deref() == Some("index_lag") {
                    Some(
                        "Ord indexer is lagging behind the Bitcoin chain tip; wait briefly and retry."
                            .to_string(),
                    )
                } else if failure.upstream_code.as_deref() == Some("mempool_fee") {
                    Some(
                        "Transaction fee rate is below mempool minimum; rebuild the PSBT with a higher --fee-rate."
                            .to_string(),
                    )
                } else {
                    match failure.category {
                        BackendFailureCategoryV1::RateLimited => Some(
                            "Upstream endpoint rate limited this request; respect retry_after_secs before retrying."
                                .to_string(),
                        ),
                        BackendFailureCategoryV1::WrongNetwork => Some(
                            "The configured Esplora/Ord endpoint serves a different Bitcoin network than this profile."
                                .to_string(),
                        ),
                        BackendFailureCategoryV1::Conflict => Some(
                            "Transaction conflicts with mempool or spends already-spent inputs; resync and rebuild the PSBT."
                                .to_string(),
                        ),
                        BackendFailureCategoryV1::Offline | BackendFailureCategoryV1::Timeout => {
                            Some(
                                "Verify network connectivity and endpoint URLs with 'zinc-cli doctor'."
                                    .to_string(),
                            )
                        }
                        _ => None,
                    }
                }
            }
            _ => None,
        }
    }

    pub fn to_envelope(&self, message_override: Option<String>) -> ErrorEnvelope {
        ErrorEnvelope {
            exit_code: self.exit_code(),
            error_type: self.tag().to_string(),
            code: self.code(),
            retryable: self.retryable(),
            retry_after_secs: self.retry_after_secs(),
            hint: self.hint(),
            message: message_override.unwrap_or_else(|| self.to_string()),
        }
    }
}

fn format_backend_failure(failure: &BackendFailureV1) -> String {
    let dep = match failure.dependency {
        BackendDependencyV1::Esplora => "Esplora",
        BackendDependencyV1::Electrum => "Electrum",
        BackendDependencyV1::Ord => "Ord",
    };
    let op = match failure.operation {
        BackendOperationV1::Connect => "connect",
        BackendOperationV1::Sync => "sync",
        BackendOperationV1::Broadcast => "broadcast",
        BackendOperationV1::TransactionLookup => "transaction lookup",
        BackendOperationV1::AddressAssets => "address assets",
        BackendOperationV1::InscriptionDetails => "inscription details",
        BackendOperationV1::InscriptionContent => "inscription content",
        BackendOperationV1::RuneInfo => "rune info",
        BackendOperationV1::Outputs => "outputs",
        BackendOperationV1::BlockHeight => "block height",
        BackendOperationV1::Offers => "offers",
    };
    let cat = match failure.category {
        BackendFailureCategoryV1::Offline => "offline",
        BackendFailureCategoryV1::Timeout => "timeout",
        BackendFailureCategoryV1::RateLimited => "rate limited",
        BackendFailureCategoryV1::Unavailable => "unavailable",
        BackendFailureCategoryV1::InvalidResponse => "invalid response",
        BackendFailureCategoryV1::WrongNetwork => "wrong network",
        BackendFailureCategoryV1::ProtocolRejected => "protocol rejected",
        BackendFailureCategoryV1::Conflict => "transaction conflict",
        BackendFailureCategoryV1::Unknown => "unknown backend failure",
    };
    use std::fmt::Write as _;
    let mut msg = format!("{dep} {op} failed: {cat}");
    if let Some(status) = failure.upstream_status {
        let _ = write!(msg, " (HTTP {status})");
    }
    if let Some(code) = failure.upstream_code.as_deref() {
        let _ = write!(msg, " [{code}]");
    }
    if let Some(ms) = failure.retry_after_ms {
        let _ = write!(msg, "; retry after {}s", ms.div_ceil(1_000));
    }
    msg
}

impl From<std::io::Error> for AppError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err.to_string())
    }
}

impl From<String> for AppError {
    fn from(msg: String) -> Self {
        Self::Internal(msg)
    }
}

#[cfg(test)]
mod tests {
    use super::AppError;
    use zinc_core::{
        BackendDependencyV1, BackendFailureCategoryV1, BackendFailureV1, BackendOperationV1,
    };

    fn all_variants() -> Vec<AppError> {
        vec![
            AppError::Invalid("x".into()),
            AppError::Config("x".into()),
            AppError::Internal("x".into()),
            AppError::Io("x".into()),
            AppError::NotFound("x".into()),
            AppError::Auth("x".into()),
            AppError::Network("x".into()),
            AppError::from_backend_failure(BackendFailureV1::new(
                BackendDependencyV1::Esplora,
                BackendOperationV1::Sync,
                BackendFailureCategoryV1::Unavailable,
            )),
            AppError::InsufficientFunds("x".into()),
            AppError::Policy("x".into()),
            AppError::Capability("x".into()),
        ]
    }

    #[test]
    fn tag_matches_each_variant() {
        assert_eq!(AppError::Invalid("a".into()).tag(), "invalid");
        assert_eq!(AppError::Config("a".into()).tag(), "config");
        assert_eq!(AppError::Io("a".into()).tag(), "config");
        assert_eq!(AppError::NotFound("a".into()).tag(), "not_found");
        assert_eq!(AppError::Auth("a".into()).tag(), "auth");
        assert_eq!(AppError::Network("a".into()).tag(), "network");
        assert_eq!(
            AppError::InsufficientFunds("a".into()).tag(),
            "insufficient_funds"
        );
        assert_eq!(AppError::Policy("a".into()).tag(), "policy");
        assert_eq!(AppError::Capability("a".into()).tag(), "capability");
        assert_eq!(AppError::Internal("a".into()).tag(), "internal");
    }

    #[test]
    fn exit_code_matches_each_variant() {
        assert_eq!(AppError::Invalid("a".into()).exit_code(), 2);
        assert_eq!(AppError::Config("a".into()).exit_code(), 10);
        assert_eq!(AppError::Io("a".into()).exit_code(), 10);
        assert_eq!(AppError::NotFound("a".into()).exit_code(), 15);
        assert_eq!(AppError::Auth("a".into()).exit_code(), 11);
        assert_eq!(AppError::Network("a".into()).exit_code(), 12);
        assert_eq!(AppError::InsufficientFunds("a".into()).exit_code(), 13);
        assert_eq!(AppError::Policy("a".into()).exit_code(), 14);
        assert_eq!(AppError::Capability("a".into()).exit_code(), 16);
        assert_eq!(AppError::Internal("a".into()).exit_code(), 1);
    }

    #[test]
    fn backend_failure_maps_codes_retryable_and_retry_after() {
        let rate_limited = AppError::from_backend_failure(
            BackendFailureV1::new(
                BackendDependencyV1::Ord,
                BackendOperationV1::Outputs,
                BackendFailureCategoryV1::RateLimited,
            )
            .with_status(429)
            .with_retry_after_ms(Some(12_500)),
        );
        assert_eq!(rate_limited.tag(), "network");
        assert_eq!(rate_limited.exit_code(), 12);
        assert_eq!(rate_limited.code(), "ord_rate_limited");
        assert!(rate_limited.retryable());
        assert_eq!(rate_limited.retry_after_secs(), Some(13));
        assert!(rate_limited.hint().is_some());

        let conflict = AppError::from_backend_failure(
            BackendFailureV1::new(
                BackendDependencyV1::Esplora,
                BackendOperationV1::Broadcast,
                BackendFailureCategoryV1::Conflict,
            )
            .with_status(400),
        );
        assert_eq!(conflict.tag(), "invalid");
        assert_eq!(conflict.exit_code(), 2);
        assert_eq!(conflict.code(), "esplora_conflict");
        assert!(!conflict.retryable());

        let index_lag = AppError::from_backend_failure(
            BackendFailureV1::new(
                BackendDependencyV1::Ord,
                BackendOperationV1::BlockHeight,
                BackendFailureCategoryV1::Unavailable,
            )
            .with_upstream_code("index_lag"),
        );
        assert_eq!(index_lag.code(), "ord_index_lag");
        assert!(index_lag.retryable());
        assert!(index_lag.hint().unwrap().contains("lagging"));
    }

    #[test]
    fn unconfirmed_change_policy_codes_and_hints_are_structured() {
        let cases = [
            (
                "unconfirmed_change.witness_changed",
                "unconfirmed_change_witness_changed",
            ),
            (
                "unconfirmed_change.envelope_capable_input",
                "unconfirmed_change_envelope_capable",
            ),
            (
                "unconfirmed_change.protected",
                "unconfirmed_change_protected",
            ),
            (
                "unconfirmed_change.foreign_sats",
                "unconfirmed_change_foreign_sats",
            ),
            (
                "unconfirmed_change.rune_route",
                "unconfirmed_change_rune_route",
            ),
            ("unconfirmed_change.stale", "unconfirmed_change_stale"),
            (
                "unconfirmed_change.no_longer_pending",
                "unconfirmed_change_no_longer_pending",
            ),
            (
                "unconfirmed_change.provenance_unavailable",
                "unconfirmed_change_unavailable",
            ),
        ];
        for (raw, expected_code) in cases {
            let err = crate::wallet_service::map_wallet_error(raw.to_string());
            assert_eq!(err.exit_code(), 14, "raw={raw}");
            assert_eq!(err.tag(), "policy", "raw={raw}");
            assert_eq!(err.code(), expected_code, "raw={raw}");
            assert!(err.hint().is_some(), "expected hint for {raw}");
        }

        let env_err = crate::wallet_service::map_wallet_error(
            "unconfirmed_change.envelope_capable_input".to_string(),
        );
        assert!(env_err
            .hint()
            .unwrap()
            .contains("--allow-observed-foreign-witness"));

        for invalid_raw in [
            "unconfirmed_change.child_mismatch",
            "unconfirmed_change.resource_limit",
        ] {
            let err = crate::wallet_service::map_wallet_error(invalid_raw.to_string());
            assert_eq!(err.exit_code(), 2, "raw={invalid_raw}");
            assert_eq!(err.code(), "invalid_input", "raw={invalid_raw}");
        }
    }

    #[test]
    fn exit_codes_are_nonzero_and_tags_are_stable() {
        for err in all_variants() {
            assert_ne!(err.exit_code(), 0, "exit code must be non-zero");
            assert!(!err.tag().is_empty(), "tag must be non-empty");
            assert!(!err.code().is_empty(), "code must be non-empty");
        }
    }

    #[test]
    fn display_includes_message_payload() {
        assert_eq!(
            AppError::Invalid("bad arg".into()).to_string(),
            "Invalid input: bad arg"
        );
        assert_eq!(
            AppError::Network("timeout".into()).to_string(),
            "Network error: timeout"
        );
        assert_eq!(
            AppError::Config("missing".into()).to_string(),
            "Configuration error: missing"
        );
    }

    #[test]
    fn from_io_error_maps_to_io_variant() {
        let io = std::io::Error::new(std::io::ErrorKind::NotFound, "nope");
        let err: AppError = io.into();
        assert_eq!(err.tag(), "config");
        assert!(matches!(err, AppError::Io(_)));
        assert!(err.to_string().contains("nope"));
    }

    #[test]
    fn from_string_maps_to_internal_variant() {
        let err: AppError = String::from("boom").into();
        assert_eq!(err.tag(), "internal");
        assert_eq!(err.exit_code(), 1);
        assert!(matches!(err, AppError::Internal(_)));
    }
}
