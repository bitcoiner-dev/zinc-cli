use httpmock::prelude::*;
use serde_json::Value;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_zinc-cli");

fn unique_data_dir(prefix: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    std::env::temp_dir()
        .join(format!("{prefix}_{}_{nanos}", std::process::id()))
        .display()
        .to_string()
}

fn zinc_cmd() -> (Command, PathBuf) {
    let mut cmd = Command::new(BIN);
    let isolated_home = PathBuf::from(unique_data_dir("zinc_cli_agent_home"));
    let _ = fs::create_dir_all(&isolated_home);
    cmd.env("HOME", &isolated_home);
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
    (cmd, isolated_home)
}

fn run_zinc(args: &[&str], data_dir: &str, password: &str) -> Value {
    let (mut cmd, home) = zinc_cmd();
    cmd.env("ZINC_WALLET_PASSWORD", password)
        .arg("--agent")
        .arg("--data-dir")
        .arg(data_dir)
        .args(args);

    let output = cmd.output().expect("failed to execute zinc-cli");
    let _ = fs::remove_dir_all(&home);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    if !output.status.success() {
        panic!(
            "Command failed (exit {:?}): zinc-cli {}\nstdout: {}\nstderr: {}",
            output.status.code(),
            args.join(" "),
            stdout,
            stderr
        );
    }

    parse_json_from_output(&stdout)
}

fn run_zinc_with_status(args: &[&str], data_dir: &str, password: &str) -> (Option<i32>, Value) {
    let (mut cmd, home) = zinc_cmd();
    cmd.env("ZINC_WALLET_PASSWORD", password)
        .arg("--agent")
        .arg("--data-dir")
        .arg(data_dir)
        .args(args);

    let output = cmd.output().expect("failed to execute zinc-cli");
    let _ = fs::remove_dir_all(&home);
    let stdout = String::from_utf8_lossy(&output.stdout);

    (output.status.code(), parse_json_from_output(&stdout))
}

fn parse_json_from_output(output: &str) -> Value {
    for line in output.lines().rev() {
        let trimmed = line.trim();
        if trimmed.starts_with('{') {
            if let Ok(json) = serde_json::from_str(trimmed) {
                return json;
            }
        }
    }
    panic!("No valid JSON found in output: {output}");
}

fn get_str(json: &Value, key: &str) -> String {
    json.get(key)
        .unwrap_or_else(|| panic!("Missing key: {key} in JSON: {json}"))
        .as_str()
        .unwrap_or_default()
        .to_string()
}

fn get_u64(json: &Value, key: &str) -> u64 {
    json.get(key)
        .unwrap_or_else(|| panic!("Missing key: {key}"))
        .as_u64()
        .unwrap_or_else(|| panic!("Expected u64 for {key}"))
}

fn get_bool(json: &Value, key: &str) -> bool {
    json.get(key)
        .unwrap_or_else(|| panic!("Missing key: {key}"))
        .as_bool()
        .unwrap_or_else(|| panic!("Expected bool for {key}"))
}

fn assert_ok(json: &Value) {
    if !get_bool(json, "ok") {
        panic!("Expected ok=true but got: {json:?}");
    }
}

fn total_balance_sats(balance_json: &Value) -> u64 {
    let total = balance_json
        .get("total")
        .unwrap_or_else(|| panic!("Missing total in balance JSON: {balance_json}"));
    [
        "immature",
        "trusted_pending",
        "untrusted_pending",
        "confirmed",
    ]
    .iter()
    .map(|k| {
        total
            .get(*k)
            .and_then(Value::as_u64)
            .unwrap_or_else(|| panic!("Missing/invalid total.{k} in balance JSON: {balance_json}"))
    })
    .sum()
}

fn spendable_balance_sats(balance_json: &Value) -> u64 {
    let spendable = balance_json
        .get("spendable")
        .unwrap_or_else(|| panic!("Missing spendable in balance JSON: {balance_json}"));
    [
        "immature",
        "trusted_pending",
        "untrusted_pending",
        "confirmed",
    ]
    .iter()
    .map(|k| {
        spendable
            .get(*k)
            .and_then(Value::as_u64)
            .unwrap_or_else(|| {
                panic!("Missing/invalid spendable.{k} in balance JSON: {balance_json}")
            })
    })
    .sum()
}

fn tx_list_contains(tx_list_json: &Value, txid: &str) -> bool {
    tx_list_json
        .get("transactions")
        .and_then(Value::as_array)
        .is_some_and(|txs| {
            txs.iter()
                .any(|tx| tx.get("txid").and_then(Value::as_str) == Some(txid))
        })
}

fn live_tests_enabled() -> bool {
    std::env::var("ZINC_CLI_LIVE_TESTS")
        .is_ok_and(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"))
}

fn ensure_live_test_enabled(test_name: &str) -> bool {
    if live_tests_enabled() {
        return true;
    }

    eprintln!(
        "Skipping {test_name}: set ZINC_CLI_LIVE_TESTS=1 to run live network integration checks."
    );
    false
}

const TEST_MNEMONIC: &str = "rotate text off rich waste jump grab doctor today renew fault exotic";
const TEST_PASSWORD: &str = "test_password_123";

#[test]
fn test_agent_wallet_workflow() {
    if !ensure_live_test_enabled("test_agent_wallet_workflow") {
        return;
    }

    let data_dir = unique_data_dir("zinc_agent_wallet");
    let _ = fs::remove_dir_all(&data_dir);
    const TRANSFER_SATS: u64 = 1_000;
    const FEE_BUFFER_SATS: u64 = 500;

    let import_result = run_zinc(
        &[
            "wallet",
            "import",
            "--mnemonic",
            TEST_MNEMONIC,
            "--network",
            "regtest",
            "--scheme",
            "dual",
            "--overwrite",
        ],
        &data_dir,
        TEST_PASSWORD,
    );
    assert_ok(&import_result);
    assert_eq!(get_str(&import_result, "network"), "regtest");
    assert_eq!(get_str(&import_result, "scheme"), "dual");

    let info = run_zinc(&["wallet", "info"], &data_dir, TEST_PASSWORD);
    assert_ok(&info);
    assert_eq!(get_str(&info, "network"), "regtest");
    assert_eq!(get_str(&info, "scheme"), "dual");

    let sync_chain = run_zinc(&["sync", "chain"], &data_dir, TEST_PASSWORD);
    assert_ok(&sync_chain);

    let sync_ordinals = run_zinc(&["sync", "ordinals"], &data_dir, TEST_PASSWORD);
    assert_ok(&sync_ordinals);
    let inscription_count = get_u64(&sync_ordinals, "inscriptions");
    assert!(
        inscription_count >= 3,
        "Expected at least 3 inscriptions in seeded test wallet, got {inscription_count}"
    );

    let inscriptions = run_zinc(&["inscription", "list"], &data_dir, TEST_PASSWORD);
    assert_ok(&inscriptions);
    let listed_inscriptions = inscriptions
        .get("inscriptions")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    assert!(listed_inscriptions >= 3);

    let taproot = run_zinc(&["address", "taproot"], &data_dir, TEST_PASSWORD);
    assert_ok(&taproot);
    assert_eq!(get_str(&taproot, "type"), "taproot");
    let taproot_addr = get_str(&taproot, "address");
    assert!(taproot_addr.starts_with("bcrt1p"));

    let payment = run_zinc(&["address", "payment"], &data_dir, TEST_PASSWORD);
    assert_ok(&payment);
    assert_eq!(get_str(&payment, "type"), "payment");
    let payment_addr = get_str(&payment, "address");
    assert!(payment_addr.starts_with("bcrt1q"));
    assert_ne!(taproot_addr, payment_addr);

    let taproot3 = run_zinc(
        &["address", "taproot", "--index", "3"],
        &data_dir,
        TEST_PASSWORD,
    );
    assert_ok(&taproot3);

    let balance_0_before = run_zinc(&["balance", "--sync"], &data_dir, TEST_PASSWORD);
    assert_ok(&balance_0_before);
    let account0_spendable_before = spendable_balance_sats(&balance_0_before);

    let accounts = run_zinc(&["account", "list"], &data_dir, TEST_PASSWORD);
    assert_ok(&accounts);
    let account_entries = accounts
        .get("accounts")
        .and_then(Value::as_array)
        .unwrap_or_else(|| panic!("Missing accounts array: {accounts}"));
    assert!(account_entries.len() >= 2);

    let use_account = run_zinc(
        &["account", "use", "--index", "1"],
        &data_dir,
        TEST_PASSWORD,
    );
    assert_ok(&use_account);
    assert_eq!(get_u64(&use_account, "account_index"), 1);
    let account1_taproot = get_str(&use_account, "taproot_address");
    let account1_payment = get_str(&use_account, "payment_address");
    assert!(account1_taproot.starts_with("bcrt1p"));
    assert!(account1_payment.starts_with("bcrt1q"));
    assert_ne!(account1_taproot, account1_payment);

    let new_taproot = run_zinc(&["address", "taproot"], &data_dir, TEST_PASSWORD);
    assert_ne!(taproot_addr, get_str(&new_taproot, "address"));

    let balance_1_before = run_zinc(&["balance", "--sync"], &data_dir, TEST_PASSWORD);
    assert_ok(&balance_1_before);
    let account1_total_before = total_balance_sats(&balance_1_before);

    let use0 = run_zinc(
        &["account", "use", "--index", "0"],
        &data_dir,
        TEST_PASSWORD,
    );
    assert_ok(&use0);

    let min_required = TRANSFER_SATS + FEE_BUFFER_SATS;
    if account0_spendable_before < min_required {
        let _ = fs::remove_dir_all(&data_dir);
        return;
    }

    let create = run_zinc(
        &[
            "psbt",
            "create",
            "--to",
            &account1_payment,
            "--amount-sats",
            "1000",
            "--fee-rate",
            "1",
        ],
        &data_dir,
        TEST_PASSWORD,
    );
    assert_ok(&create);
    let unsigned_psbt = get_str(&create, "psbt");
    assert_ne!(unsigned_psbt, "");

    let analyze = run_zinc(
        &["psbt", "analyze", "--psbt", &unsigned_psbt],
        &data_dir,
        TEST_PASSWORD,
    );
    assert_ok(&analyze);
    assert!(analyze["analysis"].get("fee_sats").is_some());

    let sign = run_zinc(
        &["psbt", "sign", "--psbt", &unsigned_psbt, "--finalize"],
        &data_dir,
        TEST_PASSWORD,
    );
    assert_ok(&sign);
    let signed_psbt = get_str(&sign, "psbt");

    let broadcast = run_zinc(
        &["psbt", "broadcast", "--psbt", &signed_psbt],
        &data_dir,
        TEST_PASSWORD,
    );
    assert_ok(&broadcast);
    let transfer_txid = get_str(&broadcast, "txid");

    assert_ok(&run_zinc(&["sync", "chain"], &data_dir, TEST_PASSWORD));
    let tx_list_0 = run_zinc(&["tx", "list", "--limit", "100"], &data_dir, TEST_PASSWORD);
    assert_ok(&tx_list_0);
    assert!(tx_list_contains(&tx_list_0, &transfer_txid));

    assert_ok(&run_zinc(
        &["account", "use", "--index", "1"],
        &data_dir,
        TEST_PASSWORD,
    ));
    assert_ok(&run_zinc(&["sync", "chain"], &data_dir, TEST_PASSWORD));
    let tx_list_1 = run_zinc(&["tx", "list", "--limit", "100"], &data_dir, TEST_PASSWORD);
    assert_ok(&tx_list_1);
    assert!(tx_list_contains(&tx_list_1, &transfer_txid));
    let balance_1_after = run_zinc(&["balance", "--sync"], &data_dir, TEST_PASSWORD);
    assert_ok(&balance_1_after);
    assert!(total_balance_sats(&balance_1_after) >= account1_total_before + TRANSFER_SATS);

    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn test_agent_config_workflow() {
    let data_dir = unique_data_dir("zinc_agent_config");
    let _ = fs::remove_dir_all(&data_dir);

    let _ = run_zinc(
        &[
            "wallet",
            "import",
            "--mnemonic",
            TEST_MNEMONIC,
            "--network",
            "regtest",
            "--scheme",
            "unified",
            "--overwrite",
        ],
        &data_dir,
        TEST_PASSWORD,
    );

    let config = run_zinc(&["config", "show"], &data_dir, TEST_PASSWORD);
    assert_ok(&config);

    let _ = run_zinc(
        &[
            "config",
            "set",
            "esplora-url",
            "https://esplora.zincwallet.app",
        ],
        &data_dir,
        TEST_PASSWORD,
    );
    let config2 = run_zinc(&["config", "show"], &data_dir, TEST_PASSWORD);
    assert_ok(&config2);

    let _ = run_zinc(
        &["config", "unset", "esplora-url"],
        &data_dir,
        TEST_PASSWORD,
    );

    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn test_agent_snapshot_workflow() {
    let data_dir = unique_data_dir("zinc_agent_snapshot");
    let _ = fs::remove_dir_all(&data_dir);

    let _ = run_zinc(
        &[
            "wallet",
            "import",
            "--mnemonic",
            TEST_MNEMONIC,
            "--network",
            "regtest",
            "--scheme",
            "unified",
            "--overwrite",
        ],
        &data_dir,
        TEST_PASSWORD,
    );

    let save = run_zinc(
        &["snapshot", "save", "--name", "test-snap"],
        &data_dir,
        TEST_PASSWORD,
    );
    assert_ok(&save);

    let list = run_zinc(&["snapshot", "list"], &data_dir, TEST_PASSWORD);
    assert_ok(&list);
    let has_snap = list
        .get("snapshots")
        .and_then(|s| s.as_array())
        .is_some_and(|a| {
            a.iter()
                .any(|v| v.as_str().unwrap_or("").contains("test-snap"))
        });
    assert!(has_snap);

    let restore = run_zinc(
        &["snapshot", "restore", "--name", "test-snap"],
        &data_dir,
        TEST_PASSWORD,
    );
    assert_ok(&restore);

    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn test_agent_misc_commands() {
    if !ensure_live_test_enabled("test_agent_misc_commands") {
        return;
    }

    let data_dir = unique_data_dir("zinc_agent_misc");
    let _ = fs::remove_dir_all(&data_dir);

    let _ = run_zinc(
        &[
            "wallet",
            "import",
            "--mnemonic",
            TEST_MNEMONIC,
            "--network",
            "regtest",
            "--scheme",
            "unified",
            "--overwrite",
        ],
        &data_dir,
        TEST_PASSWORD,
    );

    let lock = run_zinc(&["lock", "info"], &data_dir, TEST_PASSWORD);
    assert_ok(&lock);

    let doctor = run_zinc(&["doctor"], &data_dir, TEST_PASSWORD);
    assert_ok(&doctor);

    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn test_psbt_error_handling() {
    let data_dir = unique_data_dir("zinc_psbt_error");
    let _ = fs::remove_dir_all(&data_dir);

    // Mock an empty Esplora + Ord server so live sync succeeds deterministically offline
    // and PSBT creation fails with exact semantic exit code 13 (insufficient_funds).
    let esplora = MockServer::start();
    let ord = MockServer::start();

    let genesis_hash = "0f9188f13cb7b2c71f2a335e3a4fc328bf5beb436012afca590b1a11466e2206";
    let block1_hash = "0000000000000000000000000000000000000000000000000000000000000001";
    esplora.mock(|when, then| {
        when.method(GET).path("/blocks/tip/hash");
        then.status(200).body(block1_hash);
    });
    esplora.mock(|when, then| {
        when.method(GET).path("/blocks/tip/height");
        then.status(200).body("1");
    });
    esplora.mock(|when, then| {
        when.method(GET).path("/blocks");
        then.status(200)
            .header("content-type", "application/json")
            .body(format!(
                r#"[{{"id":"{block1_hash}","height":1,"version":1,"timestamp":1700000001,"tx_count":1,"size":100,"weight":400,"merkle_root":"0000000000000000000000000000000000000000000000000000000000000000","previousblockhash":"{genesis_hash}","mediantime":1700000000,"nonce":0,"bits":0,"difficulty":1}}]"#
            ));
    });
    esplora.mock(|when, then| {
        when.method(GET).path("/block-height/0");
        then.status(200).body(genesis_hash);
    });
    esplora.mock(|when, then| {
        when.method(GET).path("/block-height/1");
        then.status(200).body(block1_hash);
    });
    esplora.mock(|when, then| {
        when.method(GET)
            .path_matches(httpmock::Regex::new(r"^/scripthash/[^/]+/utxo$").unwrap());
        then.status(200)
            .header("content-type", "application/json")
            .body("[]");
    });
    esplora.mock(|when, then| {
        when.method(GET)
            .path_matches(httpmock::Regex::new(r"^/scripthash/[^/]+/txs").unwrap());
        then.status(200)
            .header("content-type", "application/json")
            .body("[]");
    });
    esplora.mock(|when, then| {
        when.method(GET)
            .path_matches(httpmock::Regex::new(r"^/scripthash/[^/]+$").unwrap());
        then.status(200)
            .header("content-type", "application/json")
            .body(r#"{"chain_stats":{"tx_count":0,"funded_txo_count":0,"funded_txo_sum":0,"spent_txo_count":0,"spent_txo_sum":0},"mempool_stats":{"tx_count":0,"funded_txo_count":0,"funded_txo_sum":0,"spent_txo_count":0,"spent_txo_sum":0}}"#);
    });
    ord.mock(|when, then| {
        when.method(GET).path("/blockheight");
        then.status(200).body("1");
    });

    let esplora_url = esplora.base_url();
    let ord_url = ord.base_url();

    let _ = run_zinc(
        &[
            "--esplora-url",
            &esplora_url,
            "--ord-url",
            &ord_url,
            "wallet",
            "import",
            "--mnemonic",
            TEST_MNEMONIC,
            "--network",
            "regtest",
            "--scheme",
            "unified",
            "--overwrite",
        ],
        &data_dir,
        TEST_PASSWORD,
    );

    let taproot = run_zinc(&["address", "taproot"], &data_dir, TEST_PASSWORD);
    let dest = get_str(&taproot, "address");

    let (code, create) = run_zinc_with_status(
        &[
            "psbt",
            "create",
            "--to",
            &dest,
            "--amount-sats",
            "1000",
            "--fee-rate",
            "1",
        ],
        &data_dir,
        TEST_PASSWORD,
    );

    let _ = fs::remove_dir_all(&data_dir);

    assert_eq!(
        code,
        Some(13),
        "expected exit 13 (InsufficientFunds); got {create}"
    );
    assert_eq!(create["ok"], false);
    assert_eq!(create["error"]["type"], "insufficient_funds");
    assert_eq!(create["error"]["code"], "insufficient_funds");
    assert_eq!(create["error"]["exit_code"], 13);
    assert_eq!(create["error"]["retryable"], false);
}

#[test]
fn test_command_list_complete() {
    let (mut cmd, home) = zinc_cmd();
    cmd.args(["--agent", "help"]);
    let output = cmd.output().expect("failed to execute zinc-cli");
    let _ = fs::remove_dir_all(&home);

    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let json = parse_json_from_output(&stdout);

    let commands = json["command_list"].as_array().expect("command_list array");
    let command_strings: Vec<&str> = commands.iter().filter_map(Value::as_str).collect();

    let required = [
        "wallet init",
        "wallet import",
        "wallet info",
        "wallet reveal-mnemonic",
        "wallet migrate",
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
        "sync chain",
        "sync ordinals",
        "tx list",
        "inscription list",
        "account list",
        "account use",
        "psbt create",
        "psbt analyze",
        "psbt sign",
        "psbt broadcast",
        "snapshot save",
        "snapshot list",
        "snapshot restore",
        "lock info",
        "lock clear",
        "doctor",
    ];

    let missing: Vec<&str> = required
        .into_iter()
        .filter(|r| !command_strings.contains(r))
        .collect();
    assert!(missing.is_empty(), "Missing commands: {missing:?}");

    for dropped in ["listing", "offer", "pulse", "insight", "dashboard"] {
        assert!(
            !command_strings.iter().any(|c| c.starts_with(dropped)),
            "Dropped command '{dropped}' must not appear in command_list"
        );
    }
}
