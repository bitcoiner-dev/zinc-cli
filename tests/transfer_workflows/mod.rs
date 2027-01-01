//! BTC plans, restart/replay, consent, reservations, grants and recovery.
use super::{invoke, Fixture, FundedMockBackends};
use httpmock::prelude::*;
use serde_json::{json, Value};
use std::fs;

fn send(f: &Fixture, n: u64) -> String {
    json!({"to":f.recipient,"amount_sats":n,"fee_rate":2}).to_string()
}
fn plan(f: &Fixture) -> Value {
    f.run(&[
        "transfer",
        "plan",
        "--kind",
        "btc",
        "--request",
        &send(f, 1200),
    ])
}
fn reject(f: &Fixture, args: &[&str]) -> Value {
    invoke(&mut f.command(), args, false)["error"].clone()
}
#[test]
fn btc_review_reserves_inputs_and_replay_binds_to_resolved_file_and_wallet() {
    let f = Fixture::new(FundedMockBackends::start);
    let path = f.home.join("request.json");
    fs::write(&path, send(&f, 1200)).unwrap();
    let cmd = [
        "--idempotency-key",
        "plan-A",
        "transfer",
        "plan",
        "--kind",
        "btc",
        "--file",
        path.to_str().unwrap(),
    ];
    let p = f.run(&cmd);
    let id = p["plan_id"].as_str().unwrap();
    assert_eq!(p["state"], "planned");
    assert_eq!(p["idempotency"]["replayed"], false);
    assert_eq!(p["intent"]["amountSats"], 1200);
    let cached = f.run(&cmd);
    assert_eq!(cached["idempotency"]["replayed"], true);
    assert_eq!(cached["plan_id"], id);
    fs::write(&path, send(&f, 1300)).unwrap();
    assert_eq!(reject(&f, &cmd)["code"], "invalid_input");
    assert_eq!(f.run(&["balance", "--sync"])["spendable"]["confirmed"], 0);
    let conflict = reject(
        &f,
        &[
            "transfer",
            "plan",
            "--kind",
            "btc",
            "--request",
            &send(&f, 1500),
        ],
    );
    assert_eq!(conflict["code"], "input_reserved");
    assert!(f.run(&["utxo", "list", "--spendable-only"])["utxos"]
        .as_array()
        .unwrap()
        .is_empty());
    let approve = [
        "transfer",
        "approve",
        "--plan-id",
        id,
        "--review-hash",
        p["review_hash"].as_str().unwrap(),
    ];
    f.run(&["account", "use", "--index", "1"]);
    assert_eq!(reject(&f, &approve)["exit_code"], 14);
    f.run(&["account", "use", "--index", "0"]);
    f.run(&approve);
    fs::write(f.home.join("policy.json"), r#"{"max_sats_per_tx":1000}"#).unwrap();
    assert_eq!(
        reject(&f, &["transfer", "execute", "--plan-id", id, "--sign-only"])["exit_code"],
        14
    );
    assert_eq!(
        f.run(&["transfer", "cancel", "--plan-id", id])["state"],
        "cancelled"
    );
    assert_eq!(
        f.run(&["balance", "--sync"])["spendable"]["confirmed"],
        100_000
    );
    assert_eq!(
        reject(&f, &["transfer", "execute", "--plan-id", id])["exit_code"],
        14
    );
}

#[test]
fn delegated_btc_rejects_wrong_recipient_budget_and_direct_signing_then_revokes() {
    let f = Fixture::new(FundedMockBackends::start);
    let grant = [
        "grant",
        "set",
        "--recipient",
        &f.recipient,
        "--allow-btc",
        "--max-sats-24h",
        "1200",
        "--max-fees-24h",
        "1000",
        "--expires-in-secs",
        "300",
    ];
    assert_eq!(f.run(&grant)["active"], true);
    let over = reject(
        &f,
        &[
            "transfer",
            "plan",
            "--kind",
            "btc",
            "--request",
            &send(&f, 1300),
        ],
    );
    assert_eq!(over["code"], "spending_policy_blocked");
    let different = f.run(&["address", "payment", "--index", "33"]);
    let wrong = json!({"to":different["address"],"amount_sats":1200,"fee_rate":2});
    assert_eq!(
        reject(
            &f,
            &[
                "transfer",
                "plan",
                "--kind",
                "btc",
                "--request",
                &wrong.to_string()
            ]
        )["code"],
        "spending_policy_blocked"
    );
    let p = plan(&f);
    let id = p["plan_id"].as_str().unwrap();
    let usage = f.run(&["grant", "show"]);
    assert_eq!(usage["used_and_reserved_24h"]["sats"], 1200);
    assert_eq!(usage["used_and_reserved_24h"]["fee_sats"], p["fee_sats"]);
    for args in [
        vec!["transfer", "execute", "--plan-id", id, "--sign-only"],
        vec!["psbt", "sign", "--psbt", "unused"],
        vec!["sale", "authorize", "--psbt", "unused"],
        vec!["psbt", "broadcast", "--psbt", "unused"],
    ] {
        assert_eq!(reject(&f, &args)["exit_code"], 14);
    }
    let revoked = f.run(&["grant", "revoke"]);
    assert_eq!(revoked["active"], false);
    assert_eq!(revoked["used_and_reserved_24h"]["sats"], 0);
    assert_eq!(
        f.run(&["operation", "status", "--plan-id", id])["state"],
        "cancelled"
    );
    assert_eq!(
        reject(&f, &["transfer", "execute", "--plan-id", id])["exit_code"],
        14
    );
}

#[test]
fn signed_btc_replay_retains_receipt_without_storing_signature_and_reconciles_by_txid() {
    use base64::{engine::general_purpose::STANDARD as B64, Engine};
    use bitcoin::{consensus::serialize, psbt::Psbt};
    let f = Fixture::new(FundedMockBackends::start);
    let p = plan(&f);
    let id = p["plan_id"].as_str().unwrap();
    f.run(&[
        "transfer",
        "approve",
        "--plan-id",
        id,
        "--review-hash",
        p["review_hash"].as_str().unwrap(),
    ]);
    let cmd = [
        "--idempotency-key",
        "sign-A",
        "transfer",
        "execute",
        "--plan-id",
        id,
        "--sign-only",
    ];
    let result = f.run(&cmd);
    let encoded = result["psbt"].as_str().unwrap();
    let tx = Psbt::deserialize(&B64.decode(encoded).unwrap())
        .unwrap()
        .extract_tx()
        .unwrap();
    let txid = tx.compute_txid().to_string();
    assert_eq!(result["txid"], txid);
    let replay = f.run(&cmd);
    assert_eq!(replay["idempotency"]["replayed"], true);
    assert_eq!(replay["psbt"], "<redacted from idempotency cache>");
    for file in [
        "profiles/default.operations.json",
        "idempotency/default.json",
    ] {
        assert!(!fs::read_to_string(f.home.join(file))
            .unwrap()
            .contains(encoded));
    }
    let no_post = f.backends.esplora.mock(|when, then| {
        when.method(POST).path("/tx");
        then.status(500);
    });
    assert_eq!(
        f.run(&["transfer", "execute", "--plan-id", id])["state"],
        "signed"
    );
    let refresh = ["operation", "status", "--plan-id", id, "--refresh"];
    assert_eq!(f.run(&refresh)["state"], "unknown");
    f.backends.esplora.mock(|when, then| {
        when.method(GET).path(format!("/tx/{txid}/raw"));
        then.status(200).body(serialize(&tx));
    });
    let mut pending = f.backends.esplora.mock(|when, then| {
        when.method(GET).path(format!("/tx/{txid}/status"));
        then.status(200).json_body(json!({"confirmed":false}));
    });
    assert_eq!(f.run(&refresh)["state"], "accepted");
    pending.delete();
    f.backends.esplora.mock(|when, then| {
        when.method(GET).path(format!("/tx/{txid}/status"));
        then.status(200)
            .json_body(json!({"confirmed":true,"block_height":2,"block_time":1_700_000_000}));
    });
    let confirmed = f.run(&refresh);
    assert_eq!(confirmed["state"], "confirmed");
    // The mock Ord server still reports the original outputs, so asset success must stay unknown.
    assert!(confirmed["assets_match_index"].is_null());
    assert_eq!(f.run(&["operation", "list"])["operations"][0]["txid"], txid);
    // Point the same profile at an independently advancing index. Check
    // both the expected outputs and an unexpected rare sat at offset zero.
    let index = MockServer::start();
    index.mock(|when, then| {
        when.method(GET).path("/blockheight");
        then.status(200).body("2");
    });
    for expected in [true, false] {
        let mut start: u64 = if expected { 1000 } else { 5_000_000_000 };
        let rows:Vec<_>=tx.output.iter().enumerate().map(|(vout,out)|{
            let value=out.value.to_sat();
            let lower=start;
            start+=value;
            json!({"outpoint":format!("{txid}:{vout}"),"transaction":txid,"value":value,
              "address":bitcoin::Address::from_script(&out.script_pubkey,bitcoin::Network::Regtest).unwrap().to_string(),
              "indexed":true,"spent":false,"sat_ranges":[[lower,start]],"runes":{},"inscriptions":[]})
        }).collect();
        let mut outputs = index.mock(|when, then| {
            when.method(POST).path("/outputs");
            then.status(200).json_body(json!(rows));
        });
        let checked = invoke(
            super::cli(&f.home).args([
                "--esplora-url",
                &f.backends.esplora.base_url(),
                "--ord-url",
                &index.base_url(),
            ]),
            &refresh,
            true,
        );
        assert_eq!(checked["assets_match_index"], expected);
        outputs.delete();
    }
    no_post.assert_hits(0);
}

#[test]
fn two_agent_processes_cannot_reserve_the_same_funds() {
    use std::process::Stdio;
    let f = Fixture::new(FundedMockBackends::start);
    let children = [1200, 1300].map(|amount| {
        f.command()
            .args([
                "transfer",
                "plan",
                "--kind",
                "btc",
                "--request",
                &send(&f, amount),
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    });
    let results = children.map(|child| {
        let output = child.wait_with_output().unwrap();
        let result: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(output.status.success(), result["ok"]);
        result
    });
    assert_eq!(results.iter().filter(|v| v["ok"] == true).count(), 1);
    let denied = results.iter().find(|v| v["ok"] == false).unwrap();
    assert!(
        matches!(
            denied["error"]["code"].as_str(),
            Some("profile_locked" | "input_reserved")
        ),
        "{}",
        denied["error"]
    );
    let ops = f.run(&["operation", "list"]);
    assert_eq!(ops["operations"].as_array().unwrap().len(), 1);
    let id = ops["operations"][0]["plan_id"].as_str().unwrap();
    assert_eq!(
        reject(&f, &["transfer", "execute", "--plan-id", id])["code"],
        "approval_required"
    );
    assert_eq!(
        reject(
            &f,
            &[
                "transfer",
                "approve",
                "--plan-id",
                id,
                "--review-hash",
                "incorrect"
            ]
        )["exit_code"],
        14
    );
    assert_eq!(
        f.run(&["transfer", "cancel", "--plan-id", id])["state"],
        "cancelled"
    );
}
