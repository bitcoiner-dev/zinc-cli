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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effects: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result_schema: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_schema: Option<Value>,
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
    let doc = build_schema_document(filter_opt, args.compact)?;
    Ok(CommandOutput::Schema(doc))
}

pub(crate) fn build_schema_document(
    filter: Option<&str>,
    compact: bool,
) -> Result<Value, AppError> {
    let root = Cli::command();
    let mut all_commands = Vec::new();
    collect_leaf_commands(&root, &[], &mut all_commands);

    let mut commands = if let Some(target) = filter {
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

    if compact {
        return Ok(json!({
            "schema_version":crate::SCHEMA_VERSION,
            "cli_version":env!("CARGO_PKG_VERSION"),
            "filter":filter,
            "commands":commands,
        }));
    }
    for command in &mut commands {
        command.result_schema = result_schema(&command.name);
        if command.name == "transfer plan" {
            command.request_schema = Some(transfer_schema());
        }
    }
    let global_flags: Vec<SchemaArgInfo> = root
        .get_arguments()
        .filter(|a| !a.is_hide_set() && a.get_id() != "help" && a.get_id() != "version")
        .map(describe_arg)
        .collect();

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
                effects: match name.as_str() {
                    "address taproot" | "address payment" => Some("--new advances the address index under a profile lock"),
                    "sat extract" | "inscription send" | "inscription salvage" => Some("--out-file writes an unsigned PSBT unless --dry-run is set"),
                    "operation status" => Some("--refresh reconciles transaction status"),
                    _ if cmd.get_arguments().any(|arg| arg.get_id() == "dry_run") => Some("--dry-run previews without signing, broadcasting or writing the output file"),
                    _ => None,
                },
                result_schema:None,
                request_schema:None,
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
    use std::any::TypeId;
    let ty = arg.get_value_parser().type_id();
    let scalar = if matches!(arg.get_action(), ArgAction::SetTrue | ArgAction::SetFalse) {
        "bool"
    } else if has_possible_values {
        "enum"
    } else if ty == TypeId::of::<std::path::PathBuf>() {
        "path"
    } else if ty == TypeId::of::<f64>() || ty == TypeId::of::<f32>() {
        "number"
    } else if [
        TypeId::of::<u8>(),
        TypeId::of::<u16>(),
        TypeId::of::<u32>(),
        TypeId::of::<u64>(),
        TypeId::of::<usize>(),
        TypeId::of::<u128>(),
        TypeId::of::<i32>(),
        TypeId::of::<i64>(),
    ]
    .into_iter()
    .any(|id| ty == id)
    {
        "integer"
    } else {
        "string"
    };
    if matches!(arg.get_action(), ArgAction::Append) {
        format!("{scalar}[]")
    } else {
        scalar.to_owned()
    }
}

pub(crate) fn object(properties: Value, required: &[&str]) -> Value {
    json!({"type":"object","properties":properties,"required":required,"additionalProperties":false})
}

pub(crate) fn quantity_options(legacy: bool) -> Value {
    let mut options = json!([{"required":["amount_raw"]},{"required":["amount_display"]}]);
    if legacy {
        options
            .as_array_mut()
            .unwrap()
            .push(json!({"required":["amount"]}));
    }
    options
}

/// The transfer request contracts are shared by CLI discovery and MCP validation.
pub(crate) fn rune_requests() -> (Value, Value) {
    let text = json!({"type":"string"});
    let fee = json!({"type":"number","exclusiveMinimum":0});
    let raw =
        json!({"type":"string","description":"Exact integer base units. Never a JSON number."});
    let display = json!({"type":"string","description":"Display units scaled by verified Rune divisibility."});
    let mut item = object(
        json!({"rune":text,"amount_raw":raw,"amount_display":display}),
        &["rune"],
    );
    item["oneOf"] = quantity_options(false);
    let transfers = json!({"type":"array","minItems":2,"maxItems":32,"items":item});
    let mut send = object(
        json!({"rune":text,"to":text,"fee_rate":fee,"amount_raw":raw,"amount_display":display}),
        &["rune", "to", "fee_rate"],
    );
    send["oneOf"] = quantity_options(false);
    let batch = object(
        json!({"to":text,"transfers":transfers,"fee_rate":fee}),
        &["to", "transfers", "fee_rate"],
    );
    (send, batch)
}

pub(crate) fn transfer_schema() -> Value {
    let text = json!({"type":"string"});
    let positive = json!({"type":"integer","minimum":1});
    let fee = json!({"type":"number","exclusiveMinimum":0});
    let postage = json!({"type":"integer","minimum":546});
    let mut plan_input = object(
        json!({"kind":{"type":"string","enum":["btc","rune","rune-batch","inscription","salvage","extract"]},"request":{"type":"object"},"ttl_secs":{"type":"integer","minimum":1,"maximum":86400}}),
        &["kind", "request"],
    );
    let (send, batch_request) = rune_requests();
    let kinds = [
        (
            "btc",
            object(
                json!({"to":text,"amount_sats":positive,"fee_rate":fee}),
                &["to", "amount_sats", "fee_rate"],
            ),
        ),
        ("rune", send),
        ("rune-batch", batch_request),
        (
            "inscription",
            object(
                json!({"to":text,"id":text,"fee_rate":fee,"postage_sats":postage}),
                &["to", "id", "fee_rate"],
            ),
        ),
        (
            "extract",
            object(
                json!({"outpoint":text,"fee_rate":fee,"postage_sats":postage}),
                &["outpoint", "fee_rate"],
            ),
        ),
        (
            "salvage",
            object(
                json!({"outpoint":text,"fee_rate":fee,"postage_sats":postage}),
                &["outpoint", "fee_rate"],
            ),
        ),
    ];
    plan_input["oneOf"] = Value::Array(
        kinds
            .into_iter()
            .map(|(kind, request)| json!({"properties":{"kind":{"const":kind},"request":request}}))
            .collect(),
    );
    plan_input
}

/// Guaranteed payload fields shared by CLI schema discovery and MCP results.
/// The JSON envelope, optional fields and future additive extensions are allowed.
pub(crate) fn result_schema(command: &str) -> Option<Value> {
    let fields = match command {
        "wallet info" => "network:string scheme:string account_index:integer version:integer",
        "balance" => "total:object spendable:object? inscribed_sats:integer? cached:boolean synced:boolean",
        "address taproot" | "address payment" => "address:string type:string",
        "utxo list" => "utxos:array reserved_outpoints:array cached:boolean synced:boolean",
        "inscription list" => "inscriptions:array",
        "rune list" | "rune sendable" => "runes:array cached:boolean synced:boolean",
        "sync chain" => "events:array",
        "sync ordinals" => "inscriptions:integer ord_indexed_height:integer sealed_cache_hit:boolean",
        "tx list" => "transactions:array",
        "psbt create" => "psbt:string psbt_sha256:string dry_run:boolean",
        "psbt analyze" => "analysis:object safe_to_send:boolean inscription_risk:string policy_reasons:array",
        "psbt sign" => "psbt:string psbt_sha256:string dry_run:boolean analysis:object safe_to_send:boolean policy_reasons:array",
        "psbt sign-batch" => "entries:array request_sha256:string dry_run:boolean",
        "psbt broadcast" => "txid:string psbt_sha256:string dry_run:boolean safe_to_send:boolean policy_reasons:array",
        "sale review" | "sale authorize" => "review_id:string authorized_inputs:array minimum_proceeds_sats:integer unsigned_txid:string asset_set_verified:boolean dry_run:boolean",
        "rune send" => "rune_id:string amount_raw:string amount_display:string? divisibility:integer? fee_sats:integer postage_sats:integer psbt:string psbt_sha256:string intent:object safe_to_send:boolean dry_run:boolean",
        "rune send-batch" => "transfers:array fee_sats:integer postage_sats:integer psbt:string psbt_sha256:string intent:object safe_to_send:boolean dry_run:boolean",
        "message sign" => "signature:string scheme:string address:string network:string",
        "message verify" => "valid:boolean scheme:string address:string network:string",
        "policy show" => "effective:object sources:array",
        "doctor" => "healthy:boolean esplora_reachable:boolean ord_reachable:boolean",
        "portfolio inspect" => "snapshot_id:string summary:object runes:array utxos:array next_cursor:string? verification:object",
        "portfolio changes" => "snapshot_id:string since:string added:array removed:array changed:array verification:object",
        "asset explain" => "id:string carriers:array verification:object",
        "sat list" => "sats:array verification:object",
        "sat locate" => "sat:object verification:object",
        "sat extract" | "inscription send" | "inscription salvage" => "psbt:string psbt_sha256:string intent:object analysis:object fee_sats:integer safe_to_send:boolean dry_run:boolean",
        "grant show" | "grant set" | "grant revoke" => "grant:object? active:boolean account_index:integer network:string used_and_reserved_24h:object",
        "operation list" => "operations:array",
        "transfer plan" | "transfer approve" | "transfer execute" | "transfer cancel" | "operation status" => "plan_id:string review_hash:string state:string kind:string account_index:integer network:string profile:string expires_at_unix:integer fee_sats:integer inputs:array outputs:array intent:object txid:string? policy_hash:string created_at_unix:integer next_action:string assets_match_index:boolean? psbt_sha256:string conflict_txid:string?",
        _ => return None,
    };
    let mut properties = serde_json::Map::new();
    for field in fields.split_ascii_whitespace() {
        let (key, ty) = field.split_once(':').expect("static result field");
        let schema = match ty.strip_suffix('?') {
            Some(inner) => json!({"type":[inner, "null"]}),
            None => json!({"type":ty}),
        };
        properties.insert(key.to_owned(), schema);
    }
    Some(
        json!({"type":"object", "required":properties.keys().collect::<Vec<_>>(), "properties":properties}),
    )
}

/// The boolean flags describe the usual invocation. For commands with flags
/// that change effects, expose the condition separately for agent planning.
fn classify_command_mutability(name: &str) -> (bool, bool) {
    match name {
        "setup" | "config set" | "config unset" | "lock clear" => (true, false),
        "message sign" | "wallet init" | "wallet import" | "wallet migrate" | "sync chain"
        | "sync ordinals" | "psbt create" | "psbt sign" | "psbt sign-batch" | "psbt broadcast"
        | "sale authorize" | "rune send" | "rune send-batch" | "account use" | "snapshot save"
        | "snapshot restore" | "scenario mine" | "scenario fund" | "scenario reset"
        | "transfer plan" | "transfer execute" | "transfer cancel" | "transfer approve"
        | "grant set" | "grant revoke" => (true, true),
        "grant show" => (false, true),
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
            default_code: concat!(
                "policy_blocked|spending_policy_blocked|",
                "sale_asset_mismatch|sale_proceeds_below_minimum|sale_lockbox_unsafe|sale_ack_required|",
                "unconfirmed_change_envelope_capable|unconfirmed_change_witness_changed|",
                "unconfirmed_change_protected|unconfirmed_change_foreign_sats|",
                "unconfirmed_change_rune_route|unconfirmed_change_stale|",
                "unconfirmed_change_no_longer_pending|unconfirmed_change_unavailable"
            )
            .to_string(),
            retryable_by_default: false,
            description: concat!(
                "Blocked by Ordinal/Rune Shield strict policy ('policy_blocked'), ",
                "SpendingPolicy guardrails ('spending_policy_blocked'), ",
                "sale authorization safety gates ('sale_asset_mismatch', 'sale_proceeds_below_minimum', 'sale_lockbox_unsafe', 'sale_ack_required'), ",
                "or unconfirmed-change provenance proofs ('unconfirmed_change_envelope_capable', 'unconfirmed_change_witness_changed', 'unconfirmed_change_protected', 'unconfirmed_change_foreign_sats', 'unconfirmed_change_rune_route', 'unconfirmed_change_stale', 'unconfirmed_change_no_longer_pending', 'unconfirmed_change_unavailable')."
            )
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
            variant:"Transfer".into(),error_type:"policy".into(),exit_code:14,
            default_code:"input_reserved".into(),retryable_by_default:false,
            description:"An existing transfer holds an input. Inspect operation list.".into()
        },
        ErrorCodeInfo {
            variant:"Transfer".into(),error_type:"policy".into(),exit_code:14,
            default_code:"approval_required".into(),retryable_by_default:false,
            description:"Independent operator approval is required before execution.".into()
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
        let doc = build_schema_document(None, false).expect("full schema");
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
        let policy_error = errors
            .iter()
            .find(|entry| entry["variant"] == "Policy")
            .expect("Policy error_codes entry");
        let policy_default_code = policy_error["default_code"]
            .as_str()
            .expect("Policy default_code string");
        let policy_description = policy_error["description"]
            .as_str()
            .expect("Policy description string");
        for expected_subcode in [
            "policy_blocked",
            "spending_policy_blocked",
            "sale_",
            "sale_asset_mismatch",
            "sale_proceeds_below_minimum",
            "sale_lockbox_unsafe",
            "sale_ack_required",
            "unconfirmed_change_",
            "unconfirmed_change_envelope_capable",
            "unconfirmed_change_witness_changed",
            "unconfirmed_change_protected",
            "unconfirmed_change_foreign_sats",
            "unconfirmed_change_rune_route",
            "unconfirmed_change_stale",
            "unconfirmed_change_no_longer_pending",
            "unconfirmed_change_unavailable",
        ] {
            assert!(
                policy_default_code.contains(expected_subcode),
                "Policy default_code missing '{expected_subcode}': {policy_default_code}"
            );
            assert!(
                policy_description.contains(expected_subcode),
                "Policy description missing '{expected_subcode}': {policy_description}"
            );
        }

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
        let filtered =
            build_schema_document(Some("psbt create"), false).expect("psbt create schema");
        let cmds = filtered["commands"].as_array().unwrap();
        assert_eq!(cmds.len(), 1);
        assert_eq!(cmds[0]["name"], "psbt create");
        assert_eq!(cmds[0]["mutating"], true);

        let group = build_schema_document(Some("rune"), false).expect("rune group schema");
        let rune_cmds = group["commands"].as_array().unwrap();
        assert!(rune_cmds.iter().any(|cmd| cmd["name"] == "rune send-batch"));

        let err =
            build_schema_document(Some("nonexistent cmd"), false).expect_err("unknown rejected");
        assert!(matches!(err, crate::error::AppError::NotFound(_)));
    }
}
