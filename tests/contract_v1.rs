use fs2::FileExt;
use serde_json::Value;
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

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

fn zinc_cmd() -> Command {
    let mut cmd = Command::new(BIN);
    let isolated_home = unique_data_dir("zinc_cli_test_home");
    let _ = fs::create_dir_all(&isolated_home);
    cmd.env("HOME", isolated_home);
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
        "ZINC_CLI_CORRELATION_ID",
        "ZINC_CLI_LOG_JSON",
        "ZINC_CLI_IDEMPOTENCY_KEY",
        "ZINC_CLI_NETWORK_TIMEOUT_SECS",
        "ZINC_CLI_NETWORK_RETRIES",
        "ZINC_CLI_POLICY_MODE",
        "ZINC_WALLET_PASSWORD",
        "ZINC_WALLET_KEY",
    ] {
        cmd.env_remove(key);
    }
    cmd
}

fn init_wallet(data_dir: &str, password: &str) {
    let mut cmd = zinc_cmd();
    cmd.env("ZINC_WALLET_PASSWORD", password).args([
        "--agent",
        "--data-dir",
        data_dir,
        "wallet",
        "init",
        "--overwrite",
    ]);

    let output = cmd.output().expect("failed to execute zinc-cli");
    assert_eq!(
        output.status.code(),
        Some(0),
        "wallet init failed: {}",
        String::from_utf8_lossy(&output.stdout)
    );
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

fn parse_json_lines(output: &str) -> Vec<Value> {
    output
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            if trimmed.starts_with('{') {
                serde_json::from_str::<Value>(trimmed).ok()
            } else {
                None
            }
        })
        .collect()
}

fn assert_error_envelope(
    status: std::process::ExitStatus,
    json: &Value,
    expected_exit: i32,
    expected_type: &str,
    expected_code: &str,
    expected_retryable: bool,
) {
    assert_eq!(
        status.code(),
        Some(expected_exit),
        "unexpected exit code; envelope={json}"
    );
    assert_eq!(json["ok"], false, "expected ok=false; envelope={json}");
    assert_eq!(json["schema_version"], "1.0");
    assert_eq!(
        json["error"]["exit_code"], expected_exit,
        "error.exit_code mismatch; envelope={json}"
    );
    assert_eq!(
        json["error"]["type"], expected_type,
        "error.type mismatch; envelope={json}"
    );
    assert_eq!(
        json["error"]["code"], expected_code,
        "error.code mismatch; envelope={json}"
    );
    assert_eq!(
        json["error"]["retryable"], expected_retryable,
        "error.retryable mismatch; envelope={json}"
    );
}

#[test]
fn test_json_envelope_help() {
    let mut cmd = zinc_cmd();
    cmd.args(["--agent", "help"]);

    let output = cmd.output().expect("failed to execute zinc-cli");
    assert_eq!(output.status.code(), Some(0));

    let stdout = String::from_utf8_lossy(&output.stdout);
    let json = parse_json_from_output(&stdout);

    assert_eq!(json["ok"], true);
    assert_eq!(json["schema_version"], "1.0");
    assert_eq!(json["command"], "help");
    assert!(json.get("command_list").is_some());
    assert!(json.get("correlation_id").is_some());
    assert!(json.get("meta").is_some());
}

#[test]
fn test_correlation_id_can_be_overridden_by_flag() {
    let mut cmd = zinc_cmd();
    cmd.args(["--agent", "--correlation-id", "agent-run-42", "help"]);

    let output = cmd.output().expect("failed to execute zinc-cli");
    assert_eq!(output.status.code(), Some(0));

    let stdout = String::from_utf8_lossy(&output.stdout);
    let json = parse_json_from_output(&stdout);
    assert_eq!(json["correlation_id"], "agent-run-42");
}

#[test]
fn test_log_json_emits_structured_stderr_events() {
    let mut cmd = zinc_cmd();
    cmd.args(["--agent", "--log-json", "config", "show"]);

    let output = cmd.output().expect("failed to execute zinc-cli");
    assert_eq!(output.status.code(), Some(0));

    let stdout = String::from_utf8_lossy(&output.stdout);
    let envelope = parse_json_from_output(&stdout);
    let correlation_id = envelope
        .get("correlation_id")
        .and_then(Value::as_str)
        .expect("missing correlation_id in envelope")
        .to_string();

    let stderr = String::from_utf8_lossy(&output.stderr);
    let logs = parse_json_lines(&stderr);
    assert!(
        logs.len() >= 2,
        "expected at least start/finish log lines, got {}",
        logs.len()
    );

    let has_start = logs.iter().any(|line| {
        line.get("event") == Some(&Value::String("command_start".to_string()))
            && line.get("correlation_id") == Some(&Value::String(correlation_id.clone()))
    });
    let has_finish = logs.iter().any(|line| {
        line.get("event") == Some(&Value::String("command_finish".to_string()))
            && line.get("correlation_id") == Some(&Value::String(correlation_id.clone()))
    });

    assert!(has_start, "missing command_start structured log");
    assert!(has_finish, "missing command_finish structured log");
}

#[test]
fn test_json_envelope_error() {
    let mut cmd = zinc_cmd();
    cmd.args(["--agent", "invalid-command"]);

    let output = cmd.output().expect("failed to execute zinc-cli");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let json = parse_json_from_output(&stdout);

    assert_error_envelope(output.status, &json, 2, "invalid", "invalid_input", false);
}

#[test]
fn test_mnemonic_hiding() {
    let data_dir = unique_data_dir("zinc_test_hiding");
    let _ = fs::remove_dir_all(&data_dir);

    let mut cmd = zinc_cmd();
    cmd.env("ZINC_WALLET_PASSWORD", "testpass").args([
        "--agent",
        "--data-dir",
        &data_dir,
        "wallet",
        "init",
        "--overwrite",
    ]);

    let output = cmd.output().expect("failed to execute zinc-cli");
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let json = parse_json_from_output(&stdout);

    assert_eq!(json["ok"], true);
    assert_eq!(json["phrase"], "<hidden; use --reveal to show>");
    assert!(json.get("words").is_none());
    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn test_wallet_init_human_mode_shows_mnemonic() {
    let data_dir = unique_data_dir("zinc_test_human_init_shows_phrase");
    let _ = fs::remove_dir_all(&data_dir);

    let mut cmd = zinc_cmd();
    cmd.env("ZINC_WALLET_PASSWORD", "testpass").args([
        "--data-dir",
        &data_dir,
        "wallet",
        "init",
        "--overwrite",
    ]);

    let output = cmd.output().expect("failed to execute zinc-cli");
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Wallet initialized"));
    assert!(stdout.contains("Phrase"));
    assert!(!stdout.contains("<hidden"));
    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn test_mnemonic_reveal() {
    let data_dir = unique_data_dir("zinc_test_reveal");
    let _ = fs::remove_dir_all(&data_dir);

    let mut cmd = zinc_cmd();
    cmd.env("ZINC_WALLET_PASSWORD", "testpass").args([
        "--agent",
        "--reveal",
        "--data-dir",
        &data_dir,
        "wallet",
        "init",
        "--overwrite",
    ]);

    let output = cmd.output().expect("failed to execute zinc-cli");
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let json = parse_json_from_output(&stdout);

    assert_eq!(json["ok"], true);
    assert_ne!(json["phrase"], "<hidden; use --reveal to show>");
    assert!(json.get("words").is_some());
    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn test_password_stdin() {
    let data_dir = unique_data_dir("zinc_test_stdin");
    let _ = fs::remove_dir_all(&data_dir);

    let mut cmd = zinc_cmd();
    cmd.args([
        "--agent",
        "--data-dir",
        &data_dir,
        "--password-stdin",
        "wallet",
        "init",
        "--overwrite",
    ]);

    cmd.stdin(Stdio::piped());
    cmd.stdout(Stdio::piped());

    let mut child = cmd.spawn().expect("failed to spawn child");
    let mut stdin = child.stdin.take().expect("failed to open stdin");
    stdin
        .write_all(b"testpass\n")
        .expect("failed to write to stdin");
    drop(stdin);

    let output = child.wait_with_output().expect("failed to wait for child");
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let json = parse_json_from_output(&stdout);

    assert_eq!(json["ok"], true);
    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn test_lock_failure_while_os_advisory_lock_held() {
    let data_dir = unique_data_dir("zinc_test_lock");
    let _ = fs::remove_dir_all(&data_dir);
    let profiles_dir = PathBuf::from(&data_dir).join("profiles");
    fs::create_dir_all(&profiles_dir).unwrap();

    // Acquire an active OS advisory exclusive lock on default.lock
    let lock_path = profiles_dir.join("default.lock");
    let mut lock_file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(&lock_path)
        .unwrap();
    lock_file
        .try_lock_exclusive()
        .expect("acquire test advisory lock");
    lock_file
        .write_all(br#"{"pid":4242,"created_at_unix":1700000000}"#)
        .unwrap();
    lock_file.flush().unwrap();

    let mut cmd = zinc_cmd();
    cmd.env("ZINC_WALLET_PASSWORD", "testpass").args([
        "--agent",
        "--data-dir",
        &data_dir,
        "wallet",
        "init",
    ]);

    let output = cmd.output().expect("failed to execute zinc-cli");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let json = parse_json_from_output(&stdout);

    assert_error_envelope(output.status, &json, 10, "config", "profile_locked", true);
    assert!(json["error"]["message"]
        .as_str()
        .unwrap()
        .to_lowercase()
        .contains("locked"));

    // Release OS lock and verify recovery succeeds
    FileExt::unlock(&lock_file).expect("unlock test advisory lock");
    drop(lock_file);

    let mut retry_cmd = zinc_cmd();
    retry_cmd.env("ZINC_WALLET_PASSWORD", "testpass").args([
        "--agent",
        "--data-dir",
        &data_dir,
        "wallet",
        "init",
    ]);
    let retry_out = retry_cmd.output().expect("failed to execute retry");
    assert_eq!(retry_out.status.code(), Some(0));
    let retry_json = parse_json_from_output(&String::from_utf8_lossy(&retry_out.stdout));
    assert_eq!(retry_json["ok"], true);

    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn test_lock_info_and_clear() {
    let data_dir = unique_data_dir("zinc_test_lock_ops");
    let _ = fs::remove_dir_all(&data_dir);
    let profiles_dir = PathBuf::from(&data_dir).join("profiles");
    fs::create_dir_all(&profiles_dir).unwrap();

    let lock_path = profiles_dir.join("default.lock");

    // 1. Actively held lock -> lock info reports locked=true with owner_pid; lock clear refuses with exit 10
    {
        let mut lock_file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&lock_path)
            .unwrap();
        lock_file
            .try_lock_exclusive()
            .expect("acquire active advisory lock");
        lock_file
            .write_all(br#"{"pid":1234,"created_at_unix":1700000000}"#)
            .unwrap();
        lock_file.flush().unwrap();

        let mut info_cmd = zinc_cmd();
        info_cmd.args(["--agent", "--data-dir", &data_dir, "lock", "info"]);
        let info_output = info_cmd.output().expect("failed to execute zinc-cli");
        assert_eq!(info_output.status.code(), Some(0));
        let info_json = parse_json_from_output(&String::from_utf8_lossy(&info_output.stdout));
        assert_eq!(info_json["ok"], true);
        assert_eq!(info_json["locked"], true);
        assert_eq!(info_json["owner_pid"], 1234);

        let mut clear_active = zinc_cmd();
        clear_active.args(["--agent", "--yes", "--data-dir", &data_dir, "lock", "clear"]);
        let clear_active_out = clear_active.output().expect("failed to execute zinc-cli");
        let clear_active_json =
            parse_json_from_output(&String::from_utf8_lossy(&clear_active_out.stdout));
        assert_error_envelope(
            clear_active_out.status,
            &clear_active_json,
            10,
            "config",
            "profile_locked",
            true,
        );

        FileExt::unlock(&lock_file).expect("unlock");
    }

    // 2. Stale lock file (no OS lock held) -> lock info reports locked=false; lock clear removes stale file
    let mut stale_info = zinc_cmd();
    stale_info.args(["--agent", "--data-dir", &data_dir, "lock", "info"]);
    let stale_info_out = stale_info.output().expect("failed to execute zinc-cli");
    assert_eq!(stale_info_out.status.code(), Some(0));
    let stale_info_json = parse_json_from_output(&String::from_utf8_lossy(&stale_info_out.stdout));
    assert_eq!(stale_info_json["ok"], true);
    assert_eq!(stale_info_json["locked"], false);

    let mut clear_cmd = zinc_cmd();
    clear_cmd.args(["--agent", "--yes", "--data-dir", &data_dir, "lock", "clear"]);
    let clear_output = clear_cmd.output().expect("failed to execute zinc-cli");
    assert_eq!(clear_output.status.code(), Some(0));
    let clear_json = parse_json_from_output(&String::from_utf8_lossy(&clear_output.stdout));
    assert_eq!(clear_json["ok"], true);
    assert_eq!(clear_json["cleared"], true);
    assert!(!lock_path.exists());

    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn test_password_stdin_conflicts_with_psbt_stdin() {
    let mut cmd = zinc_cmd();
    cmd.args([
        "--agent",
        "--password-stdin",
        "psbt",
        "analyze",
        "--psbt-stdin",
    ]);
    let output = cmd.output().expect("failed to execute zinc-cli");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let json = parse_json_from_output(&stdout);
    assert_error_envelope(output.status, &json, 2, "invalid", "invalid_input", false);
    assert!(json["error"]["message"]
        .as_str()
        .unwrap()
        .contains("--password-stdin cannot be combined with --psbt-stdin"));
}

#[test]
fn test_psbt_analyze_requires_input_source() {
    let mut cmd = zinc_cmd();
    cmd.args(["--agent", "psbt", "analyze"]);
    let output = cmd.output().expect("failed to execute zinc-cli");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let json = parse_json_from_output(&stdout);
    assert_error_envelope(output.status, &json, 2, "invalid", "invalid_input", false);
    assert!(json["error"]["message"]
        .as_str()
        .unwrap()
        .contains("requires one of --psbt, --psbt-file, --psbt-stdin"));
}

#[test]
fn test_psbt_analyze_rejects_multiple_input_sources() {
    let mut cmd = zinc_cmd();
    cmd.args([
        "--agent",
        "psbt",
        "analyze",
        "--psbt",
        "cHNidP8BAAoCAAAAAQAAAAA=",
        "--psbt-file",
        "/tmp/not-used.psbt",
    ]);
    let output = cmd.output().expect("failed to execute zinc-cli");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let json = parse_json_from_output(&stdout);
    assert_error_envelope(output.status, &json, 2, "invalid", "invalid_input", false);
    assert!(json["error"]["message"]
        .as_str()
        .unwrap()
        .contains("accepts only one of --psbt, --psbt-file, --psbt-stdin"));
}

#[test]
fn test_psbt_analyze_stdin_empty_is_invalid() {
    let data_dir = unique_data_dir("zinc_test_psbt_stdin_empty");
    let _ = fs::remove_dir_all(&data_dir);
    init_wallet(&data_dir, "testpass");

    let mut cmd = zinc_cmd();
    cmd.env("ZINC_WALLET_PASSWORD", "testpass").args([
        "--agent",
        "--data-dir",
        &data_dir,
        "psbt",
        "analyze",
        "--offline",
        "--psbt-stdin",
    ]);
    cmd.stdin(Stdio::piped());
    cmd.stdout(Stdio::piped());

    let mut child = cmd.spawn().expect("failed to spawn child");
    drop(child.stdin.take());
    let output = child.wait_with_output().expect("failed to wait for child");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let json = parse_json_from_output(&stdout);
    assert_error_envelope(output.status, &json, 2, "invalid", "invalid_input", false);
    assert!(json["error"]["message"]
        .as_str()
        .unwrap()
        .contains("stdin did not contain a PSBT string"));
    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn test_dropped_commands_are_rejected_with_exit_2() {
    for dropped in ["listing", "offer", "pulse", "insight", "dashboard"] {
        let mut cmd = zinc_cmd();
        cmd.args(["--agent", dropped]);
        let output = cmd.output().expect("failed to execute zinc-cli");
        let json = parse_json_from_output(&String::from_utf8_lossy(&output.stdout));
        assert_error_envelope(output.status, &json, 2, "invalid", "invalid_input", false);
    }
}

#[cfg(feature = "linked-agents")]
#[test]
fn test_linked_agents_commands_available_when_feature_enabled() {
    for subcmd in ["pair", "intent"] {
        let mut cmd = zinc_cmd();
        cmd.args([subcmd, "--help"]);
        let output = cmd.output().expect("failed to execute zinc-cli");
        assert_eq!(
            output.status.code(),
            Some(0),
            "expected '{subcmd} --help' to succeed with linked-agents feature"
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            !stdout.trim().is_empty(),
            "expected non-empty help output for {subcmd}"
        );
    }
}

#[cfg(not(feature = "linked-agents"))]
#[test]
fn test_linked_agents_commands_absent_in_default_build() {
    for subcmd in ["pair", "intent"] {
        let mut cmd = zinc_cmd();
        cmd.args(["--agent", subcmd]);
        let output = cmd.output().expect("failed to execute zinc-cli");
        let json = parse_json_from_output(&String::from_utf8_lossy(&output.stdout));
        assert_error_envelope(output.status, &json, 2, "invalid", "invalid_input", false);
    }
}

#[test]
fn test_atomic_write_ignores_corrupt_temp_file() {
    let data_dir = unique_data_dir("zinc_test_atomic_temp");
    let _ = fs::remove_dir_all(&data_dir);
    init_wallet(&data_dir, "testpass");

    let profiles_dir = format!("{data_dir}/profiles");
    let profile_path = format!("{profiles_dir}/default.json");
    let corrupt_temp = format!("{profiles_dir}/.default.json.tmp-999-1");
    fs::write(&corrupt_temp, "{ not-valid-json").expect("failed to write temp");

    let mut cmd = zinc_cmd();
    cmd.env("ZINC_WALLET_PASSWORD", "testpass").args([
        "--agent",
        "--data-dir",
        &data_dir,
        "account",
        "use",
        "--index",
        "1",
    ]);
    let output = cmd.output().expect("failed to execute zinc-cli");
    assert_eq!(
        output.status.code(),
        Some(0),
        "account use failed: {}",
        String::from_utf8_lossy(&output.stdout)
    );

    let profile_bytes = fs::read_to_string(&profile_path).expect("failed to read profile");
    let parsed: Value = serde_json::from_str(&profile_bytes).expect("profile should be valid json");
    assert_eq!(parsed["account_index"], 1);
    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn test_account_use_reports_same_addresses_as_address_commands() {
    let data_dir = unique_data_dir("zinc_test_account_use_addresses");
    let _ = fs::remove_dir_all(&data_dir);
    init_wallet(&data_dir, "testpass");

    let mut switch_cmd = zinc_cmd();
    switch_cmd.env("ZINC_WALLET_PASSWORD", "testpass").args([
        "--agent",
        "--data-dir",
        &data_dir,
        "account",
        "use",
        "--index",
        "1",
    ]);
    let switch_output = switch_cmd.output().expect("failed to execute zinc-cli");
    assert_eq!(switch_output.status.code(), Some(0));
    let switch_json = parse_json_from_output(&String::from_utf8_lossy(&switch_output.stdout));
    assert_eq!(switch_json["account_index"], 1);

    let switched_taproot = switch_json["taproot_address"]
        .as_str()
        .expect("taproot_address should be present")
        .to_string();
    let switched_payment = switch_json["payment_address"]
        .as_str()
        .expect("payment_address should be present")
        .to_string();

    let mut taproot_cmd = zinc_cmd();
    taproot_cmd.env("ZINC_WALLET_PASSWORD", "testpass").args([
        "--agent",
        "--data-dir",
        &data_dir,
        "address",
        "taproot",
    ]);
    let taproot_output = taproot_cmd.output().expect("failed to execute zinc-cli");
    assert_eq!(taproot_output.status.code(), Some(0));
    let taproot_json = parse_json_from_output(&String::from_utf8_lossy(&taproot_output.stdout));
    let taproot_address = taproot_json["address"]
        .as_str()
        .expect("taproot address should be present");

    let mut payment_cmd = zinc_cmd();
    payment_cmd.env("ZINC_WALLET_PASSWORD", "testpass").args([
        "--agent",
        "--data-dir",
        &data_dir,
        "address",
        "payment",
    ]);
    let payment_output = payment_cmd.output().expect("failed to execute zinc-cli");
    assert_eq!(payment_output.status.code(), Some(0));
    let payment_json = parse_json_from_output(&String::from_utf8_lossy(&payment_output.stdout));
    let payment_address = payment_json["address"]
        .as_str()
        .expect("payment address should be present");

    assert_eq!(switched_taproot, taproot_address);
    assert_eq!(switched_payment, payment_address);
    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn test_corrupt_profile_json_maps_to_config_error() {
    let data_dir = unique_data_dir("zinc_test_corrupt_profile");
    let _ = fs::remove_dir_all(&data_dir);
    let profiles_dir = format!("{data_dir}/profiles");
    fs::create_dir_all(&profiles_dir).expect("failed to create profiles dir");
    fs::write(format!("{profiles_dir}/default.json"), "{invalid-json")
        .expect("failed to write corrupt profile");

    let mut cmd = zinc_cmd();
    cmd.args(["--agent", "--data-dir", &data_dir, "wallet", "info"]);
    let output = cmd.output().expect("failed to execute zinc-cli");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let json = parse_json_from_output(&stdout);
    assert_error_envelope(output.status, &json, 10, "config", "config_error", false);
    assert!(json["error"]["message"]
        .as_str()
        .unwrap()
        .contains("failed to parse profile"));
    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn test_agent_flag_emits_json_envelope() {
    let mut cmd = zinc_cmd();
    cmd.args(["--agent", "help"]);

    let output = cmd.output().expect("failed to execute zinc-cli");
    assert_eq!(output.status.code(), Some(0));

    let stdout = String::from_utf8_lossy(&output.stdout);
    let json = parse_json_from_output(&stdout);
    assert_eq!(json["ok"], true);
    assert_eq!(json["command"], "help");
}

#[test]
fn test_unknown_command_has_suggestion() {
    let mut cmd = zinc_cmd();
    cmd.args(["--agent", "walet", "info"]);

    let output = cmd.output().expect("failed to execute zinc-cli");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let json = parse_json_from_output(&stdout);
    assert_error_envelope(output.status, &json, 2, "invalid", "invalid_input", false);
    assert!(json["error"]["message"]
        .as_str()
        .unwrap()
        .contains("did you mean wallet"));
}

#[test]
fn test_unknown_global_flag_has_suggestion() {
    let mut cmd = zinc_cmd();
    cmd.args(["--agent", "--jons", "wallet", "info"]);

    let output = cmd.output().expect("failed to execute zinc-cli");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let json = parse_json_from_output(&stdout);
    assert_error_envelope(output.status, &json, 2, "invalid", "invalid_input", false);
    assert!(json["error"]["message"]
        .as_str()
        .unwrap()
        .contains("unexpected argument"));
}

#[test]
fn test_unknown_option_is_rejected_with_hint() {
    let mut cmd = zinc_cmd();
    cmd.env("ZINC_WALLET_PASSWORD", "testpass").args([
        "--agent",
        "wallet",
        "init",
        "--word",
        "24",
        "--overwrite",
    ]);

    let output = cmd.output().expect("failed to execute zinc-cli");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let json = parse_json_from_output(&stdout);
    assert_error_envelope(output.status, &json, 2, "invalid", "invalid_input", false);
    assert!(json["error"]["message"]
        .as_str()
        .unwrap()
        .contains("did you mean --words"));
}

#[test]
fn test_global_flags_work_after_command() {
    let data_dir = unique_data_dir("zinc_test_global_flags_anywhere");
    let _ = fs::remove_dir_all(&data_dir);
    init_wallet(&data_dir, "testpass");

    let mut cmd = zinc_cmd();
    cmd.env("ZINC_WALLET_PASSWORD", "testpass").args([
        "wallet",
        "info",
        "--data-dir",
        &data_dir,
        "--agent",
    ]);

    let output = cmd.output().expect("failed to execute zinc-cli");
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let json = parse_json_from_output(&stdout);
    assert_eq!(json["ok"], true);
    assert_eq!(json["command"], "wallet info");
    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn test_config_show_reflects_env_defaults() {
    let data_dir = unique_data_dir("zinc_test_config_show");
    let _ = fs::remove_dir_all(&data_dir);

    let mut cmd = zinc_cmd();
    cmd.args(["config", "show"])
        .env("ZINC_CLI_PROFILE", "env-profile")
        .env("ZINC_CLI_DATA_DIR", &data_dir)
        .env("ZINC_CLI_PASSWORD_ENV", "BOT_PASS_ENV")
        .env("ZINC_CLI_OUTPUT", "agent");

    let output = cmd.output().expect("failed to execute zinc-cli");
    assert_eq!(output.status.code(), Some(0));

    let stdout = String::from_utf8_lossy(&output.stdout);
    let json = parse_json_from_output(&stdout);
    assert_eq!(json["ok"], true);
    assert_eq!(json["profile"], "env-profile");
    assert_eq!(json["data_dir"], data_dir);
    assert_eq!(json["password_env"], "BOT_PASS_ENV");
    assert_eq!(json["agent"], true);
}

#[test]
fn test_wallet_init_uses_env_network_defaults() {
    let data_dir = unique_data_dir("zinc_test_env_network");
    let _ = fs::remove_dir_all(&data_dir);

    let mut init_cmd = zinc_cmd();
    init_cmd
        .env("ZINC_WALLET_PASSWORD", "testpass")
        .env("ZINC_CLI_NETWORK", "signet")
        .env("ZINC_CLI_SCHEME", "unified")
        .args([
            "--agent",
            "--data-dir",
            &data_dir,
            "wallet",
            "init",
            "--overwrite",
        ]);

    let init_output = init_cmd.output().expect("failed to execute zinc-cli");
    assert_eq!(init_output.status.code(), Some(0));

    let mut info_cmd = zinc_cmd();
    info_cmd.env("ZINC_WALLET_PASSWORD", "testpass").args([
        "--agent",
        "--data-dir",
        &data_dir,
        "wallet",
        "info",
    ]);
    let info_output = info_cmd.output().expect("failed to execute zinc-cli");
    assert_eq!(info_output.status.code(), Some(0));
    let info_json = parse_json_from_output(&String::from_utf8_lossy(&info_output.stdout));
    assert_eq!(info_json["network"], "signet");
    assert_eq!(info_json["scheme"], "unified");
    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn test_json_mode_can_be_enabled_by_env() {
    let data_dir = unique_data_dir("zinc_test_env_json");
    let _ = fs::remove_dir_all(&data_dir);
    init_wallet(&data_dir, "testpass");

    let mut cmd = zinc_cmd();
    cmd.env("ZINC_WALLET_PASSWORD", "testpass")
        .env("ZINC_CLI_OUTPUT", "agent")
        .args(["--data-dir", &data_dir, "wallet", "info"]);

    let output = cmd.output().expect("failed to execute zinc-cli");
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let json = parse_json_from_output(&stdout);
    assert_eq!(json["ok"], true);
    assert_eq!(json["command"], "wallet info");
    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn test_config_set_and_unset_roundtrip() {
    let home = unique_data_dir("zinc_test_config_roundtrip_home");
    fs::create_dir_all(&home).expect("failed to create test home");

    let mut set_cmd = zinc_cmd();
    set_cmd
        .env("HOME", &home)
        .args(["--agent", "config", "set", "network", "signet"]);
    assert_eq!(set_cmd.output().unwrap().status.code(), Some(0));

    let mut show_cmd = zinc_cmd();
    show_cmd
        .env("HOME", &home)
        .args(["--agent", "config", "show"]);
    let show_output = show_cmd.output().unwrap();
    assert_eq!(show_output.status.code(), Some(0));
    let show_json = parse_json_from_output(&String::from_utf8_lossy(&show_output.stdout));
    assert_eq!(show_json["defaults"]["network"], "signet");

    let mut unset_cmd = zinc_cmd();
    unset_cmd
        .env("HOME", &home)
        .args(["--agent", "config", "unset", "network"]);
    assert_eq!(unset_cmd.output().unwrap().status.code(), Some(0));

    let mut show_after_cmd = zinc_cmd();
    show_after_cmd
        .env("HOME", &home)
        .args(["--agent", "config", "show"]);
    let show_after_output = show_after_cmd.output().unwrap();
    assert_eq!(show_after_output.status.code(), Some(0));
    let show_after_json =
        parse_json_from_output(&String::from_utf8_lossy(&show_after_output.stdout));
    assert!(show_after_json["defaults"]["network"].is_null());

    let _ = fs::remove_dir_all(&home);
}

#[test]
fn test_wallet_outputs_include_payment_address_type_default_native() {
    let data_dir = unique_data_dir("zinc_test_payment_default_native");
    let _ = fs::remove_dir_all(&data_dir);

    let mut init_cmd = zinc_cmd();
    init_cmd.env("ZINC_WALLET_PASSWORD", "testpass").args([
        "--agent",
        "--data-dir",
        &data_dir,
        "wallet",
        "init",
        "--overwrite",
    ]);
    let init_output = init_cmd.output().unwrap();
    assert_eq!(init_output.status.code(), Some(0));
    let init_json = parse_json_from_output(&String::from_utf8_lossy(&init_output.stdout));
    assert_eq!(init_json["payment_address_type"], "native");
    assert_eq!(init_json["network"], "bitcoin");
    assert_eq!(init_json["esplora_url"], "https://esplora.zincwallet.app");
    assert_eq!(init_json["ord_url"], "https://ord.zincwallet.app");

    let mut info_cmd = zinc_cmd();
    info_cmd.env("ZINC_WALLET_PASSWORD", "testpass").args([
        "--agent",
        "--data-dir",
        &data_dir,
        "wallet",
        "info",
    ]);
    let info_output = info_cmd.output().unwrap();
    assert_eq!(info_output.status.code(), Some(0));
    let info_json = parse_json_from_output(&String::from_utf8_lossy(&info_output.stdout));
    assert_eq!(info_json["payment_address_type"], "native");
    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn test_payment_address_type_config_and_cli_override_precedence() {
    let home = unique_data_dir("zinc_test_payment_type_home");
    fs::create_dir_all(&home).expect("failed to create test home");
    let data_dir = unique_data_dir("zinc_test_payment_type_data");
    let _ = fs::remove_dir_all(&data_dir);

    let mut set_cmd = zinc_cmd();
    set_cmd
        .env("HOME", &home)
        .args(["--agent", "config", "set", "payment-address-type", "nested"]);
    assert_eq!(set_cmd.output().unwrap().status.code(), Some(0));

    let mut show_cmd = zinc_cmd();
    show_cmd
        .env("HOME", &home)
        .args(["--agent", "config", "show"]);
    let show_output = show_cmd.output().unwrap();
    assert_eq!(show_output.status.code(), Some(0));
    let show_json = parse_json_from_output(&String::from_utf8_lossy(&show_output.stdout));
    assert_eq!(show_json["defaults"]["payment_address_type"], "nested");
    assert_eq!(show_json["effective_payment_address_type"], "nested");

    let mut init_cmd = zinc_cmd();
    init_cmd
        .env("HOME", &home)
        .env("ZINC_WALLET_PASSWORD", "testpass")
        .args([
            "--agent",
            "--data-dir",
            &data_dir,
            "wallet",
            "init",
            "--overwrite",
        ]);
    let init_output = init_cmd.output().unwrap();
    assert_eq!(init_output.status.code(), Some(0));
    let init_json = parse_json_from_output(&String::from_utf8_lossy(&init_output.stdout));
    assert_eq!(init_json["payment_address_type"], "nested");

    let mut info_override_cmd = zinc_cmd();
    info_override_cmd
        .env("HOME", &home)
        .env("ZINC_WALLET_PASSWORD", "testpass")
        .args([
            "--agent",
            "--payment-address-type",
            "legacy",
            "--data-dir",
            &data_dir,
            "wallet",
            "info",
        ]);
    let info_override_output = info_override_cmd.output().unwrap();
    assert_eq!(info_override_output.status.code(), Some(0));
    let info_override_json =
        parse_json_from_output(&String::from_utf8_lossy(&info_override_output.stdout));
    assert_eq!(info_override_json["payment_address_type"], "legacy");

    // Transient override must NOT mutate persisted profile
    let mut info_after = zinc_cmd();
    info_after
        .env("HOME", &home)
        .env("ZINC_WALLET_PASSWORD", "testpass")
        .args(["--agent", "--data-dir", &data_dir, "wallet", "info"]);
    let info_after_out = info_after.output().unwrap();
    assert_eq!(info_after_out.status.code(), Some(0));
    let info_after_json = parse_json_from_output(&String::from_utf8_lossy(&info_after_out.stdout));
    assert_eq!(info_after_json["payment_address_type"], "nested");

    let _ = fs::remove_dir_all(&home);
    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn test_profile_network_wins_over_global_config_network() {
    let home = unique_data_dir("zinc_test_network_switch_home");
    fs::create_dir_all(&home).expect("failed to create test home");
    let data_dir = unique_data_dir("zinc_test_network_switch_data");
    let _ = fs::remove_dir_all(&data_dir);

    let mut init_cmd = zinc_cmd();
    init_cmd
        .env("HOME", &home)
        .env("ZINC_WALLET_PASSWORD", "testpass")
        .args([
            "--agent",
            "--data-dir",
            &data_dir,
            "--profile",
            "presto",
            "wallet",
            "init",
            "--network",
            "signet",
            "--scheme",
            "dual",
            "--overwrite",
        ]);
    assert_eq!(init_cmd.output().unwrap().status.code(), Some(0));

    let mut set_cmd = zinc_cmd();
    set_cmd.env("HOME", &home).args([
        "--agent",
        "--profile",
        "presto",
        "config",
        "set",
        "network",
        "mainnet",
    ]);
    assert_eq!(set_cmd.output().unwrap().status.code(), Some(0));

    let mut address_cmd = zinc_cmd();
    address_cmd
        .env("HOME", &home)
        .env("ZINC_WALLET_PASSWORD", "testpass")
        .args([
            "--agent",
            "--data-dir",
            &data_dir,
            "--profile",
            "presto",
            "address",
            "payment",
        ]);
    let address_output = address_cmd.output().unwrap();
    assert_eq!(address_output.status.code(), Some(0));
    let address_json = parse_json_from_output(&String::from_utf8_lossy(&address_output.stdout));
    let payment_address = address_json["address"].as_str().unwrap();
    assert!(
        payment_address.starts_with("tb1"),
        "expected signet payment address after global config switch, got {payment_address}"
    );

    let mut info_cmd = zinc_cmd();
    info_cmd.env("HOME", &home).args([
        "--agent",
        "--data-dir",
        &data_dir,
        "--profile",
        "presto",
        "wallet",
        "info",
    ]);
    let info_output = info_cmd.output().unwrap();
    assert_eq!(info_output.status.code(), Some(0));
    let info_json = parse_json_from_output(&String::from_utf8_lossy(&info_output.stdout));
    assert_eq!(info_json["network"], "signet");
    assert_eq!(
        info_json["esplora_url"],
        "https://esplora-signet.zincwallet.app"
    );
    assert_eq!(info_json["ord_url"], "https://ord-signet.zincwallet.app");

    let _ = fs::remove_dir_all(&home);
    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn test_conflicting_network_override_rejected_with_profile_network_mismatch() {
    let data_dir = unique_data_dir("zinc_test_network_mismatch");
    let _ = fs::remove_dir_all(&data_dir);

    let mut init_cmd = zinc_cmd();
    init_cmd.env("ZINC_WALLET_PASSWORD", "testpass").args([
        "--agent",
        "--data-dir",
        &data_dir,
        "wallet",
        "init",
        "--network",
        "regtest",
        "--overwrite",
    ]);
    assert_eq!(init_cmd.output().unwrap().status.code(), Some(0));

    // Conflicting --network CLI flag returns exit 10 + profile_network_mismatch
    let mut cli_mismatch = zinc_cmd();
    cli_mismatch.args([
        "--agent",
        "--data-dir",
        &data_dir,
        "--network",
        "bitcoin",
        "wallet",
        "info",
    ]);
    let cli_out = cli_mismatch.output().unwrap();
    let cli_json = parse_json_from_output(&String::from_utf8_lossy(&cli_out.stdout));
    assert_error_envelope(
        cli_out.status,
        &cli_json,
        10,
        "config",
        "profile_network_mismatch",
        false,
    );

    // Conflicting ZINC_CLI_NETWORK env var also returns profile_network_mismatch
    let mut env_mismatch = zinc_cmd();
    env_mismatch.env("ZINC_CLI_NETWORK", "mainnet").args([
        "--agent",
        "--data-dir",
        &data_dir,
        "wallet",
        "info",
    ]);
    let env_out = env_mismatch.output().unwrap();
    let env_json = parse_json_from_output(&String::from_utf8_lossy(&env_out.stdout));
    assert_error_envelope(
        env_out.status,
        &env_json,
        10,
        "config",
        "profile_network_mismatch",
        false,
    );

    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn test_transient_scheme_override_does_not_mutate_persisted_profile() {
    let home = unique_data_dir("zinc_test_scheme_switch_home");
    fs::create_dir_all(&home).expect("failed to create test home");
    let data_dir = unique_data_dir("zinc_test_scheme_switch_data");
    let _ = fs::remove_dir_all(&data_dir);

    let mut init_cmd = zinc_cmd();
    init_cmd
        .env("HOME", &home)
        .env("ZINC_WALLET_PASSWORD", "testpass")
        .args([
            "--agent",
            "--data-dir",
            &data_dir,
            "--profile",
            "presto",
            "wallet",
            "init",
            "--network",
            "regtest",
            "--scheme",
            "dual",
            "--overwrite",
        ]);
    assert_eq!(init_cmd.output().unwrap().status.code(), Some(0));

    // Global config change does NOT override existing profile
    let mut set_scheme_cmd = zinc_cmd();
    set_scheme_cmd.env("HOME", &home).args([
        "--agent",
        "--profile",
        "presto",
        "config",
        "set",
        "scheme",
        "unified",
    ]);
    assert_eq!(set_scheme_cmd.output().unwrap().status.code(), Some(0));

    let mut info_cmd = zinc_cmd();
    info_cmd.env("HOME", &home).args([
        "--agent",
        "--data-dir",
        &data_dir,
        "--profile",
        "presto",
        "wallet",
        "info",
    ]);
    let info_json =
        parse_json_from_output(&String::from_utf8_lossy(&info_cmd.output().unwrap().stdout));
    assert_eq!(info_json["scheme"], "dual");

    // Transient CLI --scheme unified changes runtime payment branch to taproot without mutating profile
    let mut payment_cmd = zinc_cmd();
    payment_cmd
        .env("HOME", &home)
        .env("ZINC_WALLET_PASSWORD", "testpass")
        .args([
            "--agent",
            "--data-dir",
            &data_dir,
            "--profile",
            "presto",
            "--scheme",
            "unified",
            "address",
            "payment",
        ]);
    let payment_json = parse_json_from_output(&String::from_utf8_lossy(
        &payment_cmd.output().unwrap().stdout,
    ));
    let payment_address = payment_json["address"].as_str().unwrap().to_string();
    assert!(
        payment_address.starts_with("bcrt1p"),
        "expected unified taproot payment address, got {payment_address}"
    );

    let mut taproot_cmd = zinc_cmd();
    taproot_cmd
        .env("HOME", &home)
        .env("ZINC_WALLET_PASSWORD", "testpass")
        .args([
            "--agent",
            "--data-dir",
            &data_dir,
            "--profile",
            "presto",
            "address",
            "taproot",
        ]);
    let taproot_json = parse_json_from_output(&String::from_utf8_lossy(
        &taproot_cmd.output().unwrap().stdout,
    ));
    assert_eq!(payment_address, taproot_json["address"].as_str().unwrap());

    // Profile still persists dual
    let mut info_after = zinc_cmd();
    info_after.env("HOME", &home).args([
        "--agent",
        "--data-dir",
        &data_dir,
        "--profile",
        "presto",
        "wallet",
        "info",
    ]);
    let info_after_json = parse_json_from_output(&String::from_utf8_lossy(
        &info_after.output().unwrap().stdout,
    ));
    assert_eq!(info_after_json["scheme"], "dual");

    let _ = fs::remove_dir_all(&home);
    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn test_setup_persists_defaults_and_wallet_uses_them() {
    let home = unique_data_dir("zinc_test_setup_home");
    fs::create_dir_all(&home).expect("failed to create test home");
    let data_dir = unique_data_dir("zinc_test_setup_data");
    let _ = fs::remove_dir_all(&data_dir);

    let mut setup_cmd = zinc_cmd();
    setup_cmd
        .env("HOME", &home)
        .env("BOT_PASS_ENV", "testpass")
        .args([
            "--agent",
            "setup",
            "--profile",
            "bot-a",
            "--data-dir",
            &data_dir,
            "--password-env",
            "BOT_PASS_ENV",
            "--default-network",
            "signet",
            "--default-scheme",
            "unified",
        ]);
    assert_eq!(setup_cmd.output().unwrap().status.code(), Some(0));

    let mut init_cmd = zinc_cmd();
    init_cmd
        .env("HOME", &home)
        .env("BOT_PASS_ENV", "testpass")
        .args(["--agent", "wallet", "init", "--overwrite"]);
    let init_output = init_cmd.output().unwrap();
    assert_eq!(init_output.status.code(), Some(0));
    let init_json = parse_json_from_output(&String::from_utf8_lossy(&init_output.stdout));
    assert_eq!(init_json["network"], "signet");
    assert_eq!(init_json["scheme"], "unified");

    let mut info_cmd = zinc_cmd();
    info_cmd
        .env("HOME", &home)
        .env("BOT_PASS_ENV", "testpass")
        .args(["--agent", "wallet", "info"]);
    let info_output = info_cmd.output().unwrap();
    assert_eq!(info_output.status.code(), Some(0));
    let info_json = parse_json_from_output(&String::from_utf8_lossy(&info_output.stdout));
    assert_eq!(info_json["profile"], "bot-a");
    assert_eq!(info_json["network"], "signet");
    assert_eq!(info_json["scheme"], "unified");

    let _ = fs::remove_dir_all(&home);
    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn test_setup_without_flags_uses_noninteractive_path_in_tests() {
    let home = unique_data_dir("zinc_test_setup_no_flags_home");
    fs::create_dir_all(&home).expect("failed to create test home");

    let mut setup_cmd = zinc_cmd();
    setup_cmd.env("HOME", &home).args(["--agent", "setup"]);

    let output = setup_cmd.output().expect("failed to execute zinc-cli");
    assert_eq!(output.status.code(), Some(0));

    let json = parse_json_from_output(&String::from_utf8_lossy(&output.stdout));
    assert_eq!(json["ok"], true);
    assert_eq!(json["wizard_used"], false);
    assert_eq!(json["profile"], "default");
    assert_eq!(json["data_dir"], format!("{home}/.zinc-cli"));
    assert_eq!(json["defaults"]["network"], "bitcoin");
    assert_eq!(
        json["defaults"]["esplora_url"],
        "https://esplora.zincwallet.app"
    );
    assert_eq!(json["defaults"]["ord_url"], "https://ord.zincwallet.app");
    assert_eq!(json["wallet"]["requested"], false);
    assert_eq!(json["wallet"]["initialized"], false);

    let config_path = format!("{home}/.zinc-cli/config.json");
    assert!(std::path::Path::new(&config_path).exists());
    let _ = fs::remove_dir_all(&home);
}

#[test]
fn test_wallet_reveal_mnemonic_matches_created_wallet_phrase() {
    let data_dir = unique_data_dir("zinc_test_reveal_existing_wallet");
    let _ = fs::remove_dir_all(&data_dir);

    let mut init_cmd = zinc_cmd();
    init_cmd.env("ZINC_WALLET_PASSWORD", "testpass").args([
        "--agent",
        "--reveal",
        "--data-dir",
        &data_dir,
        "wallet",
        "init",
        "--overwrite",
    ]);
    let init_output = init_cmd.output().unwrap();
    assert_eq!(init_output.status.code(), Some(0));
    let init_json = parse_json_from_output(&String::from_utf8_lossy(&init_output.stdout));
    let init_phrase = init_json["phrase"]
        .as_str()
        .expect("missing init phrase")
        .to_string();

    let mut reveal_cmd = zinc_cmd();
    reveal_cmd.env("ZINC_WALLET_PASSWORD", "testpass").args([
        "--agent",
        "--data-dir",
        &data_dir,
        "wallet",
        "reveal-mnemonic",
    ]);
    let reveal_output = reveal_cmd.output().unwrap();
    assert_eq!(reveal_output.status.code(), Some(0));
    let reveal_json = parse_json_from_output(&String::from_utf8_lossy(&reveal_output.stdout));
    assert_eq!(reveal_json["phrase"], init_phrase);
    assert_eq!(
        reveal_json["words"],
        init_phrase.split_whitespace().count() as u64
    );
    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn test_wallet_reveal_mnemonic_requires_correct_password() {
    let data_dir = unique_data_dir("zinc_test_reveal_wrong_password");
    let _ = fs::remove_dir_all(&data_dir);
    init_wallet(&data_dir, "testpass");

    let mut cmd = zinc_cmd();
    cmd.env("ZINC_WALLET_PASSWORD", "wrong-pass").args([
        "--agent",
        "--data-dir",
        &data_dir,
        "wallet",
        "reveal-mnemonic",
    ]);
    let output = cmd.output().unwrap();
    let json = parse_json_from_output(&String::from_utf8_lossy(&output.stdout));
    assert_error_envelope(output.status, &json, 11, "auth", "auth_failed", false);
    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn test_watch_only_profile_rejects_seed_only_command_with_exit_16() {
    let data_dir = unique_data_dir("zinc_test_capability_exit_16");
    let _ = fs::remove_dir_all(&data_dir);

    let mut init_watch = zinc_cmd();
    init_watch.args([
        "--agent",
        "--data-dir",
        &data_dir,
        "wallet",
        "import",
        "--address",
        "tb1pqqqqp399et2xygdj5xreqhjjvcmzhxw4aywxecjdzew6hylgvsesf3hn0c",
        "--network",
        "signet",
        "--overwrite",
    ]);
    let out = init_watch.output().unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "watch import failed: {}",
        String::from_utf8_lossy(&out.stdout)
    );

    let mut reveal_cmd = zinc_cmd();
    reveal_cmd.args([
        "--agent",
        "--data-dir",
        &data_dir,
        "wallet",
        "reveal-mnemonic",
    ]);
    let reveal_out = reveal_cmd.output().unwrap();
    let reveal_json = parse_json_from_output(&String::from_utf8_lossy(&reveal_out.stdout));
    assert_error_envelope(
        reveal_out.status,
        &reveal_json,
        16,
        "capability",
        "capability_missing",
        false,
    );
    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn test_parse_error_agent_mode_enabled_by_env() {
    let mut cmd = zinc_cmd();
    cmd.env("ZINC_CLI_OUTPUT", "agent")
        .env("ZINC_CLI_CORRELATION_ID", "preparse-env-cid")
        .args(["invalid-command"]);

    let output = cmd.output().expect("failed to execute zinc-cli");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let json = parse_json_from_output(&stdout);
    assert_error_envelope(output.status, &json, 2, "invalid", "invalid_input", false);
    assert_eq!(json["correlation_id"], "preparse-env-cid");
}

#[test]
fn test_setup_propagates_password_env_and_restore_mnemonic() {
    let home = unique_data_dir("zinc_test_setup_restore_home");
    fs::create_dir_all(&home).expect("failed to create test home");

    let data_dir = unique_data_dir("zinc_test_setup_restore_data");
    let _ = fs::remove_dir_all(&data_dir);
    let mnemonic = "rotate text off rich waste jump grab doctor today renew fault exotic";

    let mut setup_cmd = zinc_cmd();
    setup_cmd
        .env("HOME", &home)
        .env("BOT_PASS", "testpass")
        .args([
            "--agent",
            "setup",
            "--data-dir",
            &data_dir,
            "--password-env",
            "BOT_PASS",
            "--restore-mnemonic",
            mnemonic,
        ]);

    let setup_output = setup_cmd.output().unwrap();
    assert_eq!(setup_output.status.code(), Some(0));
    let setup_json = parse_json_from_output(&String::from_utf8_lossy(&setup_output.stdout));

    assert_eq!(setup_json["ok"], true);
    assert_eq!(setup_json["password_env"], "BOT_PASS");
    assert_eq!(setup_json["wallet"]["wallet_initialized"], true);
    assert_eq!(setup_json["wallet"]["mode"], "restore");
    assert_eq!(setup_json["wallet"]["word_count"], 12);

    let config_path = format!("{home}/.zinc-cli/config.json");
    let config_bytes = fs::read_to_string(&config_path).expect("failed to read config");
    let config_json: Value =
        serde_json::from_str(&config_bytes).expect("config should contain valid json");
    assert_eq!(config_json["password_env"], "BOT_PASS");

    let mut reveal_cmd = zinc_cmd();
    reveal_cmd
        .env("HOME", &home)
        .env("BOT_PASS", "testpass")
        .args([
            "--agent",
            "--data-dir",
            &data_dir,
            "wallet",
            "reveal-mnemonic",
        ]);

    let reveal_output = reveal_cmd.output().unwrap();
    assert_eq!(reveal_output.status.code(), Some(0));
    let reveal_json = parse_json_from_output(&String::from_utf8_lossy(&reveal_output.stdout));
    assert_eq!(reveal_json["phrase"], mnemonic);

    let _ = fs::remove_dir_all(&home);
    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn test_setup_words_24_generates_24_word_wallet() {
    let home = unique_data_dir("zinc_test_setup_words_home");
    fs::create_dir_all(&home).expect("failed to create test home");
    let data_dir = unique_data_dir("zinc_test_setup_words_data");
    let _ = fs::remove_dir_all(&data_dir);

    let mut setup_cmd = zinc_cmd();
    setup_cmd
        .env("HOME", &home)
        .env("ZINC_WALLET_PASSWORD", "testpass")
        .args(["--agent", "setup", "--data-dir", &data_dir, "--words", "24"]);

    let setup_output = setup_cmd.output().unwrap();
    assert_eq!(setup_output.status.code(), Some(0));
    let setup_json = parse_json_from_output(&String::from_utf8_lossy(&setup_output.stdout));
    assert_eq!(setup_json["ok"], true);
    assert_eq!(setup_json["wallet"]["wallet_initialized"], true);
    assert_eq!(setup_json["wallet"]["mode"], "generate");
    assert_eq!(setup_json["wallet"]["word_count"], 24);

    let _ = fs::remove_dir_all(&home);
    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn test_wait_balance_zero_target_includes_contract_fields() {
    let data_dir = unique_data_dir("zinc_test_wait_balance_zero");
    let _ = fs::remove_dir_all(&data_dir);
    init_wallet(&data_dir, "testpass");

    let mut cmd = zinc_cmd();
    cmd.env("ZINC_WALLET_PASSWORD", "testpass").args([
        "--agent",
        "--data-dir",
        &data_dir,
        "wait",
        "balance",
        "--confirmed-at-least",
        "0",
    ]);

    let output = cmd.output().unwrap();
    assert_eq!(output.status.code(), Some(0));
    let json = parse_json_from_output(&String::from_utf8_lossy(&output.stdout));
    assert_eq!(json["ok"], true);
    assert!(json.get("confirmed").is_some());
    assert!(json.get("confirmed_balance").is_some());
    assert_eq!(json["target"], 0);
    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn test_sync_chain_network_error_maps_to_network_type_and_exit_12() {
    let data_dir = unique_data_dir("zinc_test_sync_network_error");
    let _ = fs::remove_dir_all(&data_dir);
    init_wallet(&data_dir, "testpass");

    let mut cmd = zinc_cmd();
    cmd.env("ZINC_WALLET_PASSWORD", "testpass").args([
        "--agent",
        "--data-dir",
        &data_dir,
        "--esplora-url",
        "http://127.0.0.1:1",
        "--network-retries",
        "0",
        "sync",
        "chain",
    ]);

    let output = cmd.output().unwrap();
    let json = parse_json_from_output(&String::from_utf8_lossy(&output.stdout));
    assert_eq!(
        output.status.code(),
        Some(12),
        "expected exit 12; json={json}"
    );
    assert_eq!(json["ok"], false);
    assert_eq!(json["error"]["exit_code"], 12);
    assert_eq!(json["error"]["type"], "network");
    assert_eq!(json["error"]["retryable"], true);
    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn test_psbt_analyze_missing_file_maps_to_config_type_and_exit_10() {
    let mut cmd = zinc_cmd();
    cmd.args([
        "--agent",
        "psbt",
        "analyze",
        "--psbt-file",
        "/tmp/zinc_missing_psbt_input_file.psbt",
    ]);

    let output = cmd.output().unwrap();
    let json = parse_json_from_output(&String::from_utf8_lossy(&output.stdout));
    assert_error_envelope(output.status, &json, 10, "config", "io_error", false);
}

#[test]
fn test_idempotency_replays_mutating_command_response() {
    let data_dir = unique_data_dir("zinc_test_idempotency_data");
    let _ = fs::remove_dir_all(&data_dir);
    init_wallet(&data_dir, "testpass");

    let mut first = zinc_cmd();
    first.env("ZINC_WALLET_PASSWORD", "testpass").args([
        "--agent",
        "--idempotency-key",
        "idem-001",
        "--data-dir",
        &data_dir,
        "account",
        "use",
        "--index",
        "1",
    ]);
    let first_output = first.output().unwrap();
    assert_eq!(first_output.status.code(), Some(0));
    let first_json = parse_json_from_output(&String::from_utf8_lossy(&first_output.stdout));
    assert_eq!(first_json["ok"], true);
    assert_eq!(first_json["account_index"], 1);
    assert_eq!(first_json["idempotency"]["replayed"], false);

    let mut second = zinc_cmd();
    second.env("ZINC_WALLET_PASSWORD", "testpass").args([
        "--agent",
        "--idempotency-key",
        "idem-001",
        "--data-dir",
        &data_dir,
        "account",
        "use",
        "--index",
        "1",
    ]);
    let second_output = second.output().unwrap();
    assert_eq!(second_output.status.code(), Some(0));
    let second_json = parse_json_from_output(&String::from_utf8_lossy(&second_output.stdout));
    assert_eq!(second_json["ok"], true);
    assert_eq!(second_json["account_index"], 1);
    assert_eq!(second_json["idempotency"]["replayed"], true);
    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn test_idempotency_key_reuse_with_different_payload_is_rejected() {
    let data_dir = unique_data_dir("zinc_test_idempotency_conflict_data");
    let _ = fs::remove_dir_all(&data_dir);
    init_wallet(&data_dir, "testpass");

    let mut first = zinc_cmd();
    first.env("ZINC_WALLET_PASSWORD", "testpass").args([
        "--agent",
        "--idempotency-key",
        "idem-conflict",
        "--data-dir",
        &data_dir,
        "account",
        "use",
        "--index",
        "1",
    ]);
    assert_eq!(first.output().unwrap().status.code(), Some(0));

    let mut second = zinc_cmd();
    second.env("ZINC_WALLET_PASSWORD", "testpass").args([
        "--agent",
        "--idempotency-key",
        "idem-conflict",
        "--data-dir",
        &data_dir,
        "account",
        "use",
        "--index",
        "2",
    ]);
    let second_output = second.output().unwrap();
    let second_json = parse_json_from_output(&String::from_utf8_lossy(&second_output.stdout));
    assert_error_envelope(
        second_output.status,
        &second_json,
        2,
        "invalid",
        "invalid_input",
        false,
    );
    assert!(second_json["error"]["message"]
        .as_str()
        .unwrap()
        .contains("idempotency key"));
    let _ = fs::remove_dir_all(&data_dir);
}
