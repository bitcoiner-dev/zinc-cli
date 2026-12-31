use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

const BIN: &str = env!("CARGO_BIN_EXE_zinc-cli");

fn temp_dir(prefix: &str) -> PathBuf {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock should be after unix epoch")
        .as_nanos();
    std::env::temp_dir().join(format!("zinc-cli-{prefix}-{}-{now}", std::process::id()))
}

fn zinc_cmd(home: &Path, data_dir: &Path) -> Command {
    let mut cmd = Command::new(BIN);
    cmd.env("HOME", home)
        .env("ZINC_CLI_DATA_DIR", data_dir.as_os_str());
    for key in [
        "ZINC_CLI_OUTPUT",
        "ZINC_CLI_JSON",
        "ZINC_CLI_PROFILE",
        "ZINC_CLI_NETWORK",
        "ZINC_CLI_SCHEME",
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
fn policy_show_human_mode_renders_readable_output() {
    let home = temp_dir("human-home-policy");
    let data_dir = temp_dir("human-data-policy");
    fs::create_dir_all(&home).expect("create test home");
    fs::create_dir_all(&data_dir).expect("create test data dir");

    let output = zinc_cmd(&home, &data_dir)
        .args(["policy", "show"])
        .output()
        .expect("command should execute");

    let _ = fs::remove_dir_all(&home);
    let _ = fs::remove_dir_all(&data_dir);

    assert_eq!(
        output.status.code(),
        Some(0),
        "expected exit 0; stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !stdout.trim().is_empty(),
        "expected non-empty stdout for human policy show"
    );
    assert!(
        !stdout.trim_start().starts_with('{'),
        "human mode should not emit raw JSON envelope; got: {stdout}"
    );
}

#[test]
fn config_show_human_mode_renders_readable_output() {
    let home = temp_dir("human-home-config");
    let data_dir = temp_dir("human-data-config");
    fs::create_dir_all(&home).expect("create test home");
    fs::create_dir_all(&data_dir).expect("create test data dir");

    let output = zinc_cmd(&home, &data_dir)
        .args(["config", "show"])
        .output()
        .expect("command should execute");

    let _ = fs::remove_dir_all(&home);
    let _ = fs::remove_dir_all(&data_dir);

    assert_eq!(
        output.status.code(),
        Some(0),
        "expected exit 0; stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("default") && stdout.contains("ZINC_WALLET_PASSWORD"),
        "expected default profile and password env in human config output; got: {stdout}"
    );
}

#[test]
fn missing_wallet_human_mode_exits_with_not_found_code_15() {
    let home = temp_dir("human-home-missing");
    let data_dir = temp_dir("human-data-missing");
    fs::create_dir_all(&home).expect("create test home");

    let output = zinc_cmd(&home, &data_dir)
        .args(["wallet", "info"])
        .output()
        .expect("command should execute");

    let _ = fs::remove_dir_all(&home);

    assert_eq!(
        output.status.code(),
        Some(15),
        "expected semantic exit code 15 (NotFound); stdout={}, stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
