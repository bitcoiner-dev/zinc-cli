//! Spending guardrails policy (`<data_dir>/policy.json` + root-owned `/etc/zinc-cli/policy.json`).
//!
//! Guardrails are strictly enforced on `psbt create`, `psbt sign`, `psbt broadcast`, and `rune send`
//! BEFORE signing or broadcasting, and can NEVER be bypassed via `--policy-mode warn`.

use crate::config::{NetworkArg, ServiceConfig};
use crate::error::AppError;
use crate::paths::data_dir;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use zinc_core::ordinals::shield::AnalysisResult;
use zinc_core::ZincWallet;

pub const SYSTEM_POLICY_PATH: &str = "/etc/zinc-cli/policy.json";

/// Bounded address index window scanned when detecting wallet-owned return scripts.
const WALLET_OWNED_SCRIPT_SCAN_WINDOW: u32 = 20;

/// Declarative operator/user spending guardrails.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct SpendingPolicy {
    /// Maximum external (non-change) satoshis allowed to leave the wallet in one transaction.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_sats_per_tx: Option<u64>,
    /// Maximum total transaction miner fee in satoshis.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_fee_sats: Option<u64>,
    /// Maximum fee rate in sat/vB.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_fee_rate_sat_vb: Option<f64>,
    /// Whether broadcasting signed transactions is permitted (`false` blocks `psbt broadcast`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_broadcast: Option<bool>,
    /// Whether transactions touching protected assets (inscriptions, runes, rare sats) are permitted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_protected_assets: Option<bool>,
    /// Allowlist of Bitcoin networks permitted for spending operations.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_networks: Option<Vec<NetworkArg>>,
    /// Allowlist of recipient Bitcoin addresses permitted for external outputs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_recipients: Option<Vec<String>>,
    /// Whether explicit carrier-disposal `sale authorize` (`0x83`/`0x81`) is permitted.
    /// When omitted and `allow_protected_assets` is `false`, `sale authorize` is also blocked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_sale_authorization: Option<bool>,
    /// Minimum net proceeds (payout minus carrier input value, in sats) required for `sale authorize`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_sale_proceeds_sats: Option<u64>,
}

/// Source descriptor reported by `policy show`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, JsonSchema)]
pub struct PolicySourceInfo {
    /// `"user"` or `"system"`.
    pub source: String,
    /// Filesystem path inspected.
    pub path: String,
    /// Whether a policy file was loaded from this path.
    pub loaded: bool,
    /// Parsed policy from this source when loaded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub policy: Option<SpendingPolicy>,
}

/// Effective merged policy alongside the individual sources that contributed to it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, JsonSchema)]
pub struct LoadedSpendingPolicy {
    pub effective: SpendingPolicy,
    pub sources: Vec<PolicySourceInfo>,
}

/// Runtime transaction facts evaluated against [`SpendingPolicy`].
pub struct SpendingCheckContext<'a> {
    pub network: NetworkArg,
    pub is_broadcast: bool,
    pub spend_sats: Option<u64>,
    pub fee_sats: Option<u64>,
    pub fee_rate_sat_vb: Option<f64>,
    pub recipients: &'a [String],
    pub touches_protected_assets: bool,
}

impl SpendingPolicy {
    /// Validate numeric/string fields after deserializing a policy file.
    pub fn validate(&self, source_label: &str) -> Result<(), AppError> {
        if let Some(rate) = self.max_fee_rate_sat_vb {
            if !rate.is_finite() || rate < 0.0 {
                return Err(AppError::Config(format!(
                    "spending policy ({source_label}) has invalid max_fee_rate_sat_vb: {rate}"
                )));
            }
        }
        Ok(())
    }

    /// Merge two policies by taking the **strictest** constraint for every field.
    #[must_use]
    pub fn merge_strictest(&self, other: &Self) -> Self {
        let max_sats_per_tx = match (self.max_sats_per_tx, other.max_sats_per_tx) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let max_fee_sats = match (self.max_fee_sats, other.max_fee_sats) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let max_fee_rate_sat_vb = match (self.max_fee_rate_sat_vb, other.max_fee_rate_sat_vb) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let allow_broadcast = match (self.allow_broadcast, other.allow_broadcast) {
            (Some(a), Some(b)) => Some(a && b),
            (a, b) => a.or(b),
        };
        let allow_protected_assets =
            match (self.allow_protected_assets, other.allow_protected_assets) {
                (Some(a), Some(b)) => Some(a && b),
                (a, b) => a.or(b),
            };
        let allowed_networks = match (&self.allowed_networks, &other.allowed_networks) {
            (Some(a), Some(b)) => Some(
                a.iter()
                    .copied()
                    .filter(|net| b.contains(net))
                    .collect::<Vec<_>>(),
            ),
            (Some(a), None) => Some(a.clone()),
            (None, Some(b)) => Some(b.clone()),
            (None, None) => None,
        };
        let allowed_recipients = match (&self.allowed_recipients, &other.allowed_recipients) {
            (Some(a), Some(b)) => {
                let set_b: BTreeSet<&str> = b.iter().map(|s| s.trim()).collect();
                let mut merged: Vec<String> = a
                    .iter()
                    .map(|s| s.trim().to_string())
                    .filter(|s| set_b.contains(s.as_str()))
                    .collect();
                merged.sort();
                merged.dedup();
                Some(merged)
            }
            (Some(a), None) => Some(a.iter().map(|s| s.trim().to_string()).collect()),
            (None, Some(b)) => Some(b.iter().map(|s| s.trim().to_string()).collect()),
            (None, None) => None,
        };

        let allow_sale_authorization = match (
            self.allow_sale_authorization,
            other.allow_sale_authorization,
        ) {
            (Some(a), Some(b)) => Some(a && b),
            (a, b) => a.or(b),
        };
        let min_sale_proceeds_sats =
            match (self.min_sale_proceeds_sats, other.min_sale_proceeds_sats) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            };

        Self {
            max_sats_per_tx,
            max_fee_sats,
            max_fee_rate_sat_vb,
            allow_broadcast,
            allow_protected_assets,
            allowed_networks,
            allowed_recipients,
            allow_sale_authorization,
            min_sale_proceeds_sats,
        }
    }

    /// Returns `true` when at least one constraint is configured.
    #[must_use]
    pub fn has_any_constraint(&self) -> bool {
        self.max_sats_per_tx.is_some()
            || self.max_fee_sats.is_some()
            || self.max_fee_rate_sat_vb.is_some()
            || self.allow_broadcast.is_some()
            || self.allow_protected_assets.is_some()
            || self.allowed_networks.is_some()
            || self.allowed_recipients.is_some()
            || self.allow_sale_authorization.is_some()
            || self.min_sale_proceeds_sats.is_some()
    }

    /// Enforce all configured guardrails against `ctx`.
    /// Never bypassed by `--policy-mode warn`.
    pub fn enforce(&self, ctx: &SpendingCheckContext<'_>) -> Result<(), AppError> {
        self.enforce_inner(ctx, false)
    }

    fn enforce_inner(
        &self,
        ctx: &SpendingCheckContext<'_>,
        all_outputs_wallet_owned: bool,
    ) -> Result<(), AppError> {
        let mut violations = Vec::new();

        if let Some(allowed) = &self.allowed_networks {
            if !allowed.contains(&ctx.network) {
                let allowed_list = if allowed.is_empty() {
                    "none".to_string()
                } else {
                    allowed
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                violations.push(format!(
                    "network '{}' is not in allowed_networks [{}]",
                    ctx.network, allowed_list
                ));
            }
        }

        if ctx.is_broadcast && self.allow_broadcast == Some(false) {
            violations.push("broadcasting is disabled by allow_broadcast=false".to_string());
        }

        if ctx.touches_protected_assets && self.allow_protected_assets == Some(false) {
            violations.push(
                "transaction touches protected assets (inscriptions, runes, or rare sats) which is disabled by allow_protected_assets=false"
                    .to_string(),
            );
        }

        if let (Some(limit), Some(spend)) = (self.max_sats_per_tx, ctx.spend_sats) {
            if spend > limit {
                violations.push(format!(
                    "transaction spend {spend} sats exceeds max_sats_per_tx ({limit} sats)"
                ));
            }
        }

        if let (Some(limit), Some(fee)) = (self.max_fee_sats, ctx.fee_sats) {
            if fee > limit {
                violations.push(format!(
                    "transaction fee {fee} sats exceeds max_fee_sats ({limit} sats)"
                ));
            }
        }

        if let (Some(limit), Some(rate)) = (self.max_fee_rate_sat_vb, ctx.fee_rate_sat_vb) {
            if rate > limit {
                violations.push(format!(
                    "transaction fee rate {rate:.2} sat/vB exceeds max_fee_rate_sat_vb ({limit:.2} sat/vB)"
                ));
            }
        }

        if let Some(allowed_recipients) = &self.allowed_recipients {
            let allowset: BTreeSet<&str> = allowed_recipients.iter().map(|s| s.trim()).collect();
            if ctx.recipients.is_empty() {
                if !all_outputs_wallet_owned {
                    violations.push(
                        "allowed_recipients is configured but transaction has no identifiable recipient address"
                            .to_string(),
                    );
                }
            } else {
                for recipient in ctx.recipients {
                    let trimmed = recipient.trim();
                    if !allowset.contains(trimmed) {
                        violations.push(format!(
                            "recipient '{trimmed}' is not in allowed_recipients"
                        ));
                    }
                }
            }
        }

        if violations.is_empty() {
            Ok(())
        } else {
            Err(AppError::spending_policy(violations.join("; ")))
        }
    }

    /// Enforce spending guardrails specifically for explicit carrier-disposal `sale authorize`.
    /// Never bypassed by `--policy-mode warn`.
    pub fn enforce_sale_authorization(
        &self,
        network: NetworkArg,
        minimum_proceeds_sats: u64,
    ) -> Result<(), AppError> {
        let mut violations = Vec::new();

        if let Some(allowed) = &self.allowed_networks {
            if !allowed.contains(&network) {
                let allowed_list = if allowed.is_empty() {
                    "none".to_string()
                } else {
                    allowed
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                violations.push(format!(
                    "network '{network}' is not in allowed_networks [{allowed_list}]"
                ));
            }
        }

        if self.allow_sale_authorization == Some(false) {
            violations.push(
                "sale authorization is disabled by allow_sale_authorization=false".to_string(),
            );
        } else if self.allow_sale_authorization.is_none()
            && self.allow_protected_assets == Some(false)
        {
            violations.push(
                "sale authorization touches protected assets and is disabled by allow_protected_assets=false (set allow_sale_authorization=true explicitly to allow)"
                    .to_string(),
            );
        }

        if let Some(min_floor) = self.min_sale_proceeds_sats {
            if minimum_proceeds_sats < min_floor {
                violations.push(format!(
                    "sale net proceeds {minimum_proceeds_sats} sats is below min_sale_proceeds_sats ({min_floor} sats)"
                ));
            }
        }

        if violations.is_empty() {
            Ok(())
        } else {
            Err(AppError::spending_policy(violations.join("; ")))
        }
    }
}

/// Collect hex-encoded `scriptPubKey`s owned by `wallet` across receive and change
/// indices `0..=20` (both Taproot and payment branches) plus every currently known UTXO address.
#[must_use]
pub fn wallet_owned_script_hexes(wallet: &ZincWallet) -> HashSet<String> {
    let mut scripts = HashSet::new();
    let network = wallet.network();
    for idx in 0..=WALLET_OWNED_SCRIPT_SCAN_WINDOW {
        scripts.insert(hex::encode(
            wallet.peek_taproot_address(idx).script_pubkey().as_bytes(),
        ));
        if let Some(pay_addr) = wallet.peek_payment_address(idx) {
            scripts.insert(hex::encode(pay_addr.script_pubkey().as_bytes()));
        }
        for change_addr in wallet.peek_change_addresses(idx) {
            scripts.insert(hex::encode(change_addr.script_pubkey().as_bytes()));
        }
    }
    for utxo in wallet.list_utxos() {
        if let Some(addr_str) = utxo.address {
            if let Ok(unchecked) =
                addr_str.parse::<bitcoin::Address<bitcoin::address::NetworkUnchecked>>()
            {
                if let Ok(addr) = unchecked.require_network(network) {
                    scripts.insert(hex::encode(addr.script_pubkey().as_bytes()));
                }
            }
        }
    }
    scripts
}

/// Mark outputs paying back to any script in `owned_scripts` with `is_change = true`.
pub fn mark_owned_scripts_as_change(
    owned_scripts: &HashSet<String>,
    analysis: &mut AnalysisResult,
) {
    for output in &mut analysis.outputs {
        if !output.is_change && owned_scripts.contains(&output.script_pubkey.to_ascii_lowercase()) {
            output.is_change = true;
        }
    }
}

/// Mark outputs paying back to any wallet-owned script (including external payment/taproot
/// receive addresses that Core does not flag as internal-keychain change) with `is_change = true`.
///
/// Ensures `max_sats_per_tx` counts only external satoshis leaving the wallet and
/// `allowed_recipients` does not reject the wallet's own return/change outputs.
pub fn mark_wallet_owned_outputs_as_change(wallet: &ZincWallet, analysis: &mut AnalysisResult) {
    let owned_scripts = wallet_owned_script_hexes(wallet);
    mark_owned_scripts_as_change(&owned_scripts, analysis);
}

/// Extract spending facts from a Shield [`AnalysisResult`].
///
/// Returns `(external_sats, external_recipients, touches_protected_assets)`.
/// Pure wallet-internal splits/consolidations (where every non-`OP_RETURN` output is
/// marked `is_change`) yield `external_sats == 0` and an empty `external_recipients` list.
pub fn extract_analysis_spending_facts(
    analysis: &AnalysisResult,
    force_protected_assets: bool,
) -> (u64, Vec<String>, bool) {
    let mut external_sats: u64 = 0;
    let mut recipients = Vec::new();

    for out in &analysis.outputs {
        if out.is_change {
            continue;
        }
        // OP_RETURN outputs have no decoded address and value 0; don't treat them as missing recipients.
        if let Some(addr) = &out.address {
            external_sats = external_sats.saturating_add(out.value);
            recipients.push(addr.clone());
        } else if out.value > 0 {
            external_sats = external_sats.saturating_add(out.value);
        }
    }

    let touches_protected_assets = force_protected_assets
        || !analysis.inscriptions_burned.is_empty()
        || !analysis.rare_sats_burned.is_empty()
        || !analysis.inscription_destinations.is_empty()
        || !analysis.new_inscriptions.is_empty()
        || analysis.rune_actions.is_some()
        || analysis
            .inputs
            .iter()
            .any(|i| !i.inscriptions.is_empty() || !i.runes.is_empty() || !i.rare_sats.is_empty());

    (external_sats, recipients, touches_protected_assets)
}

/// Returns `true` when every non-`OP_RETURN` output in `analysis` is flagged as wallet-owned
/// (`is_change == true`) and there is at least one such output, with zero external sats leaving
/// the wallet (e.g., a wallet-internal UTXO split or consolidation).
fn is_pure_wallet_internal_tx(
    analysis: &AnalysisResult,
    external_sats: u64,
    external_recipients: &[String],
) -> bool {
    external_sats == 0
        && external_recipients.is_empty()
        && analysis.outputs.iter().any(|o| o.is_change)
        && analysis
            .outputs
            .iter()
            .all(|o| o.is_change || (o.address.is_none() && o.value == 0))
}

/// Enforce the effective spending policy for a Shield-analyzed PSBT.
pub fn enforce_policy_for_analysis(
    config: &ServiceConfig<'_>,
    network: NetworkArg,
    analysis: &AnalysisResult,
    is_broadcast: bool,
    fallback_fee_rate: Option<f64>,
    force_protected_assets: bool,
) -> Result<(), AppError> {
    let loaded = load_effective_policy(config)?;
    if !loaded.effective.has_any_constraint() {
        return Ok(());
    }
    let (spend_sats, recipients, touches_protected_assets) =
        extract_analysis_spending_facts(analysis, force_protected_assets);
    let all_outputs_wallet_owned = is_pure_wallet_internal_tx(analysis, spend_sats, &recipients);
    let ctx = SpendingCheckContext {
        network,
        is_broadcast,
        spend_sats: Some(spend_sats),
        fee_sats: Some(analysis.fee_sats),
        fee_rate_sat_vb: analysis.fee_rate_sat_vb.or(fallback_fee_rate),
        recipients: &recipients,
        touches_protected_assets,
    };
    loaded
        .effective
        .enforce_inner(&ctx, all_outputs_wallet_owned)
}

/// Path to the user-level spending policy file (`<data_dir>/policy.json`).
#[must_use]
pub fn user_policy_path(config: &ServiceConfig<'_>) -> PathBuf {
    data_dir(config).join("policy.json")
}

/// Load and merge `<data_dir>/policy.json` and (on Unix) root-owned `/etc/zinc-cli/policy.json`.
pub fn load_effective_policy(config: &ServiceConfig<'_>) -> Result<LoadedSpendingPolicy, AppError> {
    let user_path = user_policy_path(config);
    load_effective_policy_with_paths(&user_path, Path::new(SYSTEM_POLICY_PATH), true)
}

fn read_policy_file(path: &Path, label: &str) -> Result<SpendingPolicy, AppError> {
    let raw = fs::read_to_string(path).map_err(|e| {
        AppError::Config(format!(
            "failed to read {label} spending policy {}: {e}",
            path.display()
        ))
    })?;
    let policy: SpendingPolicy = serde_json::from_str(&raw).map_err(|e| {
        AppError::Config(format!(
            "failed to parse {label} spending policy {}: {e}",
            path.display()
        ))
    })?;
    policy.validate(label)?;
    Ok(policy)
}

fn is_trusted_system_policy_file(path: &Path, check_root_owner: bool) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let Ok(meta) = fs::metadata(path) else {
            return false;
        };
        if !meta.is_file() {
            return false;
        }
        let mode = meta.permissions().mode() & 0o777;
        // Must not be group-writable or world-writable.
        if mode & 0o022 != 0 {
            return false;
        }
        if check_root_owner && meta.uid() != 0 {
            return false;
        }
        true
    }
    #[cfg(not(unix))]
    {
        let _ = (path, check_root_owner);
        false
    }
}

pub(crate) fn load_effective_policy_with_paths(
    user_path: &Path,
    system_path: &Path,
    check_root_owner: bool,
) -> Result<LoadedSpendingPolicy, AppError> {
    let mut effective = SpendingPolicy::default();
    let mut sources = Vec::new();

    if user_path.exists() {
        let user_policy = read_policy_file(user_path, "user")?;
        effective = effective.merge_strictest(&user_policy);
        sources.push(PolicySourceInfo {
            source: "user".to_string(),
            path: user_path.display().to_string(),
            loaded: true,
            policy: Some(user_policy),
        });
    } else {
        sources.push(PolicySourceInfo {
            source: "user".to_string(),
            path: user_path.display().to_string(),
            loaded: false,
            policy: None,
        });
    }

    if is_trusted_system_policy_file(system_path, check_root_owner) {
        let sys_policy = read_policy_file(system_path, "system")?;
        effective = effective.merge_strictest(&sys_policy);
        sources.push(PolicySourceInfo {
            source: "system".to_string(),
            path: system_path.display().to_string(),
            loaded: true,
            policy: Some(sys_policy),
        });
    } else {
        sources.push(PolicySourceInfo {
            source: "system".to_string(),
            path: system_path.display().to_string(),
            loaded: false,
            policy: None,
        });
    }

    Ok(LoadedSpendingPolicy { effective, sources })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_strictest_picks_tightest_bounds_and_intersections() {
        let user = SpendingPolicy {
            max_sats_per_tx: Some(100_000),
            max_fee_sats: Some(5_000),
            max_fee_rate_sat_vb: Some(50.0),
            allow_broadcast: Some(true),
            allow_protected_assets: Some(true),
            allowed_networks: Some(vec![NetworkArg::Bitcoin, NetworkArg::Signet]),
            allowed_recipients: Some(vec!["bc1qa".to_string(), "bc1qb".to_string()]),
            allow_sale_authorization: Some(true),
            min_sale_proceeds_sats: Some(10_000),
        };
        let system = SpendingPolicy {
            max_sats_per_tx: Some(25_000),
            max_fee_sats: Some(10_000),
            max_fee_rate_sat_vb: Some(20.0),
            allow_broadcast: Some(false),
            allow_protected_assets: None,
            allowed_networks: Some(vec![NetworkArg::Signet, NetworkArg::Regtest]),
            allowed_recipients: Some(vec!["bc1qb".to_string(), "bc1qc".to_string()]),
            allow_sale_authorization: Some(false),
            min_sale_proceeds_sats: Some(50_000),
        };

        let merged = user.merge_strictest(&system);
        assert_eq!(merged.max_sats_per_tx, Some(25_000));
        assert_eq!(merged.max_fee_sats, Some(5_000));
        assert_eq!(merged.max_fee_rate_sat_vb, Some(20.0));
        assert_eq!(merged.allow_broadcast, Some(false));
        assert_eq!(merged.allow_protected_assets, Some(true));
        assert_eq!(merged.allowed_networks, Some(vec![NetworkArg::Signet]));
        assert_eq!(merged.allowed_recipients, Some(vec!["bc1qb".to_string()]));
        assert_eq!(merged.allow_sale_authorization, Some(false));
        assert_eq!(merged.min_sale_proceeds_sats, Some(50_000));
    }

    #[test]
    fn enforce_blocks_with_spending_policy_blocked_code_and_hint() {
        let policy = SpendingPolicy {
            max_sats_per_tx: Some(10_000),
            max_fee_sats: Some(500),
            max_fee_rate_sat_vb: Some(10.0),
            allow_broadcast: Some(false),
            allow_protected_assets: Some(false),
            allowed_networks: Some(vec![NetworkArg::Signet]),
            allowed_recipients: Some(vec!["tb1qallowed".to_string()]),
            ..SpendingPolicy::default()
        };

        let recipients = vec!["tb1qother".to_string()];
        let ctx = SpendingCheckContext {
            network: NetworkArg::Bitcoin,
            is_broadcast: true,
            spend_sats: Some(50_000),
            fee_sats: Some(2_000),
            fee_rate_sat_vb: Some(25.0),
            recipients: &recipients,
            touches_protected_assets: true,
        };

        let err = policy.enforce(&ctx).expect_err("all constraints violated");
        assert!(matches!(err, AppError::Policy(_)));
        assert_eq!(err.exit_code(), 14);
        assert_eq!(err.code(), "spending_policy_blocked");
        assert!(err
            .hint()
            .as_deref()
            .is_some_and(|h| h.contains("policy show")));
        let msg = err.to_string();
        assert!(msg.contains("allowed_networks"));
        assert!(msg.contains("allow_broadcast=false"));
        assert!(msg.contains("allow_protected_assets=false"));
        assert!(msg.contains("max_sats_per_tx"));
        assert!(msg.contains("max_fee_sats"));
        assert!(msg.contains("max_fee_rate_sat_vb"));
        assert!(msg.contains("allowed_recipients"));
    }

    #[test]
    fn enforce_passes_when_within_all_bounds() {
        let policy = SpendingPolicy {
            max_sats_per_tx: Some(10_000),
            max_fee_sats: Some(1_000),
            max_fee_rate_sat_vb: Some(10.0),
            allow_broadcast: Some(true),
            allow_protected_assets: Some(false),
            allowed_networks: Some(vec![NetworkArg::Signet]),
            allowed_recipients: Some(vec!["tb1qallowed".to_string()]),
            ..SpendingPolicy::default()
        };
        let recipients = vec!["tb1qallowed".to_string()];
        let ctx = SpendingCheckContext {
            network: NetworkArg::Signet,
            is_broadcast: true,
            spend_sats: Some(5_000),
            fee_sats: Some(300),
            fee_rate_sat_vb: Some(2.5),
            recipients: &recipients,
            touches_protected_assets: false,
        };
        policy.enforce(&ctx).expect("within all guardrails");
    }

    #[test]
    fn load_effective_policy_merges_user_and_system_files() {
        let dir = std::env::temp_dir().join(format!("zinc-cli-pol-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let user_path = dir.join("user-policy.json");
        let sys_path = dir.join("sys-policy.json");
        fs::write(
            &user_path,
            r#"{"max_sats_per_tx": 100000, "allow_broadcast": true}"#,
        )
        .unwrap();
        fs::write(
            &sys_path,
            r#"{"max_sats_per_tx": 50000, "allow_broadcast": false}"#,
        )
        .unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&sys_path, fs::Permissions::from_mode(0o644)).unwrap();
        }

        let loaded = load_effective_policy_with_paths(&user_path, &sys_path, false).unwrap();
        assert_eq!(loaded.effective.max_sats_per_tx, Some(50_000));
        assert_eq!(loaded.effective.allow_broadcast, Some(false));
        assert!(loaded
            .sources
            .iter()
            .any(|s| s.source == "user" && s.loaded));
        #[cfg(unix)]
        assert!(loaded
            .sources
            .iter()
            .any(|s| s.source == "system" && s.loaded));

        // Group/world-writable system file must be ignored on Unix.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&sys_path, fs::Permissions::from_mode(0o666)).unwrap();
            let loaded_untrusted =
                load_effective_policy_with_paths(&user_path, &sys_path, false).unwrap();
            assert_eq!(loaded_untrusted.effective.max_sats_per_tx, Some(100_000));
            assert_eq!(loaded_untrusted.effective.allow_broadcast, Some(true));
            assert!(loaded_untrusted
                .sources
                .iter()
                .any(|s| s.source == "system" && !s.loaded));
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn enforce_sale_authorization_enforces_flag_fallback_network_and_proceeds_floor() {
        let disallowed = SpendingPolicy {
            allow_sale_authorization: Some(false),
            ..SpendingPolicy::default()
        };
        let err = disallowed
            .enforce_sale_authorization(NetworkArg::Bitcoin, 100_000)
            .expect_err("explicit allow_sale_authorization=false must block");
        assert_eq!(err.exit_code(), 14);
        assert_eq!(err.code(), "spending_policy_blocked");
        assert!(err.to_string().contains("allow_sale_authorization=false"));

        let fallback = SpendingPolicy {
            allow_protected_assets: Some(false),
            ..SpendingPolicy::default()
        };
        let err = fallback
            .enforce_sale_authorization(NetworkArg::Bitcoin, 100_000)
            .expect_err(
                "allow_protected_assets=false blocks sales when allow_sale_authorization is unset",
            );
        assert_eq!(err.exit_code(), 14);
        assert!(err.to_string().contains("allow_protected_assets=false"));

        let opt_in = SpendingPolicy {
            allow_protected_assets: Some(false),
            allow_sale_authorization: Some(true),
            min_sale_proceeds_sats: Some(50_000),
            allowed_networks: Some(vec![NetworkArg::Bitcoin, NetworkArg::Regtest]),
            ..SpendingPolicy::default()
        };
        opt_in
            .enforce_sale_authorization(NetworkArg::Bitcoin, 50_000)
            .expect("explicit allow_sale_authorization=true permits sale at proceeds floor");

        let below_floor = opt_in
            .enforce_sale_authorization(NetworkArg::Bitcoin, 49_999)
            .expect_err("proceeds below min_sale_proceeds_sats must block");
        assert_eq!(below_floor.exit_code(), 14);
        assert!(below_floor.to_string().contains("min_sale_proceeds_sats"));

        let wrong_net = opt_in
            .enforce_sale_authorization(NetworkArg::Signet, 100_000)
            .expect_err("disallowed network must block sale authorization");
        assert_eq!(wrong_net.exit_code(), 14);
        assert!(wrong_net.to_string().contains("allowed_networks"));
    }

    #[test]
    fn mark_owned_scripts_as_change_excludes_wallet_return_from_max_sats_and_recipients() {
        use std::collections::HashMap;
        use zinc_core::ordinals::shield::{OutputInfo, WarningLevel};

        let seller_spk = "5120".to_string() + &"aa".repeat(32);
        let buyer_pay_return_spk = "0014".to_string() + &"bb".repeat(20);
        let buyer_tap_receive_spk = "5120".to_string() + &"cc".repeat(32);

        let mut analysis = AnalysisResult {
            wallet_bound: None,
            warning_level: WarningLevel::Safe,
            new_inscriptions: vec![],
            inscriptions_burned: vec![],
            inscription_destinations: HashMap::new(),
            fee_sats: 1_000,
            warnings: vec![],
            findings: vec![],
            inputs: vec![],
            outputs: vec![
                OutputInfo {
                    vout: 0,
                    value: 100_000,
                    script_pubkey: seller_spk,
                    address: Some("bcrt1pseller".to_string()),
                    is_change: false,
                    inscriptions: vec![],
                    runes: vec![],
                    rare_sats: vec![],
                    is_op_return: false,
                    is_dust: false,
                },
                OutputInfo {
                    vout: 1,
                    value: 899_000,
                    script_pubkey: buyer_pay_return_spk.clone(),
                    address: Some("bcrt1qbuyerpay0".to_string()),
                    is_change: false, // Core leaves external payment return as false
                    inscriptions: vec![],
                    runes: vec![],
                    rare_sats: vec![],
                    is_op_return: false,
                    is_dust: false,
                },
                OutputInfo {
                    vout: 2,
                    value: 546,
                    script_pubkey: buyer_tap_receive_spk.clone(),
                    address: Some("bcrt1pbuyertap0".to_string()),
                    is_change: false,
                    inscriptions: vec![],
                    runes: vec![],
                    rare_sats: vec![],
                    is_op_return: false,
                    is_dust: false,
                },
            ],
            rare_sats_burned: vec![],
            rune_actions: None,
            fee_rate_sat_vb: Some(2.0),
            sat_flow_reliable: true,
            assets_verified: true,
            unconfirmed_delivery: None,
        };

        // Before marking wallet-owned return scripts, all 999,546 sats look external.
        let (raw_spend, raw_recipients, _) = extract_analysis_spending_facts(&analysis, false);
        assert_eq!(raw_spend, 999_546);
        assert_eq!(raw_recipients.len(), 3);

        // After marking wallet-owned return scripts, only the 100,000-sat seller output is external.
        let owned: HashSet<String> = [buyer_pay_return_spk, buyer_tap_receive_spk]
            .into_iter()
            .collect();
        mark_owned_scripts_as_change(&owned, &mut analysis);

        let (spend, recipients, _) = extract_analysis_spending_facts(&analysis, false);
        assert_eq!(spend, 100_000);
        assert_eq!(recipients, vec!["bcrt1pseller".to_string()]);

        let policy = SpendingPolicy {
            max_sats_per_tx: Some(150_000),
            allowed_recipients: Some(vec!["bcrt1pseller".to_string()]),
            ..SpendingPolicy::default()
        };
        policy
            .enforce(&SpendingCheckContext {
                network: NetworkArg::Regtest,
                is_broadcast: false,
                spend_sats: Some(spend),
                fee_sats: Some(analysis.fee_sats),
                fee_rate_sat_vb: analysis.fee_rate_sat_vb,
                recipients: &recipients,
                touches_protected_assets: false,
            })
            .expect("external spend 100k <= 150k and only seller in recipients");

        // Tighter limit still blocks the genuine 100,000-sat external spend.
        let tight = SpendingPolicy {
            max_sats_per_tx: Some(99_999),
            ..SpendingPolicy::default()
        };
        let err = tight
            .enforce(&SpendingCheckContext {
                network: NetworkArg::Regtest,
                is_broadcast: false,
                spend_sats: Some(spend),
                fee_sats: Some(analysis.fee_sats),
                fee_rate_sat_vb: analysis.fee_rate_sat_vb,
                recipients: &recipients,
                touches_protected_assets: false,
            })
            .expect_err("100k external spend must exceed 99,999 limit");
        assert_eq!(err.code(), "spending_policy_blocked");
    }

    #[test]
    fn mark_wallet_owned_outputs_as_change_recognizes_dual_wallet_receive_addresses() {
        use std::collections::HashMap;
        use zinc_core::ordinals::shield::{OutputInfo, WarningLevel};
        use zinc_core::{AddressScheme, WalletBuilder, ZincMnemonic};

        let mnemonic = ZincMnemonic::parse(
            "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about",
        )
        .expect("mnemonic");
        let wallet = WalletBuilder::from_mnemonic(bitcoin::Network::Regtest, &mnemonic)
            .with_scheme(AddressScheme::Dual)
            .build()
            .expect("wallet");

        let first_payment = wallet.peek_payment_address(0).expect("payment address 0");
        let first_taproot = wallet.peek_taproot_address(0);
        let last_payment = wallet.peek_payment_address(20).expect("payment address 20");
        let seller_spk = "5120".to_string() + &"11".repeat(32);

        let mut analysis = AnalysisResult {
            wallet_bound: None,
            warning_level: WarningLevel::Safe,
            new_inscriptions: vec![],
            inscriptions_burned: vec![],
            inscription_destinations: HashMap::new(),
            fee_sats: 500,
            warnings: vec![],
            findings: vec![],
            inputs: vec![],
            outputs: vec![
                OutputInfo {
                    vout: 0,
                    value: 100_000,
                    script_pubkey: seller_spk,
                    address: Some("bcrt1pseller".to_string()),
                    is_change: false,
                    inscriptions: vec![],
                    runes: vec![],
                    rare_sats: vec![],
                    is_op_return: false,
                    is_dust: false,
                },
                OutputInfo {
                    vout: 1,
                    value: 899_000,
                    script_pubkey: hex::encode(first_payment.script_pubkey().as_bytes()),
                    address: Some(first_payment.to_string()),
                    is_change: false,
                    inscriptions: vec![],
                    runes: vec![],
                    rare_sats: vec![],
                    is_op_return: false,
                    is_dust: false,
                },
                OutputInfo {
                    vout: 2,
                    value: 546,
                    script_pubkey: hex::encode(first_taproot.script_pubkey().as_bytes()),
                    address: Some(first_taproot.to_string()),
                    is_change: false,
                    inscriptions: vec![],
                    runes: vec![],
                    rare_sats: vec![],
                    is_op_return: false,
                    is_dust: false,
                },
                OutputInfo {
                    vout: 3,
                    value: 1_000,
                    script_pubkey: hex::encode(last_payment.script_pubkey().as_bytes()),
                    address: Some(last_payment.to_string()),
                    is_change: false,
                    inscriptions: vec![],
                    runes: vec![],
                    rare_sats: vec![],
                    is_op_return: false,
                    is_dust: false,
                },
            ],
            rare_sats_burned: vec![],
            rune_actions: None,
            fee_rate_sat_vb: Some(2.0),
            sat_flow_reliable: true,
            assets_verified: true,
            unconfirmed_delivery: None,
        };

        mark_wallet_owned_outputs_as_change(&wallet, &mut analysis);
        assert!(
            !analysis.outputs[0].is_change,
            "foreign seller stays external"
        );
        assert!(analysis.outputs[1].is_change, "payment[0] return is change");
        assert!(
            analysis.outputs[2].is_change,
            "taproot[0] receive is change"
        );
        assert!(
            analysis.outputs[3].is_change,
            "payment[20] return is change"
        );

        let (spend, recipients, _) = extract_analysis_spending_facts(&analysis, false);
        assert_eq!(spend, 100_000);
        assert_eq!(recipients, vec!["bcrt1pseller".to_string()]);
    }

    #[test]
    fn pure_wallet_internal_split_passes_allowed_recipients_while_op_return_only_still_blocks() {
        use std::collections::HashMap;
        use zinc_core::ordinals::shield::{OutputInfo, WarningLevel};

        let wallet_spk = "0014".to_string() + &"bb".repeat(20);
        let split_analysis = AnalysisResult {
            wallet_bound: None,
            warning_level: WarningLevel::Safe,
            new_inscriptions: vec![],
            inscriptions_burned: vec![],
            inscription_destinations: HashMap::new(),
            fee_sats: 500,
            warnings: vec![],
            findings: vec![],
            inputs: vec![],
            outputs: vec![
                OutputInfo {
                    vout: 0,
                    value: 105_000,
                    script_pubkey: wallet_spk.clone(),
                    address: Some("bcrt1qwallet0".to_string()),
                    is_change: true,
                    inscriptions: vec![],
                    runes: vec![],
                    rare_sats: vec![],
                    is_op_return: false,
                    is_dust: false,
                },
                OutputInfo {
                    vout: 1,
                    value: 894_500,
                    script_pubkey: wallet_spk,
                    address: Some("bcrt1qwallet0".to_string()),
                    is_change: true,
                    inscriptions: vec![],
                    runes: vec![],
                    rare_sats: vec![],
                    is_op_return: false,
                    is_dust: false,
                },
            ],
            rare_sats_burned: vec![],
            rune_actions: None,
            fee_rate_sat_vb: Some(2.0),
            sat_flow_reliable: true,
            assets_verified: true,
            unconfirmed_delivery: None,
        };

        let policy = SpendingPolicy {
            max_sats_per_tx: Some(200_000),
            allowed_recipients: Some(vec!["bcrt1pseller".to_string()]),
            ..SpendingPolicy::default()
        };

        let (spend, recipients, touches) = extract_analysis_spending_facts(&split_analysis, false);
        assert_eq!(spend, 0);
        assert!(
            recipients.is_empty(),
            "internal split has no external recipients"
        );
        let all_wallet_owned = is_pure_wallet_internal_tx(&split_analysis, spend, &recipients);
        assert!(all_wallet_owned);
        policy
            .enforce_inner(
                &SpendingCheckContext {
                    network: NetworkArg::Regtest,
                    is_broadcast: false,
                    spend_sats: Some(spend),
                    fee_sats: Some(split_analysis.fee_sats),
                    fee_rate_sat_vb: split_analysis.fee_rate_sat_vb,
                    recipients: &recipients,
                    touches_protected_assets: touches,
                },
                all_wallet_owned,
            )
            .expect("pure wallet-internal split must pass allowed_recipients");

        // OP_RETURN-only tx with no wallet outputs must still fail allowed_recipients!
        let op_return_only = AnalysisResult {
            outputs: vec![OutputInfo {
                vout: 0,
                value: 0,
                script_pubkey: "6a".to_string(),
                address: None,
                is_change: false,
                inscriptions: vec![],
                runes: vec![],
                rare_sats: vec![],
                is_op_return: true,
                is_dust: false,
            }],
            ..split_analysis
        };
        let (op_spend, op_recipients, op_touches) =
            extract_analysis_spending_facts(&op_return_only, false);
        let op_wallet_owned = is_pure_wallet_internal_tx(&op_return_only, op_spend, &op_recipients);
        assert!(!op_wallet_owned);
        let err = policy
            .enforce_inner(
                &SpendingCheckContext {
                    network: NetworkArg::Regtest,
                    is_broadcast: false,
                    spend_sats: Some(op_spend),
                    fee_sats: Some(op_return_only.fee_sats),
                    fee_rate_sat_vb: op_return_only.fee_rate_sat_vb,
                    recipients: &op_recipients,
                    touches_protected_assets: op_touches,
                },
                op_wallet_owned,
            )
            .expect_err("OP_RETURN-only tx must still fail allowed_recipients");
        assert_eq!(err.code(), "spending_policy_blocked");
    }
}
