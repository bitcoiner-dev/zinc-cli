//! Contract discovery must work even in builds without the optional MCP server.
use serde_json::Value;
use std::process::Command;

fn schema(args: &[&str]) -> (Value, usize) {
    let output = Command::new(env!("CARGO_BIN_EXE_zinc-cli"))
        .env_clear()
        .args(["--agent", "schema"])
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "schema request failed");
    (
        serde_json::from_slice(&output.stdout).unwrap(),
        output.stdout.len(),
    )
}

#[test]
fn filtered_schema_uses_real_parser_types_and_compact_projection() {
    let (full, full_size) = schema(&["sale", "authorize"]);
    let (compact, compact_size) = schema(&["--compact", "sale authorize"]);
    assert!(compact_size * 2 < full_size);
    for key in ["schemas", "global_flags", "error_codes"] {
        assert!(full.get(key).is_some());
        assert!(compact.get(key).is_none());
    }
    let command = &compact["commands"][0];
    assert_eq!(command["name"], "sale authorize");
    assert_eq!(command["args"], full["commands"][0]["args"]);
    assert!(command.get("result_schema").is_none());
    assert_eq!(
        full["commands"][0]["result_schema"]["properties"]["minimum_proceeds_sats"]["type"],
        "integer"
    );
    for (id, expected) in [
        ("min_proceeds_sats", "integer"),
        ("psbt_file", "path"),
        ("dispose_rune", "string[]"),
        ("dry_run", "bool"),
    ] {
        let flag = command["args"]
            .as_array()
            .unwrap()
            .iter()
            .find(|arg| arg["id"] == id)
            .unwrap();
        assert_eq!(flag["value_type"], expected);
    }
}

#[test]
fn registry_describes_conditional_effects_and_transfer_contracts() {
    let (full, _) = schema(&[]);
    let cmd = |name: &str| {
        full["commands"]
            .as_array()
            .unwrap()
            .iter()
            .find(|cmd| cmd["name"] == name)
            .unwrap()
    };
    assert!(cmd("address taproot")["effects"]
        .as_str()
        .unwrap()
        .contains("--new"));
    assert!(cmd("operation status")["effects"]
        .as_str()
        .unwrap()
        .contains("--refresh"));
    assert_eq!(cmd("transfer execute")["mutating"], true);
    assert_eq!(cmd("grant set")["requires_lock"], true);
    assert_eq!(cmd("message sign")["requires_lock"], true);
    let spec = &cmd("transfer plan")["request_schema"];
    assert_eq!(spec["oneOf"].as_array().unwrap().len(), 6);
    assert_eq!(spec["additionalProperties"], false);
    for (name, field) in [
        ("asset explain", "carriers"),
        ("portfolio inspect", "snapshot_id"),
        ("sat extract", "safe_to_send"),
        ("inscription send", "safe_to_send"),
        ("rune sendable", "runes"),
        ("transfer plan", "review_hash"),
        ("transfer execute", "plan_id"),
        ("operation status", "state"),
    ] {
        let result = &cmd(name)["result_schema"];
        assert_eq!(result["type"], "object", "{name}");
        let required = result["required"].as_array().unwrap();
        assert!(
            required.iter().any(|key| key == field),
            "{name} must require {field}"
        );
        assert!(
            result["properties"].get(field).is_some(),
            "{name} must define {field}"
        );
    }
}
