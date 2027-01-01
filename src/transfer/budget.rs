//! Rolling limits are charged to the wallet account, across grant renewals.
//! Unsigned plans reserve capacity. Released transactions retain their charge
//! even if no response was received.
use super::{wallet_scope, Journal, Kind, Record, State};
use crate::{
    cli::Cli, error::AppError, now_unix, output::CommandOutput, profile_path, read_profile,
};
use bitcoin::Address;
use clap::{Parser, Subcommand};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::str::FromStr;

#[derive(Clone, Debug, Parser)]
pub struct GrantArgs {
    #[command(subcommand)]
    pub action: GrantAction,
}
#[derive(Clone, Debug, Subcommand)]
pub enum GrantAction {
    /// Allow only the specified recipients and rolling 24-hour amounts on this account.
    Set {
        #[arg(long, required = true)]
        recipient: Vec<String>,
        /// Sum of BTC payments and all recipient postage, excluding miner fees.
        #[arg(long)]
        max_sats_24h: u64,
        #[arg(long)]
        max_fees_24h: u64,
        /// Repeat ID=raw_units for each allowed Rune. All others are blocked.
        #[arg(long)]
        rune_limit: Vec<String>,
        /// Explicitly allow ordinary BTC transfers in addition to postage.
        #[arg(long)]
        allow_btc: bool,
        /// Permit exporting a finalized signed PSBT instead of submitting locally.
        #[arg(long)]
        allow_sign_only: bool,
        #[arg(long,value_parser=clap::value_parser!(u64).range(1..=2592000))]
        expires_in_secs: u64,
    },
    /// Inspect current authority and reservations.
    Show,
    /// Revoke the grant and cancel its unsigned plans.
    Revoke,
}
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Grant {
    scope: String,
    recipients: BTreeSet<String>,
    max_sats_24h: u64,
    max_fees_24h: u64,
    rune_limits: BTreeMap<String, String>,
    allow_btc: bool,
    allow_sign_only: bool,
    expires_at_unix: u64,
}

#[derive(Default, Debug)]
struct Usage {
    sats: u64,
    fees: u64,
    runes: BTreeMap<String, u128>,
}
fn denied(message: &str) -> AppError {
    AppError::spending_policy(format!("delegated transfer: {message}"))
}
impl Usage {
    fn charge(&mut self, r: &Record) -> Result<(), AppError> {
        let p = &r.review;
        self.fees = self
            .fees
            .checked_add(p.fee_sats)
            .ok_or_else(|| denied("fee overflow"))?;
        let recipient = p.intent["recipient"].as_str();
        for out in &p.outputs {
            if out["change"] == true && out["address"].as_str() != recipient {
                continue;
            }
            self.sats = self
                .sats
                .checked_add(
                    out["value_sats"]
                        .as_u64()
                        .ok_or_else(|| denied("unknown output value"))?,
                )
                .ok_or_else(|| denied("amount overflow"))?;
        }
        let amounts = match p.kind {
            Kind::Rune => std::slice::from_ref(&p.intent),
            Kind::RuneBatch => p.intent["transfers"]
                .as_array()
                .ok_or_else(|| denied("unknown Rune batch"))?
                .as_slice(),
            _ => &[],
        };
        for item in amounts {
            let id = item["runeId"]
                .as_str()
                .ok_or_else(|| denied("missing Rune ID"))?;
            let n = item["amount"]
                .as_str()
                .and_then(|a| a.parse::<u128>().ok())
                .ok_or_else(|| denied("invalid Rune amount"))?;
            let total = self.runes.entry(id.to_owned()).or_default();
            *total = total
                .checked_add(n)
                .ok_or_else(|| denied("Rune overflow"))?;
        }
        Ok(())
    }
    fn view(&self) -> Value {
        let raw: BTreeMap<_, _> = self.runes.iter().map(|(k, v)| (k, v.to_string())).collect();
        json!({"sats":self.sats,"fee_sats":self.fees,"runes_raw":raw})
    }
}

impl Journal {
    fn used(&self, scope: &str, exclude: &str) -> Result<Usage, AppError> {
        let mut u = Usage::default();
        for r in self.records.values() {
            if r.review.wallet_scope != scope || r.review.plan_id == exclude {
                continue;
            }
            if (r.unsigned() && !r.expired())
                || r.released_at
                    .is_some_and(|ts| ts > now_unix().saturating_sub(86400))
            {
                u.charge(r)?;
            }
        }
        Ok(u)
    }
    pub(super) fn authorize(&self, r: &Record, sign_only: bool) -> Result<(), AppError> {
        if r.expired() {
            return Err(denied("plan expired"));
        }
        let Some(g) = &self.grant else {
            if r.state == State::Approved {
                return Ok(());
            }
            return Err(AppError::Transfer{code:"approval_required",message:"operator approval is required",hint:"Ask the operator to inspect this plan in operation status and approve its exact review hash on the signer."});
        };
        if g.scope != r.review.wallet_scope || g.expires_at_unix <= now_unix() {
            return Err(denied("grant expired or wrong account"));
        }
        if sign_only && !g.allow_sign_only {
            return Err(denied("signed PSBT export is disabled"));
        }
        match r.review.kind {
            Kind::Btc if g.allow_btc => {}
            Kind::Rune | Kind::RuneBatch => {}
            _ => return Err(denied("operation is outside this grant")),
        }
        let recipient = r.review.intent["recipient"]
            .as_str()
            .ok_or_else(|| denied("recipient required"))?;
        if !g.recipients.contains(recipient) {
            return Err(denied("recipient not allowed"));
        }
        let mut u = self.used(&g.scope, &r.review.plan_id)?;
        u.charge(r)?;
        if u.sats > g.max_sats_24h || u.fees > g.max_fees_24h {
            return Err(denied("rolling BTC or fee budget exhausted"));
        }
        for (id, n) in u.runes {
            let limit = g
                .rune_limits
                .get(&id)
                .and_then(|s| s.parse::<u128>().ok())
                .unwrap_or(0);
            if n > limit
                && (r.review.intent["runeId"] == id
                    || r.review.intent["transfers"]
                        .as_array()
                        .is_some_and(|items| items.iter().any(|item| item["runeId"] == id)))
            {
                return Err(denied("Rune not allowed or rolling Rune budget exhausted"));
            }
        }
        Ok(())
    }
}
fn limits(specs: &[String]) -> Result<BTreeMap<String, String>, AppError> {
    let mut limits = BTreeMap::new();
    for spec in specs {
        let invalid = || {
            AppError::Invalid(
                "use unique canonical --rune-limit block:tx=positive_raw_units".into(),
            )
        };
        let (id, amount) = spec.split_once('=').ok_or_else(invalid)?;
        let (block, tx) = id.split_once(':').ok_or_else(invalid)?;
        let b = block.parse::<u64>().map_err(|_| invalid())?;
        let t = tx.parse::<u32>().map_err(|_| invalid())?;
        let raw = amount.parse::<u128>().map_err(|_| invalid())?;
        if b == 0
            || raw == 0
            || format!("{b}:{t}={raw}") != *spec
            || limits.insert(id.into(), raw.to_string()).is_some()
        {
            return Err(invalid());
        }
    }
    Ok(limits)
}
pub fn grant(cli: &Cli, args: &GrantArgs) -> Result<CommandOutput, AppError> {
    let profile = read_profile(&profile_path(cli)?)?;
    let scope = wallet_scope(&profile, true);
    let mut j = Journal::load(cli)?;
    match &args.action {
        GrantAction::Set {
            recipient,
            max_sats_24h,
            max_fees_24h,
            rune_limit,
            allow_btc,
            allow_sign_only,
            expires_in_secs,
        } => {
            if !*allow_btc && rune_limit.is_empty() {
                return Err(AppError::Invalid(
                    "specify --allow-btc or at least one --rune-limit".into(),
                ));
            }
            if j.grant.is_some() || j.records.values().any(|r| r.unsigned() && !r.expired()) {
                return Err(denied("revoke prior grant and cancel unsigned reservations before setting a new grant"));
            }
            let mut recipients = BTreeSet::new();
            for raw in recipient {
                let address = Address::from_str(raw)
                    .map_err(|e| AppError::Invalid(e.to_string()))?
                    .require_network(profile.network.into())
                    .map_err(|e| AppError::Invalid(e.to_string()))?;
                recipients.insert(address.to_string());
            }
            j.grant = Some(Grant {
                scope: scope.clone(),
                recipients,
                max_sats_24h: *max_sats_24h,
                max_fees_24h: *max_fees_24h,
                rune_limits: limits(rune_limit)?,
                allow_btc: *allow_btc,
                allow_sign_only: *allow_sign_only,
                expires_at_unix: now_unix() + expires_in_secs,
            });
            j.save(cli)?;
        }
        GrantAction::Revoke => {
            if j.grant.take().is_some() {
                for r in j.records.values_mut().filter(|r| r.unsigned()) {
                    r.state = State::Cancelled;
                }
                j.save(cli)?;
            }
        }
        GrantAction::Show => {}
    }
    let active = j
        .grant
        .as_ref()
        .is_some_and(|g| g.scope == scope && g.expires_at_unix > now_unix());
    Ok(CommandOutput::Generic(
        json!({"grant":j.grant,"active":active,"network":profile.network,"account_index":profile.account_index,"used_and_reserved_24h":j.used(&scope,"")?.view()}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transfer::Review;

    fn plan(id: &str) -> Record {
        Record {
            review: Review {
                plan_id: id.into(),
                kind: Kind::RuneBatch,
                profile: "test".into(),
                network: "regtest".into(),
                account_index: 0,
                wallet_scope: "account".into(),
                policy_hash: String::new(),
                created_at_unix: now_unix(),
                expires_at_unix: now_unix() + 300,
                inputs: vec![],
                outputs: vec![
                    json!({"address":"recipient","value_sats":546,"change":false}),
                    json!({"address":"ours","value_sats":10000,"change":true}),
                ],
                fee_sats: 50,
                intent: json!({"recipient":"recipient","transfers":[
                    {"runeId":"1:1","amount":"9007199254740993"},
                    {"runeId":"2:1","amount":"10"}
                ]}),
                psbt: String::new(),
            },
            review_hash: String::new(),
            state: State::Planned,
            txid: None,
            released_at: None,
            conflict_txid: None,
            indexed: None,
        }
    }

    #[test]
    fn rolling_limits_include_other_reservations_and_releases_once() {
        let pending = plan("first");
        let next = plan("second");
        let mut journal = Journal {
            records: BTreeMap::from([("first".into(), pending), ("second".into(), next.clone())]),
            grant: Some(Grant {
                scope: "account".into(),
                recipients: BTreeSet::from(["recipient".into()]),
                max_sats_24h: 1092,
                max_fees_24h: 100,
                rune_limits: limits(&["1:1=18014398509481986".into(), "2:1=20".into()]).unwrap(),
                allow_btc: false,
                allow_sign_only: false,
                expires_at_unix: now_unix() + 300,
            }),
        };
        assert!(journal.authorize(&next, false).is_ok());
        assert!(journal.authorize(&next, true).is_err());
        journal.grant.as_mut().unwrap().max_sats_24h -= 1;
        assert!(journal.authorize(&next, false).is_err());
        journal.grant.as_mut().unwrap().max_sats_24h += 1;
        journal.grant.as_mut().unwrap().max_fees_24h -= 1;
        assert!(journal.authorize(&next, false).is_err());
        journal.grant.as_mut().unwrap().max_fees_24h += 1;
        journal
            .grant
            .as_mut()
            .unwrap()
            .rune_limits
            .insert("1:1".into(), "18014398509481985".into());
        assert!(journal.authorize(&next, false).is_err());
        let first = journal.records.get_mut("first").unwrap();
        first.state = State::Unknown;
        first.released_at = Some(now_unix());
        assert!(journal.authorize(&next, false).is_err());
        journal.records.get_mut("first").unwrap().released_at = Some(now_unix() - 86_401);
        assert!(journal.authorize(&next, false).is_ok());
        assert!(journal.records["first"].reserved());
        journal.grant.as_mut().unwrap().expires_at_unix = now_unix();
        assert!(journal.authorize(&next, false).is_err());
    }

    #[test]
    fn expired_or_cancelled_plans_free_capacity_and_inputs() {
        let mut expired = plan("old");
        expired.review.expires_at_unix = now_unix();
        let mut cancelled = plan("cancelled");
        cancelled.state = State::Cancelled;
        let j = Journal {
            records: BTreeMap::from([("old".into(), expired), ("cancelled".into(), cancelled)]),
            grant: None,
        };
        assert!(j.records.values().all(|r| !r.reserved()));
        assert_eq!(j.used("account", "").unwrap().sats, 0);
        assert_eq!(j.records["old"].view()["state"], "expired");
        assert!(j.authorize(&j.records["old"], false).is_err());
        assert!(limits(&["1:1=1".into(), "1:1=2".into()]).is_err());
        assert!(limits(&["1:01=1".into()]).is_err());
    }
}
