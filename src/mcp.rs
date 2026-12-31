//! Opt-in stdio JSON-RPC 2.0 Model Context Protocol (MCP) server (`--features mcp`).
//!
//! Security guarantees:
//! - Forces `agent = true`, `yes = true`, `ascii = true`, and `PolicyMode::Strict` on every tool call.
//! - Every mutating tool executes through `crate::dispatch`, inheriting `ProfileLock` (`needs_lock`),
//!   unbypassable `SpendingPolicy` guardrails, and live fail-closed Ordinal/Rune Shield analysis.
//! - Never writes non-JSON-RPC output to stdout (diagnostic messages go to stderr only).

use crate::cli::{
    AddressArgs, AddressKind, Cli, Command, InscriptionAction, InscriptionArgs, McpAction, McpArgs,
    MessageAction, MessageArgs, MessageProofFormatArg, PolicyAction, PolicyArgs, PolicyMode,
    PsbtAction, PsbtArgs, RuneAction, RuneArgs, SaleAction, SaleArgs, SyncArgs, SyncTarget,
    TxAction, TxArgs, UtxoAction, UtxoArgs, WalletAction, WalletArgs,
};
use crate::error::AppError;
use crate::output::{AgentPresenter, CommandOutput, Presenter};
use crate::paths::validate_profile_name;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const PROTOCOL_VERSION: &str = "2024-11-05";
const JSONRPC_VERSION: &str = "2.0";

const ERR_PARSE: i32 = -32700;
const ERR_INVALID_REQUEST: i32 = -32600;
const ERR_METHOD_NOT_FOUND: i32 = -32601;
const ERR_INVALID_PARAMS: i32 = -32602;

pub async fn run(cli: &Cli, args: &McpArgs) -> Result<CommandOutput, AppError> {
    match &args.action {
        McpAction::Serve => {
            serve_stdio(cli).await?;
            Ok(CommandOutput::Message("mcp server stopped".to_string()))
        }
    }
}

async fn serve_stdio(base_cli: &Cli) -> Result<(), AppError> {
    let stdin = tokio::io::stdin();
    let mut stdout = tokio::io::stdout();
    let mut lines = BufReader::new(stdin).lines();

    while let Some(line) = lines
        .next_line()
        .await
        .map_err(|e| AppError::Io(format!("mcp stdin read error: {e}")))?
    {
        if line.trim().is_empty() {
            continue;
        }
        if let Some(response) = handle_rpc_line(base_cli, &line).await {
            let mut serialized = serde_json::to_string(&response)
                .map_err(|e| AppError::Internal(format!("mcp response serialize error: {e}")))?;
            serialized.push('\n');
            stdout
                .write_all(serialized.as_bytes())
                .await
                .map_err(|e| AppError::Io(format!("mcp stdout write error: {e}")))?;
            stdout
                .flush()
                .await
                .map_err(|e| AppError::Io(format!("mcp stdout flush error: {e}")))?;
        }
    }
    Ok(())
}

/// Process a single newline-delimited JSON-RPC 2.0 request/notification line.
/// Returns `None` for notifications (requests without an `id`).
pub(crate) async fn handle_rpc_line(base_cli: &Cli, line: &str) -> Option<Value> {
    let msg: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(err) => {
            return Some(rpc_error(
                Value::Null,
                ERR_PARSE,
                format!("parse error: {err}"),
                None,
            ));
        }
    };

    let Some(obj) = msg.as_object() else {
        return Some(rpc_error(
            Value::Null,
            ERR_INVALID_REQUEST,
            "JSON-RPC request must be a JSON object".to_string(),
            None,
        ));
    };

    let id = obj.get("id").cloned();
    let is_notification = id.is_none();

    if obj.get("jsonrpc").and_then(Value::as_str) != Some(JSONRPC_VERSION) {
        return id.map(|req_id| {
            rpc_error(
                req_id,
                ERR_INVALID_REQUEST,
                "jsonrpc field must be \"2.0\"".to_string(),
                None,
            )
        });
    }

    let Some(method) = obj.get("method").and_then(Value::as_str) else {
        return id.map(|req_id| {
            rpc_error(
                req_id,
                ERR_INVALID_REQUEST,
                "missing string method field".to_string(),
                None,
            )
        });
    };

    // MCP notifications never receive a response.
    if is_notification || method.starts_with("notifications/") {
        return None;
    }

    let req_id = id.unwrap_or(Value::Null);
    let params = obj.get("params").cloned().unwrap_or_else(|| json!({}));

    let response = match method {
        "initialize" => {
            let requested_protocol = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or(PROTOCOL_VERSION);
            let negotiated = match requested_protocol {
                "2024-11-05" | "2025-03-26" => requested_protocol,
                _ => PROTOCOL_VERSION,
            };
            rpc_ok(
                req_id,
                json!({
                    "protocolVersion": negotiated,
                    "capabilities": {
                        "tools": {
                            "listChanged": false
                        }
                    },
                    "serverInfo": {
                        "name": "zinc-cli",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }),
            )
        }
        "ping" => rpc_ok(req_id, json!({})),
        "tools/list" => rpc_ok(req_id, json!({ "tools": tool_definitions() })),
        "tools/call" => handle_tool_call(base_cli, req_id, &params).await,
        other => rpc_error(
            req_id,
            ERR_METHOD_NOT_FOUND,
            format!("method not found: {other}"),
            None,
        ),
    };

    Some(response)
}

async fn handle_tool_call(base_cli: &Cli, req_id: Value, params: &Value) -> Value {
    let Some(tool_name) = params.get("name").and_then(Value::as_str) else {
        return rpc_error(
            req_id,
            ERR_INVALID_PARAMS,
            "tools/call requires string 'name'".to_string(),
            None,
        );
    };
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
    if !args.is_object() {
        return rpc_error(
            req_id,
            ERR_INVALID_PARAMS,
            "tools/call 'arguments' must be a JSON object".to_string(),
            None,
        );
    }

    let call_cli = match build_tool_cli(base_cli, tool_name, &args) {
        Ok(c) => c,
        Err(msg) => return rpc_error(req_id, ERR_INVALID_PARAMS, msg, None),
    };

    match Box::pin(crate::dispatch(&call_cli)).await {
        Ok(output) => {
            let rendered = AgentPresenter::new().render(&output);
            let structured: Value =
                serde_json::from_str(&rendered).unwrap_or_else(|_| Value::String(rendered.clone()));
            rpc_ok(
                req_id,
                json!({
                    "content": [{
                        "type": "text",
                        "text": rendered
                    }],
                    "structuredContent": structured,
                    "isError": false
                }),
            )
        }
        Err(app_err) => {
            let envelope = app_err.to_envelope(None);
            let envelope_json = serde_json::to_value(&envelope).unwrap_or_else(|_| {
                json!({
                    "exit_code": app_err.exit_code(),
                    "type": app_err.tag(),
                    "code": app_err.code(),
                    "message": app_err.to_string()
                })
            });
            let text = serde_json::to_string_pretty(&envelope_json)
                .unwrap_or_else(|_| app_err.to_string());
            rpc_ok(
                req_id,
                json!({
                    "content": [{
                        "type": "text",
                        "text": text
                    }],
                    "structuredContent": envelope_json,
                    "isError": true
                }),
            )
        }
    }
}

fn build_tool_cli(base_cli: &Cli, tool_name: &str, args: &Value) -> Result<Cli, String> {
    let mut call_cli = base_cli.clone();
    // Always force strict policy and non-interactive agent mode inside MCP.
    call_cli.agent = true;
    call_cli.yes = true;
    call_cli.ascii = true;
    call_cli.password_stdin = false;
    call_cli.policy_mode = Some(PolicyMode::Strict);

    if let Some(profile) = opt_str(args, "profile")? {
        validate_profile_name(&profile).map_err(|e| e.to_string())?;
        call_cli.profile = Some(profile);
    }

    let command = match tool_name {
        "wallet_info" => Command::Wallet(WalletArgs {
            action: WalletAction::Info,
        }),
        "balance" => Command::Balance,
        "utxo_list" => Command::Utxo(UtxoArgs {
            action: UtxoAction::List {
                limit: opt_usize(args, "limit")?,
                spendable_only: opt_bool(args, "spendable_only")?.unwrap_or(false),
                sync: opt_bool(args, "sync")?.unwrap_or(false),
            },
        }),
        "inscription_list" => Command::Inscription(InscriptionArgs {
            action: InscriptionAction::List {
                limit: opt_usize(args, "limit")?,
            },
        }),
        "rune_list" => Command::Rune(RuneArgs {
            action: RuneAction::List {
                limit: opt_usize(args, "limit")?,
                sync: opt_bool(args, "sync")?.unwrap_or(false),
            },
        }),
        "address_taproot" => Command::Address(AddressArgs {
            kind: AddressKind::Taproot {
                index: opt_u32(args, "index")?,
                new: opt_bool(args, "new")?.unwrap_or(false),
            },
        }),
        "address_payment" => Command::Address(AddressArgs {
            kind: AddressKind::Payment {
                index: opt_u32(args, "index")?,
                new: opt_bool(args, "new")?.unwrap_or(false),
            },
        }),
        "sync_chain" => Command::Sync(SyncArgs {
            target: SyncTarget::Chain,
        }),
        "sync_ordinals" => Command::Sync(SyncArgs {
            target: SyncTarget::Ordinals,
        }),
        "tx_list" => Command::Tx(TxArgs {
            action: TxAction::List {
                limit: opt_usize(args, "limit")?,
            },
        }),
        "psbt_create" => Command::Psbt(PsbtArgs {
            action: PsbtAction::Create {
                to: req_str(args, "to")?,
                amount_sats: req_u64(args, "amount_sats")?,
                fee_rate: req_f64(args, "fee_rate")?,
                out_file: None,
                dry_run: opt_bool(args, "dry_run")?.unwrap_or(false),
            },
        }),
        "psbt_analyze" => Command::Psbt(PsbtArgs {
            action: PsbtAction::Analyze {
                psbt: Some(req_str(args, "psbt")?),
                psbt_file: None,
                psbt_stdin: false,
                offline: opt_bool(args, "offline")?.unwrap_or(false),
            },
        }),
        "psbt_sign" => Command::Psbt(PsbtArgs {
            action: PsbtAction::Sign {
                psbt: Some(req_str(args, "psbt")?),
                psbt_file: None,
                psbt_stdin: false,
                sign_inputs: opt_str(args, "sign_inputs")?,
                sighash: opt_u8(args, "sighash")?,
                finalize: opt_bool(args, "finalize")?.unwrap_or(false),
                out_file: None,
                dry_run: opt_bool(args, "dry_run")?.unwrap_or(false),
            },
        }),
        "psbt_broadcast" => Command::Psbt(PsbtArgs {
            action: PsbtAction::Broadcast {
                psbt: Some(req_str(args, "psbt")?),
                psbt_file: None,
                psbt_stdin: false,
                dry_run: opt_bool(args, "dry_run")?.unwrap_or(false),
            },
        }),
        "psbt_sign_batch" => {
            let entries_val = args
                .get("entries")
                .ok_or_else(|| "missing required parameter 'entries'".to_string())?;
            let batch_json = serde_json::to_string(&json!({ "entries": entries_val }))
                .map_err(|e| format!("invalid entries payload: {e}"))?;
            Command::Psbt(PsbtArgs {
                action: PsbtAction::SignBatch {
                    batch: Some(batch_json),
                    batch_file: None,
                    batch_stdin: false,
                    out_file: None,
                    dry_run: opt_bool(args, "dry_run")?.unwrap_or(false),
                },
            })
        }
        "sale_review" => Command::Sale(SaleArgs {
            action: SaleAction::Review {
                psbt: Some(req_str(args, "psbt")?),
                psbt_file: None,
                psbt_stdin: false,
                parent_psbt: opt_str(args, "parent_psbt")?,
                parent_psbt_file: None,
                sighash: opt_u8(args, "sighash")?,
            },
        }),
        "sale_authorize" => Command::Sale(SaleArgs {
            action: SaleAction::Authorize {
                psbt: Some(req_str(args, "psbt")?),
                psbt_file: None,
                psbt_stdin: false,
                parent_psbt: opt_str(args, "parent_psbt")?,
                parent_psbt_file: None,
                sighash: opt_u8(args, "sighash")?,
                min_proceeds_sats: opt_u64(args, "min_proceeds_sats")?,
                dispose_rune: opt_string_vec(args, "dispose_runes")?,
                dispose_inscription: opt_string_vec(args, "dispose_inscriptions")?,
                ack_carrier_disposal: opt_bool(args, "ack_carrier_disposal")?.unwrap_or(false),
                out_file: None,
                dry_run: opt_bool(args, "dry_run")?.unwrap_or(false),
            },
        }),
        "rune_send" => Command::Rune(RuneArgs {
            action: RuneAction::Send {
                rune: req_str(args, "rune")?,
                to: req_str(args, "to")?,
                amount: req_str(args, "amount")?,
                fee_rate: req_f64(args, "fee_rate")?,
                out_file: None,
                dry_run: opt_bool(args, "dry_run")?.unwrap_or(false),
            },
        }),
        "message_sign" => Command::Message(MessageArgs {
            action: MessageAction::Sign {
                address: req_str(args, "address")?,
                message: Some(req_str(args, "message")?),
                message_stdin: false,
                format: opt_message_format(args, "format")?,
            },
        }),
        "message_verify" => {
            if let Some(net) = opt_str(args, "network")? {
                call_cli.network = Some(net);
                call_cli.explicit_network = true;
            }
            Command::Message(MessageArgs {
                action: MessageAction::Verify {
                    address: req_str(args, "address")?,
                    message: Some(req_str(args, "message")?),
                    message_stdin: false,
                    signature: req_str(args, "signature")?,
                    format: opt_message_format(args, "format")?,
                },
            })
        }
        "policy_show" => Command::Policy(PolicyArgs {
            action: PolicyAction::Show,
        }),
        "doctor" => Command::Doctor,
        other => return Err(format!("unknown MCP tool: {other}")),
    };

    call_cli.command = command;
    Ok(call_cli)
}

fn req_str(args: &Value, key: &str) -> Result<String, String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(ToString::to_string)
        .ok_or_else(|| format!("missing required string argument '{key}'"))
}

fn opt_str(args: &Value, key: &str) -> Result<Option<String>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        _ => Err(format!("argument '{key}' must be a string")),
    }
}

fn opt_bool(args: &Value, key: &str) -> Result<Option<bool>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        _ => Err(format!("argument '{key}' must be a boolean")),
    }
}

fn req_u64(args: &Value, key: &str) -> Result<u64, String> {
    args.get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("missing required unsigned integer argument '{key}'"))
}

fn opt_usize(args: &Value, key: &str) -> Result<Option<usize>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let n = v
                .as_u64()
                .ok_or_else(|| format!("argument '{key}' must be an unsigned integer"))?;
            usize::try_from(n)
                .map(Some)
                .map_err(|_| format!("argument '{key}' overflows usize"))
        }
    }
}

fn opt_u32(args: &Value, key: &str) -> Result<Option<u32>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let n = v
                .as_u64()
                .ok_or_else(|| format!("argument '{key}' must be an unsigned integer"))?;
            u32::try_from(n)
                .map(Some)
                .map_err(|_| format!("argument '{key}' overflows u32"))
        }
    }
}

fn opt_u8(args: &Value, key: &str) -> Result<Option<u8>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let n = v
                .as_u64()
                .ok_or_else(|| format!("argument '{key}' must be an unsigned integer"))?;
            u8::try_from(n)
                .map(Some)
                .map_err(|_| format!("argument '{key}' overflows u8"))
        }
    }
}

fn opt_u64(args: &Value, key: &str) -> Result<Option<u64>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .ok_or_else(|| format!("argument '{key}' must be an unsigned integer"))
            .map(Some),
    }
}

fn opt_string_vec(args: &Value, key: &str) -> Result<Vec<String>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(vec![]),
        Some(Value::Array(items)) => items
            .iter()
            .map(|v| {
                v.as_str()
                    .map(ToString::to_string)
                    .ok_or_else(|| format!("argument '{key}' must be an array of strings"))
            })
            .collect(),
        Some(_) => Err(format!("argument '{key}' must be an array of strings")),
    }
}

fn req_f64(args: &Value, key: &str) -> Result<f64, String> {
    args.get(key)
        .and_then(Value::as_f64)
        .ok_or_else(|| format!("missing required number argument '{key}'"))
}

fn opt_message_format(args: &Value, key: &str) -> Result<Option<MessageProofFormatArg>, String> {
    match opt_str(args, key)? {
        None => Ok(None),
        Some(s) => match s.as_str() {
            "bare-base64" => Ok(Some(MessageProofFormatArg::BareBase64)),
            "prefixed" => Ok(Some(MessageProofFormatArg::Prefixed)),
            other => Err(format!(
                "invalid format '{other}': expected 'bare-base64' or 'prefixed'"
            )),
        },
    }
}

fn rpc_ok(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": JSONRPC_VERSION,
        "id": id,
        "result": result
    })
}

fn rpc_error(id: Value, code: i32, message: String, data: Option<Value>) -> Value {
    let mut err = json!({
        "code": code,
        "message": message
    });
    if let Some(d) = data {
        err["data"] = d;
    }
    json!({
        "jsonrpc": JSONRPC_VERSION,
        "id": id,
        "error": err
    })
}

pub(crate) fn tool_definitions() -> Vec<Value> {
    vec![
        tool(
            "wallet_info",
            "Read active wallet profile metadata (network, scheme, vault mode, passphrase flag, cache state).",
            json!({
                "type": "object",
                "properties": { "profile": { "type": "string" } },
                "additionalProperties": false
            }),
        ),
        tool(
            "balance",
            "Read total, spendable, and inscribed/protected satoshi balances from the wallet.",
            json!({
                "type": "object",
                "properties": { "profile": { "type": "string" } },
                "additionalProperties": false
            }),
        ),
        tool(
            "utxo_list",
            "List wallet UTXOs with confirmation and inscription/rune/rare-sat protection metadata.",
            json!({
                "type": "object",
                "properties": {
                    "profile": { "type": "string" },
                    "limit": { "type": "integer", "minimum": 1 },
                    "spendable_only": { "type": "boolean" },
                    "sync": { "type": "boolean" }
                },
                "additionalProperties": false
            }),
        ),
        tool(
            "inscription_list",
            "List wallet inscriptions sorted newest-first.",
            json!({
                "type": "object",
                "properties": {
                    "profile": { "type": "string" },
                    "limit": { "type": "integer", "minimum": 1 }
                },
                "additionalProperties": false
            }),
        ),
        tool(
            "rune_list",
            "List wallet Rune balances (cached or with live sync).",
            json!({
                "type": "object",
                "properties": {
                    "profile": { "type": "string" },
                    "limit": { "type": "integer", "minimum": 1 },
                    "sync": { "type": "boolean" }
                },
                "additionalProperties": false
            }),
        ),
        tool(
            "address_taproot",
            "Derive or inspect a Taproot (Ordinals/Vault) address.",
            json!({
                "type": "object",
                "properties": {
                    "profile": { "type": "string" },
                    "index": { "type": "integer", "minimum": 0 },
                    "new": { "type": "boolean" }
                },
                "additionalProperties": false
            }),
        ),
        tool(
            "address_payment",
            "Derive or inspect a Payment address (dual scheme).",
            json!({
                "type": "object",
                "properties": {
                    "profile": { "type": "string" },
                    "index": { "type": "integer", "minimum": 0 },
                    "new": { "type": "boolean" }
                },
                "additionalProperties": false
            }),
        ),
        tool(
            "sync_chain",
            "Sync wallet UTXO/chain state against the configured Esplora endpoint.",
            json!({
                "type": "object",
                "properties": { "profile": { "type": "string" } },
                "additionalProperties": false
            }),
        ),
        tool(
            "sync_ordinals",
            "Sync chain state and run verified Ord reconciliation (inscriptions, runes, rare sats).",
            json!({
                "type": "object",
                "properties": { "profile": { "type": "string" } },
                "additionalProperties": false
            }),
        ),
        tool(
            "tx_list",
            "List paginated wallet transaction activity from Esplora.",
            json!({
                "type": "object",
                "properties": {
                    "profile": { "type": "string" },
                    "limit": { "type": "integer", "minimum": 1 }
                },
                "additionalProperties": false
            }),
        ),
        tool(
            "psbt_create",
            "Create an unsigned BTC transfer PSBT after live Ord reconciliation and spending guardrail enforcement.",
            json!({
                "type": "object",
                "required": ["to", "amount_sats", "fee_rate"],
                "properties": {
                    "profile": { "type": "string" },
                    "to": { "type": "string" },
                    "amount_sats": { "type": "integer", "minimum": 1 },
                    "fee_rate": { "type": "number", "exclusiveMinimum": 0 },
                    "dry_run": { "type": "boolean" }
                },
                "additionalProperties": false
            }),
        ),
        tool(
            "psbt_analyze",
            "Analyze a base64 PSBT with Ordinal/Rune Shield (live verification by default, or offline).",
            json!({
                "type": "object",
                "required": ["psbt"],
                "properties": {
                    "profile": { "type": "string" },
                    "psbt": { "type": "string" },
                    "offline": { "type": "boolean" }
                },
                "additionalProperties": false
            }),
        ),
        tool(
            "psbt_sign",
            "Sign a base64 PSBT under strict Ordinal Shield and SpendingPolicy enforcement (Seed profile required).",
            json!({
                "type": "object",
                "required": ["psbt"],
                "properties": {
                    "profile": { "type": "string" },
                    "psbt": { "type": "string" },
                    "sign_inputs": { "type": "string" },
                    "sighash": { "type": "integer", "minimum": 0, "maximum": 255 },
                    "finalize": { "type": "boolean" },
                    "dry_run": { "type": "boolean" }
                },
                "additionalProperties": false
            }),
        ),
        tool(
            "psbt_broadcast",
            "Broadcast a finalized base64 PSBT under strict Ordinal Shield and SpendingPolicy enforcement.",
            json!({
                "type": "object",
                "required": ["psbt"],
                "properties": {
                    "profile": { "type": "string" },
                    "psbt": { "type": "string" },
                    "dry_run": { "type": "boolean" }
                },
                "additionalProperties": false
            }),
        ),
        tool(
            "psbt_sign_batch",
            "Sign a batch of 1-16 base64 PSBTs atomically under one unlock, live Ord reconciliation, strict Shield, and SpendingPolicy.",
            json!({
                "type": "object",
                "required": ["entries"],
                "properties": {
                    "profile": { "type": "string" },
                    "entries": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": 16,
                        "items": {
                            "type": "object",
                            "required": ["id", "psbt"],
                            "properties": {
                                "id": { "type": "string" },
                                "psbt": { "type": "string" },
                                "sign_inputs": { "type": "array", "items": { "type": "integer", "minimum": 0 } },
                                "sighash": { "type": "integer", "minimum": 0, "maximum": 255 },
                                "finalize": { "type": "boolean" }
                            },
                            "additionalProperties": false
                        }
                    },
                    "dry_run": { "type": "boolean" }
                },
                "additionalProperties": false
            }),
        ),
        tool(
            "sale_review",
            "Review a carrier-disposal sale PSBT (key-path or 2-of-2 Taproot lockbox) via Core SignatureAuthorization without signing.",
            json!({
                "type": "object",
                "required": ["psbt"],
                "properties": {
                    "profile": { "type": "string" },
                    "psbt": { "type": "string" },
                    "parent_psbt": { "type": "string" },
                    "sighash": { "type": "integer", "enum": [129, 131] }
                },
                "additionalProperties": false
            }),
        ),
        tool(
            "sale_authorize",
            "Authorize explicit carrier disposal (0x83/0x81) for verified Rune/Inscription listings or 2-of-2 Taproot lockboxes.",
            json!({
                "type": "object",
                "required": ["psbt"],
                "properties": {
                    "profile": { "type": "string" },
                    "psbt": { "type": "string" },
                    "parent_psbt": { "type": "string" },
                    "sighash": { "type": "integer", "enum": [129, 131] },
                    "min_proceeds_sats": { "type": "integer", "minimum": 1 },
                    "dispose_runes": { "type": "array", "items": { "type": "string" } },
                    "dispose_inscriptions": { "type": "array", "items": { "type": "string" } },
                    "ack_carrier_disposal": { "type": "boolean" },
                    "dry_run": { "type": "boolean" }
                },
                "additionalProperties": false
            }),
        ),
        tool(
            "rune_send",
            "Build an audited Rune transfer PSBT after live Ord reconciliation, SpendingPolicy, and Shield checks.",
            json!({
                "type": "object",
                "required": ["rune", "to", "amount", "fee_rate"],
                "properties": {
                    "profile": { "type": "string" },
                    "rune": { "type": "string" },
                    "to": { "type": "string" },
                    "amount": { "type": "string" },
                    "fee_rate": { "type": "number", "exclusiveMinimum": 0 },
                    "dry_run": { "type": "boolean" }
                },
                "additionalProperties": false
            }),
        ),
        tool(
            "message_sign",
            "Create a BIP-322 simple message proof for an owned wallet address (Seed profile required).",
            json!({
                "type": "object",
                "required": ["address", "message"],
                "properties": {
                    "profile": { "type": "string" },
                    "address": { "type": "string" },
                    "message": { "type": "string" },
                    "format": { "type": "string", "enum": ["bare-base64", "prefixed"] }
                },
                "additionalProperties": false
            }),
        ),
        tool(
            "message_verify",
            "Verify a BIP-322 simple message proof offline (no wallet profile required).",
            json!({
                "type": "object",
                "required": ["address", "message", "signature"],
                "properties": {
                    "profile": { "type": "string" },
                    "network": { "type": "string", "enum": ["bitcoin", "signet", "testnet", "regtest"] },
                    "address": { "type": "string" },
                    "message": { "type": "string" },
                    "signature": { "type": "string" },
                    "format": { "type": "string", "enum": ["bare-base64", "prefixed"] }
                },
                "additionalProperties": false
            }),
        ),
        tool(
            "policy_show",
            "Show active merged spending guardrails and their user/system policy sources.",
            json!({
                "type": "object",
                "properties": { "profile": { "type": "string" } },
                "additionalProperties": false
            }),
        ),
        tool(
            "doctor",
            "Check connectivity and health of configured Esplora and Ord endpoints.",
            json!({
                "type": "object",
                "properties": { "profile": { "type": "string" } },
                "additionalProperties": false
            }),
        ),
    ]
}

fn tool(name: &str, description: &str, input_schema: Value) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": input_schema
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use zinc_core::message_signing::{
        MessageEncoding, SimpleMessageRequestV1, SimpleProofFormat, SimpleProofScheme,
    };
    use zinc_core::{AddressScheme, Network, WalletBuilder, ZincMnemonic};

    fn test_base_cli(data_dir: &std::path::Path) -> Cli {
        let mut cli = Cli::try_parse_from(["zinc-cli", "mcp", "serve"]).expect("parse mcp serve");
        cli.data_dir = Some(data_dir.to_path_buf());
        cli.profile = Some("default".to_string());
        // Even if server was invoked with warn mode, tool calls MUST force strict.
        cli.policy_mode = Some(PolicyMode::Warn);
        cli
    }

    #[tokio::test]
    async fn mcp_handles_initialize_ping_notifications_and_tools_list() {
        let dir = std::env::temp_dir().join(format!("zinc-cli-mcp-{}", std::process::id()));
        let cli = test_base_cli(&dir);

        let init = handle_rpc_line(
            &cli,
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}}"#,
        )
        .await
        .expect("initialize response");
        assert_eq!(init["id"], 1);
        assert_eq!(init["result"]["protocolVersion"], "2024-11-05");
        assert_eq!(init["result"]["serverInfo"]["name"], "zinc-cli");

        // Notifications return None (no stdout response).
        assert!(handle_rpc_line(
            &cli,
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#
        )
        .await
        .is_none());

        let ping = handle_rpc_line(&cli, r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#)
            .await
            .expect("ping response");
        assert_eq!(ping["result"], json!({}));

        let list = handle_rpc_line(&cli, r#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#)
            .await
            .expect("tools/list response");
        let tools = list["result"]["tools"].as_array().expect("tools array");
        assert_eq!(tools.len(), 22);
        let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
        for required in [
            "wallet_info",
            "balance",
            "utxo_list",
            "inscription_list",
            "rune_list",
            "address_taproot",
            "address_payment",
            "sync_chain",
            "sync_ordinals",
            "tx_list",
            "psbt_create",
            "psbt_analyze",
            "psbt_sign",
            "psbt_broadcast",
            "rune_send",
            "message_sign",
            "message_verify",
            "policy_show",
            "doctor",
        ] {
            assert!(names.contains(&required), "missing MCP tool '{required}'");
        }
    }

    #[tokio::test]
    async fn mcp_tool_call_forces_strict_mode_and_executes_policy_and_message_verify() {
        let dir = std::env::temp_dir().join(format!("zinc-cli-mcp-call-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("policy.json"), r#"{"max_sats_per_tx": 12345}"#).unwrap();

        let cli = test_base_cli(&dir);

        // Verify build_tool_cli forces Strict + Agent mode.
        let built = build_tool_cli(&cli, "policy_show", &json!({})).expect("build cli");
        assert!(built.agent);
        assert_eq!(built.effective_policy_mode(), PolicyMode::Strict);

        // policy_show returns active spending policy.
        let pol_resp = handle_rpc_line(
            &cli,
            r#"{"jsonrpc":"2.0","id":"p1","method":"tools/call","params":{"name":"policy_show","arguments":{}}}"#,
        )
        .await
        .expect("policy_show response");
        assert_eq!(pol_resp["result"]["isError"], false);
        assert_eq!(
            pol_resp["result"]["structuredContent"]["effective"]["max_sats_per_tx"],
            12345
        );

        // message_verify works offline via MCP without any wallet profile.
        let mnemonic = ZincMnemonic::parse(
            "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about",
        )
        .unwrap();
        let wallet = WalletBuilder::from_mnemonic(Network::Signet, &mnemonic)
            .with_scheme(AddressScheme::Dual)
            .build()
            .unwrap();
        let addr = wallet.peek_taproot_address(0).to_string();
        let sig = wallet
            .sign_message_simple(&SimpleMessageRequestV1 {
                version: 1,
                scheme: SimpleProofScheme::Bip322Simple,
                address: addr.clone(),
                message: "hello mcp".to_string(),
                encoding: MessageEncoding::Utf8,
                format: SimpleProofFormat::BareBase64,
            })
            .unwrap();

        let verify_req = json!({
            "jsonrpc": "2.0",
            "id": "m1",
            "method": "tools/call",
            "params": {
                "name": "message_verify",
                "arguments": {
                    "address": addr,
                    "message": "hello mcp",
                    "signature": sig
                }
            }
        });
        let verify_resp = handle_rpc_line(&cli, &verify_req.to_string())
            .await
            .expect("verify response");
        assert_eq!(verify_resp["result"]["isError"], false);
        assert_eq!(verify_resp["result"]["structuredContent"]["valid"], true);

        // Unknown tool returns JSON-RPC invalid params error (-32602).
        let unknown = handle_rpc_line(
            &cli,
            r#"{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"nope","arguments":{}}}"#,
        )
        .await
        .expect("unknown tool response");
        assert_eq!(unknown["error"]["code"], ERR_INVALID_PARAMS);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
