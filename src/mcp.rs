//! Stdio MCP server. Only explicitly granted tools are advertised or dispatched.
//! Every wallet action uses the CLI policy, profile lock, and idempotency paths.

use crate::assets_cli::{
    AssetAction, AssetArgs, BalanceArgs, PlanArgs, PortfolioAction, PortfolioArgs, SatAction,
    SatArgs,
};
use crate::cli::{
    AddressArgs, AddressKind, Cli, Command, InscriptionAction, InscriptionArgs, McpAction, McpArgs,
    McpCapability as Capability, MessageAction, MessageArgs, MessageProofFormatArg, PolicyAction,
    PolicyArgs, PolicyMode, PsbtAction, PsbtArgs, RuneAction, RuneArgs, SaleAction, SaleArgs,
    SyncArgs, SyncTarget, TxAction, TxArgs, UtxoAction, UtxoArgs, WalletAction, WalletArgs,
};
use crate::commands::schema::{
    object, quantity_options, result_schema, rune_requests, transfer_schema,
};
use crate::config::NetworkArg;
use crate::error::AppError;
use crate::output::{AgentPresenter, CommandOutput, Presenter};
use crate::transfer::{OperationAction, OperationArgs, TransferAction, TransferArgs};
use crate::utils::parse_network;

use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const MODERN: &str = "2026-07-28";
const LEGACY: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
const JSONRPC_VERSION: &str = "2.0";
const PROTOCOL_KEY: &str = "io.modelcontextprotocol/protocolVersion";
const CLIENT_CAPS_KEY: &str = "io.modelcontextprotocol/clientCapabilities";
const CLIENT_INFO_KEY: &str = "io.modelcontextprotocol/clientInfo";

const ERR_PARSE: i32 = -32700;
const ERR_INVALID_REQUEST: i32 = -32600;
const ERR_METHOD_NOT_FOUND: i32 = -32601;
const ERR_INVALID_PARAMS: i32 = -32602;
const ERR_UNSUPPORTED_VERSION: i32 = -32022;

/// Stored only on the server's in-memory CLI. No client-supplied metadata
/// participates in authorization. Include wallet material in the fingerprint
/// so replacing a profile under the same name also requires a restart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Binding {
    profile: String,
    wallet: Option<(NetworkArg, u32, String)>,
}

impl Binding {
    fn capture(cli: &Cli) -> Result<Self, AppError> {
        let path = crate::profile_path(cli)?;
        let wallet = match crate::read_profile(&path) {
            Ok(p) => Some((
                p.network,
                p.account_index,
                crate::transfer::wallet_scope(&p, true),
            )),
            Err(AppError::NotFound(_)) => None,
            Err(e) => return Err(e),
        };
        Ok(Self {
            profile: crate::service_config(cli).profile.to_owned(),
            wallet,
        })
    }
}

/// Re-check the active account under the same lock as command execution.
pub(crate) fn check_binding(cli: &Cli) -> Result<(), AppError> {
    if let Some(expected) = &cli.mcp_binding {
        if &Binding::capture(cli)? != expected {
            return Err(AppError::Policy("MCP wallet, network or active account changed. Restart the server after reviewing the binding.".into()));
        }
        if expected.wallet.is_none() {
            return Err(AppError::NotFound("no wallet bound at MCP startup".into()));
        }
    }
    Ok(())
}

pub async fn run(cli: &Cli, args: &McpArgs) -> Result<CommandOutput, AppError> {
    let McpAction::Serve { account_index, .. } = &args.action;
    let mut server = cli.clone();
    let binding = Binding::capture(cli)?;
    if let Some((network, index, _)) = &binding.wallet {
        if account_index.is_some_and(|i| i != *index)
            || cli
                .network
                .as_deref()
                .map(parse_network)
                .transpose()?
                .is_some_and(|n| n != *network)
        {
            return Err(AppError::Config(
                "MCP account or network does not match the profile".into(),
            ));
        }
    } else if account_index.is_some() {
        return Err(AppError::NotFound(
            "cannot bind an account without an existing profile".into(),
        ));
    }
    server.mcp_binding = Some(binding);
    serve_stdio(&server).await?;
    Ok(CommandOutput::Message("mcp server stopped".to_string()))
}

fn permits(cli: &Cli, capability: Capability) -> bool {
    let Command::Mcp(McpArgs {
        action: McpAction::Serve { capabilities, .. },
    }) = &cli.command
    else {
        return false;
    };
    capability == Capability::Read || capabilities.contains(&capability)
}

#[derive(Default)]
struct Connection {
    legacy_initialized: bool,
    recent_calls: VecDeque<Instant>,
}

impl Connection {
    /// Limit the amount of wallet work a runaway agent can trigger on one
    /// stdio connection. No client identifiers or tool arguments are retained.
    fn retry_after(&mut self) -> Option<u64> {
        let window = Duration::from_secs(60);
        let now = Instant::now();
        while self
            .recent_calls
            .front()
            .is_some_and(|start| now.duration_since(*start) >= window)
        {
            self.recent_calls.pop_front();
        }
        if self.recent_calls.len() >= 120 {
            let elapsed = now.duration_since(self.recent_calls[0]);
            return Some(window.as_secs() - elapsed.as_secs());
        }
        self.recent_calls.push_back(now);
        None
    }
}

async fn serve_stdio(base_cli: &Cli) -> Result<(), AppError> {
    let stdin = tokio::io::stdin();
    let mut stdout = tokio::io::stdout();
    let mut lines = BufReader::new(stdin).lines();
    let mut connection = Connection::default();

    while let Some(line) = lines
        .next_line()
        .await
        .map_err(|e| AppError::Io(format!("mcp stdin read error: {e}")))?
    {
        if line.trim().is_empty() {
            continue;
        }
        if let Some(response) = handle_request(base_cli, &line, &mut connection).await {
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
async fn handle_request(base_cli: &Cli, line: &str, connection: &mut Connection) -> Option<Value> {
    let msg: Value = match crate::request::parse(line) {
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
    if !(req_id.is_string() || req_id.is_i64() || req_id.is_u64()) {
        return Some(rpc_error(
            Value::Null,
            ERR_INVALID_REQUEST,
            "invalid request id".into(),
            None,
        ));
    }
    let params = obj.get("params").cloned().unwrap_or_else(|| json!({}));
    if !params.is_object() {
        return Some(rpc_error(
            req_id,
            ERR_INVALID_PARAMS,
            "expected object params".into(),
            None,
        ));
    }
    let meta = &params["_meta"];
    let modern = (!connection.legacy_initialized && method != "initialize")
        || method == "server/discover"
        || meta.get(PROTOCOL_KEY).is_some()
        || meta.get(CLIENT_CAPS_KEY).is_some()
        || meta.get(CLIENT_INFO_KEY).is_some();
    if modern {
        let Some(version) = meta[PROTOCOL_KEY].as_str() else {
            return Some(rpc_error(
                req_id,
                ERR_INVALID_PARAMS,
                "missing protocol version in params._meta".into(),
                None,
            ));
        };
        if version != MODERN {
            return Some(rpc_error(
                req_id,
                ERR_UNSUPPORTED_VERSION,
                "Unsupported protocol version".into(),
                Some(json!({"supported":[MODERN], "requested":version})),
            ));
        }
        if !meta[CLIENT_CAPS_KEY].is_object()
            || meta
                .get(CLIENT_INFO_KEY)
                .is_some_and(|info| !info["name"].is_string() || !info["version"].is_string())
        {
            return Some(rpc_error(
                req_id,
                ERR_INVALID_PARAMS,
                "expected clientCapabilities object and valid optional clientInfo in params._meta"
                    .into(),
                None,
            ));
        }
    }
    let server_info = json!({"name":"zinc-cli", "version":env!("CARGO_PKG_VERSION")});
    let capabilities = json!({"tools":{"listChanged":false}});
    let mut response = match method {
        "initialize" if !modern => {
            connection.legacy_initialized = true;
            let negotiated = params["protocolVersion"]
                .as_str()
                .filter(|v| LEGACY.contains(v))
                .unwrap_or(LEGACY[0]);
            rpc_ok(
                req_id,
                json!({"protocolVersion":negotiated, "capabilities":capabilities, "serverInfo":server_info}),
            )
        }
        "server/discover" => rpc_ok(
            req_id,
            json!({
                "supportedVersions":[MODERN], "capabilities":capabilities, "serverInfo":server_info
            }),
        ),
        "ping" => rpc_ok(req_id, json!({})),
        "tools/list" => rpc_ok(req_id, json!({ "tools": tool_definitions(base_cli) })),
        "tools/call" => match connection.retry_after() {
            Some(wait) => tool_result(
                req_id,
                json!({
                    "type":"network","code":"rate_limited","exit_code":12,
                    "message":"MCP call rate exceeded. Wait before retrying.",
                    "retryable":true,"retry_after_secs":wait
                }),
                true,
            ),
            None => handle_tool_call(base_cli, req_id, &params).await,
        },
        _ => rpc_error(
            req_id,
            ERR_METHOD_NOT_FOUND,
            "method not found".into(),
            None,
        ),
    };
    if let Some(result) = response.get_mut("result").filter(|_| modern) {
        result["resultType"] = json!("complete");
        if matches!(method, "server/discover" | "tools/list") {
            // Discovery contains permissions for this launcher. Never share it
            // between clients or cache it across restarts.
            result["ttlMs"] = json!(0);
            result["cacheScope"] = json!("private");
            result["_meta"] = json!({"io.modelcontextprotocol/serverInfo":server_info});
        }
    }
    Some(response)
}

async fn handle_tool_call(base_cli: &Cli, id: Value, params: &Value) -> Value {
    // Never silently ignore misplaced controls such as dry_run or sign_only.
    if params.as_object().is_some_and(|fields| {
        fields
            .keys()
            .any(|key| !matches!(key.as_str(), "name" | "arguments" | "_meta"))
    }) {
        return rpc_error(
            id,
            ERR_INVALID_PARAMS,
            "put tool options in params.arguments".into(),
            None,
        );
    }
    let Some(name) = params["name"].as_str() else {
        return rpc_error(id, ERR_INVALID_PARAMS, "missing tool name".into(), None);
    };
    // Dispatch only through the capability-filtered registry, including calls
    // from clients that skip discovery or hold stale tool definitions.
    let Some(def) = tool_definitions(base_cli)
        .into_iter()
        .find(|t| t["name"] == name)
    else {
        return rpc_error(
            id,
            ERR_INVALID_PARAMS,
            "unknown or ungranted tool".into(),
            None,
        );
    };
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let call_cli = match validate(&args, &def["inputSchema"], "arguments")
        .and_then(|()| build_tool_cli(base_cli, name, &args))
    {
        Ok(c) => c,
        Err(msg) => return rpc_error(id, ERR_INVALID_PARAMS, msg, None),
    };
    let outcome = Box::pin(crate::dispatch(&call_cli)).await;
    let (structured, error) = match outcome {
        Ok(output) => {
            let rendered = AgentPresenter::new().render(&output);
            let Ok(mut value) = serde_json::from_str::<Value>(&rendered) else {
                return rpc_error(id, -32603, "failed to serialize tool result".into(), None);
            };
            if name == "policy_show" {
                if let Some(sources) = value["sources"].as_array_mut() {
                    for source in sources.iter_mut().filter_map(Value::as_object_mut) {
                        source.remove("path");
                    }
                }
            } else if name == "wallet_info" {
                // Server-side endpoint URLs and node arguments can contain credentials.
                for key in ["esplora_url", "ord_url", "bitcoin_cli", "bitcoin_cli_args"] {
                    if let Some(obj) = value.as_object_mut() {
                        obj.remove(key);
                    }
                }
            } else if name == "doctor" {
                for key in ["esplora_url", "ord_url", "ord_error"] {
                    if let Some(obj) = value.as_object_mut() {
                        obj.remove(key);
                    }
                }
            }
            (value, false)
        }
        Err(err) => (json!(err.to_envelope(None)), true),
    };
    let branch = usize::from(error);
    if let Err(reason) = validate(&structured, &def["outputSchema"]["anyOf"][branch], "result") {
        return rpc_error(
            id,
            -32603,
            format!("tool result contract mismatch: {reason}. Reconcile before retrying"),
            None,
        );
    }
    tool_result(id, structured, error)
}

fn tool_result(id: Value, structured: Value, error: bool) -> Value {
    rpc_ok(
        id,
        json!({
            "content":[{"type":"text","text":structured.to_string()}],
            "structuredContent":structured,
            "isError":error
        }),
    )
}

fn build_tool_cli(base_cli: &Cli, tool_name: &str, args: &Value) -> Result<Cli, String> {
    let mut call_cli = base_cli.clone();
    // Always force strict policy and non-interactive agent mode inside MCP.
    call_cli.agent = true;
    call_cli.yes = true;
    call_cli.ascii = true;
    call_cli.password_stdin = false;
    call_cli.policy_mode = Some(PolicyMode::Strict);

    call_cli.reveal = false;
    call_cli.idempotency_key = opt_str(args, "idempotency_key")?;
    if tool_name == "message_verify" {
        if let Some((network, _, _)) = call_cli
            .mcp_binding
            .as_ref()
            .and_then(|b| b.wallet.as_ref())
        {
            call_cli.network = Some(network.to_string());
            call_cli.explicit_network = true;
        }
    }
    if matches!(tool_name, "policy_show" | "message_verify") {
        call_cli.mcp_binding = None;
    }

    let command = match tool_name {
        "wallet_info" => Command::Wallet(WalletArgs {
            action: WalletAction::Info,
        }),
        "balance" => Command::Balance(BalanceArgs {
            sync: opt_bool(args, "sync")?.unwrap_or(false),
        }),
        "portfolio_inspect" => Command::Portfolio(PortfolioArgs {
            action: PortfolioAction::Inspect {
                sync: true,
                limit: opt_usize(args, "limit")?,
                cursor: opt_str(args, "cursor")?,
            },
        }),
        "portfolio_changes" => Command::Portfolio(PortfolioArgs {
            action: PortfolioAction::Changes {
                since: req_str(args, "since")?,
            },
        }),
        "asset_explain" => Command::Asset(AssetArgs {
            action: AssetAction::Explain {
                id: req_str(args, "id")?,
            },
        }),
        "sat_list" => Command::Sat(SatArgs {
            action: SatAction::List {
                rarity: opt_str(args, "rarity")?,
                limit: opt_usize(args, "limit")?,
            },
        }),
        "sat_locate" => Command::Sat(SatArgs {
            action: SatAction::Locate {
                number: req_u64(args, "number")?,
            },
        }),
        "sat_extract" => Command::Sat(SatArgs {
            action: SatAction::Extract {
                outpoint: req_str(args, "outpoint")?,
                plan: asset_plan(args)?,
            },
        }),
        "inscription_send" => Command::Inscription(InscriptionArgs {
            action: InscriptionAction::Send {
                id: req_str(args, "id")?,
                to: req_str(args, "to")?,
                plan: asset_plan(args)?,
            },
        }),
        "inscription_salvage" => Command::Inscription(InscriptionArgs {
            action: InscriptionAction::Salvage {
                outpoint: req_str(args, "outpoint")?,
                plan: asset_plan(args)?,
            },
        }),
        "rune_sendable" => Command::Rune(RuneArgs {
            action: RuneAction::Sendable,
        }),
        "rune_send_batch" => Command::Rune(RuneArgs {
            action: RuneAction::SendBatch {
                batch: Some(args["transfers"].to_string()),
                file: None,
                to: req_str(args, "to")?,
                fee_rate: req_f64(args, "fee_rate")?,
                dry_run: opt_bool(args, "dry_run")?.unwrap_or(false),
                out_file: None,
            },
        }),
        "transfer_plan" => Command::Transfer(TransferArgs {
            action: TransferAction::Plan {
                kind: serde_json::from_value(args["kind"].clone())
                    .map_err(|_| "invalid transfer kind".to_owned())?,
                request: Some(args["request"].to_string()),
                file: None,
                ttl_secs: opt_u64(args, "ttl_secs")?.unwrap_or(600),
            },
        }),
        "transfer_execute" => Command::Transfer(TransferArgs {
            action: TransferAction::Execute {
                plan_id: req_str(args, "plan_id")?,
                sign_only: opt_bool(args, "sign_only")?.unwrap_or(false),
            },
        }),
        "transfer_cancel" => Command::Transfer(TransferArgs {
            action: TransferAction::Cancel {
                plan_id: req_str(args, "plan_id")?,
            },
        }),
        "operation_status" => Command::Operation(OperationArgs {
            action: OperationAction::Status {
                plan_id: req_str(args, "plan_id")?,
                refresh: opt_bool(args, "refresh")?.unwrap_or(false),
            },
        }),
        "operation_list" => Command::Operation(OperationArgs {
            action: OperationAction::List {
                limit: opt_usize(args, "limit")?.unwrap_or(25),
            },
        }),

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
                allow_unconfirmed_change: opt_bool(args, "allow_unconfirmed_change")?
                    .unwrap_or(false),
                allow_observed_foreign_witness: opt_bool(args, "allow_observed_foreign_witness")?
                    .unwrap_or(false),
                keep_derivation: opt_bool(args, "keep_derivation")?.unwrap_or(false),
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
                    allow_unconfirmed_change: opt_bool(args, "allow_unconfirmed_change")?
                        .unwrap_or(false),
                    allow_observed_foreign_witness: opt_bool(
                        args,
                        "allow_observed_foreign_witness",
                    )?
                    .unwrap_or(false),
                    keep_derivation: opt_bool(args, "keep_derivation")?.unwrap_or(false),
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
                keep_derivation: opt_bool(args, "keep_derivation")?.unwrap_or(false),
                out_file: None,
                dry_run: opt_bool(args, "dry_run")?.unwrap_or(false),
            },
        }),
        "rune_send" => Command::Rune(RuneArgs {
            action: RuneAction::Send {
                rune: req_str(args, "rune")?,
                to: req_str(args, "to")?,
                amount: opt_str(args, "amount")?,
                amount_raw: opt_str(args, "amount_raw")?,
                amount_display: opt_str(args, "amount_display")?,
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
                if let Some(bound) = call_cli.network.as_deref() {
                    if parse_network(bound).ok() != parse_network(&net).ok() {
                        return Err("network differs from MCP server binding".into());
                    }
                }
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

fn asset_plan(args: &Value) -> Result<PlanArgs, String> {
    Ok(PlanArgs {
        fee_rate: req_f64(args, "fee_rate")?,
        postage_sats: opt_u64(args, "postage_sats")?.unwrap_or(546),
        out_file: None,
        dry_run: true,
    })
}

/// Validate the closed subset of JSON Schema used by this static registry.
/// Never dereference remote schemas or accept a client-supplied schema.
fn validate(value: &Value, spec: &Value, path: &str) -> Result<(), String> {
    let type_matches = |t: &str| match t {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "integer" => value.is_u64() || value.is_i64(),
        "boolean" => value.is_boolean(),
        "number" => value.is_number(),
        "null" => value.is_null(),
        _ => false,
    };
    if let Some(ty) = spec.get("type") {
        let valid = match ty {
            Value::Array(types) => types.iter().filter_map(Value::as_str).any(type_matches),
            Value::String(t) => type_matches(t),
            _ => false,
        };
        if !valid {
            return Err(format!("{path} must have type {ty}"));
        }
    }
    if spec.get("const").is_some_and(|expected| expected != value)
        || spec["enum"]
            .as_array()
            .is_some_and(|options| !options.contains(value))
    {
        return Err(format!("{path} value is not permitted"));
    }
    if let Some(choices) = spec["oneOf"].as_array() {
        if choices
            .iter()
            .filter(|s| validate(value, s, path).is_ok())
            .count()
            != 1
        {
            return Err(format!(
                "{path} must match exactly one of the published alternatives"
            ));
        }
    }
    if let Some(o) = value.as_object() {
        if let Some(keys) = spec["required"].as_array() {
            for key in keys.iter().filter_map(Value::as_str) {
                if !o.contains_key(key) {
                    return Err(format!("missing required {path}.{key}"));
                }
            }
        }
        for (k, v) in o {
            if let Some(child) = spec["properties"].get(k) {
                validate(v, child, &format!("{path}.{k}"))?;
            } else if spec["additionalProperties"] == false {
                return Err(format!("{path} contains an unknown field"));
            }
        }
    }
    if let Some(items) = value.as_array() {
        let n = items.len() as u64;
        if spec["minItems"].as_u64().is_some_and(|min| n < min)
            || spec["maxItems"].as_u64().is_some_and(|max| n > max)
        {
            return Err(format!("{path} length outside permitted range"));
        }
        if let Some(child) = spec.get("items") {
            for (i, item) in items.iter().enumerate() {
                validate(item, child, &format!("{path}[{i}]"))?;
            }
        }
    }
    if let Some(n) = value.as_f64() {
        if spec["minimum"].as_f64().is_some_and(|min| n < min)
            || spec["maximum"].as_f64().is_some_and(|max| n > max)
            || spec["exclusiveMinimum"]
                .as_f64()
                .is_some_and(|min| n <= min)
        {
            return Err(format!("{path} outside permitted range"));
        }
    }
    Ok(())
}

/// Build the allowed tool set and its validation rules from the exact same
/// definitions. Each extra authority is opted into on the server command line.
fn tool_definitions(cli: &Cli) -> Vec<Value> {
    use Capability::{Broadcast, Execute, Message, Plan, Read, Sale, Sign};
    let plan = permits(cli, Plan);
    let sign = permits(cli, Sign);
    let submit = permits(cli, Execute) || (sign && permits(cli, Broadcast));
    let mut tools = Vec::new();
    let mut add = |access: Capability, command: &str, description: &str, mut input: Value| {
        if !permits(cli, access) {
            return;
        }
        let name = command.replace([' ', '-'], "_");
        let writes = matches!(
            command,
            "psbt create"
                | "psbt sign"
                | "psbt sign-batch"
                | "psbt broadcast"
                | "sale authorize"
                | "rune send"
                | "rune send-batch"
                | "transfer plan"
                | "transfer execute"
                | "transfer cancel"
        ) || (command.starts_with("address ") && plan);
        let read_only = !(writes
            || matches!(command, "sync chain" | "sync ordinals" | "message sign")
            || (command == "operation status" && (plan || submit)));
        let privileged = matches!(access, Sign | Broadcast | Message | Sale | Execute);
        input["properties"]["profile"] = json!({"type":"string", "const":crate::service_config(cli).profile,
            "description":"Optional assertion of the bound profile"});
        if writes {
            input["properties"]["idempotency_key"] = json!({"type":"string",
                "description":"Stable per-operation key. Reuse for identical retries."});
        }
        let success = result_schema(command).expect("every tool has a result contract");
        let error = json!({"type":"object","required":["exit_code","type","code","retryable","message"],
            "properties":{"exit_code":{"type":"integer"},"type":{"type":"string"},"code":{"type":"string"},
                "retryable":{"type":"boolean"},"message":{"type":"string"},"hint":{"type":"string"},
                "retry_after_secs":{"type":"integer"}}});
        tools.push(json!({
            "name":name,"description":description,"inputSchema":input,
            "outputSchema":{"type":"object","anyOf":[success,error]},
            "annotations":{
                "readOnlyHint":read_only,"destructiveHint":privileged || command=="transfer cancel",
                "idempotentHint":read_only,
                "openWorldHint":!matches!(command,"wallet info"|"message sign"|"message verify"|"policy show"|"address taproot"|"address payment")
            }
        }));
    };

    let text = json!({"type":"string"});
    let flag = json!({"type":"boolean"});
    let positive = json!({"type":"integer","minimum":1});
    let nonnegative = json!({"type":"integer","minimum":0});
    let fee = json!({"type":"number","exclusiveMinimum":0});
    let postage = json!({"type":"integer","minimum":546});
    let format = json!({"type":"string","enum":["bare-base64","prefixed"]});
    let sighash = json!({"type":"integer","minimum":0,"maximum":255});
    let sale_sighash = json!({"type":"integer","enum":[129,131]});
    let strings = json!({"type":"array","items":text});
    let mut addresses = object(json!({"index":nonnegative}), &[]);
    if plan {
        addresses["properties"]["new"] = flag.clone();
    }

    add(
        Read,
        "wallet info",
        "Read bound wallet network, address scheme and active account.",
        object(json!({}), &[]),
    );
    add(
        Read,
        "balance",
        "Read balances. Set sync=true to verify spendability. Cached spendability is unknown.",
        object(json!({"sync":flag}), &[]),
    );
    add(
        Read,
        "utxo list",
        "List outputs. Spendable-only requires live verification.",
        object(
            json!({"limit":positive,"spendable_only":flag,"sync":flag}),
            &[],
        ),
    );
    add(
        Read,
        "inscription list",
        "List cached inscriptions, newest first.",
        object(json!({"limit":positive}), &[]),
    );
    add(
        Read,
        "rune list",
        "List cached or live Rune balances.",
        object(json!({"limit":positive,"sync":flag}), &[]),
    );
    add(
        Read,
        "rune sendable",
        "Show sendable Rune balances and units held with protected assets.",
        object(json!({}), &[]),
    );
    add(
        Read,
        "address taproot",
        "Inspect a Taproot address. If available, new=true advances the address index.",
        addresses.clone(),
    );
    add(
        Read,
        "address payment",
        "Inspect a payment address. If available, new=true advances the address index.",
        addresses,
    );
    add(
        Plan,
        "sync chain",
        "Sync the wallet against Esplora.",
        object(json!({}), &[]),
    );
    add(
        Plan,
        "sync ordinals",
        "Sync the chain and reconcile Ord data, updating the local cache.",
        object(json!({}), &[]),
    );
    add(
        Read,
        "tx list",
        "List wallet transaction activity.",
        object(json!({"limit":positive}), &[]),
    );
    add(
        Read,
        "portfolio inspect",
        "Reconcile holdings, returning a summary and one page of classified outputs.",
        object(
            json!({"limit":{"type":"integer","minimum":1,"maximum":250},"cursor":text}),
            &[],
        ),
    );
    add(
        Read,
        "portfolio changes",
        "Compare live holdings with a prior snapshot ID.",
        object(json!({"since":text}), &["since"]),
    );
    add(
        Read,
        "asset explain",
        "Explain an inscription ID, Rune ID, sat number or outpoint and its co-located assets.",
        object(json!({"id":text}), &["id"]),
    );
    add(
        Read,
        "sat list",
        "List verified non-common sats.",
        object(json!({"limit":positive,"rarity":text}), &[]),
    );
    add(
        Read,
        "sat locate",
        "Locate a non-common sat by absolute ordinal number.",
        object(json!({"number":nonnegative}), &["number"]),
    );
    add(
        Plan,
        "sat extract",
        "Preview rare-sat extraction to wallet-owned Taproot. Returns an unsigned PSBT.",
        object(
            json!({"outpoint":text,"fee_rate":fee,"postage_sats":postage}),
            &["outpoint", "fee_rate"],
        ),
    );
    add(
        Plan,
        "inscription send",
        "Preview inscription delivery by ID. Returns an unsigned PSBT.",
        object(
            json!({"id":text,"to":text,"fee_rate":fee,"postage_sats":postage}),
            &["id", "to", "fee_rate"],
        ),
    );
    add(
        Plan,
        "inscription salvage",
        "Preview recovery of excess cardinal sats while retaining the inscription.",
        object(
            json!({"outpoint":text,"fee_rate":fee,"postage_sats":postage}),
            &["outpoint", "fee_rate"],
        ),
    );
    add(
        Plan,
        "psbt create",
        "Build an unsigned BTC transfer PSBT with live reconciliation.",
        object(
            json!({"to":text,"amount_sats":positive,"fee_rate":fee,"dry_run":flag}),
            &["to", "amount_sats", "fee_rate"],
        ),
    );
    add(
        Read,
        "psbt analyze",
        "Inspect a base64 PSBT with live Shield verification by default.",
        object(json!({"psbt":text,"offline":flag}), &["psbt"]),
    );
    add(
        Sign,
        "psbt sign",
        "Sign a policy-compliant PSBT. Requires independent signing authority.",
        object(
            json!({"psbt":text,"sign_inputs":text,"sighash":sighash,"finalize":flag,"allow_unconfirmed_change":flag,"allow_observed_foreign_witness":flag,"keep_derivation":flag,"dry_run":flag}),
            &["psbt"],
        ),
    );
    add(
        Broadcast,
        "psbt broadcast",
        "Broadcast a finalized PSBT after strict live checks.",
        object(json!({"psbt":text,"dry_run":flag}), &["psbt"]),
    );
    let entry = object(
        json!({"id":text,"psbt":text,"sign_inputs":{"type":"array","items":nonnegative},"sighash":sighash,"finalize":flag}),
        &["id", "psbt"],
    );
    add(
        Sign,
        "psbt sign-batch",
        "Preflight and sign 1 to 16 PSBTs atomically.",
        object(
            json!({"entries":{"type":"array","minItems":1,"maxItems":16,"items":entry},"allow_unconfirmed_change":flag,"allow_observed_foreign_witness":flag,"keep_derivation":flag,"dry_run":flag}),
            &["entries"],
        ),
    );
    add(
        Read,
        "sale review",
        "Review disposal and proceeds without signing.",
        object(
            json!({"psbt":text,"parent_psbt":text,"sighash":sale_sighash}),
            &["psbt"],
        ),
    );
    add(Sale,"sale authorize","Authorize an explicitly acknowledged carrier disposal under verified proceeds and asset constraints.",object(json!({"psbt":text,"parent_psbt":text,"sighash":sale_sighash,"min_proceeds_sats":positive,"dispose_runes":strings,"dispose_inscriptions":strings,"ack_carrier_disposal":flag,"keep_derivation":flag,"dry_run":flag}),&["psbt"]));
    let (mut legacy_send, mut batch) = rune_requests();
    legacy_send["properties"]["dry_run"] = flag.clone();
    batch["properties"]["dry_run"] = flag.clone();
    legacy_send["properties"]["amount"] = json!({"type":"string","deprecated":true,"description":"Legacy. Integer is raw, fraction is display. Prefer an explicit unit."});
    legacy_send["oneOf"] = quantity_options(true);
    add(
        Plan,
        "rune send",
        "Build a verified unsigned Rune transfer. Choose amount_raw or amount_display.",
        legacy_send,
    );
    add(
        Plan,
        "rune send-batch",
        "Build a verified unsigned transfer of multiple Rune IDs to one recipient.",
        batch,
    );

    add(
        Plan,
        "transfer plan",
        "Reserve inputs for a reviewed intent. Default expiry is 600 seconds. Use the receipt to request independent approval.",
        transfer_schema(),
    );
    add(
        Plan,
        "transfer cancel",
        "Cancel an unexecuted plan.",
        object(json!({"plan_id":text}), &["plan_id"]),
    );
    if submit || sign {
        let mut execute = object(json!({"plan_id":text}), &["plan_id"]);
        if sign {
            execute["properties"]["sign_only"] = flag.clone();
            if !submit {
                execute["properties"]["sign_only"]["const"] = json!(true);
                execute["required"] = json!(["plan_id", "sign_only"]);
            }
        }
        add(
            if sign { Sign } else { Execute },
            "transfer execute",
            "Execute the exact plan after approval or a valid grant. By default this broadcasts.",
            execute,
        );
    }
    let mut status = object(json!({"plan_id":text}), &["plan_id"]);
    if plan || submit {
        status["properties"]["refresh"] = flag.clone();
    }
    add(
        Read,
        "operation list",
        "List recent receipts on the bound account.",
        object(
            json!({"limit":{"type":"integer","minimum":1,"maximum":250}}),
            &[],
        ),
    );
    add(
        Read,
        "operation status",
        "Read a durable operation receipt after a timeout or restart.",
        status,
    );

    add(
        Message,
        "message sign",
        "Sign a BIP-322 message with a wallet-owned address.",
        object(
            json!({"address":text,"message":text,"format":format}),
            &["address", "message"],
        ),
    );
    add(
        Read,
        "message verify",
        "Verify a BIP-322 message offline.",
        object(
            json!({"network":{"type":"string","enum":["bitcoin","signet","testnet","regtest"]},"address":text,"message":text,"signature":text,"format":format}),
            &["address", "message", "signature"],
        ),
    );
    add(
        Read,
        "policy show",
        "Inspect the effective spending policy.",
        object(json!({}), &[]),
    );
    add(
        Read,
        "doctor",
        "Check configured Esplora and Ord service health.",
        object(json!({}), &[]),
    );
    tools
}
#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    async fn handle_rpc_line(cli: &Cli, line: &str) -> Option<Value> {
        let mut connection = Connection {
            legacy_initialized: true,
            ..Connection::default()
        };
        handle_request(cli, line, &mut connection).await
    }

    use zinc_core::message_signing::{
        MessageEncoding, SimpleMessageRequestV1, SimpleProofFormat, SimpleProofScheme,
    };
    use zinc_core::{AddressScheme, Network, WalletBuilder, ZincMnemonic};

    fn test_base_cli(data_dir: &std::path::Path) -> Cli {
        let mut cli = Cli::try_parse_from([
            "zinc-cli",
            "mcp",
            "serve",
            "--capabilities",
            "plan,sign,broadcast,message,sale",
        ])
        .expect("parse mcp serve");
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
        assert!(tools.len() >= 35);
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

        // Verify optional keep_derivation wiring on psbt_sign, psbt_sign_batch, and sale_authorize.
        let psbt_sign_keep = build_tool_cli(
            &cli,
            "psbt_sign",
            &json!({"psbt": "cHNidP8=", "keep_derivation": true}),
        )
        .expect("build psbt_sign");
        assert!(matches!(
            psbt_sign_keep.command,
            Command::Psbt(PsbtArgs {
                action: PsbtAction::Sign {
                    keep_derivation: true,
                    ..
                }
            })
        ));
        let psbt_batch_default = build_tool_cli(
            &cli,
            "psbt_sign_batch",
            &json!({"entries": [{"id": "a", "psbt": "cHNidP8="}]}),
        )
        .expect("build psbt_sign_batch");
        assert!(matches!(
            psbt_batch_default.command,
            Command::Psbt(PsbtArgs {
                action: PsbtAction::SignBatch {
                    keep_derivation: false,
                    ..
                }
            })
        ));
        let sale_auth_keep = build_tool_cli(
            &cli,
            "sale_authorize",
            &json!({"psbt": "cHNidP8=", "keep_derivation": true}),
        )
        .expect("build sale_authorize");
        assert!(matches!(
            sale_auth_keep.command,
            Command::Sale(SaleArgs {
                action: SaleAction::Authorize {
                    keep_derivation: true,
                    ..
                }
            })
        ));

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
