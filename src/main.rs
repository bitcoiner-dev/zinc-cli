mod cli;
mod commands;
mod config;
mod config_resolver;
mod error;
mod lock;
#[cfg(feature = "mcp")]
mod mcp;
mod network_retry;
mod output;
mod paths;
mod policy;
mod presenter;
mod utils;
mod vault_v3;
mod wallet_service;

use crate::cli::{Cli, Command, PolicyMode};
use crate::config::load_persisted_config;
use crate::error::AppError;
use crate::utils::{env_bool, env_non_empty, sha256_hex};
use clap::parser::ValueSource;
use clap::{CommandFactory, FromArgMatches};
use is_terminal::IsTerminal;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use supports_unicode::{self, Stream};
use zeroize::Zeroizing;

pub use wallet_service::{
    load_wallet_session as svc_load_wallet_session, now_unix,
    persist_wallet_session as svc_persist_wallet_session,
    profile_lock_path as svc_profile_lock_path, profile_path as svc_profile_path,
    read_lock_metadata as svc_read_lock_metadata, read_profile as svc_read_profile,
    snapshot_dir as svc_snapshot_dir, wallet_password as svc_wallet_password,
    write_bytes_atomic as svc_write_bytes_atomic, write_profile as svc_write_profile, LockMetadata,
    Profile, ProfileLock, ServiceConfig, WalletSession,
};

const SCHEMA_VERSION: &str = "1.0";
static CORRELATION_SEQ: AtomicU64 = AtomicU64::new(1);

const GLOBAL_FLAGS: &[&str] = &[
    "--agent",
    "--yes",
    "--password-env",
    "--password-stdin",
    "--vault-key-env",
    "--vault-key-file",
    "--reveal",
    "--data-dir",
    "--profile",
    "--network",
    "--scheme",
    "--payment-address-type",
    "--esplora-url",
    "--ord-url",
    "--ascii",
    "--correlation-id",
    "--log-json",
    "--idempotency-key",
    "--network-timeout-secs",
    "--network-retries",
    "--policy-mode",
];

const COMMAND_LIST: &[&str] = &[
    "setup",
    "config show",
    "config set",
    "config unset",
    "wallet init",
    "wallet import",
    "wallet info",
    "wallet reveal-mnemonic",
    "wallet migrate",
    "sync chain",
    "sync ordinals",
    "address taproot",
    "address payment",
    "balance",
    "utxo list",
    "rune list",
    "rune send",
    "message sign",
    "message verify",
    "policy show",
    "schema",
    "tx list",
    "inscription list",
    "psbt create",
    "psbt analyze",
    "psbt sign",
    "psbt sign-batch",
    "psbt broadcast",
    "sale review",
    "sale authorize",
    "account list",
    "account use",
    "wait tx-confirmed",
    "wait balance",
    "snapshot save",
    "snapshot restore",
    "snapshot list",
    "lock info",
    "lock clear",
    "scenario mine",
    "scenario fund",
    "scenario reset",
    "doctor",
    "version",
];

#[derive(Debug, Default, Clone, Copy)]
#[allow(clippy::struct_excessive_bools)]
struct CliExplicitFlags {
    agent: bool,
    ascii: bool,
    log_json: bool,
    network: bool,
    network_timeout_secs: bool,
    network_retries: bool,
    policy_mode: bool,
}

impl CliExplicitFlags {
    fn from_matches(matches: &clap::ArgMatches) -> Self {
        let is_cli = |id: &str| matches.value_source(id) == Some(ValueSource::CommandLine);
        Self {
            agent: is_cli("agent"),
            ascii: is_cli("ascii"),
            log_json: is_cli("log_json"),
            network: is_cli("network"),
            network_timeout_secs: is_cli("network_timeout_secs"),
            network_retries: is_cli("network_retries"),
            policy_mode: is_cli("policy_mode"),
        }
    }
}

fn exit_with_error(
    err: AppError,
    cli_opt: Option<&Cli>,
    args: &[String],
    is_agent: bool,
    log_json: bool,
    correlation_id: &str,
    started_at_unix_ms: u128,
) -> ! {
    let command_name = infer_command_name_from_args(args);
    let exit_code = err.exit_code();
    let duration_ms = now_unix_ms().saturating_sub(started_at_unix_ms);

    emit_structured_log_line(
        log_json,
        correlation_id,
        &command_name,
        "command_error",
        json!({
            "ok": false,
            "duration_ms": duration_ms,
            "error_type": err.tag(),
            "error_code": err.code(),
            "retryable": err.retryable(),
            "exit_code": exit_code,
            "message": err.to_string(),
        }),
    );

    if is_agent {
        let envelope = if let Some(cli) = cli_opt {
            wrap_envelope(Err(err), cli)
        } else {
            let msg = remap_suggestions(err.to_string());
            json!({
                "ok": false,
                "schema_version": SCHEMA_VERSION,
                "correlation_id": correlation_id,
                "command": command_name,
                "meta": {
                    "started_at_unix_ms": started_at_unix_ms,
                    "duration_ms": duration_ms
                },
                "error": err.to_envelope(Some(msg)),
            })
        };
        println!("{}", serde_json::to_string(&envelope).unwrap());
    } else {
        eprintln!("{:?}", miette::Report::new(err));
    }
    std::process::exit(exit_code);
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let started_at_unix_ms = now_unix_ms();
    let is_agent = args.iter().any(|a| a == "--agent")
        || std::env::var("ZINC_CLI_OUTPUT")
            .map(|v| v.eq_ignore_ascii_case("agent"))
            .unwrap_or(false);
    let preparse_log_json =
        args.iter().any(|a| a == "--log-json") || env_bool("ZINC_CLI_LOG_JSON").unwrap_or(false);
    let preparse_correlation_id =
        resolve_correlation_id_preparse(&args).unwrap_or_else(generate_correlation_id);

    let matches_res = Cli::command().try_get_matches();
    let (cli, explicit) = match matches_res {
        Ok(matches) => {
            let explicit = CliExplicitFlags::from_matches(&matches);
            match Cli::from_arg_matches(&matches) {
                Ok(mut c) => {
                    c.explicit_network = explicit.network;
                    c.started_at_unix_ms = started_at_unix_ms;
                    (c, explicit)
                }
                Err(err) => {
                    if is_agent {
                        emit_clap_agent_error(
                            &err,
                            &args,
                            preparse_log_json,
                            &preparse_correlation_id,
                            started_at_unix_ms,
                        );
                    }
                    err.exit();
                }
            }
        }
        Err(err) => {
            if is_agent {
                emit_clap_agent_error(
                    &err,
                    &args,
                    preparse_log_json,
                    &preparse_correlation_id,
                    started_at_unix_ms,
                );
            }
            err.exit();
        }
    };

    let mut cli = match resolve_effective_cli(cli, explicit) {
        Ok(c) => c,
        Err(err) => {
            exit_with_error(
                err,
                None,
                &args,
                is_agent,
                preparse_log_json,
                &preparse_correlation_id,
                started_at_unix_ms,
            );
        }
    };

    if cli.correlation_id.is_none() {
        cli.correlation_id = Some(preparse_correlation_id.clone());
    }
    if cli.started_at_unix_ms == 0 {
        cli.started_at_unix_ms = started_at_unix_ms;
    }

    let command_name = infer_command_name_from_args(&args);
    let correlation_id = cli
        .correlation_id
        .clone()
        .unwrap_or_else(|| preparse_correlation_id.clone());

    emit_structured_log_line(
        cli.log_json,
        &correlation_id,
        &command_name,
        "command_start",
        json!({
            "agent_mode": cli.agent
        }),
    );

    let replay = match try_replay_idempotent_result(&cli, &command_name) {
        Ok(value) => value,
        Err(err) => {
            exit_with_error(
                err,
                Some(&cli),
                &args,
                cli.agent,
                cli.log_json,
                &correlation_id,
                cli.started_at_unix_ms,
            );
        }
    };

    if let Some(replay) = replay {
        let replay_value = attach_idempotency_metadata(
            replay.value,
            cli.idempotency_key.as_deref().unwrap_or(""),
            true,
            replay.recorded_at_unix_ms,
        );
        emit_structured_log_line(
            cli.log_json,
            &correlation_id,
            &command_name,
            "command_finish",
            json!({
                "ok": true,
                "duration_ms": now_unix_ms().saturating_sub(cli.started_at_unix_ms),
                "idempotency_replayed": true
            }),
        );
        if cli.agent {
            let envelope = wrap_envelope(Ok(replay_value), &cli);
            println!("{}", serde_json::to_string(&envelope).unwrap());
        } else if !replay_value.is_null() && !is_non_json_rendered_command(&cli.command) {
            let output = crate::output::CommandOutput::Generic(replay_value);
            use crate::output::Presenter;
            let presenter = crate::output::HumanPresenter::new(true);
            println!("{}", presenter.render(&output));
        }
        return;
    }

    match Box::pin(run(cli)).await {
        Ok((val, cli_final)) => {
            use crate::output::Presenter;
            let agent_str = crate::output::AgentPresenter::new().render(&val);
            let mut val_json: Value = serde_json::from_str(&agent_str).unwrap_or(Value::Null);
            if is_mutating_command(&cli_final.command)
                && cli_final
                    .idempotency_key
                    .as_ref()
                    .is_some_and(|k| !k.trim().is_empty())
            {
                if let Some(key) = cli_final.idempotency_key.as_deref() {
                    let recorded_at =
                        match record_idempotent_result(&cli_final, &command_name, &val_json) {
                            Ok(ts) => ts,
                            Err(err) => {
                                let cid = cli_final
                                    .correlation_id
                                    .as_deref()
                                    .unwrap_or("unknown")
                                    .to_string();
                                exit_with_error(
                                    err,
                                    Some(&cli_final),
                                    &args,
                                    cli_final.agent,
                                    cli_final.log_json,
                                    &cid,
                                    cli_final.started_at_unix_ms,
                                );
                            }
                        };
                    val_json = attach_idempotency_metadata(val_json, key, false, recorded_at);
                }
            }
            emit_structured_log_line(
                cli_final.log_json,
                cli_final.correlation_id.as_deref().unwrap_or("unknown"),
                &command_name,
                "command_finish",
                json!({
                    "ok": true,
                    "duration_ms": now_unix_ms().saturating_sub(cli_final.started_at_unix_ms),
                    "idempotency_key": cli_final.idempotency_key.as_deref(),
                }),
            );
            if is_mcp_command(&cli_final.command) {
                // MCP server owns stdout exclusively; never emit a trailing CLI envelope.
                return;
            }
            if cli_final.agent {
                let envelope = wrap_envelope(Ok(val_json), &cli_final);
                println!("{}", serde_json::to_string(&envelope).unwrap());
            } else if !is_non_json_rendered_command(&cli_final.command) {
                let presenter = crate::output::HumanPresenter::new(true);
                println!("{}", presenter.render(&val));
            }
        }
        Err(boxed) => {
            let (err, cli_final) = *boxed;
            let cid = cli_final
                .correlation_id
                .as_deref()
                .unwrap_or("unknown")
                .to_string();
            exit_with_error(
                err,
                Some(&cli_final),
                &args,
                cli_final.agent,
                cli_final.log_json,
                &cid,
                cli_final.started_at_unix_ms,
            );
        }
    }
}

fn emit_clap_agent_error(
    err: &clap::Error,
    args: &[String],
    log_json: bool,
    correlation_id: &str,
    started_at_unix_ms: u128,
) -> ! {
    let command = {
        let inferred = infer_command_name_from_args(args);
        if inferred == "unknown" {
            "help".to_string()
        } else {
            inferred
        }
    };

    let is_help = err.kind() == clap::error::ErrorKind::DisplayHelp
        || err.kind() == clap::error::ErrorKind::DisplayVersion;
    let msg = remap_suggestions(err.to_string());
    let duration_ms = now_unix_ms().saturating_sub(started_at_unix_ms);

    emit_structured_log_line(
        log_json,
        correlation_id,
        &command,
        if is_help {
            "command_finish"
        } else {
            "command_error"
        },
        json!({
            "ok": is_help,
            "duration_ms": duration_ms,
            "error_type": if is_help { Value::Null } else { json!("invalid") },
            "exit_code": if is_help { Value::Null } else { json!(2) },
        }),
    );

    let error_value = if is_help {
        Value::Null
    } else {
        serde_json::to_value(AppError::Invalid(msg.clone()).to_envelope(Some(msg.clone())))
            .unwrap_or_else(|_| {
                json!({
                    "exit_code": 2,
                    "type": "invalid",
                    "code": "invalid_input",
                    "retryable": false,
                    "message": msg
                })
            })
    };

    let error_json = json!({
        "ok": is_help,
        "schema_version": SCHEMA_VERSION,
        "correlation_id": correlation_id,
        "command": command,
        "meta": {
            "started_at_unix_ms": started_at_unix_ms,
            "duration_ms": duration_ms
        },
        "error": error_value,
        "help_text": msg,
        "command_list": COMMAND_LIST,
        "global_flags": GLOBAL_FLAGS,
    });
    println!("{}", serde_json::to_string(&error_json).unwrap());
    std::process::exit(if is_help { 0 } else { 2 });
}

/// Resolve effective CLI options following strict precedence:
///   explicit CLI flag > ZINC_CLI_* env var > profile > global config > default
///
/// Profile-scoped settings (`network`, `scheme`, `payment_address_type`, `esplora_url`, `ord_url`)
/// are intentionally NOT copied from global persisted config here so `ConfigResolver` can let the
/// profile take precedence over global config.
fn resolve_effective_cli(mut cli: Cli, explicit: CliExplicitFlags) -> Result<Cli, AppError> {
    let persisted = load_persisted_config()?;

    // 1. Agent mode: CLI > env > default(false)
    if !explicit.agent {
        if let Some(val) = env_non_empty("ZINC_CLI_OUTPUT") {
            if val.eq_ignore_ascii_case("agent") {
                cli.agent = true;
            }
        }
    }
    if cli.agent {
        cli.ascii = true;
    }

    // 2. ASCII mode: CLI > env > persisted > auto-detect
    if !explicit.ascii && !cli.agent {
        if let Some(val) = env_bool("ZINC_CLI_ASCII") {
            cli.ascii = val;
        } else if let Some(val) = persisted.ascii {
            cli.ascii = val;
        }
    }

    // 3. Profile selection / data_dir / password_env: CLI > env > persisted > default
    if cli.profile.is_none() {
        cli.profile = env_non_empty("ZINC_CLI_PROFILE")
            .or(persisted.profile)
            .or_else(|| Some("default".to_string()));
    }
    if cli.data_dir.is_none() {
        cli.data_dir = env_non_empty("ZINC_CLI_DATA_DIR")
            .map(PathBuf::from)
            .or_else(|| persisted.data_dir.as_ref().map(PathBuf::from));
    }
    if cli.password_env.is_none() {
        cli.password_env = env_non_empty("ZINC_CLI_PASSWORD_ENV")
            .or(persisted.password_env)
            .or_else(|| Some("ZINC_WALLET_PASSWORD".to_string()));
    }
    if cli.vault_key_env.is_none() {
        cli.vault_key_env = env_non_empty("ZINC_CLI_VAULT_KEY_ENV");
    }
    if cli.vault_key_file.is_none() {
        cli.vault_key_file = env_non_empty("ZINC_CLI_VAULT_KEY_FILE").map(PathBuf::from);
    }

    // 4. Profile-scoped overrides: ONLY CLI > env here (profile > global config > default handled by ConfigResolver).
    if cli.network.is_none() {
        if let Some(val) = env_non_empty("ZINC_CLI_NETWORK") {
            cli.network = Some(val);
            cli.explicit_network = true;
        }
    } else {
        cli.explicit_network = true;
    }
    if cli.scheme.is_none() {
        cli.scheme = env_non_empty("ZINC_CLI_SCHEME");
    }
    if cli.payment_address_type.is_none() {
        cli.payment_address_type = env_non_empty("ZINC_CLI_PAYMENT_ADDRESS_TYPE")
            .or_else(|| env_non_empty("ZINC_PAYMENT_ADDRESS_TYPE"));
    }
    if cli.esplora_url.is_none() {
        cli.esplora_url = env_non_empty("ZINC_CLI_ESPLORA_URL");
    }
    if cli.ord_url.is_none() {
        cli.ord_url = env_non_empty("ZINC_CLI_ORD_URL");
    }

    // 5. Observability / network / policy flags: CLI > env > default
    if cli.correlation_id.is_none() {
        cli.correlation_id = env_non_empty("ZINC_CLI_CORRELATION_ID");
    }
    if !explicit.log_json {
        if let Some(val) = env_bool("ZINC_CLI_LOG_JSON") {
            cli.log_json = val;
        }
    }
    if cli.idempotency_key.is_none() {
        cli.idempotency_key = env_non_empty("ZINC_CLI_IDEMPOTENCY_KEY");
    }
    if !explicit.network_timeout_secs {
        if let Some(val) = env_non_empty("ZINC_CLI_NETWORK_TIMEOUT_SECS") {
            cli.network_timeout_secs = val.parse::<u64>().map_err(|_| {
                AppError::Invalid("ZINC_CLI_NETWORK_TIMEOUT_SECS must be a valid u64".to_string())
            })?;
        }
    }
    if !explicit.network_retries {
        if let Some(val) = env_non_empty("ZINC_CLI_NETWORK_RETRIES") {
            cli.network_retries = val.parse::<u32>().map_err(|_| {
                AppError::Invalid("ZINC_CLI_NETWORK_RETRIES must be a valid u32".to_string())
            })?;
        }
    }
    if !explicit.policy_mode {
        if let Some(val) = env_non_empty("ZINC_CLI_POLICY_MODE") {
            cli.policy_mode = Some(parse_policy_mode_value(&val, "ZINC_CLI_POLICY_MODE")?);
        }
    }

    if cli.network_timeout_secs == 0 {
        return Err(AppError::Invalid(
            "--network-timeout-secs must be greater than 0".to_string(),
        ));
    }

    if !cli.ascii && !supports_unicode::on(Stream::Stdout) {
        cli.ascii = true;
    }

    Ok(cli)
}

fn wrap_envelope(outcome: Result<Value, AppError>, cli: &Cli) -> Value {
    let args: Vec<String> = std::env::args().collect();
    let command_name = infer_command_name_from_args(&args);
    let correlation_id = cli
        .correlation_id
        .clone()
        .unwrap_or_else(generate_correlation_id);
    let duration_ms = now_unix_ms().saturating_sub(cli.started_at_unix_ms);

    match outcome {
        Ok(mut val) => {
            let mut envelope = json!({
                "ok": true,
                "schema_version": SCHEMA_VERSION,
                "correlation_id": correlation_id,
                "command": command_name,
                "meta": {
                    "started_at_unix_ms": cli.started_at_unix_ms,
                    "duration_ms": duration_ms
                }
            });

            if let Some(obj) = val.as_object_mut() {
                let taken = std::mem::take(obj);
                if let Some(envelope_obj) = envelope.as_object_mut() {
                    for (k, v) in taken {
                        envelope_obj.insert(k, v);
                    }
                }
            } else if !val.is_null() {
                envelope
                    .as_object_mut()
                    .unwrap()
                    .insert("result".to_string(), val);
            }

            envelope
        }
        Err(err) => {
            let msg = remap_suggestions(err.to_string());
            json!({
                "ok": false,
                "schema_version": SCHEMA_VERSION,
                "correlation_id": correlation_id,
                "command": command_name,
                "meta": {
                    "started_at_unix_ms": cli.started_at_unix_ms,
                    "duration_ms": duration_ms
                },
                "error": err.to_envelope(Some(msg)),
            })
        }
    }
}

fn now_unix_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

fn generate_correlation_id() -> String {
    let seq = CORRELATION_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("zinc-{}-{}-{seq}", now_unix_ms(), std::process::id())
}

fn resolve_correlation_id_preparse(args: &[String]) -> Option<String> {
    extract_flag_value(args, "--correlation-id")
        .filter(|s| !s.trim().is_empty())
        .or_else(|| env_non_empty("ZINC_CLI_CORRELATION_ID"))
}

fn extract_flag_value(args: &[String], flag: &str) -> Option<String> {
    for window in args.windows(2) {
        if window[0] == flag {
            return Some(window[1].clone());
        }
    }
    None
}

fn flag_requires_value(flag: &str) -> bool {
    matches!(
        flag,
        "--profile"
            | "-p"
            | "--data-dir"
            | "-d"
            | "--network"
            | "-n"
            | "--scheme"
            | "-s"
            | "--payment-address-type"
            | "--esplora-url"
            | "-e"
            | "--ord-url"
            | "-o"
            | "--password-env"
            | "--vault-key-env"
            | "--vault-key-file"
            | "--correlation-id"
            | "--idempotency-key"
            | "--network-timeout-secs"
            | "--network-retries"
            | "--policy-mode"
    )
}

fn infer_command_name_from_args(args: &[String]) -> String {
    let mut command_parts = Vec::new();
    let mut i = 1;
    while i < args.len() {
        let arg = &args[i];
        if arg.starts_with('-') {
            if flag_requires_value(arg) {
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }

        command_parts.push(arg.clone());
        i += 1;
        if command_parts.len() == 2 {
            break;
        }
    }

    if command_parts.is_empty() {
        "unknown".to_string()
    } else {
        command_parts.join(" ")
    }
}

fn emit_structured_log_line(
    enabled: bool,
    correlation_id: &str,
    command: &str,
    event: &str,
    extra: Value,
) {
    if !enabled {
        return;
    }

    let mut payload = serde_json::Map::new();
    payload.insert("ts_unix_ms".to_string(), json!(now_unix_ms()));
    payload.insert("correlation_id".to_string(), json!(correlation_id));
    payload.insert("command".to_string(), json!(command));
    payload.insert("event".to_string(), json!(event));

    if let Some(obj) = extra.as_object() {
        for (k, v) in obj {
            payload.insert(k.clone(), v.clone());
        }
    } else {
        payload.insert("data".to_string(), extra);
    }

    if let Ok(line) = serde_json::to_string(&Value::Object(payload)) {
        eprintln!("{line}");
    }
}

#[derive(Debug, Serialize, Deserialize, Default)]
struct IdempotencyStore {
    entries: BTreeMap<String, IdempotencyEntry>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
struct IdempotencyEntry {
    command: String,
    fingerprint: String,
    value: Value,
    recorded_at_unix_ms: u128,
}

struct IdempotencyReplay {
    value: Value,
    recorded_at_unix_ms: u128,
}

fn parse_policy_mode_value(value: &str, context: &str) -> Result<PolicyMode, AppError> {
    match value.trim().to_ascii_lowercase().as_str() {
        "warn" => Ok(PolicyMode::Warn),
        "strict" => Ok(PolicyMode::Strict),
        _ => Err(AppError::Invalid(format!(
            "{context} must be one of: warn,strict"
        ))),
    }
}

fn is_mutating_command(command: &Command) -> bool {
    match command {
        Command::Setup(_) | Command::Scenario(_) => true,
        Command::Config(args) => matches!(
            &args.action,
            crate::cli::ConfigAction::Set { .. } | crate::cli::ConfigAction::Unset { .. }
        ),
        Command::Wallet(args) => matches!(
            &args.action,
            crate::cli::WalletAction::Init { .. }
                | crate::cli::WalletAction::Import { .. }
                | crate::cli::WalletAction::Migrate
        ),
        Command::Address(args) => matches!(
            &args.kind,
            crate::cli::AddressKind::Taproot { new: true, .. }
                | crate::cli::AddressKind::Payment { new: true, .. }
        ),
        Command::Psbt(args) => matches!(
            &args.action,
            crate::cli::PsbtAction::Create { dry_run: false, .. }
                | crate::cli::PsbtAction::Sign { dry_run: false, .. }
                | crate::cli::PsbtAction::SignBatch { dry_run: false, .. }
                | crate::cli::PsbtAction::Broadcast { dry_run: false, .. }
        ),
        Command::Sale(args) => matches!(
            &args.action,
            crate::cli::SaleAction::Authorize { dry_run: false, .. }
        ),
        Command::Rune(args) => matches!(
            &args.action,
            crate::cli::RuneAction::Send { dry_run: false, .. }
        ),
        Command::Account(args) => {
            matches!(&args.action, crate::cli::AccountAction::Use { .. })
        }
        Command::Snapshot(args) => matches!(
            &args.action,
            crate::cli::SnapshotAction::Save { .. } | crate::cli::SnapshotAction::Restore { .. }
        ),
        _ => false,
    }
}

/// Stable, cross-version SHA-256 request fingerprint (replaces non-portable DefaultHasher).
fn command_fingerprint(cli: &Cli) -> String {
    let payload = format!(
        "v1|cmd={:?}|profile={:?}|data_dir={:?}",
        cli.command,
        cli.profile,
        cli.data_dir.as_ref().map(|p| p.display().to_string()),
    );
    sha256_hex(payload.as_bytes())
}

/// Never persist raw secrets (mnemonics, word lists, or raw signed PSBTs) to the
/// on-disk idempotency cache.
fn redact_idempotency_secrets(command_name: &str, value: &Value) -> Value {
    let mut cloned = value.clone();
    let redact_signed = matches!(
        command_name,
        "psbt sign" | "psbt sign-batch" | "sale authorize"
    );
    redact_value_recursive(&mut cloned, redact_signed);
    cloned
}

fn redact_value_recursive(value: &mut Value, redact_signed_psbt: bool) {
    match value {
        Value::Object(map) => {
            if let Some(phrase) = map.get_mut("phrase") {
                if phrase
                    .as_str()
                    .is_some_and(|s| !s.starts_with("<hidden") && !s.is_empty())
                {
                    *phrase = Value::String("<redacted from idempotency cache>".to_string());
                }
            }
            if let Some(wp) = map.get_mut("wallet_phrase") {
                if wp
                    .as_str()
                    .is_some_and(|s| !s.starts_with("<hidden") && !s.is_empty())
                {
                    *wp = Value::String("<redacted from idempotency cache>".to_string());
                }
            }
            map.remove("words");
            map.remove("mnemonic");
            if redact_signed_psbt {
                if let Some(psbt) = map.get_mut("psbt") {
                    if psbt.as_str().is_some_and(|s| !s.is_empty()) {
                        *psbt = Value::String("<redacted from idempotency cache>".to_string());
                    }
                }
            }
            for child in map.values_mut() {
                redact_value_recursive(child, redact_signed_psbt);
            }
        }
        Value::Array(items) => {
            for item in items {
                redact_value_recursive(item, redact_signed_psbt);
            }
        }
        _ => {}
    }
}

fn idempotency_store_path(cli: &Cli) -> Result<PathBuf, AppError> {
    crate::paths::idempotency_path(&service_config(cli))
}

fn load_idempotency_store(path: &Path) -> Result<IdempotencyStore, AppError> {
    if !path.exists() {
        return Ok(IdempotencyStore::default());
    }
    let raw = std::fs::read_to_string(path).map_err(|e| {
        AppError::Config(format!(
            "failed to read idempotency store {}: {e}",
            path.display()
        ))
    })?;
    serde_json::from_str(&raw).map_err(|e| {
        AppError::Config(format!(
            "failed to parse idempotency store {}: {e}",
            path.display()
        ))
    })
}

fn save_idempotency_store(path: &Path, store: &IdempotencyStore) -> Result<(), AppError> {
    let bytes = serde_json::to_vec_pretty(store)
        .map_err(|e| AppError::Internal(format!("failed to serialize idempotency store: {e}")))?;
    write_bytes_atomic(path, &bytes, "idempotency store")
}

fn try_replay_idempotent_result(
    cli: &Cli,
    command_name: &str,
) -> Result<Option<IdempotencyReplay>, AppError> {
    let Some(key) = cli
        .idempotency_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(None);
    };
    if !is_mutating_command(&cli.command) {
        return Ok(None);
    }

    let path = idempotency_store_path(cli)?;
    let store = load_idempotency_store(&path)?;
    let Some(entry) = store.entries.get(key) else {
        return Ok(None);
    };
    let fingerprint = command_fingerprint(cli);
    if entry.fingerprint != fingerprint || entry.command != command_name {
        return Err(AppError::Invalid(format!(
            "idempotency key '{}' was already used for a different command payload",
            key
        )));
    }

    Ok(Some(IdempotencyReplay {
        value: entry.value.clone(),
        recorded_at_unix_ms: entry.recorded_at_unix_ms,
    }))
}

fn record_idempotent_result(
    cli: &Cli,
    command_name: &str,
    value: &Value,
) -> Result<u128, AppError> {
    let key = match cli
        .idempotency_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(k) => k.to_string(),
        None => return Ok(now_unix_ms()),
    };
    let path = idempotency_store_path(cli)?;
    let mut store = load_idempotency_store(&path)?;
    let fingerprint = command_fingerprint(cli);

    if let Some(existing) = store.entries.get(&key) {
        if existing.fingerprint != fingerprint || existing.command != command_name {
            return Err(AppError::Invalid(format!(
                "idempotency key '{}' was already used for a different command payload",
                key
            )));
        }
        return Ok(existing.recorded_at_unix_ms);
    }

    let recorded_at_unix_ms = now_unix_ms();
    let redacted = redact_idempotency_secrets(command_name, value);
    store.entries.insert(
        key,
        IdempotencyEntry {
            command: command_name.to_string(),
            fingerprint,
            value: redacted,
            recorded_at_unix_ms,
        },
    );
    save_idempotency_store(&path, &store)?;
    Ok(recorded_at_unix_ms)
}

fn attach_idempotency_metadata(
    mut value: Value,
    key: &str,
    replayed: bool,
    recorded_at_unix_ms: u128,
) -> Value {
    if key.trim().is_empty() {
        return value;
    }
    let meta = json!({
        "key": key,
        "replayed": replayed,
        "recorded_at_unix_ms": recorded_at_unix_ms
    });

    if let Some(obj) = value.as_object_mut() {
        obj.insert("idempotency".to_string(), meta);
        return value;
    }

    json!({
        "result": value,
        "idempotency": meta
    })
}

pub(crate) async fn run(
    cli: Cli,
) -> Result<(crate::output::CommandOutput, Cli), Box<(AppError, Cli)>> {
    let outcome = Box::pin(dispatch(&cli)).await;
    match outcome {
        Ok(v) => Ok((v, cli)),
        Err(e) => Err(Box::new((e, cli))),
    }
}

pub(crate) async fn dispatch(cli: &Cli) -> Result<crate::output::CommandOutput, AppError> {
    let _lock = if needs_lock(&cli.command) {
        let path = profile_path(cli)?;
        Some(ProfileLock::acquire(&path)?)
    } else {
        None
    };

    match &cli.command {
        Command::Setup(args) => crate::commands::setup::run(cli, args).await,
        Command::Config(args) => crate::commands::config::run(cli, args).await,
        Command::Wallet(args) => crate::commands::wallet::run(cli, args).await,
        Command::Sync(args) => crate::commands::sync::run(cli, args).await,
        Command::Address(args) => crate::commands::address::run(cli, args).await,
        Command::Balance => crate::commands::balance::run(cli).await,
        Command::Utxo(args) => crate::commands::utxo::run(cli, args).await,
        Command::Rune(args) => Box::pin(crate::commands::rune::run(cli, args)).await,
        Command::Message(args) => crate::commands::message::run(cli, args).await,
        Command::Policy(args) => crate::commands::policy::run(cli, args).await,
        Command::Schema(args) => crate::commands::schema::run(cli, args).await,
        #[cfg(feature = "mcp")]
        Command::Mcp(args) => Box::pin(crate::mcp::run(cli, args)).await,
        Command::Tx(args) => crate::commands::tx::run(cli, args).await,
        Command::Psbt(args) => Box::pin(crate::commands::psbt::run(cli, args)).await,
        Command::Sale(args) => Box::pin(crate::commands::sale::run(cli, args)).await,
        #[cfg(feature = "linked-agents")]
        Command::Intent(args) => crate::commands::intent::run(cli, args).await,
        #[cfg(feature = "linked-agents")]
        Command::Pair(args) => crate::commands::intent::run_pair(cli, args).await,
        Command::Account(args) => crate::commands::account::run(cli, args).await,
        Command::Wait(args) => crate::commands::wait::run(cli, args).await,
        Command::Snapshot(args) => crate::commands::snapshot::run(cli, args).await,
        Command::Lock(args) => crate::commands::lock::run(cli, args).await,
        Command::Scenario(args) => crate::commands::scenario::run(cli, args).await,
        Command::Inscription(args) => crate::commands::inscription::run(cli, args).await,
        Command::Version => crate::commands::version::run(cli).await,
        Command::Doctor => crate::commands::doctor::run(cli).await,
    }
}

fn is_mcp_command(command: &Command) -> bool {
    #[cfg(feature = "mcp")]
    {
        matches!(command, Command::Mcp(_))
    }
    #[cfg(not(feature = "mcp"))]
    {
        let _ = command;
        false
    }
}

fn is_non_json_rendered_command(command: &Command) -> bool {
    matches!(command, Command::Version) || is_mcp_command(command)
}

/// Exclusive profile advisory lock is held ONLY for mutating profile operations.
/// Read-only commands (`Balance`, `Tx`, `Inscription`, `Psbt::Analyze`, `Wallet::Info`,
/// `Wallet::RevealMnemonic`, `Doctor`, `Version`) and long-polling `Wait` never hold
/// an exclusive lock for the duration of the command.
pub(crate) fn needs_lock(command: &Command) -> bool {
    match command {
        Command::Wallet(args) => matches!(
            &args.action,
            crate::cli::WalletAction::Init { .. }
                | crate::cli::WalletAction::Import { .. }
                | crate::cli::WalletAction::Migrate
        ),
        Command::Sync(_) => true,
        Command::Address(args) => matches!(
            &args.kind,
            crate::cli::AddressKind::Taproot { new: true, .. }
                | crate::cli::AddressKind::Payment { new: true, .. }
        ),
        Command::Psbt(args) => matches!(
            &args.action,
            crate::cli::PsbtAction::Create { .. }
                | crate::cli::PsbtAction::Sign { .. }
                | crate::cli::PsbtAction::SignBatch { dry_run: false, .. }
                | crate::cli::PsbtAction::Broadcast { .. }
        ),
        Command::Sale(args) => matches!(
            &args.action,
            crate::cli::SaleAction::Authorize { dry_run: false, .. }
        ),
        Command::Rune(args) => matches!(&args.action, crate::cli::RuneAction::Send { .. }),
        Command::Account(args) => matches!(&args.action, crate::cli::AccountAction::Use { .. }),
        Command::Snapshot(args) => matches!(
            &args.action,
            crate::cli::SnapshotAction::Save { .. } | crate::cli::SnapshotAction::Restore { .. }
        ),
        Command::Scenario(_) => true,
        Command::Setup(_)
        | Command::Config(_)
        | Command::Balance
        | Command::Utxo(_)
        | Command::Message(_)
        | Command::Policy(_)
        | Command::Schema(_)
        | Command::Tx(_)
        | Command::Inscription(_)
        | Command::Wait(_)
        | Command::Lock(_)
        | Command::Doctor
        | Command::Version => false,
        #[cfg(feature = "mcp")]
        Command::Mcp(_) => false,
        #[cfg(feature = "linked-agents")]
        Command::Intent(_) | Command::Pair(_) => false,
    }
}

pub(crate) fn service_config(cli: &Cli) -> ServiceConfig<'_> {
    ServiceConfig {
        data_dir: cli.data_dir.as_deref(),
        profile: cli.profile.as_deref().unwrap_or("default"),
        password_env: cli
            .password_env
            .as_deref()
            .unwrap_or("ZINC_WALLET_PASSWORD"),
        password_stdin: cli.password_stdin,
        password_override: cli.password.as_deref(),
        vault_key_env: cli.vault_key_env.as_deref(),
        vault_key_file: cli.vault_key_file.as_deref(),
        agent: cli.agent,
        network_override: cli.network.as_deref(),
        explicit_network: cli.explicit_network,
        scheme_override: cli.scheme.as_deref(),
        payment_address_type_override: cli.payment_address_type.as_deref(),
        esplora_url_override: cli.esplora_url.as_deref(),
        ord_url_override: cli.ord_url.as_deref(),
        ascii_mode: cli.ascii,
    }
}

pub(crate) fn load_wallet_session(cli: &Cli) -> Result<WalletSession, AppError> {
    svc_load_wallet_session(&service_config(cli))
}

pub(crate) fn persist_wallet_session(session: &mut WalletSession) -> Result<(), AppError> {
    svc_persist_wallet_session(session)
}

pub(crate) fn profile_path(cli: &Cli) -> Result<PathBuf, AppError> {
    svc_profile_path(&service_config(cli))
}

pub(crate) fn profile_lock_path(cli: &Cli) -> Result<PathBuf, AppError> {
    svc_profile_lock_path(&service_config(cli))
}

pub(crate) fn snapshot_dir(cli: &Cli) -> Result<PathBuf, AppError> {
    svc_snapshot_dir(&service_config(cli))
}

pub(crate) fn read_profile(path: &Path) -> Result<Profile, AppError> {
    svc_read_profile(path)
}

pub(crate) fn write_profile(path: &Path, profile: &Profile) -> Result<(), AppError> {
    svc_write_profile(path, profile)
}

pub(crate) fn read_lock_metadata(path: &Path) -> Option<LockMetadata> {
    svc_read_lock_metadata(path)
}

pub(crate) fn write_bytes_atomic(path: &Path, bytes: &[u8], label: &str) -> Result<(), AppError> {
    svc_write_bytes_atomic(path, bytes, label)
}

pub(crate) fn wallet_password(cli: &Cli) -> Result<Zeroizing<String>, AppError> {
    svc_wallet_password(&service_config(cli))
}

pub(crate) fn confirm(prompt: &str, cli: &Cli) -> bool {
    if cli.yes || cli.agent {
        return true;
    }

    if !io::stdin().is_terminal() {
        return false;
    }

    eprint!("{} [y/N]: ", prompt);
    io::stderr().flush().ok();

    let mut input = String::new();
    if io::stdin().read_line(&mut input).is_err() {
        return false;
    }

    let input = input.trim().to_lowercase();
    input == "y" || input == "yes"
}

fn remap_suggestions(mut msg: String) -> String {
    msg = msg.replace("tip: a similar argument exists: ", "did you mean ");
    msg = msg.replace("tip: some similar arguments exist: ", "did you mean ");
    msg = msg.replace("tip: a similar subcommand exists: ", "did you mean ");
    msg = msg.replace("tip: some similar subcommands exist: ", "did you mean ");
    msg = msg.replace("tip: a similar value exists: ", "did you mean ");
    msg = msg.replace("tip: some similar values exist: ", "did you mean ");

    msg = msg.replace('\'', "");

    let mut result = String::new();
    for line in msg.lines() {
        let trimmed = line.trim();
        if let Some(suggestions_str) = trimmed.strip_prefix("did you mean ") {
            let suggestions: Vec<&str> = suggestions_str.split(", ").collect();
            for (i, s) in suggestions.iter().enumerate() {
                if i > 0 {
                    result.push('\n');
                }
                result.push_str("did you mean ");
                result.push_str(s);
            }
        } else {
            result.push_str(line);
        }
        result.push('\n');
    }

    if result.ends_with('\n') && !msg.ends_with('\n') {
        result.pop();
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn needs_lock_only_for_mutating_commands() {
        let parse = |args: &[&str]| {
            let mut full = vec!["zinc-cli"];
            full.extend_from_slice(args);
            Cli::try_parse_from(full).expect("parse").command
        };

        // Read-only + Wait must NOT lock
        assert!(!needs_lock(&parse(&["balance"])));
        assert!(!needs_lock(&parse(&["utxo", "list"])));
        assert!(!needs_lock(&parse(&["rune", "list"])));
        assert!(!needs_lock(&parse(&[
            "message",
            "sign",
            "--address",
            "tb1p",
            "--message",
            "hi"
        ])));
        assert!(!needs_lock(&parse(&[
            "message",
            "verify",
            "--address",
            "tb1p",
            "--message",
            "hi",
            "--signature",
            "sig"
        ])));
        assert!(!needs_lock(&parse(&["policy", "show"])));
        assert!(!needs_lock(&parse(&["schema"])));
        assert!(!needs_lock(&parse(&["tx", "list"])));
        assert!(!needs_lock(&parse(&["inscription", "list"])));
        assert!(!needs_lock(&parse(&["psbt", "analyze", "--psbt", "abc"])));
        assert!(!needs_lock(&parse(&[
            "psbt",
            "sign-batch",
            "--batch",
            "[]",
            "--dry-run"
        ])));
        assert!(!needs_lock(&parse(&["sale", "review", "--psbt", "abc"])));
        assert!(!needs_lock(&parse(&[
            "sale",
            "authorize",
            "--psbt",
            "abc",
            "--min-proceeds-sats",
            "1000",
            "--dry-run"
        ])));
        assert!(!needs_lock(&parse(&["wallet", "info"])));
        assert!(!needs_lock(&parse(&["wallet", "reveal-mnemonic"])));
        assert!(!needs_lock(&parse(&["address", "taproot"])));
        assert!(!needs_lock(&parse(&["doctor"])));
        assert!(!needs_lock(&parse(&["version"])));
        assert!(!needs_lock(&parse(&[
            "wait",
            "tx-confirmed",
            "--txid",
            "abc"
        ])));
        assert!(!needs_lock(&parse(&[
            "wait",
            "balance",
            "--confirmed-at-least",
            "1000"
        ])));

        // Mutating commands MUST lock
        assert!(needs_lock(&parse(&["wallet", "init"])));
        assert!(needs_lock(&parse(&["wallet", "migrate"])));
        assert!(needs_lock(&parse(&["sync", "chain"])));
        assert!(needs_lock(&parse(&["address", "taproot", "--new"])));
        assert!(needs_lock(&parse(&[
            "psbt",
            "create",
            "--to",
            "bc1q",
            "--amount-sats",
            "1000",
            "--fee-rate",
            "1.5"
        ])));
        assert!(needs_lock(&parse(&["psbt", "sign", "--psbt", "abc"])));
        assert!(needs_lock(&parse(&["psbt", "sign-batch", "--batch", "[]"])));
        assert!(needs_lock(&parse(&[
            "sale",
            "authorize",
            "--psbt",
            "abc",
            "--min-proceeds-sats",
            "1000"
        ])));
        assert!(needs_lock(&parse(&["psbt", "broadcast", "--psbt", "abc"])));
        assert!(needs_lock(&parse(&[
            "rune",
            "send",
            "--rune",
            "840000:1",
            "--to",
            "bc1q",
            "--amount",
            "100",
            "--fee-rate",
            "2.0"
        ])));
        assert!(needs_lock(&parse(&["account", "use", "--index", "1"])));
    }

    #[test]
    fn redact_idempotency_secrets_strips_mnemonics_and_signed_psbts() {
        let init_val = json!({
            "profile": "default",
            "phrase": "abandon abandon abandon about",
            "words": 12
        });
        let redacted_init = redact_idempotency_secrets("wallet init", &init_val);
        assert_eq!(redacted_init["phrase"], "<redacted from idempotency cache>");
        assert!(redacted_init.get("words").is_none());

        let sign_val = json!({
            "psbt": "cHNidP8signed",
            "psbt_sha256": "deadbeef",
            "safe_to_send": true
        });
        let redacted_sign = redact_idempotency_secrets("psbt sign", &sign_val);
        assert_eq!(redacted_sign["psbt"], "<redacted from idempotency cache>");
        assert_eq!(redacted_sign["psbt_sha256"], "deadbeef");

        let batch_val = json!({
            "entries": [
                { "id": "a", "psbt": "cHNidP8signedA", "psbt_sha256": "aaa" },
                { "id": "b", "psbt": "cHNidP8signedB", "psbt_sha256": "bbb" }
            ],
            "request_sha256": "ccc"
        });
        let redacted_batch = redact_idempotency_secrets("psbt sign-batch", &batch_val);
        assert_eq!(
            redacted_batch["entries"][0]["psbt"],
            "<redacted from idempotency cache>"
        );
        assert_eq!(
            redacted_batch["entries"][1]["psbt"],
            "<redacted from idempotency cache>"
        );
        assert_eq!(redacted_batch["entries"][0]["psbt_sha256"], "aaa");

        let sale_val = json!({
            "psbt": "cHNidP8signedSale",
            "psbt_sha256": "ddd",
            "minimum_proceeds_sats": 100_000
        });
        let redacted_sale = redact_idempotency_secrets("sale authorize", &sale_val);
        assert_eq!(redacted_sale["psbt"], "<redacted from idempotency cache>");
        assert_eq!(redacted_sale["psbt_sha256"], "ddd");
    }

    #[test]
    fn explicit_cli_flags_beat_env_vars() {
        let env_net = "ZINC_CLI_NETWORK";
        let env_pol = "ZINC_CLI_POLICY_MODE";
        std::env::set_var(env_net, "regtest");
        std::env::set_var(env_pol, "warn");

        let matches = Cli::command()
            .try_get_matches_from([
                "zinc-cli",
                "--network",
                "signet",
                "--policy-mode",
                "strict",
                "balance",
            ])
            .expect("matches");
        let explicit = CliExplicitFlags::from_matches(&matches);
        let cli = Cli::from_arg_matches(&matches).expect("cli");
        let resolved = resolve_effective_cli(cli, explicit).expect("resolve");

        assert_eq!(resolved.network.as_deref(), Some("signet"));
        assert_eq!(resolved.effective_policy_mode(), PolicyMode::Strict);

        std::env::remove_var(env_net);
        std::env::remove_var(env_pol);
    }

    #[test]
    fn command_fingerprint_uses_sha256_hex() {
        let cli = Cli::try_parse_from(["zinc-cli", "balance"]).expect("parse");
        let fp = command_fingerprint(&cli);
        assert_eq!(fp.len(), 64);
        assert!(fp.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(fp, command_fingerprint(&cli));
    }
}
