use crate::cli::{Cli, RuneAction, RuneArgs};
use crate::commands::psbt::{compute_psbt_sha256, derive_psbt_policy, enforce_policy_mode};
use crate::error::AppError;
use crate::output::CommandOutput;
use crate::policy::{enforce_policy_for_analysis, load_effective_policy, SpendingCheckContext};
use crate::utils::maybe_write_text;
use crate::wallet_service::{map_zinc_error, sync_and_reconcile_live};
use crate::{load_wallet_session, persist_wallet_session, service_config};
use serde::{Deserialize, Serialize};
use zinc_core::ordinals::types::{RuneBalance, RuneBalanceDisplay};
use zinc_core::CreateRuneTransferRequest;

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
        RuneAction::Send {
            rune,
            to,
            amount,
            fee_rate,
            out_file,
            dry_run,
        } => {
            if rune.trim().is_empty() {
                return Err(AppError::Invalid("--rune cannot be empty".to_string()));
            }
            if to.trim().is_empty() {
                return Err(AppError::Invalid("--to cannot be empty".to_string()));
            }
            if amount.trim().is_empty() {
                return Err(AppError::Invalid("--amount cannot be empty".to_string()));
            }
            if !fee_rate.is_finite() || *fee_rate <= 0.0 {
                return Err(AppError::Invalid(
                    "--fee-rate must be a finite number greater than 0".to_string(),
                ));
            }

            let mut session = load_wallet_session(cli)?;
            session.require_seed_mode()?;

            // Pre-flight spending guardrail check (never bypassed by --policy-mode warn).
            let svc = service_config(cli);
            let loaded_policy = load_effective_policy(&svc)?;
            if loaded_policy.effective.has_any_constraint() {
                let recipients = vec![to.clone()];
                loaded_policy.effective.enforce(&SpendingCheckContext {
                    network: session.profile.network,
                    is_broadcast: false,
                    spend_sats: None,
                    fee_sats: None,
                    fee_rate_sat_vb: Some(*fee_rate),
                    recipients: &recipients,
                    touches_protected_assets: true,
                })?;
            }

            // Fail-closed live Esplora + Ord reconciliation before building Rune transfer.
            sync_and_reconcile_live(&mut session, cli.network_timeout_secs, cli.network_retries)
                .await?;

            let (canonical_rune_id, divisibility) = resolve_rune_identifier(&session.wallet, rune)?;
            let raw_amount = parse_rune_amount(amount, divisibility)?;

            let request = CreateRuneTransferRequest {
                rune_id: canonical_rune_id.clone(),
                amount: raw_amount.to_string(),
                recipient: to.clone(),
                fee_rate_sat_vb: *fee_rate,
                postage_sats: None,
            };

            let transfer = session
                .wallet
                .create_rune_transfer(&request)
                .map_err(map_zinc_error)?;

            // Enforce full spending guardrails against exact built fee/spend/outputs.
            enforce_policy_for_analysis(
                &svc,
                session.profile.network,
                &transfer.analysis,
                false,
                Some(*fee_rate),
                true,
            )?;

            // Ordinal / Rune Shield policy derivation & strict-mode enforcement.
            let policy = derive_psbt_policy(&transfer.analysis);
            enforce_policy_mode(cli, &policy)?;

            let analysis_value = serde_json::to_value(&transfer.analysis).map_err(|e| {
                AppError::Internal(format!("failed to serialize rune transfer analysis: {e}"))
            })?;
            let intent_value = serde_json::to_value(&transfer.intent).map_err(|e| {
                AppError::Internal(format!("failed to serialize rune transfer intent: {e}"))
            })?;
            let psbt_sha256 = compute_psbt_sha256(&transfer.psbt);

            if !*dry_run {
                if let Some(path) = out_file {
                    maybe_write_text(Some(&path.display().to_string()), &transfer.psbt)?;
                }
                persist_wallet_session(&mut session)?;
            }

            Ok(CommandOutput::RuneSend {
                psbt: transfer.psbt,
                psbt_sha256,
                dry_run: *dry_run,
                safe_to_send: policy.safe_to_send,
                inscription_risk: policy.inscription_risk.to_string(),
                policy_reasons: policy.policy_reasons,
                analysis: analysis_value,
                rune_id: canonical_rune_id,
                amount: raw_amount.to_string(),
                fee_sats: transfer.fee_sats,
                vsize: transfer.vsize,
                postage_sats: transfer.postage_sats,
                intent: intent_value,
            })
        }
    }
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
        let div = wallet
            .rune_info(trimmed)
            .map(|i| i.divisibility)
            .or_else(|| {
                wallet
                    .rune_balances()
                    .iter()
                    .find(|b| b.id.as_deref() == Some(trimmed))
                    .and_then(|b| b.divisibility)
            });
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
