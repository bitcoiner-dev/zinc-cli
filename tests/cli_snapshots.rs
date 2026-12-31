use insta::assert_json_snapshot;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

const BIN: &str = env!("CARGO_BIN_EXE_zinc-cli");

fn unique_dir(prefix: &str) -> PathBuf {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock should be after unix epoch")
        .as_nanos();
    std::env::temp_dir().join(format!("zinc-cli-{prefix}-{}-{now}", std::process::id()))
}

#[test]
fn test_inscription_list_no_wallet_json() {
    let home = unique_dir("snap-home");
    let missing_data_dir = unique_dir("snap-missing-data");
    fs::create_dir_all(&home).expect("create temp home");

    let mut cmd = Command::new(BIN);
    cmd.env("HOME", &home)
        .env("ZINC_CLI_DATA_DIR", &missing_data_dir)
        .args(["inscription", "list", "--agent"]);
    for key in [
        "ZINC_CLI_PROFILE",
        "ZINC_CLI_NETWORK",
        "ZINC_CLI_SCHEME",
        "ZINC_CLI_OUTPUT",
        "ZINC_CLI_CORRELATION_ID",
    ] {
        cmd.env_remove(key);
    }

    let output = cmd.output().expect("execute zinc-cli");
    let _ = fs::remove_dir_all(&home);

    assert_eq!(
        output.status.code(),
        Some(15),
        "expected semantic exit code 15 (NotFound)"
    );
    let stdout = String::from_utf8(output.stdout).expect("valid utf-8 stdout");
    let json_output: serde_json::Value =
        serde_json::from_str(&stdout).expect("CLI did not output valid JSON");

    assert_json_snapshot!(json_output, {
        ".correlation_id" => "[REDACTED_CORRELATION_ID]",
        ".meta.started_at_unix_ms" => 0,
        ".meta.duration_ms" => 0,
        ".error.message" => "[REDACTED_ERROR_MESSAGE]"
    });
}
