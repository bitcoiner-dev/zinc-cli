//! Runtime CLI schema introspection (`zinc-cli schema [command]`).
//!
//! Dynamically inspects `Cli::command()` via Clap metadata and emits JSON Schemas
//! generated via `schemars` for core envelopes, policy structures, and error codes.

use crate::cli::{Cli, SchemaArgs};
use crate::error::{AppError, ErrorEnvelope};
use crate::output::{BtcBalance, CommandOutput};
use crate::policy::{LoadedSpendingPolicy, SpendingPolicy};
use clap::{Arg, ArgAction, CommandFactory};
use schemars::{schema_for, JsonSchema};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct EnvelopeMeta {
    pub started_at_unix_ms: u128,
    pub duration_ms: u128,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct SuccessEnvelope {
    pub ok: bool,
    pub schema_version: String,
    pub correlation_id: String,
    pub command: String,
    pub meta: EnvelopeMeta,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct ErrorResponseEnvelope {
    pub ok: bool,
    pub schema_version: String,
    pub correlation_id: String,
    pub command: String,
    pub meta: EnvelopeMeta,
    pub error: ErrorEnvelope,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct PsbtPolicy {
    pub safe_to_send: bool,
    pub inscription_risk: String,
    pub reasons: Vec<String>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct SchemaArgInfo {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub long: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub short: Option<String>,
    pub positional: bool,
    pub required: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub help: Option<String>,
    pub value_type: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub defaults: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub possible_values: Vec<String>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct SchemaCommandInfo {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub about: Option<String>,
    pub mutating: bool,
    pub requires_lock: bool,
    pub args: Vec<SchemaArgInfo>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct ErrorCodeInfo {
    pub variant: String,
    #[serde(rename = "type")]
    pub error_type: String,
    pub exit_code: i32,
    pub default_code: String,
    pub retryable_by_default: bool,
    pub description: String,
}

pub async fn run(_cli: &Cli, args: &SchemaArgs) -> Result<CommandOutput, AppError> {
    let filter_raw = args.command.join(" ");
    let filter = filter_raw.trim();
    let filter_opt = (!filter.is_empty()).then_some(filter);
    let doc = build_schema_document(filter_opt)?;
    Ok(CommandOutput::Schema(doc))
}

pub(crate) fn build_schema_document(filter: Option<&str>) -> Result<Value, AppError> {
    let root = Cli::command();
    let global_flags: Vec<SchemaArgInfo> = root
        .get_arguments()
        .filter(|a| !a.is_hide_set() && a.get_id() != "help" && a.get_id() != "version")
        .map(describe_arg)
        .collect();

    let mut all_commands = Vec::new();
    collect_leaf_commands(&root, &[], &mut all_commands);

    let commands = if let Some(target) = filter {
        let normalized = target
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_ascii_lowercase();
        let matched: Vec<SchemaCommandInfo> = all_commands
            .into_iter()
            .filter(|cmd| {
                let name_lower = cmd.name.to_ascii_lowercase();
                name_lower == normalized || name_lower.starts_with(&format!("{normalized} "))
            })
            .collect();
        if matched.is_empty() {
            return Err(AppError::NotFound(format!(
                "no command matches schema filter '{target}'"
            )));
        }
        matched
    } else {
        all_commands
    };

    let mut schemas = BTreeMap::new();
    schemas.insert("SuccessEnvelope", json!(schema_for!(SuccessEnvelope)));
    schemas.insert("ErrorEnvelope", json!(schema_for!(ErrorEnvelope)));
    schemas.insert(
        "ErrorResponseEnvelope",
        json!(schema_for!(ErrorResponseEnvelope)),
    );
    schemas.insert("PsbtPolicy", json!(schema_for!(PsbtPolicy)));
    schemas.insert("SpendingPolicy", json!(schema_for!(SpendingPolicy)));
    schemas.insert(
        "LoadedSpendingPolicy",
        json!(schema_for!(LoadedSpendingPolicy)),
    );
    schemas.insert("BtcBalance", json!(schema_for!(BtcBalance)));

    Ok(json!({
        "schema_version": crate::SCHEMA_VERSION,
        "cli_version": env!("CARGO_PKG_VERSION"),
        "filter": filter,
        "global_flags": global_flags,
        "commands": commands,
        "error_codes": error_codes_table(),
        "schemas": schemas,
    }))
}

fn collect_leaf_commands(cmd: &clap::Command, prefix: &[String], out: &mut Vec<SchemaCommandInfo>) {
    let visible_subs: Vec<&clap::Command> = cmd
        .get_subcommands()
        .filter(|sub| sub.get_name() != "help" && !sub.is_hide_set())
        .collect();

    if visible_subs.is_empty() {
        if !prefix.is_empty() {
            let name = prefix.join(" ");
            let args = cmd
                .get_arguments()
                .filter(|a| !a.is_global_set() && !a.is_hide_set() && a.get_id() != "help")
                .map(describe_arg)
                .collect();
            let (mutating, requires_lock) = classify_command_mutability(&name);
            out.push(SchemaCommandInfo {
                name,
                about: cmd.get_about().map(ToString::to_string),
                mutating,
                requires_lock,
                args,
            });
        }
        return;
    }

    for sub in visible_subs {
        let mut next = prefix.to_vec();
        next.push(sub.get_name().to_string());
        collect_leaf_commands(sub, &next, out);
    }
}

fn describe_arg(arg: &Arg) -> SchemaArgInfo {
    let positional = arg.is_positional();
    let long = arg.get_long().map(|l| format!("--{l}"));
    let short = arg.get_short().map(|s| format!("-{s}"));
    let possible_values: Vec<String> = arg
        .get_possible_values()
        .into_iter()
        .filter(|pv| !pv.is_hide_set())
        .map(|pv| pv.get_name().to_string())
        .collect();
    let defaults: Vec<String> = arg
        .get_default_values()
        .iter()
        .map(|v| v.to_string_lossy().to_string())
        .collect();
    let env = infer_arg_env(arg.get_id().as_str()).map(ToString::to_string);
    let value_type = infer_arg_type(arg, !possible_values.is_empty());

    SchemaArgInfo {
        id: arg.get_id().as_str().to_string(),
        long,
        short,
        positional,
        required: arg.is_required_set(),
        help: arg.get_help().map(ToString::to_string),
        value_type,
        defaults,
        env,
        possible_values,
    }
}

fn infer_arg_env(id: &str) -> Option<&'static str> {
    match id {
        "agent" => Some("ZINC_CLI_OUTPUT"),
        "ascii" => Some("ZINC_CLI_ASCII"),
        "profile" => Some("ZINC_CLI_PROFILE"),
        "data_dir" => Some("ZINC_CLI_DATA_DIR"),
        "password_env" => Some("ZINC_CLI_PASSWORD_ENV"),
        "vault_key_env" => Some("ZINC_CLI_VAULT_KEY_ENV"),
        "vault_key_file" => Some("ZINC_CLI_VAULT_KEY_FILE"),
        "network" => Some("ZINC_CLI_NETWORK"),
        "scheme" => Some("ZINC_CLI_SCHEME"),
        "payment_address_type" => Some("ZINC_CLI_PAYMENT_ADDRESS_TYPE"),
        "esplora_url" => Some("ZINC_CLI_ESPLORA_URL"),
        "ord_url" => Some("ZINC_CLI_ORD_URL"),
        "correlation_id" => Some("ZINC_CLI_CORRELATION_ID"),
        "log_json" => Some("ZINC_CLI_LOG_JSON"),
        "idempotency_key" => Some("ZINC_CLI_IDEMPOTENCY_KEY"),
        "network_timeout_secs" => Some("ZINC_CLI_NETWORK_TIMEOUT_SECS"),
        "network_retries" => Some("ZINC_CLI_NETWORK_RETRIES"),
        "policy_mode" => Some("ZINC_CLI_POLICY_MODE"),
        _ => None,
    }
}

fn infer_arg_type(arg: &Arg, has_possible_values: bool) -> String {
    match arg.get_action() {
        ArgAction::SetTrue | ArgAction::SetFalse => return "bool".to_string(),
        ArgAction::Count => return "integer".to_string(),
        _ => {}
    }
    if has_possible_values {
        return "enum".to_string();
    }
    let id = arg.get_id().as_str();
    if id.contains("file") || id.contains("dir") || id.contains("path") {
        return "path".to_string();
    }
    if id == "fee_rate" {
        return "number".to_string();
    }
    if matches!(
        id,
        "words"
            | "index"
            | "count"
            | "limit"
            | "amount_sats"
            | "sighash"
            | "timeout_secs"
            | "poll_secs"
            | "confirmed_at_least"
            | "blocks"
            | "mine_blocks"
            | "network_timeout_secs"
            | "network_retries"
    ) {
        return "integer".to_string();
    }
    if matches!(arg.get_action(), ArgAction::Append) {
        return "string[]".to_string();
    }
    "string".to_string()
}

/// Maps leaf command names to `(mutating, requires_lock)` consistently with `is_mutating_command`
/// and `needs_lock` in `main.rs`.
fn classify_command_mutability(name: &str) -> (bool, bool) {
    match name {
        "setup" | "config set" | "config unset" => (true, false),
        "wallet init" | "wallet import" | "wallet migrate" | "sync chain" | "sync ordinals"
        | "psbt create" | "psbt sign" | "psbt sign-batch" | "psbt broadcast" | "sale authorize"
        | "rune send" | "account use" | "snapshot save" | "snapshot restore" | "scenario mine"
        | "scenario fund" | "scenario reset" => (true, true),
        // `address taproot`/`payment` are read-only unless `--new` is passed.
        _ => (false, false),
    }
}

fn error_codes_table() -> Vec<ErrorCodeInfo> {
    vec![
        ErrorCodeInfo {
            variant: "Invalid".to_string(),
            error_type: AppError::Invalid(String::new()).tag().to_string(),
            exit_code: AppError::Invalid(String::new()).exit_code(),
            default_code: AppError::Invalid(String::new()).code(),
            retryable_by_default: false,
            description: "Invalid CLI arguments, address, PSBT, or input payload.".to_string(),
        },
        ErrorCodeInfo {
            variant: "Config".to_string(),
            error_type: AppError::Config(String::new()).tag().to_string(),
            exit_code: AppError::Config(String::new()).exit_code(),
            default_code: AppError::Config(String::new()).code(),
            retryable_by_default: false,
            description:
                "Configuration, profile lock (retryable), network mismatch, or vault migration error."
                    .to_string(),
        },
        ErrorCodeInfo {
            variant: "Io".to_string(),
            error_type: AppError::Io(String::new()).tag().to_string(),
            exit_code: AppError::Io(String::new()).exit_code(),
            default_code: AppError::Io(String::new()).code(),
            retryable_by_default: false,
            description: "Filesystem or stdin/stdout I/O failure.".to_string(),
        },
        ErrorCodeInfo {
            variant: "Auth".to_string(),
            error_type: AppError::Auth(String::new()).tag().to_string(),
            exit_code: AppError::Auth(String::new()).exit_code(),
            default_code: AppError::Auth(String::new()).code(),
            retryable_by_default: false,
            description: "Missing or incorrect wallet password, passphrase, or vault DEK."
                .to_string(),
        },
        ErrorCodeInfo {
            variant: "Network".to_string(),
            error_type: AppError::Network(String::new()).tag().to_string(),
            exit_code: AppError::Network(String::new()).exit_code(),
            default_code: AppError::Network(String::new()).code(),
            retryable_by_default: true,
            description: "Transient network transport failure or timeout.".to_string(),
        },
        ErrorCodeInfo {
            variant: "Backend".to_string(),
            error_type: "network|config|invalid".to_string(),
            exit_code: 12,
            default_code: "<esplora|electrum|ord>_<category_or_upstream_code>".to_string(),
            retryable_by_default: true,
            description:
                "Structured zinc-core BackendFailureV1 from Esplora/Ord/Electrum (exit 12 for transient/network, 10 for wrong_network, 2 for protocol_rejected/conflict)."
                    .to_string(),
        },
        ErrorCodeInfo {
            variant: "InsufficientFunds".to_string(),
            error_type: AppError::InsufficientFunds(String::new()).tag().to_string(),
            exit_code: AppError::InsufficientFunds(String::new()).exit_code(),
            default_code: AppError::InsufficientFunds(String::new()).code(),
            retryable_by_default: false,
            description: "Confirmed spendable funds (or Rune balance) are insufficient.".to_string(),
        },
        ErrorCodeInfo {
            variant: "Policy".to_string(),
            error_type: AppError::Policy(String::new()).tag().to_string(),
            exit_code: AppError::Policy(String::new()).exit_code(),
            default_code: "policy_blocked|spending_policy_blocked".to_string(),
            retryable_by_default: false,
            description:
                "Blocked by Ordinal/Rune Shield strict policy ('policy_blocked') or SpendingPolicy guardrails ('spending_policy_blocked')."
                    .to_string(),
        },
        ErrorCodeInfo {
            variant: "NotFound".to_string(),
            error_type: AppError::NotFound(String::new()).tag().to_string(),
            exit_code: AppError::NotFound(String::new()).exit_code(),
            default_code: AppError::NotFound(String::new()).code(),
            retryable_by_default: false,
            description: "Requested profile, snapshot, rune, address, or resource was not found."
                .to_string(),
        },
        ErrorCodeInfo {
            variant: "Capability".to_string(),
            error_type: AppError::Capability(String::new()).tag().to_string(),
            exit_code: AppError::Capability(String::new()).exit_code(),
            default_code: AppError::Capability(String::new()).code(),
            retryable_by_default: false,
            description: "Command requires a Seed profile; active profile is Watch-only."
                .to_string(),
        },
        ErrorCodeInfo {
            variant: "Internal".to_string(),
            error_type: AppError::Internal(String::new()).tag().to_string(),
            exit_code: AppError::Internal(String::new()).exit_code(),
            default_code: AppError::Internal(String::new()).code(),
            retryable_by_default: false,
            description: "Unexpected internal error.".to_string(),
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::build_schema_document;

    #[test]
    fn schema_document_lists_commands_errors_and_json_schemas() {
        let doc = build_schema_document(None).expect("full schema");
        assert_eq!(doc["schema_version"], "1.0");
        assert_eq!(doc["cli_version"], env!("CARGO_PKG_VERSION"));

        let commands = doc["commands"].as_array().expect("commands array");
        let names: Vec<&str> = commands.iter().filter_map(|c| c["name"].as_str()).collect();
        for expected in [
            "balance",
            "utxo list",
            "rune list",
            "rune send",
            "message sign",
            "message verify",
            "policy show",
            "schema",
            "psbt create",
            "wallet init",
        ] {
            assert!(
                names.contains(&expected),
                "expected '{expected}' in schema commands: {names:?}"
            );
        }

        let errors = doc["error_codes"].as_array().expect("error_codes");
        assert!(errors.len() >= 11);

        let schemas = doc["schemas"].as_object().expect("schemas object");
        for key in [
            "SuccessEnvelope",
            "ErrorEnvelope",
            "PsbtPolicy",
            "SpendingPolicy",
        ] {
            assert!(schemas.contains_key(key), "missing schema for {key}");
        }
    }

    #[test]
    fn schema_filter_matches_single_command_and_rejects_unknown() {
        let filtered = build_schema_document(Some("psbt create")).expect("psbt create schema");
        let cmds = filtered["commands"].as_array().unwrap();
        assert_eq!(cmds.len(), 1);
        assert_eq!(cmds[0]["name"], "psbt create");
        assert_eq!(cmds[0]["mutating"], true);

        let group = build_schema_document(Some("rune")).expect("rune group schema");
        let rune_cmds = group["commands"].as_array().unwrap();
        assert_eq!(rune_cmds.len(), 2);

        let err = build_schema_document(Some("nonexistent cmd")).expect_err("unknown rejected");
        assert!(matches!(err, crate::error::AppError::NotFound(_)));
    }
}
