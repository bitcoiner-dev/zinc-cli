#![cfg(feature = "mcp")]

use serde_json::{json, Value};
use std::fs;
use std::io::Write;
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
    assert_eq!(tools.len(), 19, "expected 19 MCP tools");
    let tool_names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
    for expected in [
        "wallet_info",
        "balance",
        "utxo_list",
        "inscription_list",
        "rune_list",
        "rune_send",
        "psbt_create",
        "psbt_analyze",
        "psbt_sign",
        "psbt_broadcast",
        "message_sign",
        "message_verify",
        "policy_show",
        "doctor",
    ] {
        assert!(
            tool_names.contains(&expected),
            "missing MCP tool {expected}"
        );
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
