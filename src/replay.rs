//! Shared CLI/MCP replay under the profile lock. Snapshot sources before hashing:
//! a changed file or stdin stream must never retrieve another operation's result.
use crate::cli::{Cli, Command, PsbtAction, RuneAction, SaleAction, WalletAction};
use crate::error::AppError;
use crate::output::{AgentPresenter, CommandOutput, Presenter};
use crate::utils::{resolve_psbt_source, sha256_hex};
use crate::{
    attach_idempotency_metadata, dispatch_locked, idempotency_store_path, load_idempotency_store,
    now_unix_ms, redact_idempotency_secrets, save_idempotency_store, IdempotencyEntry,
};
use serde_json::{json, Value};

fn freeze(cli: &mut Cli) -> Result<&'static str, AppError> {
    let password_stdin = cli.password_stdin;
    let source = |raw: &mut Option<String>,
                  file: &mut Option<std::path::PathBuf>,
                  stdin: &mut bool|
     -> Result<(), AppError> {
        if password_stdin && *stdin {
            return Err(AppError::Invalid(
                "password and PSBT cannot share stdin".into(),
            ));
        }
        *raw = Some(
            resolve_psbt_source(raw.as_deref(), file.as_deref(), *stdin)?
                .trim()
                .to_owned(),
        );
        *file = None;
        *stdin = false;
        Ok(())
    };
    Ok(match &mut cli.command {
        Command::Psbt(a) => match &mut a.action {
            PsbtAction::Create { .. } => "psbt create",
            PsbtAction::Sign {
                psbt,
                psbt_file,
                psbt_stdin,
                ..
            } => {
                source(psbt, psbt_file, psbt_stdin)?;
                "psbt sign"
            }
            PsbtAction::Broadcast {
                psbt,
                psbt_file,
                psbt_stdin,
                ..
            } => {
                source(psbt, psbt_file, psbt_stdin)?;
                "psbt broadcast"
            }
            PsbtAction::SignBatch {
                batch,
                batch_file,
                batch_stdin,
                ..
            } => {
                if password_stdin && *batch_stdin {
                    return Err(AppError::Invalid(
                        "password and batch cannot share stdin".into(),
                    ));
                }
                *batch = Some(crate::commands::psbt::resolve_batch_json_source(
                    batch.as_deref(),
                    batch_file.as_deref(),
                    *batch_stdin,
                )?);
                *batch_file = None;
                *batch_stdin = false;
                "psbt sign-batch"
            }
            PsbtAction::Analyze { .. } => unreachable!(),
        },
        Command::Sale(a) => {
            if let SaleAction::Authorize {
                psbt,
                psbt_file,
                psbt_stdin,
                parent_psbt,
                parent_psbt_file,
                ..
            } = &mut a.action
            {
                source(psbt, psbt_file, psbt_stdin)?;
                if parent_psbt_file.is_some() {
                    source(parent_psbt, parent_psbt_file, &mut false)?;
                }
            }
            "sale authorize"
        }
        Command::Rune(a) => match &mut a.action {
            RuneAction::SendBatch { batch, file, .. } => {
                *batch = Some(crate::commands::rune::batch_source(
                    batch.as_deref(),
                    file.as_deref(),
                )?);
                *file = None;
                "rune send-batch"
            }
            _ => "rune send",
        },
        Command::Transfer(args) => match &mut args.action {
            crate::transfer::TransferAction::Plan { request, file, .. } => {
                *request = Some(
                    crate::transfer::request_json(request.as_deref(), file.as_deref())?.to_string(),
                );
                *file = None;
                "transfer plan"
            }
            crate::transfer::TransferAction::Execute { .. } => "transfer execute",
            crate::transfer::TransferAction::Approve { .. } => "transfer approve",
            crate::transfer::TransferAction::Cancel { .. } => "transfer cancel",
        },
        Command::Wallet(a) => match a.action {
            WalletAction::Init { .. } => "wallet init",
            WalletAction::Import { .. } => "wallet import",
            _ => "wallet migrate",
        },
        Command::Account(_) => "account use",
        Command::Address(_) => "address",
        Command::Snapshot(_) => "snapshot",
        Command::Setup(_) => "setup",
        Command::Config(_) => "config",
        Command::Scenario(_) => "scenario",
        Command::Sync(_) => "sync",
        Command::Grant(_) => "grant",
        _ => return Err(AppError::Invalid("unsupported idempotent operation".into())),
    })
}

pub(super) async fn run(cli: &Cli) -> Result<CommandOutput, AppError> {
    let key = cli.idempotency_key.as_deref().unwrap_or_default().trim();
    if key.is_empty() || key.len() > 256 {
        return Err(AppError::Invalid(
            "idempotency key must contain 1..256 bytes".into(),
        ));
    }
    let mut cli = cli.clone();
    let name = freeze(&mut cli)?;
    let path = idempotency_store_path(&cli)?;
    let mut store = load_idempotency_store(&path)?;
    let scope = match &cli.command {
        Command::Wallet(_) | Command::Config(_) | Command::Setup(_) | Command::Scenario(_) => {
            String::new()
        }
        _ => {
            let profile = crate::read_profile(&crate::profile_path(&cli)?)?;
            crate::transfer::wallet_scope(&profile, !matches!(cli.command, Command::Account(_)))
        }
    };
    let fingerprint = fingerprint(&cli, &scope);
    if let Some(entry) = store.entries.get(key) {
        if entry.fingerprint != fingerprint || entry.command != name {
            return Err(AppError::Invalid(
                "idempotency key was already used for a different command payload or wallet".into(),
            ));
        }
        if entry.value.is_null() {
            return Err(AppError::Policy("operation outcome unknown, reconcile the stored operation or transaction before retrying".into()));
        }
        return Ok(CommandOutput::Generic(attach_idempotency_metadata(
            entry.value.clone(),
            key,
            true,
            entry.recorded_at_unix_ms,
        )));
    }
    let entry = IdempotencyEntry {
        command: name.into(),
        fingerprint,
        value: Value::Null,
        recorded_at_unix_ms: now_unix_ms(),
    };
    store.entries.insert(key.into(), entry);
    save_idempotency_store(&path, &store)?;
    let output = match Box::pin(dispatch_locked(&cli)).await {
        Ok(value) => value,
        Err(e) => {
            // A transport error may occur *after* submission. Never automatically repeat a broadcast.
            if !(matches!(name, "psbt broadcast" | "transfer execute")
                && matches!(
                    &e,
                    AppError::Network(_)
                        | AppError::Backend { .. }
                        | AppError::Io(_)
                        | AppError::Config(_)
                ))
            {
                store.entries.remove(key);
                save_idempotency_store(&path, &store)?;
            }
            return Err(e);
        }
    };
    let value: Value = serde_json::from_str(&AgentPresenter::new().render(&output))
        .map_err(|e| AppError::Internal(format!("cannot serialize operation receipt: {e}")))?;
    let timestamp = now_unix_ms();
    if let Some(entry) = store.entries.get_mut(key) {
        entry.value = if value.is_null() {
            json!({})
        } else {
            redact_idempotency_secrets(name, &value)
        };
        entry.recorded_at_unix_ms = timestamp;
    }
    save_idempotency_store(&path, &store)?;
    Ok(CommandOutput::Generic(attach_idempotency_metadata(
        value, key, false, timestamp,
    )))
}

pub(super) fn fingerprint(cli: &Cli, scope: &str) -> String {
    sha256_hex(
        format!(
            "v2|{scope}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}",
            cli.command,
            cli.effective_policy_mode(),
            cli.network,
            cli.scheme,
            cli.payment_address_type,
            cli.esplora_url,
            cli.ord_url
        )
        .as_bytes(),
    )
}
