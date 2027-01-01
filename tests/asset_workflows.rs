//! Run the CLI in a fresh process for every call to catch stale
//! asset classifications after reopening a persisted profile.
mod asset_support;
use asset_support::FundedMockBackends;
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use bitcoin::{psbt::Psbt, Address, Network};
use httpmock::prelude::*;
use serde_json::{json, Value};
use std::{fs, path::PathBuf, process::Command, str::FromStr};

struct Fixture {
    home: PathBuf,
    backends: FundedMockBackends,
    recipient: String,
}

fn cli(home: &std::path::Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_zinc-cli"));
    cmd.env_clear()
        .env("HOME", home)
        .env("ZINC_WALLET_KEY", "a3".repeat(32))
        .args(["--agent", "--network-retries", "0", "--data-dir"])
        .arg(home);
    cmd
}

fn invoke(cmd: &mut Command, args: &[&str], ok: bool) -> Value {
    let result = cmd.args(args).output().unwrap();
    let value: Value = serde_json::from_slice(&result.stdout).expect("a single agent envelope");
    assert_eq!(
        value["ok"],
        ok,
        "{} {}: {}",
        args[0],
        args.get(1).unwrap_or(&""),
        value["error"]
    );
    assert_eq!(result.status.success(), ok);
    value
}

impl Fixture {
    fn new(start: impl FnOnce(&str, &str) -> FundedMockBackends) -> Self {
        // Parallel test threads can observe identical wall-clock timestamps.
        let mut nonce = [0_u8; 16];
        getrandom::getrandom(&mut nonce).unwrap();
        let home = std::env::temp_dir().join(format!("zinc-asset-{}", hex::encode(nonce)));
        fs::create_dir(&home).unwrap();
        invoke(
            &mut cli(&home),
            &["wallet", "init", "--network", "regtest", "--scheme", "dual"],
            true,
        );
        let pay = invoke(&mut cli(&home), &["address", "payment"], true);
        let tap = invoke(&mut cli(&home), &["address", "taproot"], true);
        let recipient = invoke(
            &mut cli(&home),
            &["address", "taproot", "--index", "125"],
            true,
        );
        let backends = start(
            pay["address"].as_str().unwrap(),
            tap["address"].as_str().unwrap(),
        );
        Self {
            home,
            backends,
            recipient: recipient["address"].as_str().unwrap().to_owned(),
        }
    }

    fn command(&self) -> Command {
        let mut cmd = cli(&self.home);
        cmd.args([
            "--esplora-url",
            &self.backends.esplora.base_url(),
            "--ord-url",
            &self.backends.ord.base_url(),
        ]);
        cmd
    }

    fn run(&self, args: &[&str]) -> Value {
        invoke(&mut self.command(), args, true)
    }

    fn sign_plan(&self, kind: &str, request: &Value) -> Psbt {
        let no_post = self.backends.esplora.mock(|when, then| {
            when.method(POST).path("/tx");
            then.status(500);
        });
        let plan = self.run(&[
            "transfer",
            "plan",
            "--kind",
            kind,
            "--request",
            &request.to_string(),
        ]);
        let id = plan["plan_id"].as_str().unwrap();
        assert_eq!(plan["state"], "planned");
        assert!(plan.get("psbt").is_none());
        let outs = plan["outputs"].as_array().unwrap();
        for (n, out) in outs.iter().enumerate() {
            assert_eq!(out["change"], kind != "inscription" || n != 0);
        }
        let charged = if kind == "inscription" {
            outs[0]["value_sats"].as_u64().unwrap()
        } else {
            0
        };
        let usage = self.run(&["grant", "show"]);
        assert_eq!(usage["used_and_reserved_24h"]["sats"], charged);
        assert_eq!(usage["used_and_reserved_24h"]["fee_sats"], plan["fee_sats"]);
        if kind == "inscription" {
            let outputs = self.run(&["utxo", "list", "--spendable-only"]);
            assert_eq!(outputs["utxos"], json!([]));
            let balance = self.run(&["balance", "--sync"]);
            assert_eq!(balance["spendable"]["confirmed"], 0);
            let portfolio = self.run(&["portfolio", "inspect"]);
            assert_eq!(portfolio["summary"]["spendable_sats"], 0);
            assert_eq!(portfolio["utxos"][0]["reserved"], true);
            let explanation = self.run(&["asset", "explain", &self.backends.inscription_id]);
            assert!(explanation["carriers"][0]["blocked_reasons"]
                .as_array()
                .unwrap()
                .contains(&json!("input_reserved")));
        }
        let approved = self.run(&[
            "transfer",
            "approve",
            "--plan-id",
            id,
            "--review-hash",
            plan["review_hash"].as_str().unwrap(),
        ]);
        assert_eq!(approved["state"], "approved");
        let signed = self.run(&["transfer", "execute", "--plan-id", id, "--sign-only"]);
        assert_eq!(signed["state"], "signed");
        assert_eq!(
            self.run(&["grant", "show"])["used_and_reserved_24h"]["sats"],
            charged
        );
        assert_eq!(signed["review_hash"], plan["review_hash"]);
        let psbt =
            Psbt::deserialize(&B64.decode(signed["psbt"].as_str().unwrap()).unwrap()).unwrap();
        assert!(psbt.inputs.iter().all(|i| i.final_script_witness.is_some()));
        assert_eq!(
            psbt.unsigned_tx.input[0].previous_output.txid,
            self.backends.funding_tx.compute_txid()
        );
        no_post.assert_hits(0);
        psbt
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.home);
    }
}

#[test]
fn rare_carrier_never_becomes_cardinal_after_restart() {
    let f = Fixture::new(|pay, tap| {
        FundedMockBackends::with_assets(pay, tap, 546, 0, 5_000_000_000, 5_000_200_001)
    });
    f.run(&["sync", "ordinals"]);
    let cached = f.run(&["utxo", "list"]);
    assert_eq!(cached["cached"], true);
    assert_eq!(cached["utxos"][0]["valueSats"], 100_000);
    assert_eq!(cached["utxos"][0]["eligibility"], "unknown");
    assert!(cached["utxos"][0]["hasRareSats"].is_null());
    let balance = f.run(&["balance"]);
    assert!(balance["spendable"].is_null());
    assert_eq!(balance["cached"], true);
    let live = f.run(&["utxo", "list", "--spendable-only"]);
    assert_eq!(live["utxos"], json!([]));
    assert_eq!(live["synced"], true);
    let verified = f.run(&["balance", "--sync"]);
    assert_eq!(verified["spendable"]["confirmed"], 0);
    assert_eq!(verified["total"]["confirmed"], 100_546);
    assert_eq!(verified["inscribed_sats"], 546);
    // No fallback to cache when the Ord index becomes unavailable.
    let query = invoke(
        cli(&f.home).args([
            "--esplora-url",
            &f.backends.esplora.base_url(),
            "--ord-url",
            &f.backends.esplora.base_url(),
        ]),
        &["utxo", "list", "--spendable-only"],
        false,
    );
    assert!(query.get("utxos").is_none());
}

#[test]
fn verified_portfolio_pagination_history_and_inscription_delivery() {
    let f = Fixture::new(FundedMockBackends::start);
    let page = f.run(&["portfolio", "inspect", "--sync", "--limit", "1"]);
    assert_eq!(
        page["verification"]["ord_indexed_height"],
        f.backends.block_height
    );
    assert_eq!(page["summary"]["spendable_sats"], 100_000);
    assert_eq!(page["summary"]["inscription_count"], 1);
    assert_eq!(page["utxos"][0]["cardinal_spendable"], true);
    let next = f.run(&[
        "portfolio",
        "inspect",
        "--cursor",
        page["next_cursor"].as_str().unwrap(),
    ]);
    assert_eq!(next["snapshot_id"], page["snapshot_id"]);
    assert_eq!(next["utxos"][0]["cardinal_spendable"], false);
    assert!(next["next_cursor"].is_null());
    let changes = f.run(&[
        "portfolio",
        "changes",
        "--since",
        page["snapshot_id"].as_str().unwrap(),
    ]);
    for key in ["added", "changed", "removed"] {
        assert_eq!(changes[key], json!([]));
    }
    // The carrier is the only external payment. Index-zero funding
    // change must not exhaust the operator's per-transaction budget.
    fs::write(f.home.join("policy.json"), r#"{"max_sats_per_tx":546}"#).unwrap();
    let id = &f.backends.inscription_id;
    let explain = f.run(&["asset", "explain", id]);
    assert_eq!(explain["carriers"][0]["inscriptions"][0]["id"], *id);
    let dry = f.run(&[
        "inscription",
        "send",
        "--id",
        id,
        "--to",
        &f.recipient,
        "--fee-rate",
        "2",
        "--dry-run",
    ]);
    assert_eq!(dry["dry_run"], true);
    let psbt = f.sign_plan(
        "inscription",
        &json!({"id":id,"to":f.recipient,"fee_rate":2}),
    );
    let expected = Address::from_str(&f.recipient)
        .unwrap()
        .require_network(Network::Regtest)
        .unwrap();
    assert_eq!(
        psbt.unsigned_tx.output[0].script_pubkey,
        expected.script_pubkey()
    );
    assert_eq!(psbt.unsigned_tx.output[0].value.to_sat(), 546);
    assert_eq!(psbt.unsigned_tx.input[0].previous_output.vout, 1);
    assert_eq!(psbt.unsigned_tx.input[1].previous_output.vout, 0);
}

#[test]
fn retain_rare_sat_and_inscription_together_during_extraction() {
    let f = Fixture::new(|pay, tap| {
        FundedMockBackends::with_assets(pay, tap, 8_000, 0, 5_000_000_001, 10_000_000_000)
    });
    let source = format!("{}:1", f.backends.funding_txid);
    let sats = f.run(&["sat", "list", "--rarity", "uncommon"]);
    assert_eq!(sats["total"], 1);
    let located = f.run(&["sat", "locate", "10000000000"]);
    assert_eq!(located["sat"]["outpoint"], source);
    assert_eq!(
        located["sat"]["inscription_ids"][0],
        f.backends.inscription_id
    );
    let explain = f.run(&["asset", "explain", "10000000000"]);
    assert_eq!(
        explain["carriers"][0]["blocked_reasons"],
        json!(["inscription", "rare_sat"])
    );
    for args in [
        vec![
            "inscription",
            "send",
            "--id",
            &f.backends.inscription_id,
            "--to",
            &f.recipient,
            "--fee-rate",
            "2",
            "--postage-sats",
            "8000",
        ],
        vec![
            "inscription",
            "salvage",
            "--outpoint",
            &source,
            "--fee-rate",
            "2",
        ],
    ] {
        let err = invoke(&mut f.command(), &args, false);
        assert_eq!(err["error"]["code"], "policy_blocked");
    }
    let preview = f.run(&[
        "sat",
        "extract",
        "--outpoint",
        &source,
        "--fee-rate",
        "2",
        "--dry-run",
    ]);
    assert_eq!(preview["safe_to_send"], true);
    let psbt = f.sign_plan("extract", &json!({"outpoint":source,"fee_rate":2}));
    assert_eq!(psbt.unsigned_tx.output[0].value.to_sat(), 546);
    assert_eq!(
        psbt.unsigned_tx.output[0].script_pubkey,
        f.backends.funding_tx.output[1].script_pubkey
    );
    assert_eq!(psbt.unsigned_tx.input[0].previous_output.vout, 1);
    assert_eq!(psbt.unsigned_tx.input[1].previous_output.vout, 0);
}

#[test]
fn salvage_preserves_nonzero_offset_and_spending_policy() {
    let f = Fixture::new(|pay, tap| {
        FundedMockBackends::with_assets(pay, tap, 8_000, 777, 5_000_000_001, 5_000_200_001)
    });
    let source = format!("{}:1", f.backends.funding_txid);
    let export = f.home.join("unsigned.psbt");
    let args = [
        "inscription",
        "salvage",
        "--outpoint",
        &source,
        "--fee-rate",
        "2",
        "--dry-run",
        "--out-file",
        export.to_str().unwrap(),
    ];
    let policy = f.home.join("policy.json");
    fs::write(&policy, r#"{"allow_protected_assets":false}"#).unwrap();
    let blocked = invoke(&mut f.command(), &args, false);
    assert_eq!(blocked["error"]["code"], "spending_policy_blocked");
    fs::remove_file(policy).unwrap();
    let dry = f.run(&args);
    assert!(!export.exists());
    assert_eq!(dry["safe_to_send"], true);
    let psbt = f.sign_plan("salvage", &json!({"outpoint":source,"fee_rate":2}));
    assert_eq!(psbt.unsigned_tx.input.len(), 1);
    assert_eq!(psbt.unsigned_tx.output[0].value.to_sat(), 777);
    assert_eq!(psbt.unsigned_tx.output[1].value.to_sat(), 546);
    assert_eq!(
        psbt.unsigned_tx.output[1].script_pubkey,
        f.backends.funding_tx.output[1].script_pubkey
    );
}

#[test]
fn changes_detect_reclassification_and_reject_stale_cursor() {
    let mut f = Fixture::new(FundedMockBackends::start);
    let before = f.run(&["portfolio", "inspect", "--limit", "1"]);
    let address = |index: usize| {
        Address::from_script(
            &f.backends.funding_tx.output[index].script_pubkey,
            Network::Regtest,
        )
        .unwrap()
        .to_string()
    };
    // Same outpoints, revised classifications. No persisted balances
    // or past query results may substitute for live eligibility.
    f.backends = FundedMockBackends::with_assets(
        &address(0),
        &address(1),
        546,
        0,
        5_000_000_000,
        5_000_200_001,
    );
    let changes = f.run(&[
        "portfolio",
        "changes",
        "--since",
        before["snapshot_id"].as_str().unwrap(),
    ]);
    assert_ne!(before["snapshot_id"], changes["snapshot_id"]);
    assert_eq!(changes["changed"].as_array().unwrap().len(), 1);
    assert_eq!(changes["changed"][0]["cardinal_spendable"], false);
    let err = invoke(
        &mut f.command(),
        &[
            "portfolio",
            "inspect",
            "--cursor",
            before["next_cursor"].as_str().unwrap(),
        ],
        false,
    );
    assert_eq!(err["error"]["code"], "invalid_input");
}

#[path = "transfer_workflows/mod.rs"]
mod transfer_workflows;
