#![cfg(feature = "mcp")]

use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

const BIN: &str = env!("CARGO_BIN_EXE_zinc-cli");
const TEST_MNEMONIC: &str =
    "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

fn unique_dir(prefix: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "zinc-cli-mcp-{prefix}-{}-{nanos}",
        std::process::id()
    ))
}

fn clean_cmd(home: &Path) -> Command {
    let mut cmd = Command::new(BIN);
    cmd.env("HOME", home);
    for key in [
        "ZINC_CLI_PROFILE",
        "ZINC_CLI_DATA_DIR",
        "ZINC_CLI_PASSWORD_ENV",
        "ZINC_CLI_VAULT_KEY_ENV",
        "ZINC_CLI_VAULT_KEY_FILE",
        "ZINC_CLI_OUTPUT",
        "ZINC_CLI_JSON",
        "ZINC_CLI_NETWORK",
        "ZINC_CLI_SCHEME",
        "ZINC_CLI_PAYMENT_ADDRESS_TYPE",
        "ZINC_PAYMENT_ADDRESS_TYPE",
        "ZINC_CLI_ESPLORA_URL",
        "ZINC_CLI_ORD_URL",
        "ZINC_CLI_POLICY_MODE",
        "ZINC_WALLET_PASSWORD",
        "ZINC_WALLET_KEY",
    ] {
        cmd.env_remove(key);
    }
    cmd
}

#[test]
fn mcp_serve_stdio_jsonrpc_lifecycle_and_tools() {
    let home = unique_dir("home");
    let signer_dir = unique_dir("signer");
    let mcp_data_dir = unique_dir("data");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&mcp_data_dir).unwrap();

    // 1. Create a spending policy in the MCP server's data dir (no wallet profile needed there).
    fs::write(
        mcp_data_dir.join("policy.json"),
        r#"{"max_sats_per_tx": 50000, "allow_broadcast": false}"#,
    )
    .unwrap();

    // 2. Produce a real BIP-322 simple signature using a separate temp signer wallet.
    let import_out = clean_cmd(&home)
        .env("ZINC_WALLET_PASSWORD", "testpass")
        .args([
            "--agent",
            "--data-dir",
            signer_dir.to_str().unwrap(),
            "wallet",
            "import",
            "--mnemonic",
            TEST_MNEMONIC,
            "--network",
            "signet",
            "--scheme",
            "dual",
            "--overwrite",
        ])
        .output()
        .expect("import signer wallet");
    assert_eq!(import_out.status.code(), Some(0));

    let addr_out = clean_cmd(&home)
        .env("ZINC_WALLET_PASSWORD", "testpass")
        .args([
            "--agent",
            "--data-dir",
            signer_dir.to_str().unwrap(),
            "address",
            "taproot",
        ])
        .output()
        .expect("get taproot address");
    assert_eq!(addr_out.status.code(), Some(0));
    let addr_json: Value = serde_json::from_slice(&addr_out.stdout).unwrap();
    let taproot_addr = addr_json["address"].as_str().unwrap().to_string();

    let message = "hello mcp bip322 proof";
    let sign_out = clean_cmd(&home)
        .env("ZINC_WALLET_PASSWORD", "testpass")
        .args([
            "--agent",
            "--data-dir",
            signer_dir.to_str().unwrap(),
            "message",
            "sign",
            "--address",
            &taproot_addr,
            "--message",
            message,
        ])
        .output()
        .expect("sign message");
    assert_eq!(sign_out.status.code(), Some(0));
    let sign_json: Value = serde_json::from_slice(&sign_out.stdout).unwrap();
    let signature = sign_json["signature"].as_str().unwrap().to_string();

    // 3. Spawn `zinc-cli --data-dir <mcp_data_dir> mcp serve` and exchange JSON-RPC 2.0 lines.
    let mut child = clean_cmd(&home)
        .args(["--data-dir", mcp_data_dir.to_str().unwrap(), "mcp", "serve"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn zinc-cli mcp serve");

    {
        let mut stdin = child.stdin.take().expect("mcp stdin");
        let requests = [
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2024-11-05",
                    "capabilities": {},
                    "clientInfo": {"name": "e2e-test", "version": "1.0"}
                }
            }),
            // Notification: must NOT produce any response line.
            json!({
                "jsonrpc": "2.0",
                "method": "notifications/initialized"
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "ping"
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/list"
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": {
                    "name": "policy_show",
                    "arguments": {}
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": {
                    "name": "message_verify",
                    "arguments": {
                        "address": taproot_addr,
                        "message": message,
                        "signature": signature
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 6,
                "method": "tools/call",
                "params": {
                    "name": "message_verify",
                    "arguments": {
                        "address": taproot_addr,
                        "message": "tampered message",
                        "signature": signature
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 7,
                "method": "tools/call",
                "params": {
                    "name": "wallet_info",
                    "arguments": {}
                }
            }),
        ];

        for req in &requests {
            writeln!(stdin, "{}", serde_json::to_string(req).unwrap()).unwrap();
        }
        stdin.flush().unwrap();
    }

    let output = child.wait_with_output().expect("wait for mcp serve");
    let _ = fs::remove_dir_all(&home);
    let _ = fs::remove_dir_all(&signer_dir);
    let _ = fs::remove_dir_all(&mcp_data_dir);

    assert_eq!(
        output.status.code(),
        Some(0),
        "mcp serve should exit cleanly on EOF; stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8(output.stdout).expect("valid utf-8 stdout");
    let lines: Vec<&str> = stdout.lines().filter(|l| !l.trim().is_empty()).collect();
    assert_eq!(
        lines.len(),
        7,
        "expected exactly 7 JSON-RPC responses (no notification reply, no trailing CLI envelope); stdout=\n{stdout}"
    );

    let responses: Vec<Value> = lines
        .iter()
        .map(|l| serde_json::from_str(l).expect("every stdout line must be valid JSON-RPC"))
        .collect();

    for (idx, resp) in responses.iter().enumerate() {
        assert_eq!(resp["jsonrpc"], "2.0", "line {idx} missing jsonrpc=2.0");
        assert_eq!(resp["id"], (idx + 1) as u64, "line {idx} unexpected id");
        assert!(
            resp.get("error").is_none(),
            "line {idx} unexpected JSON-RPC protocol error: {resp}"
        );
    }

    // id=1: initialize
    assert_eq!(responses[0]["result"]["protocolVersion"], "2024-11-05");
    assert_eq!(responses[0]["result"]["serverInfo"]["name"], "zinc-cli");
    assert_eq!(
        responses[0]["result"]["serverInfo"]["version"],
        env!("CARGO_PKG_VERSION")
    );
    assert_eq!(
        responses[0]["result"]["capabilities"]["tools"]["listChanged"],
        false
    );

    // id=2: ping
    assert_eq!(responses[1]["result"], json!({}));

    // id=3: tools/list
    let tools = responses[2]["result"]["tools"]
        .as_array()
        .expect("tools array");
    assert!(tools
        .iter()
        .all(|t| t["annotations"]["readOnlyHint"] == true
            && t["inputSchema"]["additionalProperties"] == false
            && t["outputSchema"]["type"] == "object"));
    let tool_names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
    for expected in [
        "wallet_info",
        "balance",
        "utxo_list",
        "inscription_list",
        "rune_list",
        "rune_sendable",
        "sat_list",
        "sat_locate",
        "portfolio_inspect",
        "portfolio_changes",
        "asset_explain",
        "operation_status",
        "psbt_analyze",
        "message_verify",
        "policy_show",
        "doctor",
    ] {
        assert!(
            tool_names.contains(&expected),
            "missing MCP tool {expected}"
        );
    }

    for forbidden in [
        "psbt_sign",
        "message_sign",
        "sale_authorize",
        "psbt_broadcast",
        "transfer_execute",
        "sync_chain",
        "transfer_approve",
    ] {
        assert!(!tool_names.contains(&forbidden));
    }

    // id=4: policy_show
    assert_eq!(responses[3]["result"]["isError"], false);
    assert_eq!(
        responses[3]["result"]["structuredContent"]["effective"]["max_sats_per_tx"],
        50_000
    );
    assert_eq!(
        responses[3]["result"]["structuredContent"]["effective"]["allow_broadcast"],
        false
    );

    // id=5: message_verify (valid)
    assert_eq!(responses[4]["result"]["isError"], false);
    assert_eq!(responses[4]["result"]["structuredContent"]["valid"], true);
    assert_eq!(
        responses[4]["result"]["structuredContent"]["scheme"],
        "bip322-simple"
    );

    // id=6: message_verify (tampered)
    assert_eq!(responses[5]["result"]["isError"], false);
    assert_eq!(responses[5]["result"]["structuredContent"]["valid"], false);

    // id=7: wallet_info (missing wallet -> structured tool error with exit_code=15)
    assert_eq!(responses[6]["result"]["isError"], true);
    assert_eq!(responses[6]["result"]["structuredContent"]["exit_code"], 15);
    assert_eq!(
        responses[6]["result"]["structuredContent"]["code"],
        "not_found"
    );
}

fn modern(id: u64, method: &str, mut params: Value) -> Value {
    params["_meta"] = json!({
        "io.modelcontextprotocol/protocolVersion":"2026-07-28",
        "io.modelcontextprotocol/clientCapabilities":{},
        "io.modelcontextprotocol/clientInfo":{"name":"fixture","version":"1"}
    });
    json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
}

fn call(id: u64, name: &str, args: Value) -> Value {
    modern(id, "tools/call", json!({"name":name,"arguments":args}))
}

struct Server {
    child: std::process::Child,
    reader: BufReader<std::process::ChildStdout>,
}

impl Server {
    fn new(dir: &Path, options: &[&str]) -> Self {
        let mut child = clean_cmd(dir)
            .env("ZINC_WALLET_KEY", "e1".repeat(32))
            .args(["--data-dir", dir.to_str().unwrap(), "mcp", "serve"])
            .args(options)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let reader = BufReader::new(child.stdout.take().unwrap());
        Self { child, reader }
    }

    fn rpc(&mut self, req: &Value) -> Value {
        let stdin = self.child.stdin.as_mut().unwrap();
        writeln!(stdin, "{req}").unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        assert!(self.reader.read_line(&mut line).unwrap() > 0);
        let resp: Value = serde_json::from_str(&line).expect("one JSON-RPC response");
        assert_eq!(resp["id"], req["id"]);
        resp
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        drop(self.child.stdin.take());
        let _ = self.child.wait();
    }
}

#[test]
fn modern_stateless_discovery_rejects_invalid_metadata_and_ungranted_calls() {
    let home = unique_dir("modern");
    fs::create_dir_all(&home).unwrap();
    let mut server = Server::new(&home, &[]);
    let discover = server.rpc(&modern(1, "server/discover", json!({})));
    assert_eq!(discover["result"]["resultType"], "complete");
    assert_eq!(discover["result"]["supportedVersions"][0], "2026-07-28");
    assert_eq!(
        discover["result"]["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
        "zinc-cli"
    );
    assert_eq!(discover["result"]["cacheScope"], "private");
    assert_eq!(discover["result"]["ttlMs"], 0);
    let mut unsupported = modern(2, "tools/list", json!({}));
    unsupported["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"] = json!("2099-01-01");
    let response = server.rpc(&unsupported);
    assert_eq!(response["error"]["code"], -32022);
    assert_eq!(response["error"]["data"]["requested"], "2099-01-01");
    assert_eq!(
        response["error"]["data"]["supported"],
        json!(["2026-07-28"])
    );
    let missing = json!({"jsonrpc":"2.0","id":3,"method":"tools/list"});
    assert_eq!(server.rpc(&missing)["error"]["code"], -32602);
    let mut invalid = modern(4, "tools/list", json!({}));
    invalid["params"]["_meta"]["io.modelcontextprotocol/clientCapabilities"] = Value::Null;
    assert_eq!(server.rpc(&invalid)["error"]["code"], -32602);
    let mut no_info = call(5, "policy_show", json!({}));
    no_info["params"]["_meta"]
        .as_object_mut()
        .unwrap()
        .remove("io.modelcontextprotocol/clientInfo");
    let policy = server.rpc(&no_info);
    assert_eq!(policy["result"]["resultType"], "complete");
    assert_eq!(policy["result"]["isError"], false);

    for (name, args) in [
        ("wallet_info", json!({"profile":"other"})),
        ("wallet_info", json!({"reveal":true})),
        ("address_taproot", json!({"new":true})),
        ("utxo_list", json!({"limit":0})),
        ("operation_status", json!({"plan_id":"x","refresh":true})),
        ("psbt_sign", json!({"psbt":"x"})),
        ("sale_authorize", json!({"psbt":"x"})),
        ("transfer_execute", json!({"plan_id":"x"})),
        ("message_sign", json!({"address":"x","message":"y"})),
        ("psbt_broadcast", json!({"psbt":"x"})),
    ] {
        let resp = server.rpc(&call(6, name, args));
        assert_eq!(resp["error"]["code"], -32602, "{name}: {resp}");
    }
    drop(server);
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn scoped_tools_enforce_nested_schemas_and_separate_delegation_from_signature_export() {
    let home = unique_dir("scopes");
    fs::create_dir_all(&home).unwrap();
    let mut server = Server::new(&home, &["--capabilities", "plan,execute"]);
    let list = server.rpc(&modern(1, "tools/list", json!({})));
    assert_eq!(list["result"]["cacheScope"], "private");
    assert_eq!(list["result"]["ttlMs"], 0);
    let tools = list["result"]["tools"].as_array().unwrap();
    let names: Vec<_> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert!(names.contains(&"transfer_execute"));
    assert!(names.contains(&"transfer_plan"));
    assert!(names.contains(&"rune_send_batch"));
    for name in [
        "psbt_sign",
        "psbt_broadcast",
        "message_sign",
        "transfer_approve",
        "grant_set",
        "sale_authorize",
    ] {
        assert!(!names.contains(&name));
    }
    for (name, args) in [
        ("transfer_execute", json!({"plan_id":"x","sign_only":true})),
        ("transfer_approve", json!({"plan_id":"x","review_hash":"y"})),
        (
            "transfer_plan",
            json!({"kind":"btc","request":{"to":"x","amount_sats":1,"fee_rate":1,"out_file":"x"}}),
        ),
        (
            "transfer_plan",
            json!({"kind":"rune","request":{"rune":"1:1","to":"x","amount":"1","fee_rate":2}}),
        ),
        (
            "rune_send",
            json!({"rune":"1:1","to":"x","amount_raw":"1","amount_display":"1","fee_rate":1}),
        ),
        (
            "rune_send",
            json!({"rune":"1:1","to":"x","amount_raw":1,"fee_rate":1}),
        ),
        (
            "rune_send_batch",
            json!({"transfers":[{"rune":"1:1","amount_raw":"1"},{"rune":"1:2","amount_display":"1","unexpected":true}],"to":"x","fee_rate":1}),
        ),
        ("inscription_send", json!({"id":"x","to":"x","fee_rate":0})),
    ] {
        let response = server.rpc(&call(2, name, args));
        assert_eq!(response["error"]["code"], -32602, "{name}: {response}");
    }
    let mut misplaced = call(2, "transfer_execute", json!({"plan_id":"x"}));
    misplaced["params"]["sign_only"] = json!(true);
    assert_eq!(server.rpc(&misplaced)["error"]["code"], -32602);
    // This valid request reaches wallet handling. No profile is bound.
    let valid=server.rpc(&call(3,"transfer_plan",json!({"kind":"rune","request":{"rune":"1:1","to":"x","amount_raw":"9007199254740993","fee_rate":2}})));
    assert_eq!(valid["result"]["structuredContent"]["code"], "not_found");
    drop(server);
    let mut signer = Server::new(&home, &["--capabilities", "sign"]);
    for (name, args) in [
        ("transfer_execute", json!({"plan_id":"x"})),
        ("transfer_execute", json!({"plan_id":"x","sign_only":false})),
        ("psbt_broadcast", json!({"psbt":"x"})),
        (
            "psbt_sign_batch",
            json!({"entries":[{"id":"a","psbt":"x","extra":true}]}),
        ),
        ("psbt_sign_batch", json!({"entries":[]})),
        ("psbt_sign", json!({"psbt":"x","policy_mode":"warn"})),
    ] {
        let response = signer.rpc(&call(4, name, args));
        assert_eq!(response["error"]["code"], -32602, "{name}: {response}");
    }
    drop(signer);
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn wallet_binding_and_address_idempotency_survive_mcp_restart() {
    let home = unique_dir("bound");
    fs::create_dir_all(&home).unwrap();
    let wallet = clean_cmd(&home)
        .env("ZINC_WALLET_KEY", "e1".repeat(32))
        .args([
            "--agent",
            "--data-dir",
            home.to_str().unwrap(),
            "wallet",
            "import",
            "--mnemonic",
            TEST_MNEMONIC,
            "--network",
            "regtest",
        ])
        .output()
        .unwrap();
    assert!(wallet.status.success());
    let opts = ["--capabilities", "plan", "--account-index", "0"];
    let mut server = Server::new(&home, &opts);
    let info = server.rpc(&call(1, "wallet_info", json!({"profile":"default"})));
    let payload = &info["result"]["structuredContent"];
    assert_eq!(payload["network"], "regtest");
    assert!(payload.get("bitcoin_cli_args").is_none());
    assert!(payload.get("ord_url").is_none());
    let request = call(
        2,
        "address_taproot",
        json!({"new":true,"idempotency_key":"derive-1"}),
    );
    let first = server.rpc(&request);
    assert_eq!(first["result"]["isError"], false, "{first}");
    let address = &first["result"]["structuredContent"]["address"];
    assert!(address.is_string());
    drop(server);
    let mut second = Server::new(&home, &opts);
    let repeated = second.rpc(&request);
    let replay = &repeated["result"]["structuredContent"];
    assert_eq!(&replay["address"], address);
    assert_eq!(replay["idempotency"]["replayed"], true, "{replay}");
    let conflict = second.rpc(&call(
        3,
        "address_payment",
        json!({"new":true,"idempotency_key":"derive-1"}),
    ));
    assert_eq!(
        conflict["result"]["structuredContent"]["code"],
        "invalid_input"
    );
    let wrong_net = second.rpc(&call(
        4,
        "message_verify",
        json!({"network":"bitcoin","address":"x","signature":"x","message":"y"}),
    ));
    assert_eq!(wrong_net["error"]["code"], -32602);
    // Simulate another local process switching active accounts while MCP stays open.
    let path = home.join("profiles/default.json");
    let mut profile: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    profile["account_index"] = json!(1);
    fs::write(&path, profile.to_string()).unwrap();
    let stale = second.rpc(&request);
    assert_eq!(
        stale["result"]["structuredContent"]["code"], "policy_blocked",
        "{stale}"
    );
    drop(second);
    let mismatch = clean_cmd(&home)
        .args([
            "--data-dir",
            home.to_str().unwrap(),
            "mcp",
            "serve",
            "--account-index",
            "0",
        ])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!mismatch.status.success());
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn tool_rate_limit_preserves_discovery_and_gives_retry_guidance() {
    let home = unique_dir("rate");
    fs::create_dir_all(&home).unwrap();
    let mut server = Server::new(&home, &[]);
    for id in 1..=120 {
        let out = server.rpc(&call(id, "policy_show", json!({})));
        assert_eq!(out["result"]["isError"], false);
    }
    let out = server.rpc(&call(121, "policy_show", json!({})));
    assert_eq!(out["result"]["isError"], true);
    let error = &out["result"]["structuredContent"];
    assert_eq!(error["code"], "rate_limited");
    assert_eq!(error["retryable"], true);
    assert!((1..=60).contains(&error["retry_after_secs"].as_u64().unwrap()));
    let list = server.rpc(&modern(122, "tools/list", json!({})));
    assert!(list["result"]["tools"].is_array());
    drop(server);
    fs::remove_dir_all(home).unwrap();
}
