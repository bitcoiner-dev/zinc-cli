//! All backend traffic stays on regtest loopback mocks. Every call starts a
//! new CLI process so these tests exercise profile loading and lost state.
use super::*;
use std::time::Instant;

// Only the benchmark opts into metric lines. Never log command arguments,
// response bodies, profile names, keys, file paths or transaction data.
fn metric(transport: &str, command: &str, started: Instant, bytes: usize, ok: bool) {
    if std::env::var_os("ZINC_AGENT_EVAL").is_some() {
        println!(
            "ZINC_AGENT_METRIC {}",
            json!({
                "transport": transport, "command": command, "duration_us": started.elapsed().as_micros(),
                "bytes": bytes, "ok": ok,
            })
        );
    }
}

struct Fixture {
    home: PathBuf,
    data: PathBuf,
    recipient: String,
    esplora: MockServer,
    ord: MockServer,
}

impl Fixture {
    fn new(second_rune: bool) -> Self {
        let mut nonce = [0_u8; 16];
        getrandom::getrandom(&mut nonce).unwrap();
        let home = std::env::temp_dir().join(format!("zinc-rune-{}", hex::encode(nonce)));
        fs::create_dir(&home).unwrap();
        let data = home.join("data");
        let mnemonic = ZincMnemonic::parse(TEST_MNEMONIC).unwrap();
        let wallet = WalletBuilder::from_mnemonic(Network::Regtest, &mnemonic)
            .with_scheme(AddressScheme::Dual)
            .build()
            .unwrap();
        let funding = Transaction {
            version: bitcoin::transaction::Version::TWO,
            lock_time: bitcoin::absolute::LockTime::ZERO,
            input: vec![TxIn {
                previous_output: OutPoint::new(Txid::from_byte_array([0x21; 32]), 0),
                ..Default::default()
            }],
            output: vec![
                TxOut {
                    value: Amount::from_sat(100_000),
                    script_pubkey: wallet.peek_payment_address(0).unwrap().script_pubkey(),
                },
                TxOut {
                    value: Amount::from_sat(546),
                    script_pubkey: wallet.peek_taproot_address(0).script_pubkey(),
                },
            ],
        };
        let (esplora, ord) = mock_asset_backends(
            &funding,
            None,
            ("TESTRUNE", "1:1", 1000, 2),
            0,
            None,
            second_rune,
        );
        let fixture = Self {
            home,
            data,
            recipient: Address::p2wsh(&ScriptBuf::new(), Network::Regtest).to_string(),
            esplora,
            ord,
        };
        fixture.ok(&[
            "--esplora-url",
            &fixture.esplora.base_url(),
            "--ord-url",
            &fixture.ord.base_url(),
            "wallet",
            "import",
            "--mnemonic",
            TEST_MNEMONIC,
            "--network",
            "regtest",
            "--scheme",
            "dual",
        ]);
        fixture
    }

    fn call(&self, args: &[&str], success: bool) -> Value {
        let started = Instant::now();
        let out = clean_cmd(&self.home)
            .env("ZINC_WALLET_KEY", "d4".repeat(32))
            .args(["--agent", "--data-dir", self.data.to_str().unwrap()])
            .args(args)
            .output()
            .unwrap();
        let body = parse_json(&out.stdout);
        assert_eq!(body["ok"], success, "error={}", body["error"]);
        assert_eq!(out.status.success(), success);
        if body["command"] != "wallet import" {
            metric(
                "cli",
                body["command"].as_str().unwrap(),
                started,
                out.stdout.len(),
                success,
            );
        }
        body
    }

    fn ok(&self, args: &[&str]) -> Value {
        self.call(args, true)
    }

    fn rejected(&self, args: &[&str]) -> Value {
        self.call(args, false)["error"].clone()
    }

    fn approve_and_sign(&self, kind: &str, request: &Value, preview: &Value) {
        let plan = self.ok(&[
            "transfer",
            "plan",
            "--kind",
            kind,
            "--request",
            &request.to_string(),
        ]);
        assert!(plan.get("psbt").is_none());
        assert_eq!(plan["intent"], preview["intent"]);
        assert_eq!(plan["psbt_sha256"], preview["psbt_sha256"]);
        let id = plan["plan_id"].as_str().unwrap();
        let hash = plan["review_hash"].as_str().unwrap();
        self.rejected(&["transfer", "execute", "--plan-id", id, "--sign-only"]);
        self.rejected(&[
            "transfer",
            "approve",
            "--plan-id",
            id,
            "--review-hash",
            &"0".repeat(64),
        ]);
        self.ok(&[
            "transfer",
            "approve",
            "--plan-id",
            id,
            "--review-hash",
            hash,
        ]);
        let response = self.ok(&["transfer", "execute", "--plan-id", id, "--sign-only"]);
        assert_eq!(response["plan_id"], id);
        assert_eq!(response["state"], "signed");
        let signed =
            Psbt::deserialize(&B64.decode(response["psbt"].as_str().unwrap()).unwrap()).unwrap();
        let reviewed =
            Psbt::deserialize(&B64.decode(preview["psbt"].as_str().unwrap()).unwrap()).unwrap();
        assert_eq!(reviewed.unsigned_tx, signed.unsigned_tx);
        let tx = signed.extract_tx().unwrap();
        assert_eq!(response["txid"], tx.compute_txid().to_string());
        for input in &tx.input {
            assert!(!input.witness.is_empty());
        }
        let receipt = self.ok(&["operation", "status", "--plan-id", id]);
        assert_eq!(receipt["txid"], response["txid"]);
        assert!(receipt.get("psbt").is_none());
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.home);
    }
}

#[test]
fn runes_remain_protected_across_processes_and_sendable_uses_raw_strings() {
    let f = Fixture::new(false);
    f.ok(&["sync", "ordinals"]);
    let cached = f.ok(&["balance"]);
    assert_eq!(cached["cached"], true);
    assert!(cached["spendable"].is_null());
    let balance = f.ok(&["balance", "--sync"]);
    assert_eq!(balance["spendable"]["confirmed"], 100_000);
    let filtered = f.ok(&["utxo", "list", "--spendable-only"]);
    assert_eq!(filtered["synced"], true);
    assert_eq!(filtered["utxos"].as_array().unwrap().len(), 1);
    assert_eq!(filtered["utxos"][0]["valueSats"], 100_000);
    let available = f.ok(&["rune", "sendable"]);
    assert_eq!(available["synced"], true);
    assert_eq!(
        available["runes"][0],
        json!({
            "rune_id":"1:1","divisibility":2,"total":"1000","sendable":"1000",
            "held_with_inscriptions":"0","held_with_rare_sats":"0","reserved":"0","unconfirmed":"0"
        })
    );
}

#[test]
fn strict_exact_send_is_approved_only_through_bound_intent() {
    let f = Fixture::new(false);
    let post = f.esplora.mock(|when, then| {
        when.method(POST).path("/tx");
        then.status(500);
    });
    let preview = |quantity: &str, n: &str| {
        f.ok(&[
            "rune",
            "send",
            "--rune",
            "1:1",
            "--to",
            &f.recipient,
            quantity,
            n,
            "--fee-rate",
            "2",
            "--dry-run",
        ])
    };
    let partial = preview("--amount-raw", "500");
    assert_eq!(partial["amount_display"], "5");
    assert_eq!(partial["intent"]["amount"], "500");
    assert_eq!(partial["analysis"]["rune_actions"]["has_runestone"], true);
    let exact = preview("--amount-display", "10");
    assert_eq!(exact["amount"], "1000");
    assert_eq!(exact["amount_raw"], "1000");
    assert_eq!(exact["divisibility"], 2);
    assert_eq!(exact["safe_to_send"], true);
    assert_eq!(
        exact["analysis"]["rune_actions"]["default_transfer_without_runestone"],
        true
    );
    assert_eq!(exact["intent"]["recipient"], f.recipient);
    assert_eq!(exact["intent"]["recipientVout"], 0);
    // The same PSBT presented without the Core-verified intent stays blocked.
    let generic = f.rejected(&[
        "psbt",
        "sign",
        "--psbt",
        exact["psbt"].as_str().unwrap(),
        "--dry-run",
    ]);
    assert_eq!(generic["code"], "policy_blocked");
    let request = json!({"to":f.recipient,"rune":"1:1","amount_raw":"1000","fee_rate":2});
    f.approve_and_sign("rune", &request, &exact);
    post.assert_hits(0);
}

#[test]
fn rune_batch_allocates_each_asset_rejects_duplicates_and_obeys_spending_policy() {
    let f = Fixture::new(true);
    let post = f.esplora.mock(|when, then| {
        when.method(POST).path("/tx");
        then.status(500);
    });
    let items = json!([{"rune":"1:2","amount_raw":"1200"},{"rune":"1:1","amount_display":"4.5"}]);
    let input = f.home.join("transfers.json");
    fs::write(&input, items.to_string()).unwrap();
    let preview = f.ok(&[
        "rune",
        "send-batch",
        "--file",
        input.to_str().unwrap(),
        "--to",
        &f.recipient,
        "--fee-rate",
        "2",
        "--dry-run",
    ]);
    assert_eq!(preview["safe_to_send"], true);
    assert_eq!(preview["transfers"][0]["rune_id"], "1:1");
    assert_eq!(preview["transfers"][0]["amount_raw"], "450");
    assert_eq!(preview["transfers"][1]["amount_raw"], "1200");
    assert_ne!(
        preview["transfers"][0]["recipient_vout"],
        preview["transfers"][1]["recipient_vout"]
    );
    let duplicate = json!([{"rune":"1:1","amount_raw":"1"},{"rune":"TESTRUNE","amount_raw":"2"}]);
    let reject = |entries: &Value| {
        f.rejected(&[
            "--policy-mode",
            "warn",
            "rune",
            "send-batch",
            "--batch",
            &entries.to_string(),
            "--to",
            &f.recipient,
            "--fee-rate",
            "2",
            "--dry-run",
        ])
    };
    assert_eq!(reject(&duplicate)["code"], "invalid_input");
    let policy = f.data.join("policy.json");
    fs::write(&policy, r#"{"allow_protected_assets":false}"#).unwrap();
    assert_eq!(reject(&items)["code"], "spending_policy_blocked");
    fs::remove_file(policy).unwrap();
    let request = json!({"to":f.recipient,"transfers":items,"fee_rate":2});
    f.approve_and_sign("rune-batch", &request, &preview);
    post.assert_hits(0);
}

#[cfg(feature = "mcp")]
impl Fixture {
    fn mcp(&self, tool: &str, arguments: &Value, success: bool) -> Value {
        let started = Instant::now();
        let mut child = clean_cmd(&self.home)
            .env("ZINC_WALLET_KEY", "d4".repeat(32))
            .args([
                "--data-dir",
                self.data.to_str().unwrap(),
                "mcp",
                "serve",
                "--capabilities",
                "plan,execute",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        for request in [
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
                "protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"regtest","version":"1"}
            }}),
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":tool,"arguments":arguments}}),
        ] {
            writeln!(input, "{request}").unwrap();
        }
        drop(input);
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        let replies: Vec<Value> = String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(replies.len(), 2);
        assert_eq!(replies[1]["id"], 2);
        let result = &replies[1]["result"];
        assert_eq!(result["isError"], !success);
        metric(
            "mcp",
            &tool.replace('_', " "),
            started,
            serde_json::to_vec(&replies[1]).unwrap().len() + 1,
            success,
        );
        result["structuredContent"].clone()
    }
}

#[cfg(feature = "mcp")]
#[test]
fn mcp_and_cli_agree_on_verified_holdings_exact_transfer_and_refusal() {
    let f = Fixture::new(false);
    let cli = f.ok(&["rune", "sendable"]);
    let mcp = f.mcp("rune_sendable", &json!({}), true);
    assert_eq!(cli["runes"], mcp["runes"]);
    let args =
        json!({"rune":"1:1","amount_display":"10","fee_rate":2,"to":f.recipient,"dry_run":true});
    let cli_args = [
        "rune",
        "send",
        "--rune",
        "1:1",
        "--to",
        &f.recipient,
        "--amount-display",
        "10",
        "--fee-rate",
        "2",
        "--dry-run",
    ];
    let cli = f.ok(&cli_args);
    let mcp = f.mcp("rune_send", &args, true);
    for key in [
        "rune_id",
        "amount_raw",
        "amount_display",
        "intent",
        "psbt_sha256",
        "safe_to_send",
        "postage_sats",
        "fee_sats",
    ] {
        assert_eq!(cli[key], mcp[key], "mismatched field {key}");
    }
    fs::write(
        f.data.join("policy.json"),
        r#"{"allow_protected_assets":false}"#,
    )
    .unwrap();
    let cli_err = f.rejected(&cli_args);
    let mcp_err = f.mcp("rune_send", &args, false);
    assert_eq!(cli_err["code"], "spending_policy_blocked");
    assert_eq!(
        cli_err["code"],
        mcp_err.get("error").unwrap_or(&mcp_err)["code"]
    );
}

fn exercise_broadcast(status: u16, expected: &str) {
    let f = Fixture::new(false);
    // An ambiguous 5xx can mean that Esplora accepted the transaction but
    // the response was lost. The mock does not expose it via GET initially.
    let submission = f.esplora.mock(|when, then| {
        when.method(POST).path("/tx");
        then.status(status);
    });
    f.ok(&[
        "grant",
        "set",
        "--recipient",
        &f.recipient,
        "--max-sats-24h",
        "1000",
        "--max-fees-24h",
        "2000",
        "--rune-limit",
        "1:1=1000",
        "--expires-in-secs",
        "600",
    ]);
    let request = json!({"to":f.recipient,"rune":"1:1","amount_raw":"1000","fee_rate":2});
    let planned = f.ok(&[
        "transfer",
        "plan",
        "--kind",
        "rune",
        "--request",
        &request.to_string(),
    ]);
    let id = planned["plan_id"].as_str().unwrap();
    assert_eq!(planned["intent"]["amount"], "1000");
    let available = f.ok(&["rune", "sendable"]);
    assert_eq!(available["runes"][0]["sendable"], "0");
    assert_eq!(available["runes"][0]["reserved"], "1000");
    let usage = || f.ok(&["grant", "show"])["used_and_reserved_24h"]["runes_raw"]["1:1"].clone();
    assert_eq!(usage(), "1000");
    f.rejected(&["transfer", "execute", "--plan-id", id, "--sign-only"]);
    submission.assert_hits(0);
    let execute = ["transfer", "execute", "--plan-id", id];
    let receipt = f.ok(&execute);
    assert_eq!(receipt["state"], expected);
    let txid = receipt["txid"].as_str().unwrap();
    assert!(Txid::from_str(txid).is_ok());
    assert!(receipt.get("psbt").is_none());
    assert_eq!(receipt["outputs"][0]["address"], f.recipient);
    assert_eq!(receipt["outputs"][0]["runes"][0]["amount_raw"], "1000");
    let duplicate = f.ok(&execute);
    assert_eq!(duplicate["state"], expected);
    assert_eq!(duplicate["txid"], txid);
    let status = f.ok(&["operation", "status", "--plan-id", id]);
    assert_eq!(status["txid"], txid);
    assert_eq!(status["state"], expected);
    assert_eq!(usage(), "1000");
    submission.assert_hits(1);
}

#[test]
fn approved_full_rune_transfer_submits_once_and_cannot_export_signatures() {
    exercise_broadcast(200, "accepted");
}

#[test]
fn ambiguous_full_rune_submission_keeps_budget_reserved_after_retry() {
    exercise_broadcast(503, "unknown");
}

#[cfg(feature = "mcp")]
#[test]
fn mcp_plan_cli_approval_mcp_execution_and_cli_replay_share_one_operation() {
    let f = Fixture::new(false);
    let submission = f.esplora.mock(|when, then| {
        when.method(POST).path("/tx");
        then.status(200);
    });
    let request = json!({"to":f.recipient,"rune":"1:1","amount_raw":"1000","fee_rate":2});
    let p = f.mcp(
        "transfer_plan",
        &json!({"kind":"rune","request":request,"idempotency_key":"plan-once"}),
        true,
    );
    let id = p["plan_id"].as_str().unwrap();
    let again = f.ok(&[
        "--idempotency-key",
        "plan-once",
        "transfer",
        "plan",
        "--kind",
        "rune",
        "--request",
        &request.to_string(),
    ]);
    assert_eq!(again["plan_id"], id);
    assert_eq!(again["idempotency"]["replayed"], true);
    let denied = f.mcp("transfer_execute", &json!({"plan_id":id}), false);
    assert_eq!(
        denied.get("error").unwrap_or(&denied)["code"],
        "approval_required"
    );
    submission.assert_hits(0);
    let reviewed = f.ok(&["operation", "status", "--plan-id", id]);
    assert_eq!(reviewed["outputs"], p["outputs"]);
    f.ok(&[
        "transfer",
        "approve",
        "--plan-id",
        id,
        "--review-hash",
        reviewed["review_hash"].as_str().unwrap(),
    ]);
    let receipt = f.mcp(
        "transfer_execute",
        &json!({"plan_id":id,"idempotency_key":"submit-once"}),
        true,
    );
    assert_eq!(receipt["state"], "accepted");
    assert!(receipt.get("psbt").is_none());
    let duplicate = f.ok(&[
        "--idempotency-key",
        "submit-once",
        "transfer",
        "execute",
        "--plan-id",
        id,
    ]);
    assert_eq!(duplicate["idempotency"]["replayed"], true);
    assert_eq!(duplicate["txid"], receipt["txid"]);
    assert_eq!(
        f.mcp("operation_status", &json!({"plan_id":id}), true)["txid"],
        receipt["txid"]
    );
    submission.assert_hits(1);
}
