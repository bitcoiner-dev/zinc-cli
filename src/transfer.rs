//! Durable, profile-locked transfer plans. Only unsigned bytes are stored.
//! Authority comes from the isolated local operator or a bounded grant, never an ID.
mod budget;
mod build;
mod receipt;
pub use budget::{grant, GrantAction, GrantArgs};

use crate::cli::{Cli, Command, PolicyMode, PsbtAction, SaleAction};
use crate::error::AppError;
use crate::output::CommandOutput;
use crate::policy::load_effective_policy;
use crate::utils::sha256_hex;
use crate::wallet_service::sync_and_reconcile_live;
use crate::{
    load_wallet_session, now_unix, persist_wallet_session, profile_path, read_profile,
    service_config, Profile,
};
use clap::{Parser, Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

fn reserved_error() -> AppError {
    AppError::Transfer {
        code: "input_reserved",
        message: "another transfer holds this input",
        hint: "Use operation list to locate the reservation. Wait for settlement or cancel an unused unsigned plan.",
    }
}

#[derive(Clone, Debug, Parser)]
pub struct TransferArgs {
    #[command(subcommand)]
    pub action: TransferAction,
}
#[derive(Clone, Debug, Subcommand)]
pub enum TransferAction {
    /// Build, verify and reserve unsigned inputs. Never signs.
    Plan {
        #[arg(long, value_enum)]
        kind: Kind,
        /// Strict JSON object for this kind, using explicit Rune units.
        #[arg(long, conflicts_with = "file", required_unless_present = "file")]
        request: Option<String>,
        #[arg(long)]
        file: Option<PathBuf>,
        #[arg(long,default_value_t=600,value_parser=clap::value_parser!(u64).range(1..=86400))]
        ttl_secs: u64,
    },
    /// Local operator approval for exactly the reviewed plan. Unavailable over MCP.
    Approve {
        #[arg(long)]
        plan_id: String,
        #[arg(long)]
        review_hash: String,
    },
    /// Sign a previously approved or delegated transfer, submitting unless --sign-only.
    Execute {
        #[arg(long)]
        plan_id: String,
        #[arg(long)]
        sign_only: bool,
    },
    /// Release an unsigned reservation. Does not revoke signatures.
    Cancel {
        #[arg(long)]
        plan_id: String,
    },
}
#[derive(Clone, Debug, Parser)]
pub struct OperationArgs {
    #[command(subcommand)]
    pub action: OperationAction,
}
#[derive(Clone, Debug, Subcommand)]
pub enum OperationAction {
    /// Read the local receipt or reconcile its exact transaction and indexed outputs.
    Status {
        #[arg(long)]
        plan_id: String,
        #[arg(long)]
        refresh: bool,
    },
    /// List recent operations without unsigned transaction bytes.
    List {
        #[arg(long, default_value_t = 25)]
        limit: usize,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    Btc,
    Rune,
    RuneBatch,
    Inscription,
    Salvage,
    Extract,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum State {
    Planned,
    Approved,
    Cancelled,
    Signed,
    Submitting,
    Unknown,
    Accepted,
    Confirmed,
    Conflicted,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Review {
    plan_id: String,
    kind: Kind,
    profile: String,
    account_index: u32,
    network: String,
    wallet_scope: String,
    policy_hash: String,
    created_at_unix: u64,
    expires_at_unix: u64,
    inputs: Vec<String>,
    outputs: Vec<Value>,
    fee_sats: u64,
    intent: Value,
    psbt: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    review: Review,
    review_hash: String,
    state: State,
    txid: Option<String>,
    released_at: Option<u64>,
    conflict_txid: Option<String>,
    indexed: Option<bool>,
}
impl Record {
    fn unsigned(&self) -> bool {
        matches!(self.state, State::Approved | State::Planned)
    }
    fn expired(&self) -> bool {
        self.unsigned() && self.review.expires_at_unix <= now_unix()
    }
    fn reserved(&self) -> bool {
        !self.expired() && !matches!(self.state, State::Cancelled | State::Confirmed)
    }
    fn view(&self) -> Value {
        let r = &self.review;
        let mut result = json!({
            "plan_id":r.plan_id,"kind":r.kind,"profile":r.profile,"account_index":r.account_index,
            "network":r.network,"created_at_unix":r.created_at_unix,"expires_at_unix":r.expires_at_unix,
            "review_hash":self.review_hash,"policy_hash":r.policy_hash,"state":self.state,"inputs":r.inputs,"outputs":r.outputs,
            "fee_sats":r.fee_sats,"intent":r.intent,"txid":self.txid,"conflict_txid":self.conflict_txid,
            "assets_match_index":self.indexed,"psbt_sha256":crate::commands::psbt::compute_psbt_sha256(&r.psbt),
            "next_action":match self.state{
                State::Planned=>"review_or_execute_with_grant",
                State::Approved=>"execute",
                State::Cancelled=>"none",
                State::Confirmed if self.indexed==Some(true)=>"none",
                State::Conflicted=>"review_conflict",
                State::Confirmed if self.indexed==Some(false)=>"review_asset_mismatch",
                _=>"refresh_status"
            }
        });
        if self.expired() {
            result["state"] = json!("expired");
            result["next_action"] = json!("replan");
        }
        result
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    records: BTreeMap<String, Record>,
    grant: Option<budget::Grant>,
}

fn encode<T: Serialize>(value: &T) -> Result<Vec<u8>, AppError> {
    serde_json::to_vec(value).map_err(|e| AppError::Internal(e.to_string()))
}
fn hash<T: Serialize>(value: &T) -> Result<String, AppError> {
    Ok(sha256_hex(&encode(value)?))
}
pub(crate) fn wallet_scope(p: &Profile, account: bool) -> String {
    // Fingerprint stable encrypted profile identity, never persist the source material here.
    sha256_hex(
        format!(
            "{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}",
            p.network,
            p.scheme,
            p.payment_address_type,
            p.encrypted_mnemonic,
            p.taproot_xpub,
            p.payment_xpub,
            p.watch_address,
            account.then_some(p.account_index)
        )
        .as_bytes(),
    )
}

fn policy_hash(cli: &Cli) -> Result<String, AppError> {
    let effective = load_effective_policy(&service_config(cli))?.effective;
    hash(&effective)
}

impl Journal {
    fn load(cli: &Cli) -> Result<Self, AppError> {
        let path = profile_path(cli)?.with_extension("operations.json");
        match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|e| AppError::Config(format!("invalid operations journal: {e}"))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(AppError::Io(e.to_string())),
        }
    }
    fn save(&self, cli: &Cli) -> Result<(), AppError> {
        let path = profile_path(cli)?.with_extension("operations.json");
        crate::write_bytes_atomic(&path, &encode(self)?, "operations journal")?;
        #[cfg(unix)]
        if let Some(parent) = path.parent() {
            std::fs::File::open(parent)
                .and_then(|f| f.sync_all())
                .map_err(|e| AppError::Io(format!("journal sync failed: {e}")))?;
        }
        Ok(())
    }
    fn find(&self, cli: &Cli, id: &str) -> Result<Record, AppError> {
        let r = self
            .records
            .get(id)
            .ok_or_else(|| AppError::NotFound("unknown transfer plan".into()))?;
        let profile = read_profile(&profile_path(cli)?)?;
        if r.review.plan_id != id
            || hash(&r.review)? != r.review_hash
            || r.review.wallet_scope != wallet_scope(&profile, true)
            || r.review.profile != service_config(cli).profile
        {
            return Err(AppError::Policy(
                "plan does not match the reviewed payload, wallet or active account".into(),
            ));
        }
        Ok(r.clone())
    }
    fn store(&mut self, cli: &Cli, r: &Record) -> Result<(), AppError> {
        self.records.insert(r.review.plan_id.clone(), r.clone());
        self.save(cli)
    }
}

pub(super) fn request_json(request: Option<&str>, file: Option<&Path>) -> Result<Value, AppError> {
    let raw = match (request, file) {
        (Some(raw), None) => raw.to_string(),
        (None, Some(path)) => {
            use std::io::Read;
            let mut text = String::new();
            std::fs::File::open(path)
                .and_then(|file| file.take(65_537).read_to_string(&mut text))
                .map_err(|e| AppError::Io(e.to_string()))?;
            text
        }
        _ => {
            return Err(AppError::Invalid(
                "provide exactly one of --request or --file".into(),
            ))
        }
    };
    if raw.len() > 65_536 {
        return Err(AppError::Invalid("request exceeds 65536 bytes".into()));
    }
    crate::request::parse(&raw)
        .map_err(|e| AppError::Invalid(format!("invalid transfer request: {e}")))
}

pub(crate) fn guard_direct_signing(cli: &Cli) -> Result<(), AppError> {
    let direct = match &cli.command {
        Command::Psbt(a) => matches!(
            a.action,
            PsbtAction::Sign { dry_run: false, .. }
                | PsbtAction::SignBatch { dry_run: false, .. }
                | PsbtAction::Broadcast { dry_run: false, .. }
        ),
        Command::Sale(a) => matches!(a.action, SaleAction::Authorize { dry_run: false, .. }),
        Command::Message(a) => matches!(a.action, crate::cli::MessageAction::Sign { .. }),
        _ => false,
    };
    if direct {
        let j = Journal::load(cli)?;
        if j.grant.is_some() {
            return Err(AppError::Policy("a delegated profile must use transfer execute, revoke the grant before direct signing".into()));
        }
    }
    Ok(())
}

pub async fn run(cli: &Cli, args: &TransferArgs) -> Result<CommandOutput, AppError> {
    let mut strict = cli.clone();
    strict.policy_mode = Some(PolicyMode::Strict);
    let cli = &strict;
    let mut j = Journal::load(cli)?;
    let receipt = match &args.action {
        TransferAction::Plan {
            kind,
            request,
            file,
            ttl_secs,
        } => {
            let raw = request_json(request.as_deref(), file.as_deref())?;
            let review = Box::pin(build::prepare(cli, *kind, raw, *ttl_secs)).await?;
            if j.records.values().any(|r| {
                r.reserved()
                    && r.review.network == review.network
                    && r.review.inputs.iter().any(|i| review.inputs.contains(i))
            }) {
                return Err(reserved_error());
            }
            let r = Record {
                review_hash: hash(&review)?,
                review,
                state: State::Planned,
                txid: None,
                released_at: None,
                conflict_txid: None,
                indexed: None,
            };
            if j.grant.is_some() {
                j.authorize(&r, false)?;
            }
            j.store(cli, &r)?;
            r
        }
        TransferAction::Approve {
            plan_id,
            review_hash,
        } => {
            let mut r = j.find(cli, plan_id)?;
            if !r.unsigned()
                || r.expired()
                || r.review_hash != *review_hash
                || policy_hash(cli)? != r.review.policy_hash
            {
                return Err(AppError::Policy(
                    "approval requires an active plan with matching review hash and policy".into(),
                ));
            }
            r.state = State::Approved;
            j.store(cli, &r)?;
            r
        }
        TransferAction::Cancel { plan_id } => {
            let mut r = j.find(cli, plan_id)?;
            if !r.unsigned() && r.state != State::Cancelled {
                return Err(AppError::Policy(
                    "cannot cancel after releasing a signature or attempting submission".into(),
                ));
            }
            r.state = State::Cancelled;
            j.store(cli, &r)?;
            r
        }
        TransferAction::Execute { plan_id, sign_only } => {
            let r = j.find(cli, plan_id)?;
            return Box::pin(execute(cli, &mut j, r, *sign_only)).await;
        }
    };
    Ok(CommandOutput::Generic(receipt.view()))
}

fn check_inputs(wallet: &zinc_core::ZincWallet, p: &Review) -> Result<(), AppError> {
    let current = wallet.list_utxos();
    if p.inputs.iter().any(|i| {
        !current
            .iter()
            .any(|u| u.confirmed && *i == format!("{}:{}", u.txid, u.vout))
    }) {
        return Err(AppError::Policy(
            "a reserved input is spent, unconfirmed or missing".into(),
        ));
    }
    Ok(())
}

async fn execute(
    cli: &Cli,
    j: &mut Journal,
    mut r: Record,
    sign_only: bool,
) -> Result<CommandOutput, AppError> {
    if r.expired() || r.state == State::Cancelled {
        return Err(AppError::Policy(
            "plan expired or cancelled, review a new plan".into(),
        ));
    }
    if !r.unsigned() {
        return Ok(CommandOutput::Generic(r.view()));
    }
    j.authorize(&r, sign_only)?;
    if policy_hash(cli)? != r.review.policy_hash {
        return Err(AppError::Policy(
            "spending policy changed, review a new plan".into(),
        ));
    }
    let mut session = load_wallet_session(cli)?;
    session.require_seed_mode()?;
    sync_and_reconcile_live(&mut session, cli.network_timeout_secs, cli.network_retries).await?;
    crate::commands::utxo::ensure_verified(&session.wallet)?;
    let p = &r.review;
    let verified = build::verify(cli, &session.wallet, p.kind, &p.psbt, &p.intent, !sign_only)?;
    build::compare(p, &verified)?;
    check_inputs(&session.wallet, p)?;
    j.authorize(&r, sign_only)?;
    let signed = build::sign(&mut session.wallet, p)?;
    let parsed = build::decode(&signed)?;
    if parsed.unsigned_tx != build::decode(&p.psbt)?.unsigned_tx
        || parsed
            .inputs
            .iter()
            .any(|input| input.final_script_witness.is_none() && input.final_script_sig.is_none())
    {
        return Err(AppError::Policy(
            "signed transaction changed or is incomplete".into(),
        ));
    }
    let tx = parsed
        .extract_tx()
        .map_err(|e| AppError::Policy(e.to_string()))?;
    if !sign_only {
        // The signed bytes have never left this process. Recheck current
        // ownership and policy on the exact approved unsigned transaction.
        sync_and_reconcile_live(&mut session, cli.network_timeout_secs, cli.network_retries)
            .await?;
        crate::commands::utxo::ensure_verified(&session.wallet)?;
        check_inputs(&session.wallet, p)?;
        build::compare(
            p,
            &build::verify(cli, &session.wallet, p.kind, &p.psbt, &p.intent, true)?,
        )?;
    }
    if policy_hash(cli)? != p.policy_hash || r.expired() {
        return Err(AppError::Policy(
            "plan or policy changed during signing".into(),
        ));
    }
    j.authorize(&r, sign_only)?;
    persist_wallet_session(&mut session)?;
    let txid = tx.compute_txid().to_string();
    r.txid = Some(txid.clone());
    r.released_at = Some(now_unix());
    r.state = if sign_only {
        State::Signed
    } else {
        State::Submitting
    };
    // Write ahead of any irreversible effect. A crash here requires reconciliation by txid.
    j.store(cli, &r)?;
    if sign_only {
        let stripped = crate::commands::psbt::strip_wallet_derivation_metadata(
            &signed,
            &session.wallet,
            None,
        )?;
        let mut result = r.view();
        result["psbt"] = json!(stripped);
        return Ok(CommandOutput::Generic(result));
    }
    let outcome = tokio::time::timeout(
        Duration::from_secs(cli.network_timeout_secs),
        session
            .wallet
            .broadcast(&signed, &session.runtime_esplora_url),
    )
    .await;
    match outcome {
        Ok(Ok(id)) if id == txid => r.state = State::Accepted,
        _ => r.state = State::Unknown,
    }
    j.store(cli, &r)?;
    Ok(CommandOutput::Generic(r.view()))
}

pub async fn status(cli: &Cli, args: &OperationArgs) -> Result<CommandOutput, AppError> {
    let mut j = Journal::load(cli)?;
    match &args.action {
        OperationAction::Status { plan_id, refresh } => {
            let mut r = j.find(cli, plan_id)?;
            if *refresh && r.txid.is_some() {
                receipt::refresh(cli, &mut r).await?;
                j.store(cli, &r)?;
            }
            Ok(CommandOutput::Generic(r.view()))
        }
        OperationAction::List { limit } => {
            if !(1..=250).contains(limit) {
                return Err(AppError::Invalid("limit must be 1..250".into()));
            }
            let scope = wallet_scope(&read_profile(&profile_path(cli)?)?, true);
            let mut rows: Vec<_> = j
                .records
                .values()
                .filter(|r| r.review.wallet_scope == scope)
                .collect();
            rows.sort_by_key(|r| std::cmp::Reverse(r.review.created_at_unix));
            Ok(CommandOutput::Generic(
                json!({"operations":rows.into_iter().take(*limit).map(Record::view).collect::<Vec<_>>()}),
            ))
        }
    }
}

/// Account for reservations in every direct signing route, including batches.
pub(crate) fn reserved_inputs(cli: &Cli) -> Result<std::collections::BTreeSet<String>, AppError> {
    Ok(Journal::load(cli)?
        .records
        .into_values()
        .filter(Record::reserved)
        .flat_map(|r| r.review.inputs)
        .collect())
}

pub(crate) fn check_reservations(cli: &Cli, source: &str) -> Result<(), AppError> {
    let reserved = reserved_inputs(cli)?;
    if !reserved.is_empty()
        && build::decode(source)?
            .unsigned_tx
            .input
            .iter()
            .any(|i| reserved.contains(&i.previous_output.to_string()))
    {
        return Err(reserved_error());
    }
    Ok(())
}
